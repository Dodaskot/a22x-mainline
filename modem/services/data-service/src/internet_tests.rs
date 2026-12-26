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
        line.rat = net::PacketRat::Other(2);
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

#[test]
fn shutdown_cannot_discard_a_connect_or_setup_on_either_sim() {
    for binding in [ONE, TWO] {
        let mut s = start(binding);
        let op = begin(&mut s, binding, 11);
        assert!(s.retire_survey().is_err());
        assert_eq!(s.pending(), Some(op));
        peer_checked(&mut s, op);
        assert!(s.retire_survey().is_err());
        assert_eq!(s.pending(), Some(op));
        s.dispatch_setup(op, SEC).unwrap();
        assert!(s.retire_survey().is_err());
        assert_eq!(s.pending(), Some(op));
    }
}

#[test]
fn mode_wait_tracks_only_the_original_live_connect() {
    for owner in [ONE, TWO] {
        let mut s = start(owner);
        assert!(s.connecting().is_none());
        let op = begin(&mut s, owner, 1);
        assert_eq!(s.connecting(), Some(op));
        peer_checked(&mut s, op);
        assert_eq!(s.connecting(), Some(op));
        s.dispatch_setup(op, s.now).unwrap();
        assert_eq!(s.connecting(), Some(op));
        assert!(s.retire_setup());
        assert_eq!(s.pending(), Some(op));
        assert!(s.connecting().is_none());

        let mut s = start(owner);
        let op = begin(&mut s, owner, 2);
        let _ = s
            .prepare(owner, 3, SEC, Request::BearerDisconnect, ":1.16")
            .unwrap();
        assert!(s.connecting().is_none());
        assert_ne!(s.pending(), Some(op));
    }
}

#[test]
fn connect_time_reports_only_relative_ms_for_the_original_request() {
    for owner in [ONE, TWO] {
        let mut s = start(owner);
        let op = begin(&mut s, owner, 1);
        let start = s.now;
        let slot = owner.slot.number();
        s.clock(start + 42_500_000).unwrap();
        peer_checked(&mut s, op);
        assert_eq!(
            s.dispatch_setup(Operation { serial: 2, ..op }, start + 44_000_000),
            Err(Error::Stale)
        );
        assert_eq!(s.call.as_ref().unwrap().timing.setup, None);
        s.dispatch_setup(op, start + 50_200_000).unwrap();
        let after = start + 114_999_999;
        let update = s
            .complete(op, after, Outcome::Confirmed, snapshot(owner, after))
            .unwrap();
        assert_eq!(update.replies.len(), 1);
        assert_eq!(s.last_timing.as_deref(), Some(format!("data connect time SIM{slot} ok=true peer_ms=42 setup_ms=50 done_ms=114 reply_ms=114").as_str()));
        let _ = s
            .observe(owner, after + 1, snapshot(owner, after + 1))
            .unwrap();
        assert!(s.call.is_none());
        let next = begin(&mut s, owner, 2);
        s.clock(after + 15_000_001).unwrap();
        let mut out = Update::default();
        s.cancel_call(&mut out).unwrap();
        assert_eq!(out.replies[0].serial, next.serial);
        assert_eq!(s.last_timing.as_deref(), Some(format!("data connect time SIM{slot} ok=false peer_ms=-1 setup_ms=-1 done_ms=-1 reply_ms=15").as_str()));
    }
}

fn after_move(from: Binding, target: Binding, at: u64) -> Snapshot {
    let mut cut = snapshot(from, at);
    cut.files.selected = Some(target.slot);
    cut.files.explicit = Some(target.slot);
    cut.files.owner = None; // Old lane still present, now without a grant.
    cut.lines[1].as_mut().unwrap().rat = net::PacketRat::Lte;
    cut
}

fn store_on_live_link(from: Binding, target: Binding, fault: &str) -> (Service, Update) {
    use net::nm::{Connection, Value::*};
    let mut s = start(from);
    let active = begin(&mut s, from, 1);
    peer_checked(&mut s, active);
    s.dispatch_setup(active, SEC + 1).unwrap();
    let up = s
        .complete(active, SEC + 2, Outcome::Confirmed, snapshot(from, SEC + 2))
        .unwrap();
    assert_eq!(up.replies.len(), 1);
    assert!(s.projection(from).unwrap().config.connected());
    let file = net::Setting::Text(if from == ONE { "1" } else { "2" });
    let mut settings = net::Settings::watched(file);
    settings.changed(SEC);
    let now = 3 * SEC;
    let op = settings
        .poll(from, s.serial().unwrap(), now, true)
        .unwrap()
        .unwrap();
    let row = Connection {
        path: "/org/freedesktop/NetworkManager/Settings/7",
        sections: &[
            ("connection", &[("type", Text("gsm"))]),
            (
                "gsm",
                &[("device-id", Text(DEVICE_IDS[target.slot as usize]))],
            ),
            (
                "ipv4",
                &[("method", Text("auto")), ("route-metric", I64(1040))],
            ),
        ],
        version: 3,
        rechecked: Some(3),
    };
    let choice = net::nm_choice(":1.5", &[row], ":1.5");
    let store = settings.complete(op, now, choice, file).unwrap().unwrap();
    assert_eq!(store.selected, target.slot);
    s.settings = Some(settings);
    let mut offer = Update::default();
    s.issue(
        op,
        Stage::Store(target.slot),
        now + SEC,
        Effect::Store(store),
        &mut offer,
    )
    .unwrap();
    let mut cut = after_move(from, target, now);
    let outcome = match fault {
        "rejected" => {
            cut = snapshot(from, now);
            Outcome::Rejected
        }
        "unknown" => Outcome::Unknown,
        "stale" => {
            cut = snapshot(from, now);
            Outcome::Confirmed
        }
        "off" => {
            cut.files.mobile_enabled = false;
            Outcome::Confirmed
        }
        "flight" => {
            cut.files.radio_on = false;
            Outcome::Confirmed
        }
        "switching" => {
            cut.files.lane.as_mut().unwrap().want = 1;
            Outcome::Confirmed
        }
        "moved" => {
            cut = snapshot(target, now);
            Outcome::Confirmed
        }
        "ok" => Outcome::Confirmed,
        _ => panic!(),
    };
    let out = s.complete(op, now, outcome, cut).unwrap();
    assert!(out.effects.is_empty() && out.replies.is_empty());
    (s, out)
}

#[test]
fn a_confirmed_store_requests_a_fresh_lane_cut_before_the_periodic_timer() {
    for (from, target) in [(ONE, TWO), (TWO, ONE)] {
        for fault in [
            "ok",
            "rejected",
            "unknown",
            "stale",
            "off",
            "flight",
            "switching",
            "moved",
        ] {
            let (mut s, out) = store_on_live_link(from, target, fault);
            assert_eq!(out.resample, fault == "ok", "{from:?} {fault}");
            if fault != "ok" {
                continue;
            }
            assert!(!s.projection(from).unwrap().config.connected());
            assert!(s.pending().is_none());
            let first = 3 * SEC + 1_000_000;
            let wait = if target == TWO { 500_000_000 } else { 0 };
            let observe = s
                .observe(from, first, after_move(from, target, first))
                .unwrap();
            assert!(observe.effects.is_empty());
            if target == TWO {
                let t = first + wait - 1;
                let early = s
                    .confirm(
                        target,
                        t,
                        after_move(from, target, t),
                        Some(net::Apn::new(6, "example", "", "").unwrap()),
                    )
                    .unwrap();
                assert!(early.effects.is_empty() && s.pending().is_none());
            }
            let t = first + wait;
            let before = s.observe(from, t, after_move(from, target, t)).unwrap();
            assert!(before.effects.is_empty());
            let switch = s
                .confirm(
                    target,
                    t,
                    after_move(from, target, t),
                    Some(net::Apn::new(6, "example", "", "").unwrap()),
                )
                .unwrap();
            assert!(
                matches!(switch.effects.as_slice(),[Effect::Switch{op,..}] if op.binding==target)
            );
        }
    }
}

#[test]
fn peer_settle_begins_at_a_proven_withdrawal_and_is_not_credited_twice() {
    let passive = |update: Update| {
        assert!(update.effects.is_empty() && update.replies.is_empty());
    };
    for (from, target) in [(ONE, TWO), (TWO, ONE)] {
        for fault in [
            "ok",
            "advanced",
            "counter",
            "held",
            "late",
            "off",
            "new-edit",
            "wrong-way",
            "phase",
            "step",
            "skip",
            "fail",
            "absent",
            "new-flight",
        ] {
            let (mut s, receipt) = store_on_live_link(from, target, "ok");
            assert!(receipt.resample && !s.bearer.connected(from.slot));
            let withdrawal = 3 * SEC;
            let first = withdrawal + 1_000_000;
            passive(
                s.observe(from, first, after_move(from, target, first))
                    .unwrap(),
            );
            let start = first
                + if fault == "late" {
                    2 * SEC
                } else {
                    650_000_000
                };
            if fault == "held" {
                s.set_held([true, true]);
                s.set_held([false, false]);
            }
            if fault == "off" {
                let mut cut = after_move(from, target, first + 1);
                cut.files.mobile_enabled = false;
                passive(s.observe(from, first + 1, cut).unwrap());
                passive(
                    s.observe(from, first + 2, after_move(from, target, first + 2))
                        .unwrap(),
                );
            }
            passive(
                s.observe(from, start, after_move(from, target, start))
                    .unwrap(),
            );
            let u = s
                .confirm(
                    target,
                    start,
                    after_move(from, target, start),
                    Some(net::Apn::new(6, "example", "", "").unwrap()),
                )
                .unwrap();
            let [Effect::Switch { op, .. }] = u.effects.as_slice() else {
                panic!("{fault}")
            };
            let op = *op;
            let ack = start + 40_000_000;
            let mut cut = after_move(from, target, ack);
            let lane = cut.files.lane.as_mut().unwrap();
            lane.want = if target == TWO { 1 } else { 2 };
            match fault {
                "advanced" | "skip" => {
                    lane.slot = target.slot;
                    lane.phase = 0;
                    lane.want = 0;
                    lane.switches += if fault == "skip" { 2 } else { 1 };
                    cut.files.session = None;
                }
                "absent" => {
                    cut.files.lane = None;
                }
                "new-flight" => cut.files.radio_on = false,
                "phase" => lane.phase = 3,
                "step" => lane.step = 5,
                "fail" => lane.fail = 1,
                "counter" => lane.switches += 1,
                "new-edit" => s.settings.as_mut().unwrap().changed(ack),
                "wrong-way" => lane.want = 3 - lane.want,
                _ => (),
            }
            passive(s.complete(op, ack, Outcome::Confirmed, cut).unwrap());
            let credited = matches!(fault, "ok" | "advanced");
            let due = if credited { withdrawal } else { ack } + bearer::SETTLE_NS;
            let ready = |at| {
                let mut cut = snapshot(target, at);
                cut.files.lane.as_mut().unwrap().switches = 2;
                cut
            };
            passive(s.observe(target, due - 1, ready(due - 1)).unwrap());
            assert!(!s.bearer.can_inspect_target(target), "{from:?} {fault}");
            if credited {
                assert_eq!(s.deadline_ns(), Some(due), "{from:?} {fault}");
                assert!(!s.sample_due());
                assert_eq!(s.bearer.inspection_at(target), Some(due));
                let stale = Binding {
                    generation: target.generation + 1,
                    ..target
                };
                assert!(s.bearer.inspection_at(stale).is_none());
                for held in [[true, false], [false, true], [true; 2]] {
                    s.set_held(held);
                    assert!(s.inspection_deadline().is_none());
                }
                s.set_held([false; 2]);
                let wwan = s.wwan.replace(false);
                assert!(s.inspection_deadline().is_none());
                s.wwan = wwan;
                let active = s.reconnect.take();
                assert!(s.inspection_deadline().is_none());
                s.reconnect = active;
                s.clock(due).unwrap();
                assert!(s.sample_due());
                assert!(!s.bearer.can_inspect_target(target));
                assert!(s.flight.is_none());
            }
            let out = s.observe(target, due, ready(due)).unwrap();
            assert!(s.inspection_deadline().is_none());
            assert!(out.effects.is_empty() && out.replies.is_empty());
            assert!(s.bearer.can_inspect_target(target), "{from:?} {fault}");
            assert!(!s.bearer.connected(target.slot));
            if credited {
                assert!(matches!(
                    s.flight,
                    Some(Flight {
                        stage: Stage::Queue(Task {
                            work: Work::Reconnect,
                            ..
                        }),
                        ..
                    })
                ));
                let later = s
                    .bearer
                    .switched_after_withdrawal(from, target, withdrawal, due + 1)
                    .unwrap();
                assert!(later.action.is_none() && later.reply.is_none());
                assert!(!s.bearer.can_inspect_target(target));
            }
        }
    }
}

#[test]
fn active_ps_can_only_keep_the_same_primary_home_session() {
    let proof = Some((ONE, 2));
    let watch = |at| {
        let mut current = snapshot(ONE, at);
        let line = current.lines[0].as_mut().unwrap();
        line.registration = None;
        line.state = 6;
        current
    };
    for loss in [
        "foreign",
        "new-generation",
        "proof",
        "roaming",
        "direct-report",
        "pdn",
        "session",
        "counter",
        "stamps",
        "held",
        "off",
        "radio",
        "selection",
        "moving",
    ] {
        let mut s = start(ONE);
        let active = begin(&mut s, ONE, 1);
        peer_checked(&mut s, active);
        s.dispatch_setup(active, SEC + 1).unwrap();
        let _ = s
            .complete(active, SEC + 2, Outcome::Confirmed, snapshot(ONE, SEC + 2))
            .unwrap();
        let before = s.projection(ONE).unwrap();
        assert_eq!(before.state, 11);
        assert!(before.config.connected());
        assert!(s.set_primary_watch(proof));
        for at in [SEC + 3, 10 * SEC, 40 * SEC] {
            assert!(!s.set_primary_watch(proof));
            let update = s.observe(ONE, at, watch(at)).unwrap();
            assert!(update.effects.is_empty() && update.replies.is_empty());
            let after = s.projection(ONE).unwrap();
            assert_eq!(after.state, 11);
            assert!(before.config == after.config);
            assert!(s.sample(ONE).unwrap().registration.is_none());
        }
        let now = 41 * SEC;
        let mut cut = watch(now);
        let line = cut.lines[0].as_mut().unwrap();
        match loss {
            "proof" => assert!(s.set_primary_watch(None)),
            "direct-report" => {
                line.registration = Some(bearer::Registration {
                    binding: ONE,
                    packet: 6,
                    advertised: 5,
                });
            }
            "roaming" => assert!(s.set_primary_watch(Some((ONE, 6)))),
            "foreign" => assert!(s.set_primary_watch(Some((TWO, 2)))),
            "new-generation" => assert!(s.set_primary_watch(Some((
                Binding {
                    generation: ONE.generation + 1,
                    ..ONE
                },
                2
            )))),
            "pdn" => cut.files.status.pdn = Some(3),
            "session" => cut.files.session = None,
            "counter" => cut.files.lane.as_mut().unwrap().switches += 1,
            "stamps" => cut.files.status.stamps_ms[4] = Some(42),
            "held" => line.held = true,
            "off" => cut.files.mobile_enabled = false,
            "radio" => cut.files.radio_on = false,
            "selection" => {
                cut.files.selected = Some(Slot::Two);
                cut.files.explicit = cut.files.selected;
                cut.files.owner = None;
            }
            "moving" => {
                cut.files.lane.as_mut().unwrap().want = 2;
                cut.files.owner = None;
            }
            _ => unreachable!(),
        }
        let update = s.observe(ONE, now, cut).unwrap();
        assert!(update.effects.is_empty());
        assert!(!s.bearer().connected(Slot::One), "{loss}");
        assert!(!s.bearer().connected(Slot::Two));
        let _ = s.observe(ONE, now + 1, watch(now + 1)).unwrap();
        assert!(!s.bearer().connected(Slot::One), "{loss}");
    }
    let mut s = start(ONE);
    assert!(!s.set_primary_watch(proof));
    let op = begin(&mut s, ONE, 1);
    peer_checked(&mut s, op);
    s.dispatch_setup(op, SEC + 1).unwrap();
    assert!(!s.set_primary_watch(proof));
    let result = s
        .complete(op, SEC + 2, Outcome::Confirmed, watch(SEC + 2))
        .unwrap();
    assert_eq!(result.replies[0].result, Err(Error::WrongState));
    assert!(!s.bearer().connected(Slot::One));
}

#[test]
fn gf1_primary_live_through_peer_work_only_ends_on_a_new_loss() {
    // Relative order of the first data connection, peer registration,
    // a first-line worker and a late profile query. No actual modem or NM.
    const MS: u64 = 1_000_000;
    for cause in [
        "steady",
        "no-ps",
        "roaming",
        "session",
        "alias",
        "epoch",
        "selection",
        "owner",
        "mobile",
        "radio",
        "held",
        "present",
        "visible",
    ] {
        let mut service = start(ONE);
        let activation = begin(&mut service, ONE, 1);
        peer_checked(&mut service, activation);
        service.dispatch_setup(activation, 24_411 * MS).unwrap();
        let _ = service
            .complete(
                activation,
                24_412 * MS,
                Outcome::Confirmed,
                snapshot(ONE, 24_412 * MS),
            )
            .unwrap();
        let original = service.projection(ONE).unwrap().config;
        assert!(original.connected());
        for stamp in [24_593, 32_976, 33_034, 33_981, 34_656, 34_736, 34_981] {
            let time = stamp * MS;
            let mut cut = snapshot(ONE, time);
            let line = cut.lines[0].as_mut().unwrap();
            line.rat = net::PacketRat::Lte;
            if matches!(stamp, 33_034 | 33_981 | 34_656) {
                line.registration = None;
                if stamp != 33_034 {
                    line.state = 6;
                }
                let proof = if stamp == 34_656 && cause == "no-ps" {
                    None
                } else {
                    Some((ONE, 2))
                };
                let _ = service.set_primary_watch(proof);
            } else {
                let _ = service.set_primary_watch(None);
            }
            if stamp == 34_656 {
                match cause {
                    "steady" | "no-ps" => (),
                    "roaming" => {
                        line.registration = Some(bearer::Registration {
                            binding: ONE,
                            packet: 6,
                            advertised: 5,
                        })
                    }
                    "session" => cut.files.session = None,
                    "alias" => {
                        cut.files.session =
                            Some(bearer::Session::parse("test 2001:db8::2 v4=192.0.2.1").unwrap())
                    }
                    "epoch" => cut.files.status.stamps_ms[4] = Some(22),
                    "selection" => {
                        cut.files.selected = Some(TWO.slot);
                        cut.files.explicit = Some(TWO.slot);
                        cut.files.owner = None;
                    }
                    "owner" => {
                        cut.files.lane.as_mut().unwrap().want = 2;
                        cut.files.owner = None;
                    }
                    "mobile" => cut.files.mobile_enabled = false,
                    "radio" => cut.files.radio_on = false,
                    "held" => line.held = true,
                    "present" => line.present = false,
                    "visible" => line.visible = false,
                    _ => unreachable!(),
                }
            }
            let peer = cut.lines[1].as_mut().unwrap();
            peer.profile = if stamp == 34_736 {
                net::ProfileWork::Pending
            } else {
                net::ProfileWork::Resolved(TWO)
            };
            assert_eq!(cut.files.status.pdn, Some(5));
            let out = service.observe(TWO, time, cut).unwrap();
            assert!(out.effects.is_empty() && out.replies.is_empty());
            let actual = service.projection(ONE).unwrap();
            let up = stamp < 34_656 || cause == "steady";
            assert_eq!(actual.config.connected(), up, "{stamp} {cause}");
            assert_eq!(actual.state == 11, up, "{stamp} {cause}");
            if up {
                assert!(actual.config == original);
            }
            assert!(!service.bearer().connected(TWO.slot));
        }
    }
}
