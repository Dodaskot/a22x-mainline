//! The scheduler reads the private worker and its public notices on different
//! turns. Bind them before deciding the voice route. No worker starts here.
use super::{calls, ims_adapter, Binding, Error, Result};

#[derive(Default, Clone, Copy)]
pub(super) struct Evidence {
    worker: Option<Binding>,
    epoch: Option<u64>,
    registration: Option<u64>,
    uncertain: bool,
    /// The recorded worker has ended and nothing of it is open any more.
    ended: bool,
    state: ims_adapter::Readiness,
}

impl Evidence {
    pub(super) fn read(ims: &ims_adapter::Controller, owner: Binding) -> Self {
        let worker = ims.binding(owner.slot);
        Self {
            worker,
            ended: worker.is_some_and(|b| ims.ended(b)),
            epoch: ims.worker_epoch(owner),
            registration: ims.registration_epoch(owner),
            uncertain: ims.uncertain(owner.slot).is_some(),
            state: ims.readiness(owner),
        }
    }

    pub(super) fn apply(self, voice: &mut calls::Service, owner: Binding, cs: bool) -> Result<()> {
        if self.uncertain {
            return Err(Error::InProgress);
        }
        let unavailable = self.state == ims_adapter::Readiness::default();
        // The slot remembers its last worker until the next one starts. After
        // a change of the card that is the client of the old card. Once it has
        // ended it says nothing about this one: the line has no IMS, and a
        // call takes the circuit path as before the first client.
        let worker = self.worker.filter(|b| *b == owner || !self.ended);
        match (worker, self.epoch) {
            (None, None) if self.registration.is_none() && unavailable => {
                voice.registration(owner, cs, false, false)
            }
            (Some(current), Some(epoch)) if current == owner && epoch != 0 => {
                if !self.state.worker {
                    // Startup or withdrawal cannot establish an IMS route.
                    if !unavailable {
                        return Err(Error::Stale);
                    }
                    return voice.registration(owner, cs, false, false);
                }
                if self.state.registered && self.registration.is_none_or(|n| n == 0) {
                    return Err(Error::Stale);
                }
                voice.refresh_worker(owner, epoch, cs, self.state.registered, self.state.voice)
            }
            _ => Err(Error::Stale),
        }
    }

    pub(super) fn voice_available(self) -> bool {
        self.state.voice
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a22x_telephony::{
        backend::Backend,
        subscription::{Line, LineState, Slot},
    };
    use calls::{
        cs::Request,
        ims::{EventKind, Notice, NoticeKind},
        Gate, Intent,
    };
    use std::num::NonZeroU32;

    fn lines() -> (Backend, calls::Service) {
        let mut b = Backend::new(NonZeroU32::new(1).unwrap());
        let mut v = calls::Service::new(false, false);
        v.set_gate(Gate {
            owns_bus_name: true,
            present: true,
            local_audio_ready: true,
            sec_floor: Some(1),
            ..Gate::default()
        });
        for slot in Slot::ALL {
            let owner = Binding {
                slot,
                generation: 1,
            };
            b.update_line(Line {
                owner,
                state: LineState::Home,
            })
            .unwrap();
            v.seed(owner, 0).unwrap();
            v.registration(owner, true, false, false).unwrap();
        }
        b.drain().for_each(drop);
        (b, v)
    }
    fn event(b: &mut Backend, v: &mut calls::Service, binding: Binding, kind: NoticeKind) {
        let n = Notice {
            binding,
            serial: None,
            operation: None,
            kind,
        };
        let u = v.observe_worker(b, binding, 1, 7, None, &n).unwrap();
        assert!(u.intent.is_none() && u.reply.is_none());
    }
    fn live(owner: Binding) -> Evidence {
        Evidence {
            worker: Some(owner),
            epoch: Some(7),
            registration: Some(11),
            uncertain: false,
            ended: false,
            state: ims_adapter::Readiness {
                worker: true,
                registered: true,
                voice: true,
                ..Default::default()
            },
        }
    }
    /// A client that leaves, also to replace a doubted registration, never
    /// stands in the way of a circuit call. 112 always is one.
    #[test]
    fn a_line_dials_over_the_circuit_path_while_its_client_withdraws() {
        for slot in Slot::ALL {
            let owner = lines().0.line(slot).owner;
            let leaving = Evidence {
                state: ims_adapter::Readiness::default(),
                ..live(owner)
            };
            assert!(!leaving.voice_available());
            for number in ["112", "110", "+12025550123"] {
                let (mut b, mut v) = lines();
                leaving.apply(&mut v, owner, true).unwrap();
                let id = v
                    .prepare(&mut b, owner, 1, 1, Request::Create(number))
                    .unwrap()
                    .created
                    .unwrap();
                let u = v.prepare(&mut b, owner, 2, 1, Request::Start(id)).unwrap();
                assert!(matches!(u.intent, Some(Intent::Cs(_))));
            }
        }
    }

    #[test]
    fn exact_owner_and_ready_notice_precede_registration() {
        for slot in Slot::ALL {
            let (mut b, mut v) = lines();
            let owner = b.line(slot).owner;
            let evidence = live(owner);
            assert_eq!(evidence.apply(&mut v, owner, true), Err(Error::Stale));
            event(&mut b, &mut v, owner, NoticeKind::Publish(EventKind::Ready));
            event(
                &mut b,
                &mut v,
                owner,
                NoticeKind::Publish(EventKind::Registered),
            );
            evidence.apply(&mut v, owner, true).unwrap();
            for wrong in [
                Evidence {
                    worker: Some(Binding {
                        generation: 2,
                        ..owner
                    }),
                    ..evidence
                },
                Evidence {
                    epoch: Some(6),
                    ..evidence
                },
                Evidence {
                    epoch: None,
                    ..evidence
                },
                Evidence {
                    registration: None,
                    ..evidence
                },
                Evidence {
                    registration: Some(0),
                    ..evidence
                },
                Evidence {
                    worker: None,
                    ..evidence
                },
            ] {
                assert_eq!(wrong.apply(&mut v, owner, true), Err(Error::Stale));
            }
            assert_eq!(
                Evidence {
                    uncertain: true,
                    ..evidence
                }
                .apply(&mut v, owner, true),
                Err(Error::InProgress)
            );
            let _ = v.interrupt(owner);
            assert_eq!(evidence.apply(&mut v, owner, true), Err(Error::Stale));
        }
    }
    /// 23.12., 7154 s to 7463 s: a registered line loses its card, another
    /// card comes, its IMS is not there yet, and the user dials.
    #[test]
    fn a_new_card_dials_over_the_circuit_path_until_its_own_client_is_there() {
        for slot in Slot::ALL {
            for number in ["00000001", "112"] {
                let (mut b, mut v) = lines();
                let old = b.line(slot).owner;
                event(&mut b, &mut v, old, NoticeKind::Publish(EventKind::Ready));
                event(
                    &mut b,
                    &mut v,
                    old,
                    NoticeKind::Publish(EventKind::Registered),
                );
                live(old).apply(&mut v, old, true).unwrap();
                assert!(v.interrupt(old).is_none());
                let new = Binding {
                    generation: 2,
                    ..old
                };
                b.update_line(Line {
                    owner: new,
                    state: LineState::Home,
                })
                .unwrap();
                b.drain().for_each(drop);
                v.seed(new, 0).unwrap();
                let mut e = Evidence {
                    worker: Some(old),
                    ..Evidence::default()
                };
                // The old client still withdraws: no route is known.
                assert_eq!(e.apply(&mut v, new, true), Err(Error::Stale));
                e.ended = true;
                // Nothing of it may be doubtful either.
                e.uncertain = true;
                assert_eq!(e.apply(&mut v, new, true), Err(Error::InProgress));
                e.uncertain = false;
                e.apply(&mut v, new, true).unwrap();
                let id = v
                    .prepare(&mut b, new, 1, 1, Request::Create(number))
                    .unwrap()
                    .created
                    .unwrap();
                let u = v.prepare(&mut b, new, 2, 1, Request::Start(id)).unwrap();
                assert!(matches!(u.intent, Some(Intent::Cs(_))));
            }
        }
    }
    #[test]
    fn private_and_public_registration_must_intersect() {
        for slot in Slot::ALL {
            for (published, registered, withdrawn) in [
                (false, true, false),
                (true, false, false),
                (true, true, false),
                (true, true, true),
            ] {
                let (mut b, mut v) = lines();
                let owner = b.line(slot).owner;
                let ims = ims_adapter::Controller::new(0);
                Evidence::read(&ims, owner)
                    .apply(&mut v, owner, true)
                    .unwrap();
                event(&mut b, &mut v, owner, NoticeKind::Publish(EventKind::Ready));
                if published {
                    event(
                        &mut b,
                        &mut v,
                        owner,
                        NoticeKind::Publish(EventKind::Registered),
                    );
                }
                if withdrawn {
                    event(
                        &mut b,
                        &mut v,
                        owner,
                        NoticeKind::Withdraw(EventKind::Unregistered(
                            calls::ims::client::Reason::Expired,
                        )),
                    );
                }
                let mut e = live(owner);
                e.state.registered = registered;
                e.state.voice = registered;
                e.apply(&mut v, owner, true).unwrap();
                // Inspect an in-memory routing decision. No intent is dispatched.
                let id = v
                    .prepare(&mut b, owner, 1, 1, Request::Create("00000001"))
                    .unwrap()
                    .created
                    .unwrap();
                let u = v.prepare(&mut b, owner, 2, 1, Request::Start(id)).unwrap();
                assert_eq!(
                    matches!(u.intent, Some(Intent::Ims(_))),
                    published && registered && !withdrawn
                );
            }
        }
    }
}

#[cfg(all(test, feature = "service"))]
mod trial_tests {
    use a22x_ims_access::InviteTerms;

    /// The words are the ones the trial file has. Only a build for trials
    /// understands them.
    #[test]
    fn an_ordinary_build_knows_no_trial_words() {
        for words in ["no-timer", "precondition 199", "no-options"] {
            let known = InviteTerms::parse(words) != InviteTerms::default();
            assert_eq!(known, cfg!(feature = "trials"), "{words}");
        }
    }
}
