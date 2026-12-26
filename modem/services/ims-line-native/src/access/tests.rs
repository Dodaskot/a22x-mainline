// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;
mod endpoint;
mod events;
use endpoint::{config, link};

fn nz(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}
fn selector() -> Selector {
    Selector::new(nz(1))
}
fn uplink(epoch: u64, index: u32) -> Uplink {
    Uplink {
        epoch: nz(epoch),
        ifindex: NonZeroU32::new(index).unwrap(),
    }
}
fn frame() -> Sample {
    Sample {
        sampled_ns: 10,
        until_ns: 200,
        wlan: Some(uplink(9, 5)),
        calls: Calls::Idle,
        lines: Slot::ALL.map(|slot| {
            Some(Subscriber {
                owner: Binding {
                    slot,
                    generation: 1,
                },
                cellular: Cellular::Unavailable,
                permit: Some(nz(1)),
            })
        }),
    }
}
fn scope(t: Ticket) -> Scope {
    Scope {
        binding: t.binding(),
        worker_epoch: 7,
        registration_epoch: 4,
    }
}
fn media(t: Ticket) -> Media {
    Media {
        ticket: t,
        scope: scope(t),
        until_ns: 130,
    }
}
fn connect(turn: &mut Turn<'_>, s: Slot) -> Ticket {
    let Some(Work::Connect(t)) = turn.reserve(s, 30).unwrap() else {
        panic!()
    };
    assert_eq!(t.binding().slot, s);
    assert_eq!(t.network(), uplink(9, 5));
    t
}
fn registering(turn: &mut Turn<'_>, s: Slot) -> Ticket {
    let t = connect(turn, s);
    let tunnel = turn.connected(config(t, 120), link(t)).unwrap();
    assert_eq!(turn.reserve(s, 60), Ok(Some(Work::Register(t))));
    turn.attach(t, scope(t), &tunnel).unwrap();
    t
}
fn offer(turn: &mut Turn<'_>, s: Slot) -> Ticket {
    let t = registering(turn, s);
    turn.registered(t, scope(t), 140).unwrap();
    assert!(
        matches!(turn.choice(s, Destination::Ordinary, Some(media(t))),
                     Choice::Wifi { ticket, until_ns: 120, .. } if ticket == t)
    );
    t
}

#[test]
fn no_tunnel_request_without_positive_requirements() {
    for s in Slot::ALL {
        for cellular in [
            Cellular::Unavailable,
            Cellular::Registered,
            Cellular::Unknown,
        ] {
            for calls in [Calls::Idle, Calls::Busy, Calls::Unknown] {
                for bits in 0..32_u8 {
                    let mut sample = frame();
                    let line = sample.lines[s as usize].as_mut().unwrap();
                    line.cellular = cellular;
                    sample.calls = calls;
                    if bits & 1 != 0 {
                        line.owner.slot = if s == Slot::One { Slot::Two } else { Slot::One };
                    }
                    if bits & 2 != 0 {
                        line.owner.generation = 0;
                    }
                    if bits & 4 != 0 {
                        line.permit = None;
                    }
                    if bits & 8 != 0 {
                        sample.wlan = None;
                    }
                    if bits & 16 != 0 {
                        sample.lines[s as usize] = None;
                    }
                    let mut owner = selector();
                    let mut turn = owner.turn(10, sample).unwrap();
                    assert!(turn.choice(s, Destination::Emergency, None) == Choice::CellularOnly);
                    assert!(turn.choice(s, Destination::Unknown, None) == Choice::Hold);
                    assert_eq!(
                        turn.reserve(s, 120).unwrap().is_some(),
                        bits == 0 && calls == Calls::Idle && cellular == Cellular::Unavailable
                    );
                    assert_eq!(turn.reserve(s, 120), Ok(None));
                }
            }
        }
    }
}

#[test]
fn cellular_is_not_replaced_or_obstructed_without_an_eligible_wifi_path() {
    let mut owner = selector();
    let mut s = frame();
    s.lines[0].as_mut().unwrap().cellular = Cellular::Registered;
    s.lines[1].as_mut().unwrap().permit = None;
    let mut turn = owner.turn(10, s).unwrap();
    for slot in Slot::ALL {
        assert!(turn.choice(slot, Destination::Ordinary, None) == Choice::CellularOnly);
        assert_eq!(turn.reserve(slot, 20), Ok(None));
    }
}

#[test]
fn positive_receipts_are_ordered_and_single_use() {
    let mut owner = selector();
    let mut turn = owner.turn(10, frame()).unwrap();
    let slot = Slot::One;
    let t = connect(&mut turn, slot);
    assert_eq!(turn.reserve(slot, 20), Ok(None));
    assert!(turn.registered(t, scope(t), 100).is_err());
    let tunnel = turn.connected(config(t, 120), link(t)).unwrap();
    assert!(turn.connected(config(t, 160), link(t)).is_err());
    assert!(turn.registered(t, scope(t), 100).is_err());
    assert!(turn.choice(slot, Destination::Ordinary, Some(media(t))) == Choice::Hold);
    assert_eq!(turn.reserve(slot, 70), Ok(Some(Work::Register(t))));
    assert_eq!(turn.reserve(slot, 70), Ok(None));
    assert!(turn.choice(slot, Destination::Ordinary, Some(media(t))) == Choice::Hold);
    assert!(turn.registered(t, scope(t), 100).is_err());
    turn.attach(t, scope(t), &tunnel).unwrap();
    turn.registered(t, scope(t), 100).unwrap();
    assert!(turn.registered(t, scope(t), 180).is_err());
    assert_eq!(turn.reserve(slot, 70), Ok(None));
    assert!(turn.choice(slot, Destination::Ordinary, None) == Choice::Registered);
    assert!(matches!(
        turn.choice(slot, Destination::Ordinary, Some(media(t))),
        Choice::Wifi { until_ns: 100, .. }
    ));
    assert!(turn.choice(slot, Destination::Emergency, Some(media(t))) == Choice::CellularOnly);
    assert!(turn.choice(slot, Destination::Unknown, Some(media(t))) == Choice::Hold);
}

#[test]
fn cross_sim_or_stale_media_never_authorizes_a_call() {
    let mut owner = selector();
    let mut turn = owner.turn(10, frame()).unwrap();
    let [a, b] = Slot::ALL.map(|s| offer(&mut turn, s));
    for n in 0..5 {
        let mut m = media(a);
        match n {
            0 => m.ticket = b,
            1 => m.scope.binding = b.binding(),
            2 => m.scope.registration_epoch += 1,
            3 => m.scope.worker_epoch += 1,
            _ => m.until_ns = 10,
        }
        assert!(turn.choice(Slot::One, Destination::Ordinary, Some(m)) == Choice::Registered);
    }
    let mut m = media(b);
    m.until_ns = 45;
    assert!(matches!(
        turn.choice(Slot::Two, Destination::Ordinary, Some(m)),
        Choice::Wifi { until_ns: 45, .. }
    ));
}

#[test]
fn each_slot_can_lose_only_its_own_grant() {
    for i in 0..2 {
        for change in 0..5 {
            let mut s = frame();
            let mut owner = selector();
            let tickets = {
                let mut turn = owner.turn(10, s).unwrap();
                Slot::ALL.map(|slot| offer(&mut turn, slot))
            };
            let line = s.lines[i].as_mut().unwrap();
            match change {
                0 => line.owner.generation += 1,
                1 => line.permit = None,
                2 => line.permit = Some(nz(4)),
                3 => line.owner.slot = Slot::ALL[1 - i],
                _ => s.lines[i] = None,
            }
            let mut turn = owner.turn(11, s).unwrap();
            assert_eq!(
                turn.reserve(Slot::ALL[i], 20),
                Ok(Some(Work::Release(tickets[i])))
            );
            assert_eq!(turn.reserve(Slot::ALL[i], 20), Ok(None));
            assert!(matches!(
                turn.choice(
                    Slot::ALL[1 - i],
                    Destination::Ordinary,
                    Some(media(tickets[1 - i]))
                ),
                Choice::Wifi { .. }
            ));
            assert!(owner.drained(tickets[1 - i]).is_err());
            owner.drained(tickets[i]).unwrap();
        }
    }
}

#[test]
fn wlan_loss_or_rebind_retires_both_paths_without_reviving_old_tickets() {
    for next in [
        None,
        Some(uplink(10, 5)),
        Some(uplink(9, 6)),
        Some(uplink(10, 6)),
    ] {
        let mut owner = selector();
        let mut s = frame();
        let old = {
            let mut turn = owner.turn(10, s).unwrap();
            Slot::ALL.map(|slot| offer(&mut turn, slot))
        };
        s.wlan = next;
        let mut turn = owner.turn(11, s).unwrap();
        for t in old {
            assert_eq!(
                turn.reserve(t.binding().slot, 30),
                Ok(Some(Work::Release(t)))
            );
            assert!(turn.connected(config(t, 120), link(t)).is_err());
        }
        owner.drained(old[0]).unwrap();
        assert_eq!(
            owner.turn(12, frame()).unwrap().reserve(Slot::One, 30),
            Ok(None)
        );
        let mut retry = frame();
        retry.lines[0].as_mut().unwrap().permit = Some(nz(2));
        let mut turn = owner.turn(12, retry).unwrap();
        let new = connect(&mut turn, Slot::One);
        assert_ne!(old[0], new);
        assert!(turn.connected(config(old[0], 120), link(old[0])).is_err());
        assert_eq!(turn.reserve(Slot::Two, 20), Ok(None));
        assert!(owner.drained(old[0]).is_err());
        owner.drained(old[1]).unwrap();
    }
}

#[test]
fn hold_any_call_or_uncertain_audio_ownership_on_both_sims() {
    for calls in [Calls::Busy, Calls::Unknown] {
        let mut owner = selector();
        let mut s = frame();
        let t = offer(&mut owner.turn(10, s).unwrap(), Slot::One);
        s.calls = calls;
        s.lines[0].as_mut().unwrap().cellular = Cellular::Registered;
        let mut turn = owner.turn(11, s).unwrap();
        for slot in Slot::ALL {
            assert_eq!(turn.reserve(slot, 70), Ok(None));
            assert!(turn.choice(slot, Destination::Ordinary, Some(media(t))) == Choice::Hold);
        }
        // The existing dialog still owns the Wi-Fi path during LTE recovery.
        s.calls = Calls::Idle;
        let mut turn = owner.turn(12, s).unwrap();
        assert!(
            turn.choice(Slot::One, Destination::Ordinary, Some(media(t))) == Choice::CellularOnly
        );
        assert_eq!(turn.reserve(Slot::One, 70), Ok(Some(Work::Release(t))));
    }
}

#[test]
fn an_uncertain_cellular_report_is_not_proof_of_loss() {
    let mut owner = selector();
    let mut s = frame();
    let t = offer(&mut owner.turn(10, s).unwrap(), Slot::One);
    s.lines[0].as_mut().unwrap().cellular = Cellular::Unknown;
    let mut turn = owner.turn(11, s).unwrap();
    assert!(turn.choice(Slot::One, Destination::Ordinary, Some(media(t))) == Choice::Hold);
    assert_eq!(turn.reserve(Slot::One, 60), Ok(None));
    let turn = owner.turn(12, frame()).unwrap();
    assert!(matches!(
        turn.choice(Slot::One, Destination::Ordinary, Some(media(t))),
        Choice::Wifi { .. }
    ));
}

#[test]
fn a_lost_path_during_a_call_cannot_authorize_fallback_after_reconnecting() {
    let mut owner = selector();
    let mut s = frame();
    let t = offer(&mut owner.turn(10, s).unwrap(), Slot::One);
    s.calls = Calls::Busy;
    s.wlan = None;
    let mut turn = owner.turn(11, s).unwrap();
    assert!(turn.choice(Slot::One, Destination::Ordinary, Some(media(t))) == Choice::Hold);
    assert_eq!(turn.reserve(Slot::One, 60), Ok(None));
    let mut turn = owner.turn(12, frame()).unwrap();
    assert_eq!(turn.reserve(Slot::One, 60), Ok(Some(Work::Release(t))));
}

#[test]
fn expired_or_incoherent_frames_fail_closed() {
    for (time, observed, expires) in [
        (0, 0, 0),
        (12, 0, 20),
        (12, 13, 20),
        (12, 10, 12),
        (9, 9, 20),
        (12, 9, 20),
    ] {
        let mut owner = selector();
        let t = offer(&mut owner.turn(10, frame()).unwrap(), Slot::One);
        let s = Sample {
            sampled_ns: observed,
            until_ns: expires,
            ..frame()
        };
        assert!(owner.turn(time, s).is_err());
        let mut turn = owner.turn(19, frame()).unwrap();
        assert_eq!(turn.reserve(Slot::One, 70), Ok(Some(Work::Release(t))));
    }
}

#[test]
fn no_expired_result_or_expiry_extension_in_either_phase() {
    for at_registration in [false, true] {
        let mut owner = selector();
        let t = {
            let mut turn = owner.turn(10, frame()).unwrap();
            if at_registration {
                registering(&mut turn, Slot::One)
            } else {
                connect(&mut turn, Slot::One)
            }
        };
        let mut turn = owner
            .turn(if at_registration { 60 } else { 30 }, frame())
            .unwrap();
        assert!(turn.connected(config(t, 120), link(t)).is_err());
        assert!(turn.registered(t, scope(t), 150).is_err());
        assert_eq!(turn.reserve(Slot::One, 140), Ok(Some(Work::Release(t))));
    }
    let mut owner = selector();
    let t = offer(&mut owner.turn(10, frame()).unwrap(), Slot::One);
    let mut turn = owner.turn(120, frame()).unwrap();
    assert!(turn.choice(Slot::One, Destination::Ordinary, Some(media(t))) == Choice::Hold);
    assert_eq!(turn.reserve(Slot::One, 130), Ok(Some(Work::Release(t))));
}

#[test]
fn late_or_invalid_grant_requires_cleanup() {
    for n in 0..7 {
        let mut owner = selector();
        let mut turn = owner.turn(10, frame()).unwrap();
        let t = registering(&mut turn, Slot::One);
        let mut s = scope(t);
        match n {
            0 => s.binding.slot = Slot::Two,
            1 => s.binding.generation += 1,
            2 => s.registration_epoch = 0,
            3 => s.worker_epoch = 0,
            5 => s.worker_epoch += 1,
            6 => s.registration_epoch += 1,
            _ => (),
        }
        assert!(turn.registered(t, s, if n == 4 { 10 } else { 80 }).is_err());
        assert_eq!(turn.reserve(Slot::One, 40), Ok(Some(Work::Release(t))));
    }
}

#[test]
fn no_reissue_while_unknown_or_draining() {
    let mut owner = selector();
    let t = connect(&mut owner.turn(10, frame()).unwrap(), Slot::One);
    owner.revoke(t).unwrap();
    assert!(owner.drained(t).is_err());
    let mut turn = owner.turn(11, frame()).unwrap();
    assert!(turn.connected(config(t, 120), link(t)).is_err());
    assert_eq!(turn.reserve(Slot::One, 60), Ok(Some(Work::Release(t))));
    owner.revoke(t).unwrap();
    for now in 12..100 {
        let mut turn = owner.turn(now, frame()).unwrap();
        assert_eq!(turn.reserve(Slot::One, 130), Ok(None));
    }
    owner.drained(t).unwrap();
    assert!(owner.drained(t).is_err());
    assert_eq!(
        owner.turn(100, frame()).unwrap().reserve(Slot::One, 130),
        Ok(None)
    );
}

#[test]
fn another_run_cannot_reuse_a_ticket_even_after_counters_reset() {
    let mut a = selector();
    let mut b = Selector::new(nz(2));
    let old = connect(&mut a.turn(10, frame()).unwrap(), Slot::One);
    let mut turn = b.turn(10, frame()).unwrap();
    let current = connect(&mut turn, Slot::One);
    assert_ne!(old, current);
    assert!(turn.connected(config(old, 60), link(old)).is_err());
    turn.connected(config(current, 60), link(current)).unwrap();
    assert!(b.revoke(old).is_err());
}

#[test]
fn zero_or_wrapped_reservations_fail_before_issuance() {
    let mut owner = selector();
    assert!(owner
        .turn(10, frame())
        .unwrap()
        .reserve(Slot::One, 10)
        .is_err());
    owner.serial = u64::MAX;
    assert!(owner
        .turn(10, frame())
        .unwrap()
        .reserve(Slot::One, 30)
        .is_err());
    assert!(owner.lanes[0].is_none());
}

#[test]
fn no_grant_promotion_in_a_busy_or_uncertain_turn() {
    for slot in Slot::ALL {
        for (calls, cellular) in [
            (Calls::Busy, Cellular::Unavailable),
            (Calls::Unknown, Cellular::Unavailable),
            (Calls::Idle, Cellular::Unknown),
            (Calls::Busy, Cellular::Registered),
        ] {
            let mut s = selector();
            let k = registering(&mut s.turn(10, frame()).unwrap(), slot);
            let mut blocked = frame();
            blocked.calls = calls;
            blocked.lines[slot as usize].as_mut().unwrap().cellular = cellular;
            let mut turn = s.turn(11, blocked).unwrap();
            assert_eq!(turn.registered(k, scope(k), 70), Err(Error::InProgress));
            assert_eq!(turn.reserve(slot, 80), Ok(None));
            let t = s.turn(12, frame()).unwrap();
            assert!(t.choice(slot, Destination::Ordinary, Some(media(k))) == Choice::Hold);
        }
    }
}

/// Wi-Fi stays connected, but its ePDG refused or vanished. That attempt is
/// over, so it must not keep the line from its cellular owner.
#[test]
fn a_finished_attempt_returns_new_calls_to_the_cellular_owner() {
    for slot in Slot::ALL {
        for registered in [false, true] {
            let peer = Slot::ALL[1 - slot as usize];
            let mut sample = frame();
            sample.lines[peer as usize].as_mut().unwrap().cellular = Cellular::Registered;
            let mut owner = selector();
            let mut turn = owner.turn(10, sample).unwrap();
            let t = if registered {
                offer(&mut turn, slot)
            } else {
                connect(&mut turn, slot)
            };
            owner.revoke(t).unwrap();
            let mut turn = owner.turn(11, sample).unwrap();
            // Until the path is positively gone there is no new offer here.
            assert!(turn.choice(slot, Destination::Ordinary, Some(media(t))) == Choice::Hold);
            assert!(turn.choice(slot, Destination::Emergency, None) == Choice::CellularOnly);
            assert!(turn.choice(peer, Destination::Ordinary, None) == Choice::CellularOnly);
            assert_eq!(turn.reserve(slot, 40), Ok(Some(Work::Release(t))));
            assert_eq!(turn.reserve(peer, 40), Ok(None));
            owner.drained(t).unwrap();
            let mut turn = owner.turn(12, sample).unwrap();
            for line in Slot::ALL {
                assert!(turn.choice(line, Destination::Ordinary, None) == Choice::CellularOnly);
                assert_eq!(turn.reserve(line, 40), Ok(None));
            }
            // Only a new permission or another Wi-Fi link is a new candidate.
            let line = sample.lines[slot as usize].as_mut().unwrap();
            line.permit = Some(nz(2));
            let mut turn = owner.turn(13, sample).unwrap();
            assert!(turn.choice(slot, Destination::Ordinary, None) == Choice::Hold);
            assert!(matches!(turn.reserve(slot, 40), Ok(Some(Work::Connect(_)))));
        }
    }
}
