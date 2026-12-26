use super::super::{EventKind, NoticeKind, Worker};
use super::*;

fn published_worker(owner: Binding, serial: u64, epoch: Option<u64>) -> Worker {
    let mut w = Worker::new(owner, serial);
    if epoch.is_some() {
        let (_, seen) = w.public(&NoticeKind::Publish(EventKind::Registered), epoch);
        assert_eq!(seen, epoch);
    }
    w
}

// No worker or port is opened. Reuse Worker::readiness to model the published
// capabilities, including registration with media temporarily unavailable.
impl Port {
    pub(crate) fn fixture(owner: Binding, serial: u64, epoch: Option<u64>) -> Self {
        let w = published_worker(owner, serial, epoch);
        Self {
            bound: Some(owner),
            worker: Some((owner, serial)),
            last_mm: serial,
            phase: Some(Phase::Running),
            epoch,
            published: w.published,
            registered: epoch.is_some(),
            ready: w.readiness(true, epoch, epoch.is_some(), false, false),
            ..Self::default()
        }
    }
}

/// 23.12., 25 s to 49 s of a start: SIM2 waits for an answer of its operator.
/// SIM1 has its session and no client yet.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn a_registration_under_way_does_not_unsettle_the_other_line() {
    for slot in Slot::ALL {
        let owner = |slot| Binding {
            slot,
            generation: 3,
        };
        let other = owner(Slot::ALL[1 - slot as usize]);
        let mut waiting = Port::fixture(other, 5, None);
        waiting.pending = true;
        let mut ports = [Port::default(); 2];
        ports[other.slot as usize] = waiting;
        let lines = Slot::ALL.map(|s| (owner(s), true));
        assert!(!settled(ports, lines));
        assert!(ports[slot as usize].quiet(owner(slot), true));
        assert!(!ports[other.slot as usize].quiet(other, true));
    }
}

#[test]
fn profile_gate_distinguishes_voice_use_from_registration_on_both_lines() {
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 3,
        };
        for mask in 0u16..512 {
            let yes = |n: u32| mask & (1u16 << n) != 0;
            let registered = yes(0);
            let epoch = registered.then_some(23);
            let w = published_worker(owner, 5, epoch);
            let mut p = Port::fixture(owner, 5, epoch);
            p.ready = w.readiness(true, epoch, registered, yes(1), yes(2));
            p.owns_voice = yes(3);
            p.pending = yes(4);
            p.doubtful = yes(5);
            p.revoked = yes(6);
            p.start = yes(7).then_some(owner);
            let visible = !yes(8);
            let home_idle = mask < 8;
            assert_eq!(p.quiet(owner, visible), home_idle, "{slot:?} {mask}");
            assert_eq!(
                p.quiet(owner, visible) && p.unregistered(),
                home_idle && !registered
            );
        }
    }
}

#[test]
fn private_epoch_cannot_grant_a_public_idle_window() {
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 2,
        };
        let mut p = Port::fixture(owner, 5, Some(10));
        let mut w = Worker::new(owner, 5);
        w.registration = Some(10);
        p.published = w.published;
        p.ready = w.readiness(true, w.registration, true, true, true);
        assert!(!p.quiet(owner, true) && !p.unregistered());
        w.public(&NoticeKind::Publish(EventKind::Registered), w.registration);
        p.published = w.published;
        p.ready = w.readiness(true, w.registration, true, true, true);
        assert!(p.quiet(owner, true));
        p.epoch = Some(11);
        assert!(!p.quiet(owner, true));
    }
}

#[test]
fn missing_epoch_wrong_owner_and_every_nonrunning_phase_refuse_home() {
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 1,
        };
        let next = Binding {
            generation: 2,
            ..owner
        };
        let p = Port::fixture(owner, 11, Some(77));
        assert!(p.quiet(owner, true));
        assert!(!p.quiet(next, true));
        assert!(!p.unregistered());
        for phase in [
            None,
            Some(Phase::Starting),
            Some(Phase::Stopping),
            Some(Phase::Terminating),
            Some(Phase::Killing),
            Some(Phase::Exited),
        ] {
            let q = Port { phase, ..p };
            assert!(!q.quiet(owner, true));
            assert!(!q.stopped());
        }
        for q in [
            Port { worker: None, ..p },
            Port {
                worker: Some((next, 11)),
                ..p
            },
            Port {
                worker: Some((owner, 0)),
                ..p
            },
            Port { last_mm: 10, ..p },
            Port {
                bound: Some(next),
                ..p
            },
            Port {
                published: None,
                ..p
            },
            Port {
                published: Some(78),
                ..p
            },
            Port { epoch: None, ..p },
            Port {
                epoch: Some(0),
                published: Some(0),
                ..p
            },
            Port {
                registered: false,
                ..p
            },
            Port { drained: true, ..p },
            Port {
                ready: Readiness::default(),
                ..p
            },
        ] {
            assert!(!q.quiet(owner, true), "{q:?}");
        }
    }
}

#[test]
fn reliable_exit_preserves_attribution_but_a_late_receipt_blocks_new_owners() {
    for slot in Slot::ALL {
        let old = Binding {
            slot,
            generation: 2,
        };
        let current = Binding {
            generation: 3,
            ..old
        };
        let exited = Port {
            registered: false,
            ready: Readiness::default(),
            phase: Some(Phase::Exited),
            revoked: true,
            drained: true,
            epoch: None,
            ..Port::fixture(old, 4, Some(10))
        };
        assert!(exited.stopped() && exited.quiet(current, true) && exited.unregistered());
        assert!(!exited.quiet(
            Binding {
                generation: 1,
                ..old
            },
            true
        ));
        for q in [
            Port {
                pending: true,
                ..exited
            },
            Port {
                doubtful: true,
                ..exited
            },
            Port {
                drained: false,
                ..exited
            },
            Port {
                owns_voice: true,
                ..exited
            },
            Port {
                start: Some(current),
                ..exited
            },
        ] {
            assert!(!q.stopped());
            assert!(!q.quiet(current, true));
        }
    }
}

/// An idle phone has a registered VoLTE client. It is no open work for the
/// service loop, while anything it still owes the network is.
#[test]
fn a_registered_client_is_settled_and_any_open_part_is_not() {
    let one = Binding {
        slot: Slot::One,
        generation: 2,
    };
    let two = Binding {
        slot: Slot::Two,
        generation: 3,
    };
    let lines = [(one, true), (two, true)];
    let none = Port::default();
    assert!(settled([none, none], lines));
    let registered = Port::fixture(two, 5, Some(23));
    assert!(!registered.stopped(), "a retirement still waits for it");
    assert!(settled([none, registered], lines));
    // A registration the worker has not yet published.
    let w = published_worker(two, 5, None);
    let unpublished = Port {
        epoch: Some(24),
        registered: true,
        ready: w.readiness(true, Some(24), true, false, false),
        ..registered
    };
    for open in [
        unpublished,
        Port {
            pending: true,
            ..registered
        },
        Port {
            doubtful: true,
            ..registered
        },
        Port {
            revoked: true,
            ..registered
        },
        Port {
            owns_voice: true,
            ..registered
        },
        Port {
            start: Some(two),
            ..registered
        },
        Port {
            phase: Some(Phase::Stopping),
            ..registered
        },
        Port {
            phase: Some(Phase::Starting),
            ..registered
        },
    ] {
        assert!(!settled([none, open], lines), "{open:?}");
    }
    // A hidden line, or a client of an older card, keeps the full pace.
    assert!(!settled([none, registered], [(one, true), (two, false)]));
    let renewed = Binding {
        generation: 4,
        ..two
    };
    assert!(!settled([none, registered], [(one, true), (renewed, true)]));
}
