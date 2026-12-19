//! Synthetic MM owner and journal correlations. No listener or peer.
use super::*;
use crate::engine::{
    ims_scheduler::{Handoff, Record},
    ims_signaling::{fixture_dispatch, fixture_line, fixture_session},
};
use a22x_ims_channel_native::{
    inbound::{self, Event, Peer},
    registration::Leg,
    Key, Native, Outcome,
};
use a22x_ims_line_native::Ids;
use std::os::fd::OwnedFd;

fn owner(slot: rt::Slot) -> (Scope, Signaling) {
    let binding = Binding {
        slot,
        generation: 4,
    };
    let signal = Signaling::new(Native::new(binding, 7, 1).unwrap()).unwrap();
    (signal.scope(), signal)
}

fn grant(scope: Scope, event: Event<'static>) -> Granted<'static> {
    Granted {
        scope: inbound::Scope {
            key: Key {
                binding: scope.binding,
                serial: 901,
            },
            worker_epoch: scope.worker_epoch,
            registration_epoch: scope.registration_epoch,
            path: 2,
        },
        until_ns: 20,
        session: fixture_session(),
        event,
    }
}

fn bytes() -> Event<'static> {
    Event::Receive {
        channel: 10,
        data: b"synthetic",
        timing: None,
    }
}

// An anonymous pipe endpoint is enough to prove that early refusals do
// not need to touch any descriptor. It can never become a valid socket.
fn dummy() -> OwnedFd {
    std::io::pipe().unwrap().0.into()
}

fn input() -> Event<'static> {
    Event::Input {
        channel: 10,
        socket: dummy(),
    }
}

#[test]
fn displaced_or_expired_grant_cannot_advance_or_empty_the_current_reader() {
    for slot in rt::Slot::ALL {
        let (s, mut signal) = owner(slot);
        let mut reader = Ingress {
            now_ns: 10,
            pending: Some(Pending {
                scope: s,
                until_ns: 25,
            }),
            text: "reserved".into(),
        };
        let session = fixture_session();
        let other = Session::new(session.local(), "2001:db8::3".parse().unwrap(), None).unwrap();
        let mut changed = s;
        changed.binding.generation += 1;
        let mut worker = s;
        worker.worker_epoch += 1;
        let mut registration = s;
        registration.registration_epoch += 1;
        let mut opposite = s;
        opposite.binding.slot = if slot == rt::Slot::One {
            rt::Slot::Two
        } else {
            rt::Slot::One
        };
        for (current, supplied, line, at, expected) in [
            (None, s, session, 11, Error::Stale),
            (Some(s), opposite, session, 11, Error::Stale),
            (Some(s), changed, session, 11, Error::Stale),
            (Some(s), worker, session, 11, Error::Stale),
            (Some(s), registration, session, 11, Error::Stale),
            (Some(s), s, other, 11, Error::Stale),
            (Some(s), s, session, 20, Error::Timeout),
            (Some(s), s, session, 21, Error::Timeout),
            (Some(worker), worker, session, 11, Error::Stale),
            (Some(s), s, session, 9, Error::Stale),
            (Some(s), s, session, 19, Error::InProgress),
        ] {
            assert_eq!(
                reader.admit(&mut signal, current, line, at, grant(supplied, input())),
                Err(expected)
            );
            assert_eq!(reader.now_ns, 10);
            assert!(reader.pending());
            assert_eq!(signal.parts().1.poll_fds().count(), 0);
        }
        assert!(matches!(reader.input(Some(s), 11).unwrap(),
            Some(Feed::Packet { binding, epoch, text: "reserved" })
            if binding == s.binding && epoch == s.registration_epoch));
        assert!(reader.input(Some(s), 12).unwrap().is_none());
    }
}

#[test]
fn supplied_bytes_are_never_an_alternate_packet_source() {
    for slot in rt::Slot::ALL {
        let (s, mut signal) = owner(slot);
        let mut reader = Ingress::default();
        assert_eq!(
            reader.admit(
                &mut signal,
                Some(s),
                fixture_session(),
                1,
                grant(s, bytes())
            ),
            Err(Error::Rejected)
        );
        assert!(!reader.pending());
        assert!(reader.input(Some(s), 2).unwrap().is_none());
        assert!(signal.uncertain().is_none());
        assert_eq!(signal.parts().1.poll_fds().count(), 0);
    }
}

#[test]
fn pending_and_uncertain_dispatches_keep_exclusive_ownership() {
    for slot in rt::Slot::ALL {
        let (s, mut signal) = owner(slot);
        let mut reader = Ingress::default();
        let job = fixture_dispatch(s, 1, 100);
        let action = job.action;
        assert_eq!(signal.handoff(job, Some(s), 1), Handoff::Submitted);
        assert_eq!(
            reader.admit(
                &mut signal,
                Some(s),
                fixture_session(),
                2,
                grant(s, input())
            ),
            Err(Error::InProgress)
        );
        assert!(signal.pending());
        signal.observe(&Record::Unknown(action), 3);
        let fence = signal.uncertain().unwrap();
        assert_eq!(
            reader.admit(
                &mut signal,
                Some(s),
                fixture_session(),
                4,
                grant(s, input())
            ),
            Err(Error::Aborted)
        );
        assert_eq!(signal.uncertain(), Some(fence));
        assert_eq!(signal.parts().1.poll_fds().count(), 0);
    }
}

#[test]
fn initial_register_reader_cannot_adopt_any_dialog_descriptor() {
    for slot in rt::Slot::ALL {
        let (s, mut signal) = owner(slot);
        let mut reader = Ingress::default();
        let mut line = fixture_line(s.binding);
        let rt::NoticeKind::Action(prepare) = fixture_dispatch(s, 1, 100).notice.kind else {
            panic!()
        };
        let initial = line
            .initial(
                &prepare,
                "local",
                "reg@example.invalid",
                Ids {
                    primary: 1,
                    backup: None,
                },
            )
            .unwrap();
        let (reg, _) = signal.parts_mut();
        reg.prepare(
            &prepare,
            1,
            Leg {
                sequence: 1,
                branch: 1,
            },
            Some(initial),
        )
        .unwrap();
        let rt::NoticeKind::Action(send) = fixture_dispatch(s, 2, 100).notice.kind else {
            panic!()
        };
        let submitted = reg.submit(&send, 2).unwrap();
        reg.delivery(submitted.key, 3, Outcome::Confirmed).unwrap();
        let session = fixture_session();
        for event in [
            Event::Attach {
                input_channel: 10,
                output_channel: 20,
                peer_port: 5055,
                link: dummy(),
                forward: dummy(),
            },
            input(),
            Event::Connected {
                peer: Peer {
                    address: session.primary(),
                    port: 5055,
                },
                stream: dummy(),
            },
        ] {
            assert_eq!(
                reader.admit(&mut signal, Some(s), session, 4, grant(s, event)),
                Err(Error::WrongState)
            );
            let (reg, native) = signal.parts();
            assert_eq!(reg.state(), ExchangeState::Watching(submitted.ticket));
            assert!(reg.epoch().is_none());
            assert_eq!(native.poll_fds().count(), 0);
            assert!(!reader.pending());
        }
    }
}
