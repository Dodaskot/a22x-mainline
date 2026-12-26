//! External radio evidence belongs to a voice selection, never to an
//! inferred CS registration. Only the current controller can supply epochs.
use super::{clocks, Backend, Binding, Clock, Error, Gate, Link, Requirements, Result, Slot, Work};

#[derive(Clone, Copy)]
pub(crate) struct Observation {
    /// The observed voice line, including its generation.
    pub(crate) owner: Binding,
    pub(crate) observed_ns: u64,
    pub(crate) valid_until_ns: u64,
    pub(crate) enabled: Option<bool>,
    pub(crate) stopping: Option<bool>,
    pub(crate) pending_end: Option<bool>,
    pub(crate) connected: Option<bool>,
    pub(crate) switching: Option<bool>,
    /// Raw packet access code. MM's AccessTechnologies is a bit mask.
    pub(crate) act: Option<u32>,
}

/// A closed gate is a normal poll outcome. Only Ready states that the
/// bearer and controller could carry USSI. Selection still requires the
/// original CS refusal evidence and a subsequent explicit user request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Readiness {
    Ready,
    Disabled,
    NoRegistration,
    Incomplete,
    Expired,
    Stale,
    Unavailable,
}

impl Observation {
    fn requirements(
        self,
        b: &Backend,
        now: Clock,
        link: Option<Link>,
    ) -> std::result::Result<Requirements, Readiness> {
        if self.owner.generation == 0
            || b.line(self.owner.slot).owner != self.owner
            || self.observed_ns > now.boot_ns
            || self.valid_until_ns <= self.observed_ns
        {
            return Err(Readiness::Stale);
        }
        if self.valid_until_ns <= now.boot_ns {
            return Err(Readiness::Expired);
        }
        // An explicit stop or another selected line revokes this lane
        // without requiring any bearer fields from the stopped owner.
        if self.owner.slot != Slot::One
            || self.enabled == Some(false)
            || self.stopping == Some(true)
        {
            return Err(Readiness::Disabled);
        }
        // MM also sets this flag for an active call. A call prevents
        // admission now, but does not end the registration or its cookie.
        if self.pending_end == Some(true) {
            return Err(Readiness::Unavailable);
        }
        let (
            Some(enabled),
            Some(stopping),
            Some(pending_end),
            Some(connected),
            Some(switching),
            Some(act),
        ) = (
            self.enabled,
            self.stopping,
            self.pending_end,
            self.connected,
            self.switching,
            self.act,
        )
        else {
            return Err(Readiness::Incomplete);
        };
        let link = link.ok_or(Readiness::NoRegistration)?;
        if self.owner != link.owner {
            return Err(Readiness::Stale);
        }
        if !b.line(self.owner.slot).state.unlocked() {
            return Err(Readiness::Unavailable);
        }
        Ok(Requirements {
            owner: self.owner,
            worker_epoch: link.worker,
            registration_epoch: link.epoch,
            observed_ns: self.observed_ns,
            valid_until_ns: self.valid_until_ns,
            enabled,
            stopping,
            pending_end,
            connected,
            switching,
            act: Some(act),
        })
    }
}

impl Gate {
    fn suspend(&mut self, link: Option<Link>, stamp: u64) {
        self.sample = None;
        if let Some(link) = link.filter(|l| !self.is_retired(*l)) {
            let floor = self
                .latest
                .filter(|(old, _)| *old == link)
                .map_or(stamp, |(_, old)| old.max(stamp));
            self.latest = Some((link, floor));
        }
    }
}

impl Work {
    /// Called by MM after the scheduler has consumed all notices of this
    /// turn. No controller is created and this method never selects a lane.
    pub(crate) fn ims_ussd_poll(
        &mut self,
        b: &Backend,
        sample: Option<Observation>,
    ) -> Result<Readiness> {
        let now = clocks()?;
        let owner = b.line(Slot::One).owner;
        if self.ussd.binding(Slot::One) != Some(owner) {
            self.ims_ussd.prune(None);
            return Ok(if self.ussd.binding(Slot::One).is_none() {
                Readiness::NoRegistration
            } else {
                Readiness::Stale
            });
        }
        let live = Link::live(&self.ims, owner).ok();
        let floor = self.ims_ussd.latest.filter(|(old, _)| Some(*old) == live);
        let decision = sample.ok_or(Readiness::Incomplete).and_then(|s| {
            if floor.is_some_and(|(_, stamp)| s.observed_ns < stamp) {
                // A delayed stop cannot tear down a newer IMS dialogue.
                return Err(Readiness::Stale);
            }
            s.requirements(b, now, live)
        });
        let requirements = match decision {
            Err(Readiness::Disabled) => {
                self.end_ussi(owner, self.ims.worker_epoch(owner), now)?;
                return Ok(Readiness::Disabled);
            }
            Err(reason) => {
                // A missing radio observation has no authority to end a
                // dialogue. Keep its terminal notice routable on this epoch.
                let stamp = sample.map_or(now.boot_ns, |s| s.observed_ns.min(now.boot_ns));
                self.ims_ussd.suspend(live, stamp);
                self.ims_ussd_refresh(b, owner)?;
                return Ok(reason);
            }
            Ok(r) => r,
        };
        let link = live.ok_or(Error::Stale)?;
        if self.ims_ussd.is_retired(link) || !self.ims.readiness(owner).registered {
            self.ims_ussd.suspend(live, now.boot_ns);
            self.ims_ussd_refresh(b, owner)?;
            return Ok(Readiness::NoRegistration);
        }
        match self.ims_ussd_sample(b, requirements) {
            Ok(()) => (),
            Err(Error::Stale) => {
                let now = clocks()?;
                self.ims_ussd.suspend(live, now.boot_ns);
                // ims_ussd_sample already refreshed the controller, including
                // a rejected capture. Do not retry its side effects.
                return Ok(if requirements.valid_until_ns <= now.boot_ns {
                    Readiness::Expired
                } else {
                    Readiness::Stale
                });
            }
            Err(error) => return Err(error),
        }
        let now = clocks()?;
        if requirements.valid_until_ns <= now.boot_ns {
            self.ims_ussd.suspend(live, now.boot_ns);
            self.ims_ussd_refresh(b, owner)?;
            return Ok(Readiness::Expired);
        }
        let policy = self.ims_ussd.policy(b, link, now, self.ussi_busy())?;
        let enabled = b.line(owner.slot).state.registered()
            && self
                .ims_ussd_registration(owner, policy)
                .is_some_and(|r| self.ims_ussd.usable(link, r));
        Ok(if enabled {
            Readiness::Ready
        } else {
            Readiness::Unavailable
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::synthetic::{at, A, B, EPOCH, ONLINE};
    use super::super::ussd;
    use super::*;
    use a22x_telephony::subscription::{Line, LineState};
    use std::num::NonZeroU32;

    const LIVE: Link = Link {
        owner: A,
        worker: 4,
        epoch: EPOCH,
    };

    fn observed() -> Observation {
        Observation {
            owner: A,
            observed_ns: at(2).boot_ns,
            valid_until_ns: at(8).boot_ns,
            enabled: Some(true),
            stopping: Some(false),
            pending_end: Some(false),
            connected: Some(true),
            switching: Some(false),
            act: Some(33),
        }
    }

    fn backend() -> Backend {
        let mut b = Backend::new(NonZeroU32::new(1).unwrap());
        for owner in [A, B] {
            b.update_line(Line {
                owner,
                state: LineState::Home,
            })
            .unwrap();
        }
        b
    }

    #[test]
    fn a_connected_line_never_supplies_a_missing_worker_registration() {
        let b = backend();
        let mut work = Work::new(None);
        assert_eq!(work.ims_ussd_poll(&b, None), Ok(Readiness::NoRegistration));
        work.ussd.bind(A).unwrap();
        let fresh = clocks().unwrap().boot_ns;
        let sample = Observation {
            observed_ns: fresh,
            valid_until_ns: fresh + 3_000_000_000,
            ..observed()
        };
        assert_eq!(
            work.ims_ussd_poll(&b, Some(sample)),
            Ok(Readiness::NoRegistration)
        );
        assert_eq!(work.ims_ussd_poll(&b, None), Ok(Readiness::Incomplete));
        assert!(work.ims_ussd.sample.is_none());
        assert!(work.ims_ussd.accepted.is_none());
    }

    #[test]
    fn caller_does_not_supply_epochs_or_infer_ims_from_cs() {
        let b = backend();
        let radio = observed();
        let requirements = radio.requirements(&b, at(2), Some(LIVE)).unwrap();
        assert_eq!(
            (requirements.worker_epoch, requirements.registration_epoch),
            (4, EPOCH)
        );
        assert_eq!(
            radio.requirements(&b, at(2), None).err(),
            Some(Readiness::NoRegistration)
        );
        for radio in [
            Observation {
                enabled: None,
                ..radio
            },
            Observation {
                stopping: None,
                ..radio
            },
            Observation {
                pending_end: None,
                ..radio
            },
            Observation {
                connected: None,
                ..radio
            },
            Observation {
                switching: None,
                ..radio
            },
            Observation { act: None, ..radio },
        ] {
            assert_eq!(
                radio.requirements(&b, at(2), Some(LIVE)).err(),
                Some(Readiness::Incomplete)
            );
        }
    }

    #[test]
    fn explicit_stop_acts_only_on_the_current_voice_selection() {
        let b = backend();
        let radio = observed();
        for stop in [
            Observation { owner: B, ..radio },
            Observation {
                enabled: Some(false),
                act: None,
                ..radio
            },
            Observation {
                stopping: Some(true),
                ..radio
            },
        ] {
            let check = |stamp| stop.requirements(&b, at(stamp), Some(LIVE)).err();
            assert_eq!(check(1), Some(Readiness::Stale));
            assert_eq!(check(2), Some(Readiness::Disabled));
            assert_eq!(check(8), Some(Readiness::Expired));
            let stale = Observation {
                owner: Binding {
                    generation: stop.owner.generation + 1,
                    ..stop.owner
                },
                ..stop
            };
            assert_eq!(
                stale.requirements(&b, at(3), Some(LIVE)).err(),
                Some(Readiness::Stale)
            );
        }
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    #[test]
    fn a_missing_observation_can_only_hold_an_inert_mode_wait_on_the_same_link() {
        let mut gate = Gate::default();
        let b = backend();
        assert!(!gate.gap_for(Some(LIVE)));
        let sample = observed().requirements(&b, at(2), Some(LIVE)).unwrap();
        gate.capture(sample, &b, LIVE, at(2)).unwrap();
        assert!(!gate.gap_for(Some(LIVE)));
        gate.suspend(Some(LIVE), at(3).boot_ns);
        assert!(gate.gap_for(Some(LIVE)));
        assert!(!gate.mode_sample_gap(&Work::new(None).ims, &b));
        assert!(gate.policy(&b, LIVE, at(3), false).is_err());
        assert!(!gate.gap_for(None));
        let replacement = Link { worker: 9, ..LIVE };
        assert!(!gate.gap_for(Some(replacement)));
        assert!(!gate.gap_for(Some(Link {
            epoch: EPOCH + 1,
            ..LIVE
        })));
        gate.link = Some(replacement);
        assert!(!gate.gap_for(Some(LIVE)));
        gate.link = Some(LIVE);
        gate.accepted = Some((replacement, ussd::Mode::Online));
        assert!(!gate.gap_for(Some(LIVE)));
        gate.accepted = Some((LIVE, ussd::Mode::Online));
        gate.ready = Some((LIVE, 7, ussd::Mode::Online));
        assert!(!gate.gap_for(Some(LIVE)));
        gate.ready = None;
        assert!(gate.gap_for(Some(LIVE)));
        gate.stopped = Some((LIVE.owner, LIVE.worker));
        assert!(!gate.gap_for(Some(LIVE)));
        gate.stopped = None;
        gate.retired = Some(LIVE);
        assert!(!gate.gap_for(Some(LIVE)));
    }

    #[test]
    fn voice_occupancy_suspends_without_retiring_the_registration() {
        let b = backend();
        let mut gate = Gate {
            link: Some(LIVE),
            accepted: Some((LIVE, ussd::Mode::Online)),
            ..Default::default()
        };
        let radio = observed();
        let sample = radio.requirements(&b, at(2), Some(LIVE)).unwrap();
        gate.capture(sample, &b, LIVE, at(2)).unwrap();
        let busy = Observation {
            observed_ns: at(3).boot_ns,
            pending_end: Some(true),
            ..radio
        };
        assert_eq!(
            busy.requirements(&b, at(3), Some(LIVE)).err(),
            Some(Readiness::Unavailable)
        );
        gate.suspend(Some(LIVE), busy.observed_ns);
        assert!(gate.policy(&b, LIVE, at(3), false).is_err());
        assert!(matches!(
            gate.capture(sample, &b, LIVE, at(3)),
            Err(Error::Stale)
        ));
        assert!(gate.accepted.is_some() && !gate.is_retired(LIVE));
        let resumed = Observation {
            observed_ns: at(4).boot_ns,
            ..radio
        };
        let sample = resumed.requirements(&b, at(4), Some(LIVE)).unwrap();
        gate.capture(sample, &b, LIVE, at(4)).unwrap();
        assert_eq!(gate.policy(&b, LIVE, at(4), false).unwrap().act, Some(33));
        assert!(gate.policy(&b, LIVE, at(8), false).is_err());
    }

    #[test]
    fn mode_and_controller_match_the_accepted_ready() {
        let mut gate = Gate {
            link: Some(LIVE),
            ..Default::default()
        };
        let reg = |availability| ussd::Registration {
            owner: A,
            epoch: EPOCH,
            availability,
        };
        assert!(!gate.usable(LIVE, reg(ONLINE)));
        for mode in [ussd::Mode::Online, ussd::Mode::Exempt] {
            gate.accepted = Some((LIVE, mode));
            assert!(gate.usable(LIVE, reg(ONLINE)));
            assert!(!gate.usable(Link { worker: 9, ..LIVE }, reg(ONLINE)));
            for a in [
                ussd::Availability {
                    connected: false,
                    ..ONLINE
                },
                ussd::Availability {
                    switching: true,
                    ..ONLINE
                },
            ] {
                assert_eq!(gate.usable(LIVE, reg(a)), mode == ussd::Mode::Exempt);
            }
            for a in [
                ussd::Availability {
                    registered: false,
                    ..ONLINE
                },
                ussd::Availability {
                    worker_available: false,
                    ..ONLINE
                },
                ussd::Availability {
                    in_call: true,
                    ..ONLINE
                },
                ussd::Availability {
                    act: Some(0x4000),
                    ..ONLINE
                },
                ussd::Availability {
                    act: None,
                    ..ONLINE
                },
            ] {
                assert!(!gate.usable(LIVE, reg(a)));
            }
        }
        let next = Link {
            epoch: EPOCH + 1,
            ..LIVE
        };
        gate.ready = Some((next, 1, ussd::Mode::Online));
        gate.retire(LIVE);
        assert!(gate.link.is_none() && gate.accepted.is_none());
        assert!(gate.ready.is_some_and(|(l, _, _)| l == next));
        assert!(gate.is_retired(Link { worker: 5, ..LIVE }));
        assert!(!gate.is_retired(next));
    }
}
