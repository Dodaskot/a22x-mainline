// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;

const HALF: u64 = 50_000_000;

// BOOTTIME - MONOTONIC is 1000 ms at admission, 950 ms at the PS
// observation and 1000 ms again when the next operation is issued.
fn after_packet(ps: (u8, u8)) -> (Start, Witness) {
    let first = witness();
    let mut start = Start::new(first, SERIAL).unwrap();
    let q = submit(&mut start, first, 3);
    let mut packet = after(first, WAIT);
    packet.monotonic_ns += HALF;
    let row = raw(q, ps, false);
    assert!(matches!(
        start.receive(packet, q, row.as_bytes()),
        Ok(Step::Next)
    ));
    (start, after(first, 2 * WAIT))
}

fn suspended(mut w: Witness, ns: u64) -> Witness {
    w.boot_ns += ns;
    w
}

#[test]
fn an_intermediate_callback_cannot_hide_the_ps_to_cs_suspend_boundary() {
    for delay in [HALF - 1, HALF, HALF + 1] {
        for waiting in [false, true] {
            let (mut start, w) = after_packet(LTE);
            let q = submit(&mut start, w, 2);
            let before = after(w, WAIT);
            start.before_read(before, q).unwrap();
            let row = if waiting {
                pending(q)
            } else {
                raw(q, IDLE, false)
            };
            let post = suspended(before, delay);
            let result = start.receive(post, q, row.as_bytes());
            if delay >= HALF {
                assert!(matches!(result, Err(Error::Stale)));
                dead(&mut start, post);
            } else if waiting {
                assert!(matches!(result, Ok(Step::Wait(at)) if at == post.boot_ns + WAIT));
            } else {
                assert!(matches!(result, Ok(Step::Next)));
            }
        }
    }
}

#[test]
fn changed_ps_or_owner_during_the_circuit_read_cannot_rejoin_the_old_event() {
    for change in [1, 2, 9] {
        for waiting in [false, true] {
            let (mut start, w) = after_packet(IDLE);
            let q = submit(&mut start, w, 2);
            let before = after(w, WAIT);
            start.before_read(before, q).unwrap();
            let row = if waiting {
                pending(q)
            } else {
                raw(q, IDLE, false)
            };
            let result = start.receive(alter(before, change), q, row.as_bytes());
            assert!(matches!(result, Err(Error::Stale)));
            dead(&mut start, before);
            assert!(start.into_facility().is_none());
        }
    }
}

#[test]
fn proof_and_display_keep_the_clock_range_seen_during_inspection() {
    for ps in [IDLE, LTE] {
        let (mut start, mut w) = after_packet(ps);
        for op in [2, 1] {
            let q = submit(&mut start, w, op);
            w = after(w, WAIT);
            let row = raw(q, IDLE, false);
            let step = start.receive(w, q, row.as_bytes()).unwrap();
            assert!(matches!(
                (op, step),
                (2, Step::Next) | (1, Step::Complete(_))
            ));
        }
        let just_before = suspended(w, HALF - 1);
        let end = suspended(w, HALF);
        assert_eq!(start.proof(just_before).is_some(), ps == IDLE);
        assert!(start.proof(end).is_none());
        let mut receipt = start.into_facility().unwrap();
        let observe = |receipt: &mut a22x_sim_settings::start::Facility, t| {
            receipt.observe_display(w.binding, w.owner_epoch, w.event, clocks(t))
        };
        assert_eq!(observe(&mut receipt, just_before).is_some(), ps == LTE);
        assert!(observe(&mut receipt, end).is_none());
        assert!(observe(&mut receipt, after(w, WAIT)).is_none());
        assert_eq!(receipt.mask(w.binding, w.owner_epoch, w.event), Some(0));
    }
}
