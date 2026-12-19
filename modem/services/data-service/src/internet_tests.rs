//! The queue and actual handoff are separate MM turns. No bus or link is used.
use super::*;
use bearer::{Family, Options, Roaming, Success, Target};

const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 3,
};
const TWO: Binding = Binding {
    slot: Slot::Two,
    generation: 5,
};

pub(super) fn snapshot(active: Binding, now_ns: u64) -> Snapshot {
    let lines = [ONE, TWO].map(|binding| {
        let mut line = Line::new(binding);
        line.visible = true;
        line.ready = true;
        line.present = true;
        line.unlock_required = 1;
        line.state = 8;
        line.modem.device_id = DEVICE_IDS[binding.slot as usize].into();
        line.profile = net::ProfileWork::Resolved(binding);
        let (packet, advertised) = if binding == ONE { (2, 1) } else { (6, 5) };
        line.registration = Some(bearer::Registration {
            binding,
            packet,
            advertised,
        });
        Some(line)
    });
    let files = Files {
        lane: Some(net::Lane {
            slot: active.slot,
            phase: 5,
            want: 0,
            step: 0,
            fail: 0,
            switches: 1,
        }),
        explicit: Some(active.slot),
        selected: Some(active.slot),
        owner: Some(active.slot),
        radio_on: true,
        mobile_enabled: true,
        session: Some(bearer::Session::parse("test 2001:db8::1 v4=192.0.2.1").unwrap()),
        status: net::Status {
            pdn: Some(5),
            registered: Some(12),
            state: Some(2),
            faults: [Some(0); 4],
            ..Default::default()
        },
        now_ns,
        monotonic_ms: now_ns / 1_000_000,
        ..Default::default()
    };
    Snapshot { lines, files }
}

fn start(binding: Binding) -> Service {
    let mut s = Service::default().with_staged_links();
    for b in [ONE, TWO] {
        let _ = s.bind(b).unwrap();
    }
    let u = s.observe(binding, SEC, snapshot(binding, SEC)).unwrap();
    assert!(u.effects.is_empty());
    s
}

pub(super) fn begin(s: &mut Service, binding: Binding, serial: u64) -> Operation {
    let options = Options {
        family: Some(Family::Dual),
        roaming: if binding == ONE {
            Roaming::Home
        } else {
            Roaming::Away
        },
    };
    let u = s
        .prepare(
            binding,
            serial,
            s.now,
            Request::SimpleConnect(options),
            ":1.12",
        )
        .unwrap();
    assert!(u.effects.is_empty() && u.replies.is_empty());
    Operation { binding, serial }
}

pub(super) fn peer_checked(s: &mut Service, op: Operation) {
    let work = s.call.as_mut().unwrap().next.take().unwrap();
    assert!(work == Work::Start);
    let mut u = Update::default();
    s.peer_read(Task { op, work }, true, ":1.30", &mut u)
        .unwrap();
    assert!(matches!(u.effects.as_slice(), [Effect::Setup(v)] if v.op == op));
    assert!(u.replies.is_empty());
}

// Inject only the result of the NM read, without constructing a bus.
fn prepared(s: &mut Service, op: Operation, check: bearer::Check) -> Update {
    let next = s.call.as_mut().unwrap().next.take().unwrap();
    assert!(
        next == if check == bearer::Check::Initial {
            Work::Prepare(check)
        } else {
            Work::CheckPeer
        }
    );
    let event = bearer::Event::Prepared {
        serial: op.serial,
        check,
        activation: Some(op.serial),
    };
    let result = s.bearer.observe(op.binding, s.now, event).unwrap();
    let mut update = Update::default();
    s.absorb(result, &mut update).unwrap();
    update
}

fn confirming() -> (Service, Operation) {
    let mut s = start(TWO);
    let mut opening = snapshot(TWO, SEC + 1);
    opening.files.session = None;
    let _ = s.observe(TWO, SEC + 1, opening).unwrap();
    let op = begin(&mut s, TWO, 1);
    let work = s.call.as_mut().unwrap().next.take().unwrap();
    let mut u = Update::default();
    s.peer_read(Task { op, work }, true, ":1.12", &mut u)
        .unwrap();
    assert_eq!(s.retained().unwrap().op, op);
    let waiting = prepared(&mut s, op, bearer::Check::Initial);
    assert!(waiting.effects.is_empty() && waiting.replies.is_empty());
    let _ = s.observe(TWO, SEC + 2, snapshot(TWO, SEC + 2)).unwrap();
    (s, op)
}

// Model only the MM side of a retained SIM2 activation. The two typed
// Prepared replies and the link receipt are synthetic inputs.
pub(super) fn held_link() -> (Service, Operation) {
    let (mut s, op) = confirming();
    let u = prepared(&mut s, op, bearer::Check::Confirm);
    assert!(matches!(u.effects.as_slice(), [Effect::Setup(v)] if v.op == op));
    s.dispatch_setup(op, s.now).unwrap();
    assert!(s.flight.take().unwrap().stage == Stage::Setup(Some(op.serial)));
    s.preparation.cancel(op);
    s.call.as_mut().unwrap().setup = SetupPhase::Confirmed;
    (s, op)
}

#[test]
fn nm_recheck_requires_a_later_local_cut_on_the_same_secondary_session() {
    for case in 0..10 {
        let (mut s, op) = held_link();
        let mut u = Update::default();
        s.clock(SEC + 3).unwrap();
        assert_eq!(s.rechecked(op, 2, &mut u), Err(Error::Stale));
        s.rechecked(op, 1, &mut u).unwrap();
        assert!(u.resample && u.effects.is_empty() && u.replies.is_empty());
        assert!(s.projection(TWO).unwrap().active_path().is_none());
        assert_eq!(s.retained().unwrap().op, op);
        assert_eq!(s.rechecked(op, 1, &mut u), Err(Error::Stale));
        let mut next = snapshot(TWO, SEC + 4);
        match case {
            0 => {}
            1 => next.files.status.registered = None, // primary counter only
            2 => next.files.now_ns = SEC + 3,
            3 => next.files.session = None,
            4 => next.files.status.stamps_ms[4] = Some(17),
            5 => next.files.lane.as_mut().unwrap().switches += 1,
            6 => next.lines[1].as_mut().unwrap().registration = None,
            7 => next.files.mobile_enabled = false,
            8 => next.files.radio_on = false,
            _ => next = snapshot(ONE, SEC + 4),
        }
        let result = s.observe(TWO, next.files.now_ns, next).unwrap();
        assert_eq!(result.replies.len(), 1);
        let reply = result.replies[0];
        assert_eq!((reply.binding, reply.serial), (TWO, 1));
        assert_eq!(reply.result.is_ok(), case < 2);
        assert_eq!(s.projection(TWO).unwrap().config.connected(), case < 2);
        assert!(result.effects.is_empty() && s.retained().is_none() && s.uncertain().is_none());
    }
}

#[test]
fn withdrawal_while_waiting_for_the_last_cut_cannot_revive_a_held_invocation() {
    for after_read in [false, true] {
        let (mut s, op) = held_link();
        if after_read {
            s.rechecked(op, 1, &mut Update::default()).unwrap();
        }
        let u = s
            .prepare(TWO, 2, s.now, Request::BearerDisconnect, ":1.16")
            .unwrap();
        assert_eq!(u.replies.len(), 2);
        assert_eq!(u.replies[0].result, Err(Error::WrongState));
        assert_eq!(u.replies[1].result, Ok(Success::Empty));
        assert!(u.effects.is_empty() && s.uncertain().is_none());
        assert_eq!(
            s.rechecked(op, 1, &mut Update::default()),
            Err(Error::Stale)
        );
        let next = s.observe(TWO, SEC + 4, snapshot(TWO, SEC + 4)).unwrap();
        assert!(next.replies.is_empty() && next.effects.is_empty());
        assert!(s.projection(TWO).unwrap().active_path().is_none());
    }
}

#[test]
fn disconnect_before_handoff_revokes_exact_ticket_without_fencing_an_unissued_link() {
    for owner in [ONE, TWO] {
        for request in [
            Request::SimpleDisconnect(Target::All),
            Request::SimpleDisconnect(Target::Internet(owner.slot)),
            Request::BearerDisconnect,
        ] {
            let mut s = start(owner);
            let op = begin(&mut s, owner, 1);
            // The peer can finish another call while MM waits on its first read.
            let peer = if owner == ONE { TWO } else { ONE };
            let u = s
                .prepare(peer, 2, SEC, Request::BearerDisconnect, ":1.13")
                .unwrap();
            assert_eq!(
                u.replies,
                [Reply {
                    binding: peer,
                    serial: 2,
                    result: Ok(Success::Empty)
                }]
            );
            peer_checked(&mut s, op);
            assert_eq!(
                s.complete(op, SEC, Outcome::Confirmed, snapshot(owner, SEC))
                    .err(),
                Some(Error::Stale)
            );
            let u = s.prepare(owner, 3, SEC, request, ":1.14").unwrap();
            assert_eq!(
                u.replies,
                [
                    Reply {
                        binding: owner,
                        serial: 1,
                        result: Err(Error::WrongState)
                    },
                    Reply {
                        binding: owner,
                        serial: 3,
                        result: Ok(Success::Empty)
                    },
                ]
            );
            assert_eq!(u.reset_mms, owner == ONE);
            assert!(u.effects.is_empty() && s.pending().is_none() && s.uncertain().is_none());
            assert_eq!(s.dispatch_setup(op, SEC), Err(Error::Stale));
            assert_eq!(
                s.complete(op, SEC, Outcome::Confirmed, snapshot(owner, SEC))
                    .err(),
                Some(Error::Stale)
            );
            assert_eq!(s.projection(owner).unwrap().active_path(), None);
        }
    }
}

#[test]
fn disconnect_after_handoff_cannot_report_success_or_allow_another_connect() {
    for owner in [ONE, TWO] {
        let mut s = start(owner);
        let op = begin(&mut s, owner, 1);
        peer_checked(&mut s, op);
        let newer = Binding {
            generation: owner.generation + 1,
            ..owner
        };
        assert_eq!(
            s.dispatch_setup(
                Operation {
                    binding: newer,
                    ..op
                },
                SEC
            ),
            Err(Error::Stale)
        );
        assert_eq!(
            s.dispatch_setup(Operation { serial: 2, ..op }, SEC),
            Err(Error::Stale)
        );
        assert_eq!(
            s.dispatch_setup(op, SEC + bearer::SETUP_NS),
            Err(Error::Stale)
        );
        s.dispatch_setup(op, SEC).unwrap();
        assert_eq!(s.dispatch_setup(op, SEC), Err(Error::Stale));
        let u = s
            .prepare(owner, 2, SEC, Request::BearerDisconnect, ":1.13")
            .unwrap();
        assert_eq!(
            u.replies,
            [
                Reply {
                    binding: owner,
                    serial: 1,
                    result: Err(Error::WrongState)
                },
                Reply {
                    binding: owner,
                    serial: 2,
                    result: Err(Error::Aborted)
                },
            ]
        );
        assert!(!u.reset_mms && u.effects.is_empty());
        assert_eq!(s.uncertain(), Some(op));
        assert_eq!(
            s.prepare(owner, 3, SEC, Request::BearerConnect, ":1.15")
                .err(),
            Some(Error::WrongState)
        );
        assert_eq!(
            s.complete(op, SEC, Outcome::Confirmed, snapshot(owner, SEC))
                .err(),
            Some(Error::Stale)
        );
        assert_eq!(s.uncertain(), Some(op));
        assert_eq!(s.projection(owner).unwrap().active_path(), None);
    }
}

#[test]
fn a_competing_request_cannot_publish_or_lose_the_live_bearer_and_its_policy() {
    for owner in [ONE, TWO] {
        let mut s = start(owner);
        let old = s.projection(owner).unwrap();
        let op = begin(&mut s, owner, 1);
        peer_checked(&mut s, op);
        s.dispatch_setup(op, SEC).unwrap();
        assert_eq!(
            s.prepare(owner, 2, SEC, Request::BearerConnect, ":1.13")
                .err(),
            Some(Error::WrongState)
        );
        assert_eq!(s.projection(owner).unwrap().active_path(), None);
        let u = s
            .complete(op, SEC + 1, Outcome::Confirmed, snapshot(owner, SEC + 1))
            .unwrap();
        assert_eq!(
            u.replies,
            [Reply {
                binding: owner,
                serial: 1,
                result: Ok(Success::Path(bearer::path(owner.slot)))
            }]
        );
        let active = s.projection(owner).unwrap();
        assert!(u.changed && active.config.ipv4.is_some() && active.config.ipv6.is_some());
        assert!(matches!(
            active.changes(old, true).unwrap().as_slice(),
            [
                mm::Signal::Bearer(mm::Fields {
                    ipv4: true,
                    ipv6: true,
                    connected: false,
                    ..
                }),
                mm::Signal::Bearer(mm::Fields {
                    connected: true,
                    ..
                }),
                mm::Signal::Modem { bearers: true, .. },
                mm::Signal::StateChanged { after: 11, .. }
            ]
        ));
        let invalid = Request::SimpleDisconnect(Target::Internet(peer(owner.slot)));
        assert_eq!(
            s.prepare(owner, 3, SEC + 1, invalid, ":1.13").err(),
            Some(Error::InvalidArgs)
        );
        let next = begin(&mut s, owner, 4);
        peer_checked(&mut s, next);
        assert!(s
            .projection(owner)
            .unwrap()
            .changes(active, true)
            .unwrap()
            .is_empty());
        let mut lost = snapshot(owner, SEC + 2);
        lost.lines[owner.slot as usize]
            .as_mut()
            .unwrap()
            .registration = None;
        let u = s.observe(owner, SEC + 2, lost).unwrap();
        assert_eq!(
            u.replies,
            [Reply {
                binding: owner,
                serial: 4,
                result: Err(Error::WrongState)
            }]
        );
        assert!(u.changed && !u.primary_down && u.effects.is_empty());
        assert!(s.uncertain().is_none());
        assert_eq!(s.dispatch_setup(next, SEC + 2), Err(Error::Stale));
        let down = s.projection(owner).unwrap();
        assert!(
            down.active_path().is_none()
                && down.config.ipv4.is_none()
                && down.config.ipv6.is_none()
        );
        assert!(matches!(
            down.changes(active, true).unwrap().as_slice(),
            [
                mm::Signal::Bearer(mm::Fields {
                    ipv4: true,
                    ipv6: true,
                    connected: true,
                    ..
                }),
                mm::Signal::Modem { bearers: true, .. },
                mm::Signal::StateChanged { before: 11, .. }
            ]
        ));
    }
}

fn pdn(owner: Binding, at: u64, first: u64) -> Snapshot {
    let mut cut = snapshot(owner, at);
    cut.files.status.stamps_ms = [first, 2, 4, 6, 8].map(Some);
    cut
}

#[test]
fn same_alias_different_establishment_cannot_complete_either_link() {
    for owner in [ONE, TWO] {
        for (outcome, error) in [
            (Outcome::Confirmed, Error::WrongState),
            (Outcome::Rejected, Error::Rejected),
            (Outcome::Unknown, Error::Aborted),
        ] {
            let mut s = start(owner);
            let _ = s.observe(owner, SEC + 1, pdn(owner, SEC + 1, 100)).unwrap();
            let op = begin(&mut s, owner, 1);
            peer_checked(&mut s, op);
            s.dispatch_setup(op, SEC + 2).unwrap();
            let u = s
                .complete(op, SEC + 3, outcome, pdn(owner, SEC + 3, 200))
                .unwrap();
            assert_eq!(
                u.replies,
                [Reply {
                    binding: owner,
                    serial: 1,
                    result: Err(error)
                }]
            );
            assert!(u.effects.is_empty() && s.pending().is_none());
            assert_eq!(s.uncertain(), (outcome == Outcome::Unknown).then_some(op));
            assert_eq!(s.projection(owner).unwrap().active_path(), None);
            assert_eq!(
                s.complete(op, SEC + 4, Outcome::Confirmed, pdn(owner, SEC + 4, 100))
                    .err(),
                Some(Error::Stale)
            );
            assert_eq!(s.projection(owner).unwrap().active_path(), None);
        }
    }
}

#[test]
fn repeated_connect_cannot_adopt_the_replacement_while_waiting_for_a_peer() {
    for (owner, other) in [(ONE, TWO), (TWO, ONE)] {
        let mut s = start(owner);
        let _ = s.observe(owner, SEC + 1, pdn(owner, SEC + 1, 100)).unwrap();
        let initial = begin(&mut s, owner, 1);
        peer_checked(&mut s, initial);
        s.dispatch_setup(initial, SEC + 2).unwrap();
        let active = s
            .complete(
                initial,
                SEC + 3,
                Outcome::Confirmed,
                pdn(owner, SEC + 3, 100),
            )
            .unwrap();
        let path = bearer::path(owner.slot);
        assert_eq!(active.replies[0].result, Ok(Success::Path(path)));
        let op = begin(&mut s, owner, 2);
        // Neither the peer's specific foreign target nor its own disconnect
        // can withdraw the published link or complete the pending Connect.
        let foreign = Request::SimpleDisconnect(Target::Internet(owner.slot));
        assert_eq!(
            s.prepare(other, 3, SEC + 4, foreign, ":1.16").err(),
            Some(Error::InvalidArgs)
        );
        let peer = s
            .prepare(other, 4, SEC + 4, Request::BearerDisconnect, ":1.16")
            .unwrap();
        assert_eq!(
            peer.replies,
            [Reply {
                binding: other,
                serial: 4,
                result: Ok(Success::Empty)
            }]
        );
        assert_eq!(s.pending(), Some(op));
        assert_eq!(s.projection(owner).unwrap().active_path(), Some(path));
        let lost = s.observe(other, SEC + 5, pdn(owner, SEC + 5, 200)).unwrap();
        assert!(lost.changed && lost.effects.is_empty());
        assert_eq!(
            lost.replies,
            [Reply {
                binding: owner,
                serial: 2,
                result: Err(Error::WrongState)
            }]
        );
        assert!(s.pending().is_none() && s.uncertain().is_none());
        assert_eq!(s.dispatch_setup(op, SEC + 6), Err(Error::Stale));
        for binding in [owner, other] {
            assert_eq!(s.projection(binding).unwrap().active_path(), None);
        }
        let returned = s.observe(owner, SEC + 7, pdn(owner, SEC + 7, 100)).unwrap();
        assert!(returned.replies.is_empty() && returned.effects.is_empty());
        assert_eq!(s.projection(owner).unwrap().active_path(), None);
    }
}

#[test]
fn a_new_pdn_during_the_second_prepare_cannot_reuse_the_first_link() {
    let (mut service, op) = confirming();
    let result = service
        .observe(TWO, SEC + 3, pdn(TWO, SEC + 3, 500))
        .unwrap();
    assert_eq!(
        result.replies,
        [Reply {
            binding: TWO,
            serial: op.serial,
            result: Err(Error::WrongState)
        }]
    );
    assert!(result.effects.is_empty() && service.uncertain().is_none());
    assert!(service.pending().is_none() && service.retained().is_none());
    let returned = service
        .observe(TWO, SEC + 4, snapshot(TWO, SEC + 4))
        .unwrap();
    assert!(returned.effects.is_empty() && returned.replies.is_empty());
    assert_eq!(service.dispatch_setup(op, SEC + 5), Err(Error::Stale));
    assert_eq!(service.projection(TWO).unwrap().active_path(), None);
}
