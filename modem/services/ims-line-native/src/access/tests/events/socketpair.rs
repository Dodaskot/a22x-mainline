// SPDX-License-Identifier: GPL-2.0-or-later
//! Two in-process AF_UNIX socket pairs, with no listener or named endpoint.
//! Reuse the synthetic monitor frames and provider projections. The peers
//! can only exchange subscription frames and synthetic lifecycle events.
use super::*;
use crate::access::lifecycle::{Access, Process, Publication, Services};
use crate::access::lifecycle::{
    Bearer, Grant, Lease, Observation, Round, Status, Supervisor, Voice, Worker,
};
use crate::access::vici::{Interest, Step};
use crate::Line;
use a22x_ims_registration::dispatch::client::Phase;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;

type Owner = Supervisor<UnixStream>;
type Cycle<'a, 'b> = Round<'a, 'b, UnixStream>;
const HOME: [&str; 2] = ["00101", "001001"]; // different widths, same DNS form
const ONE: Slot = Slot::One;
const TWO: Slot = Slot::Two;

fn empty(sequence: u64) -> Observation<'static> {
    Observation {
        sequence: nz(sequence),
        sample: frame(),
        daemon: Some(nz(SERVICE)),
        status: Slot::ALL.map(|s| Status {
            home: Some(HOME[s as usize]),
            worker: Worker::VACANT,
            bearer: Bearer::Absent,
            publication: None,
        }),
    }
}

fn socket() -> (UnixStream, UnixStream) {
    let (a, b) = UnixStream::pair().unwrap();
    a.set_nonblocking(true).unwrap();
    b.set_nonblocking(true).unwrap();
    (a, b)
}

fn poll(turn: &mut Cycle<'_, '_>, t: Ticket) -> Result<Step> {
    for _ in 0..32 {
        match turn.advance(t)? {
            Step::Progress => (),
            event => return Ok(event),
        }
    }
    panic!("socketpair failed to settle")
}

fn quiet(turn: &mut Cycle<'_, '_>, t: Ticket) {
    assert_eq!(poll(turn, t), Ok(Step::Wait));
}

fn line(s: Slot) -> Line {
    Line::new(
        frame().lines[s as usize].unwrap().owner,
        HOME[s as usize],
        None,
    )
    .unwrap()
}

fn open(turn: &mut Cycle<'_, '_>, slot: Slot) -> (Ticket, UnixStream) {
    let (local, mut peer) = socket();
    let t = turn.open(slot, line(slot), local, 40).unwrap();
    for (i, event) in TYPES.iter().enumerate() {
        assert_eq!(turn.interest(t), Ok(Interest::Write));
        quiet(turn, t);
        assert_eq!(turn.interest(t), Ok(Interest::Read));
        let want = segment(&named(3, event));
        let mut got = vec![0; want.len()];
        peer.read_exact(&mut got).unwrap();
        assert_eq!(got, want);
        peer.write_all(CONFIRM).unwrap();
        let state = if i == 4 {
            Update::Subscribed
        } else {
            Update::Confirmed
        };
        assert_eq!(poll(turn, t), Ok(Step::Event(state)));
    }
    (t, peer)
}

fn pair_up(turn: &mut Cycle<'_, '_>, t: Ticket, p: &mut UnixStream, xfrm: u32) {
    let n = t.binding().slot as u64;
    let ike = (6 + n).to_string();
    let child = (8 + n).to_string();
    let x = format!("{xfrm:08x}");
    for event in ["child-updown", "ike-updown"] {
        let mut m = Message::new(turn.names(t).unwrap(), event);
        m.ike_fields[1].1 = ike.as_bytes();
        m.child_fields[0].1 = child.as_bytes();
        m.child_fields[6].1 = x.as_bytes();
        m.child_fields[7].1 = x.as_bytes();
        p.write_all(&m.bytes()).unwrap();
    }
    assert_eq!(poll(turn, t), Ok(Step::Event(Update::Partial)));
    assert_eq!(poll(turn, t), Ok(Step::Event(Update::Pair)));
    quiet(turn, t);
}

fn start(turn: &mut Cycle<'_, '_>, s: Slot) -> (Ticket, UnixStream) {
    let (k, mut peer) = open(turn, s);
    pair_up(turn, k, &mut peer, 10 + s as u32);
    (k, peer)
}

fn provider(t: Ticket) -> Assigned<'static> {
    let mut a = config(t, 130);
    a.child = nz(8 + t.binding().slot as u64);
    a
}

fn witness(t: Ticket) -> Association {
    let n = t.binding().slot as u32;
    Association {
        ike: nz(6 + u64::from(n)),
        xfrm_id: NonZeroU32::new(10 + n).unwrap(),
        ifindex: NonZeroU32::new(7 + n).unwrap(),
        ..assoc()
    }
}

fn present(t: Ticket, worker: Worker) -> Status<'static> {
    let mut route = link(t);
    route.tunnel_ifindex = Some(witness(t).ifindex);
    route.child = provider(t).child;
    Status {
        home: Some(HOME[t.binding().slot as usize]),
        worker,
        publication: None,
        bearer: Bearer::Up {
            route,
            xfrm: witness(t).xfrm_id,
        },
    }
}

fn process(k: Lease) -> Process {
    Process {
        owner: k.scope().binding,
        worker: k.scope().worker_epoch,
        phase: Phase::Running,
        ready: true,
        registered: true,
        registration: Some(k.scope().registration_epoch),
    }
}
fn registered(k: Lease) -> Worker {
    Worker::observe(k, process(k))
}
fn ready(k: Lease) -> Worker {
    Worker::observe(
        k,
        Process {
            registered: false,
            registration: None,
            ..process(k)
        },
    )
}
fn starting(k: Lease) -> Worker {
    Worker::observe(
        k,
        Process {
            phase: Phase::Starting,
            ready: false,
            registered: false,
            registration: None,
            ..process(k)
        },
    )
}

fn published(lease: Lease, seq: u64) -> Publication {
    Publication {
        lease,
        sequence: nz(seq),
        until_ns: 150,
        access: Access::Wifi(lease.ticket().network()),
        epdg_connected: Some(true),
        services: Services {
            mmtel: Some(true),
            smsip: None,
        },
    }
}

fn observed(seq: u64, leases: &[Lease]) -> Observation<'static> {
    let mut f = empty(seq);
    for &k in leases {
        let t = k.ticket();
        let i = t.binding().slot as usize;
        f.status[i] = present(t, registered(k));
        f.status[i].publication = Some(published(k, seq));
    }
    f
}

fn attached(s: &mut Owner, slot: Slot) -> (Lease, UnixStream) {
    let (t, peer) = start(&mut s.turn(10, empty(1)).unwrap(), slot);
    let mut c = empty(2);
    c.status[slot as usize] = present(t, Worker::VACANT);
    let mut turn = s.turn(10, c).unwrap();
    quiet(&mut turn, t);
    let (k, bound) = turn
        .admit(t, provider(t), witness(t), scope(t), 65)
        .unwrap();
    assert!(k.scope() == scope(t));
    assert_eq!(k.ticket(), t);
    assert_eq!(bound.ifindex, Some(witness(t).ifindex));
    assert_eq!(bound.child, provider(t).child);
    (k, peer)
}

fn grant(k: Lease, seq: u64) -> Grant {
    Grant {
        lease: k,
        sequence: nz(seq),
        until_ns: 105,
    }
}

fn call(turn: &mut Cycle<'_, '_>, s: Slot, k: Lease, seq: u64) -> Choice {
    turn.choice(
        s,
        Destination::Ordinary,
        Some(Voice {
            lease: k,
            sequence: nz(seq),
            until_ns: 125,
        }),
    )
}

fn live(s: &mut Owner) -> (Lease, UnixStream) {
    let (k, peer) = attached(s, ONE);
    let mut turn = s.turn(12, observed(3, &[k])).unwrap();
    quiet(&mut turn, k.ticket());
    turn.registered(grant(k, 3)).unwrap();
    assert!(matches!(
        call(&mut turn, ONE, k, 3),
        Choice::Wifi { until_ns: 105, .. }
    ));
    (k, peer)
}

#[test]
fn no_synthetic_lte_or_worker_start_on_uncertain_selection() {
    for slot in Slot::ALL {
        let i = slot as usize;
        for variant in 0..10 {
            let mut s = Owner::new(nz(1));
            let mut c = empty(1);
            let line_info = c.sample.lines[i].as_mut().unwrap();
            match variant {
                0 => c.daemon = None,
                1 => c.status[i].home = Some(HOME[1 - i]),
                2 => c.status[i].worker = Worker::UNKNOWN,
                3 => c.status[i].bearer = Bearer::Unknown,
                4 => line_info.cellular = Cellular::Registered,
                5 => line_info.cellular = Cellular::Unknown,
                6 => c.sample.calls = Calls::Busy,
                7 => c.sample.calls = Calls::Unknown,
                8 => line_info.owner.generation += 1,
                _ => line_info.permit = None,
            }
            let mut turn = s.turn(10, c).unwrap();
            let (io, mut peer) = socket();
            assert!(turn.open(slot, line(slot), io, 60).is_err());
            assert_eq!(peer.read(&mut [0]).unwrap(), 0);
            assert!(turn.choice(slot, Destination::Emergency, None) == Choice::CellularOnly);
            assert!(turn.release(slot, 95).unwrap().is_none());
            if variant == 4 {
                assert!(turn.choice(slot, Destination::Ordinary, None) == Choice::CellularOnly);
            }
        }
    }
}

#[test]
fn one_current_cut_for_worker_grant_events_and_media() {
    for slot in Slot::ALL {
        let mut s = Owner::new(nz(1));
        let (k, _peer) = attached(&mut s, slot);
        let t = k.ticket();
        let i = slot as usize;
        for (seq, worker) in [(3, starting(k)), (4, ready(k))] {
            let mut c = observed(seq, &[k]);
            c.status[i].worker = worker;
            let mut turn = s.turn(11, c).unwrap();
            quiet(&mut turn, t);
            assert_eq!(turn.registered(grant(k, seq)), Err(Error::InProgress));
            assert!(call(&mut turn, slot, k, seq) == Choice::Hold);
        }
        let mut turn = s.turn(11, observed(5, &[k])).unwrap();
        assert_eq!(turn.registered(grant(k, 5)), Err(Error::InProgress));
        quiet(&mut turn, t);
        assert_eq!(turn.registered(grant(k, 4)), Err(Error::Stale));
        assert!(call(&mut turn, slot, k, 5) == Choice::Hold);
        turn.registered(grant(k, 5)).unwrap();
        assert!(call(&mut turn, slot, k, 4) == Choice::Registered);
        assert!(matches!(call(&mut turn, slot, k, 5), Choice::Wifi {ticket,..} if ticket == t));
        assert!(s.turn(11, observed(5, &[k])).is_err());
        assert!(s.turn(11, empty(1)).is_err());
        let mut c = observed(6, &[k]);
        c.sample.lines[i].as_mut().unwrap().cellular = Cellular::Unknown;
        let mut turn = s.turn(12, c).unwrap();
        quiet(&mut turn, t);
        assert!(call(&mut turn, slot, k, 6) == Choice::Hold);
        assert!(turn.release(slot, 96).unwrap().is_none());
        let mut c = observed(7, &[k]);
        c.sample.lines[i].as_mut().unwrap().cellular = Cellular::Registered;
        let mut turn = s.turn(13, c).unwrap();
        assert!(call(&mut turn, slot, k, 7) == Choice::CellularOnly);
        assert!(turn.release(slot, 96).unwrap().unwrap().worker() == Some(k));
    }
}

#[test]
fn actual_queued_partial_or_down_event_prevents_sip_promotion() {
    let mut s = Owner::new(nz(1));
    let (k, mut peer) = attached(&mut s, ONE);
    let t = k.ticket();
    let mut turn = s.turn(12, observed(3, &[k])).unwrap();
    let bytes = Message::new(turn.names(t).unwrap(), "ike-rekey").bytes();
    peer.write_all(&bytes[..2]).unwrap();
    quiet(&mut turn, t);
    assert_eq!(turn.registered(grant(k, 3)), Err(Error::InProgress));
    peer.write_all(&bytes[2..]).unwrap();
    assert_eq!(poll(&mut turn, t), Ok(Step::Event(Update::Retired)));
    assert!(turn.registered(grant(k, 3)).is_err());
    assert!(call(&mut turn, ONE, k, 3) == Choice::Hold);
    assert_eq!(turn.release(ONE, 80).unwrap().unwrap().ticket(), t);
}

#[test]
fn voice_or_pending_dialog_on_either_sim_holds_cleanup_until_new_idle_receipts() {
    for calls in [Calls::Busy, Calls::Unknown] {
        let mut s = Owner::new(nz(1));
        let (k, peer) = live(&mut s);
        let t = k.ticket();
        drop(peer);
        let mut c = observed(4, &[k]);
        c.sample.calls = calls;
        let mut turn = s.turn(13, c).unwrap();
        assert_eq!(poll(&mut turn, t), Err(Error::Aborted));
        assert!(call(&mut turn, ONE, k, 4) == Choice::Hold);
        assert!(turn.release(ONE, 80).unwrap().is_none());
        let mut c = empty(5);
        c.sample.wlan = None;
        c.sample.calls = calls;
        c.sample.lines[0] = None;
        let mut turn = s.turn(14, c).unwrap();
        assert!(turn.release(ONE, 80).unwrap().is_none());
        let mut turn = s.turn(15, empty(6)).unwrap();
        let request = turn.release(ONE, 80).unwrap().unwrap();
        assert!(request.worker() == Some(k));
        assert_eq!(request.ticket(), t);
        assert!(turn.release(ONE, 80).unwrap().is_none());
        assert_eq!(turn.drained(request), Err(Error::InProgress));
        for n in 7..11 {
            let mut c = empty(n);
            match n {
                7 => c.status[0].worker = Worker::UNKNOWN,
                8 => c.status[0].bearer = Bearer::Unknown,
                9 => c.sample.calls = Calls::Unknown,
                _ => c.sample.calls = Calls::Busy,
            }
            let mut turn = s.turn(16, c).unwrap();
            assert_eq!(turn.drained(request), Err(Error::InProgress));
            assert!(turn.release(ONE, 80).unwrap().is_none());
        }
        let mut turn = s.turn(17, empty(11)).unwrap();
        turn.drained(request).unwrap();
        assert_eq!(turn.drained(request), Err(Error::Stale));
        assert!(turn.open(ONE, line(ONE), socket().0, 100).is_err());
        let mut c = empty(12);
        c.sample.lines[0].as_mut().unwrap().permit = Some(nz(55));
        let mut turn = s.turn(18, c).unwrap();
        let (new, _peer) = open(&mut turn, ONE);
        assert_ne!(t, new);
        assert_eq!(turn.advance(t), Err(Error::Stale));
        assert_eq!(turn.drained(request), Err(Error::Stale));
        assert_eq!(turn.registered(grant(k, 12)), Err(Error::Stale));
        quiet(&mut turn, new);
    }
}

#[test]
fn same_worker_numbers_on_both_sims_do_not_transfer_authority() {
    let mut s = Owner::new(nz(1));
    let mut turn = s.turn(10, empty(1)).unwrap();
    let (a, mut ap) = start(&mut turn, ONE);
    let (b, mut bp) = start(&mut turn, TWO);
    assert_ne!(turn.names(a).unwrap(), turn.names(b).unwrap());
    assert_eq!(scope(a).worker_epoch, scope(b).worker_epoch);
    assert_eq!(scope(a).registration_epoch, scope(b).registration_epoch);
    let mut c = empty(2);
    c.status = [present(a, Worker::VACANT), present(b, Worker::VACANT)];
    let mut turn = s.turn(10, c).unwrap();
    for (own, other) in [(a, b), (b, a)] {
        quiet(&mut turn, own);
        assert!(turn
            .admit(own, provider(other), witness(own), scope(own), 65)
            .is_err());
        assert!(turn
            .admit(own, provider(own), witness(own), scope(other), 65)
            .is_err());
    }
    let (ka, _) = turn
        .admit(a, provider(a), witness(a), scope(a), 65)
        .unwrap();
    let (kb, _) = turn
        .admit(b, provider(b), witness(b), scope(b), 65)
        .unwrap();
    let mut turn = s.turn(11, observed(3, &[ka, kb])).unwrap();
    quiet(&mut turn, a);
    quiet(&mut turn, b);
    turn.registered(grant(ka, 3)).unwrap();
    assert!(matches!(call(&mut turn, ONE, ka, 3), Choice::Wifi { ticket,.. } if ticket == a));
    assert!(call(&mut turn, TWO, kb, 3) == Choice::Hold);
    turn.registered(grant(kb, 3)).unwrap();
    assert!(call(&mut turn, ONE, kb, 3) == Choice::Registered);
    assert!(call(&mut turn, TWO, ka, 3) == Choice::Registered);
    let msg = Message::new(turn.names(a).unwrap(), "ike-update").bytes();
    ap.write_all(&msg).unwrap();
    bp.write_all(&msg).unwrap();
    let mut turn = s.turn(12, observed(4, &[ka, kb])).unwrap();
    assert_eq!(poll(&mut turn, b), Ok(Step::Event(Update::Unrelated)));
    assert!(call(&mut turn, TWO, kb, 4) == Choice::Hold);
    quiet(&mut turn, b);
    assert_eq!(poll(&mut turn, a), Ok(Step::Event(Update::Retired)));
    assert!(call(&mut turn, ONE, ka, 4) == Choice::Hold);
    assert!(matches!(call(&mut turn, TWO, kb, 4), Choice::Wifi {ticket,..} if ticket == b));
    let retiring = turn.release(ONE, 90).unwrap().unwrap();
    assert!(retiring.worker() == Some(ka));
    assert!(turn.release(TWO, 90).unwrap().is_none());
    let mut turn = s.turn(13, observed(5, &[kb])).unwrap();
    turn.drained(retiring).unwrap();
    quiet(&mut turn, b);
    assert!(matches!(call(&mut turn, TWO, kb, 5), Choice::Wifi {ticket,..} if ticket == b));
    let mut c = observed(6, &[kb]);
    c.status[1].worker = registered(ka);
    let mut turn = s.turn(14, c).unwrap();
    assert!(call(&mut turn, TWO, kb, 6) == Choice::Hold);
    assert!(turn.release(TWO, 90).unwrap().unwrap().worker() == Some(kb));
}

#[test]
fn link_and_xfrm_identifiers_stay_exclusive_through_cleanup() {
    for collide_link in [false, true] {
        for retiring in [false, true] {
            let mut s = Owner::new(nz(1));
            let mut turn = s.turn(10, empty(1)).unwrap();
            let (a, _ap) = start(&mut turn, ONE);
            let (b, mut bp) = open(&mut turn, TWO);
            let xfrm = if collide_link { 11 } else { 10 };
            let index = if collide_link { 7 } else { 8 };
            pair_up(&mut turn, b, &mut bp, xfrm);
            let mut c = empty(2);
            c.status[0] = present(a, Worker::VACANT);
            let mut turn = s.turn(10, c).unwrap();
            quiet(&mut turn, a);
            let (ka, _) = turn
                .admit(a, provider(a), witness(a), scope(a), 65)
                .unwrap();
            let mut c = observed(3, &[ka]);
            if retiring {
                c.status[0].worker = Worker::UNKNOWN;
            }
            let mut proof = witness(b);
            proof.ifindex = NonZeroU32::new(index).unwrap();
            proof.xfrm_id = NonZeroU32::new(xfrm).unwrap();
            c.status[1] = present(b, Worker::VACANT);
            if let Bearer::Up { route, xfrm } = &mut c.status[1].bearer {
                route.tunnel_ifindex = Some(proof.ifindex);
                *xfrm = proof.xfrm_id;
            }
            let mut turn = s.turn(11, c).unwrap();
            assert_eq!(turn.release(ONE, 85).unwrap().is_some(), retiring);
            quiet(&mut turn, b);
            assert!(matches!(
                turn.admit(b, provider(b), proof, scope(b), 65),
                Err(Error::Rejected)
            ));
            let r = turn.release(TWO, 85).unwrap().unwrap();
            assert_eq!(r.ticket(), b);
            assert!(r.worker().is_none());
            if !retiring {
                quiet(&mut turn, a);
                turn.registered(grant(ka, 3)).unwrap();
                assert!(matches!(call(&mut turn, ONE, ka, 3), Choice::Wifi { .. }));
            }
        }
    }
}

#[test]
fn every_current_receipt_is_required_after_admission() {
    for n in 0..27 {
        let mut s = Owner::new(nz(1));
        let (k, _peer) = live(&mut s);
        let mut c = observed(4, &[k]);
        let line = c.sample.lines[0].as_mut().unwrap();
        let st = &mut c.status[0];
        let Bearer::Up { route, xfrm } = &mut st.bearer else {
            panic!()
        };
        let duplicate = [route.protected_peers[0]; 2];
        match n {
            0 => c.daemon = None,
            1 => c.daemon = Some(nz(SERVICE + 1)),
            2 => st.home = Some(HOME[1]),
            3 => st.home = None,
            4 => st.worker = Worker::UNKNOWN,
            5 => st.worker = Worker::VACANT,
            6 => st.worker = starting(k),
            7 => st.worker = ready(k),
            8 => st.bearer = Bearer::Unknown,
            9 => st.bearer = Bearer::Absent,
            10 => *xfrm = NonZeroU32::new(233).unwrap(),
            11 => route.child = nz(27),
            12 => route.wlan_ifindex = NonZeroU32::new(27).unwrap(),
            13 => route.tunnel_ifindex = NonZeroU32::new(27),
            14 => route.enforced = false,
            15 => route.local = route.protected_peers[0],
            16 => route.protected_peers = &route.protected_peers[..1],
            17 => route.protected_peers = &duplicate,
            18 => route.sampled_ns = 9,
            19 => route.sampled_ns = 14,
            20 => route.until_ns = 13,
            21 => c.sample.wlan = None,
            22 => c.sample.wlan = Some(uplink(11, 5)),
            23 => c.sample.wlan = Some(uplink(9, 99)),
            24 => line.owner.generation += 1,
            25 => line.permit = Some(nz(29)),
            26 => line.permit = None,
            _ => unreachable!(),
        }
        let mut turn = s.turn(13, c).unwrap();
        assert!(turn.advance(k.ticket()).is_err());
        assert!(call(&mut turn, ONE, k, 4) == Choice::Hold);
        assert!(turn.choice(ONE, Destination::Emergency, None) == Choice::CellularOnly);
        assert!(turn.release(ONE, 85).unwrap().unwrap().worker() == Some(k));
        let mut turn = s.turn(14, observed(5, &[k])).unwrap();
        assert!(turn.registered(grant(k, 5)).is_err());
        assert!(call(&mut turn, ONE, k, 5) == Choice::Hold);
        assert!(turn.release(ONE, 85).unwrap().is_none());
    }
}

#[test]
fn an_unknown_or_shorter_route_cannot_be_renewed_by_an_old_grant() {
    let mut s = Owner::new(nz(1));
    let (k, _peer) = live(&mut s);
    let mut c = observed(4, &[k]);
    if let Bearer::Up { route, .. } = &mut c.status[0].bearer {
        route.until_ns = 16;
        route.sampled_ns = 13;
    }
    let mut turn = s.turn(13, c).unwrap();
    quiet(&mut turn, k.ticket());
    assert!(matches!(
        call(&mut turn, ONE, k, 4),
        Choice::Wifi { until_ns: 16, .. }
    ));
    let mut c = observed(5, &[k]);
    if let Bearer::Up { route, .. } = &mut c.status[0].bearer {
        route.sampled_ns = 15;
    }
    let mut turn = s.turn(15, c).unwrap();
    quiet(&mut turn, k.ticket());
    assert!(matches!(
        call(&mut turn, ONE, k, 5),
        Choice::Wifi { until_ns: 16, .. }
    ));
    let mut turn = s.turn(16, observed(6, &[k])).unwrap();
    assert!(turn.advance(k.ticket()).is_err());
    assert!(turn.release(ONE, 95).unwrap().is_some());
}

#[test]
fn access_changes_hold_both_admission_and_grant() {
    for (calls, cellular) in [
        (Calls::Busy, Cellular::Unavailable),
        (Calls::Unknown, Cellular::Unavailable),
        (Calls::Idle, Cellular::Unknown),
    ] {
        let mut s = Owner::new(nz(1));
        let (t, _peer) = start(&mut s.turn(10, empty(1)).unwrap(), TWO);
        let mut c = empty(2);
        c.status[1] = present(t, Worker::VACANT);
        c.sample.calls = calls;
        c.sample.lines[1].as_mut().unwrap().cellular = cellular;
        let mut turn = s.turn(10, c).unwrap();
        quiet(&mut turn, t);
        assert!(matches!(
            turn.admit(t, provider(t), witness(t), scope(t), 65),
            Err(Error::InProgress)
        ));
        assert!(turn.release(TWO, 90).unwrap().is_none());
        let mut c = empty(3);
        c.status[1] = present(t, Worker::VACANT);
        let mut turn = s.turn(10, c).unwrap();
        assert!(matches!(
            turn.admit(t, provider(t), witness(t), scope(t), 65),
            Err(Error::InProgress)
        ));
        quiet(&mut turn, t);
        let (k, _) = turn
            .admit(t, provider(t), witness(t), scope(t), 65)
            .unwrap();
        let mut c = observed(4, &[k]);
        c.sample.calls = calls;
        c.sample.lines[1].as_mut().unwrap().cellular = cellular;
        let mut turn = s.turn(11, c).unwrap();
        quiet(&mut turn, t);
        assert_eq!(turn.registered(grant(k, 4)), Err(Error::InProgress));
        assert!(call(&mut turn, TWO, k, 4) == Choice::Hold);
        let mut turn = s.turn(11, observed(5, &[k])).unwrap();
        quiet(&mut turn, t);
        assert!(call(&mut turn, TWO, k, 5) == Choice::Hold);
        assert_eq!(turn.registered(grant(k, 4)), Err(Error::Stale));
        turn.registered(grant(k, 5)).unwrap();
        assert!(matches!(call(&mut turn, TWO, k, 5), Choice::Wifi { .. }));
    }
}

#[test]
fn old_process_serial_cannot_be_reattributed_to_a_new_attempt() {
    let mut s = Owner::new(nz(1));
    let (old, peer) = live(&mut s);
    drop(peer);
    let mut turn = s.turn(13, observed(4, &[old])).unwrap();
    assert!(turn.advance(old.ticket()).is_err());
    let request = turn.release(ONE, 60).unwrap().unwrap();
    s.turn(14, empty(5)).unwrap().drained(request).unwrap();
    let next = |seq| {
        let mut c = empty(seq);
        c.sample.lines[0].as_mut().unwrap().permit = Some(nz(2));
        c
    };
    let (t, _peer) = start(&mut s.turn(15, next(6)).unwrap(), ONE);
    let mut c = next(7);
    c.status[0] = present(t, Worker::VACANT);
    if let Bearer::Up { route, .. } = &mut c.status[0].bearer {
        route.sampled_ns = 15;
    }
    let mut turn = s.turn(15, c).unwrap();
    quiet(&mut turn, t);
    let assigned = || {
        let mut a = provider(t);
        a.established_ns = 15;
        a
    };
    let mut reservation = old.scope();
    assert!(matches!(
        turn.admit(t, assigned(), witness(t), reservation, 80),
        Err(Error::Stale)
    ));
    reservation.worker_epoch += 1;
    let (k, _) = turn
        .admit(t, assigned(), witness(t), reservation, 80)
        .unwrap();
    assert!(k != old);
    let mut c = next(8);
    c.status[0] = present(t, registered(k));
    c.status[0].publication = Some(published(k, 8));
    if let Bearer::Up { route, .. } = &mut c.status[0].bearer {
        route.sampled_ns = 16;
    }
    let mut turn = s.turn(16, c).unwrap();
    quiet(&mut turn, t);
    assert_eq!(turn.registered(grant(old, 8)), Err(Error::Stale));
    assert!(call(&mut turn, ONE, old, 8) == Choice::Hold);
    turn.registered(grant(k, 8)).unwrap();
    assert!(call(&mut turn, ONE, old, 8) == Choice::Registered);
    assert!(matches!(call(&mut turn, ONE, k, 8), Choice::Wifi { .. }));
}

#[test]
fn the_original_worker_and_its_registration_have_to_survive() {
    for case in 0..11 {
        let mut s = Owner::new(nz(1));
        let (k, _peer) = live(&mut s);
        let mut c = observed(4, &[k]);
        let mut p = process(k);
        match case {
            0 => p.owner.slot = TWO,
            1 => p.owner.generation += 1,
            2 => p.worker += 1,
            3 => p.registration = Some(k.scope().registration_epoch + 1),
            4 => p.registration = None,
            5 => p.registered = false,
            6 => p.ready = false,
            7 => p.phase = Phase::Stopping,
            8 => p.phase = Phase::Terminating,
            9 => p.phase = Phase::Killing,
            _ => p.phase = Phase::Exited,
        }
        c.status[0].worker = Worker::observe(k, p);
        let mut turn = s.turn(13, c).unwrap();
        assert!(turn.advance(k.ticket()).is_err());
        assert!(call(&mut turn, ONE, k, 4) == Choice::Hold);
        assert!(turn.release(ONE, 65).unwrap().unwrap().worker() == Some(k));
    }
}

fn invalidate_after_drain(turn: &mut Cycle<'_, '_>, t: Ticket, p: &mut UnixStream) {
    quiet(turn, t);
    let bytes = Message::new(turn.names(t).unwrap(), "ike-update").bytes();
    p.write_all(&bytes).unwrap();
}

#[test]
fn arrival_after_the_background_drain_stops_attachment() {
    let mut s = Owner::new(nz(1));
    let (t, mut peer) = start(&mut s.turn(10, empty(1)).unwrap(), ONE);
    let mut c = empty(2);
    c.status[0] = present(t, Worker::VACANT);
    let mut turn = s.turn(10, c).unwrap();
    invalidate_after_drain(&mut turn, t, &mut peer);
    assert!(matches!(
        turn.admit(t, provider(t), witness(t), scope(t), 80),
        Err(Error::InProgress)
    ));
    assert_eq!(poll(&mut turn, t), Ok(Step::Event(Update::Retired)));
    assert!(turn.release(ONE, 85).unwrap().unwrap().worker().is_none());
}

#[test]
fn arrival_after_the_background_drain_stops_registration() {
    let mut s = Owner::new(nz(1));
    let (k, mut peer) = attached(&mut s, ONE);
    let mut turn = s.turn(13, observed(3, &[k])).unwrap();
    invalidate_after_drain(&mut turn, k.ticket(), &mut peer);
    assert_eq!(turn.registered(grant(k, 3)), Err(Error::InProgress));
    assert_eq!(
        poll(&mut turn, k.ticket()),
        Ok(Step::Event(Update::Retired))
    );
    assert!(turn.release(ONE, 85).unwrap().unwrap().worker() == Some(k));
}

#[test]
fn arrival_after_the_background_drain_stops_the_voice_offer() {
    let mut s = Owner::new(nz(1));
    let (k, mut peer) = live(&mut s);
    let mut turn = s.turn(13, observed(4, &[k])).unwrap();
    invalidate_after_drain(&mut turn, k.ticket(), &mut peer);
    assert!(turn.choice(ONE, Destination::Emergency, None) == Choice::CellularOnly);
    assert!(turn.choice(ONE, Destination::Unknown, None) == Choice::Hold);
    assert!(call(&mut turn, ONE, k, 4) == Choice::Hold);
    assert_eq!(
        poll(&mut turn, k.ticket()),
        Ok(Step::Event(Update::Retired))
    );
    assert!(turn.release(ONE, 85).unwrap().unwrap().worker() == Some(k));
}

#[test]
fn an_unrelated_frame_delays_the_offer_without_revoking_the_bearer() {
    for split in [1, 2, 3, 4, 9] {
        let mut s = Owner::new(nz(1));
        let (k, mut peer) = live(&mut s);
        let mut turn = s.turn(13, observed(4, &[k])).unwrap();
        quiet(&mut turn, k.ticket());
        let bytes = Message::new(("other-ike", "other-child"), "ike-rekey").bytes();
        peer.write_all(&bytes[..split]).unwrap();
        assert!(call(&mut turn, ONE, k, 4) == Choice::Hold);
        peer.write_all(&bytes[split..]).unwrap();
        assert_eq!(
            poll(&mut turn, k.ticket()),
            Ok(Step::Event(Update::Unrelated))
        );
        assert!(call(&mut turn, ONE, k, 4) == Choice::Hold);
        quiet(&mut turn, k.ticket());
        assert!(matches!(call(&mut turn, ONE, k, 4), Choice::Wifi { .. }));
        assert!(turn.release(ONE, 85).unwrap().is_none());
    }
}

#[test]
fn emergency_and_unknown_decisions_never_touch_the_stream() {
    let mut s = Owner::new(nz(1));
    let (k, peer) = live(&mut s);
    let mut turn = s.turn(13, observed(4, &[k])).unwrap();
    quiet(&mut turn, k.ticket());
    drop(peer);
    assert!(turn.choice(ONE, Destination::Emergency, None) == Choice::CellularOnly);
    assert!(turn.choice(ONE, Destination::Unknown, None) == Choice::Hold);
    assert_eq!(turn.interest(k.ticket()), Ok(Interest::Read));
    assert!(call(&mut turn, ONE, k, 4) == Choice::Hold);
    assert_eq!(turn.interest(k.ticket()), Ok(Interest::Closed));
    assert!(turn.release(ONE, 85).unwrap().unwrap().worker() == Some(k));
}

#[test]
fn a_generic_process_grant_without_current_wifi_voice_is_insufficient() {
    for slot in Slot::ALL {
        let i = slot as usize;
        for variant in 0..14 {
            let mut s = Owner::new(nz(1));
            let (k, _peer) = attached(&mut s, slot);
            let mut c = observed(3, &[k]);
            let p = c.status[i].publication.as_mut().unwrap();
            match variant {
                0 => c.status[i].publication = None,
                1 => p.sequence = nz(2),
                2 => p.until_ns = 11,
                3 => p.access = Access::Cellular,
                4 => p.access = Access::CrossSim,
                5 => p.access = Access::Switching,
                6 => p.access = Access::Unknown,
                7 => p.access = Access::Wifi(uplink(21, 5)),
                8 => p.access = Access::Wifi(uplink(9, 24)),
                9 => p.epdg_connected = None,
                10 => p.epdg_connected = Some(false),
                11 => p.services.mmtel = None,
                12 => p.services.mmtel = Some(false),
                _ => {
                    p.services = Services {
                        mmtel: Some(false),
                        smsip: Some(true),
                    }
                }
            }
            let mut turn = s.turn(11, c).unwrap();
            quiet(&mut turn, k.ticket());
            assert_eq!(turn.registered(grant(k, 3)), Err(Error::InProgress));
            assert!(call(&mut turn, slot, k, 3) == Choice::Hold);
            assert!(turn.release(slot, 90).unwrap().is_none());
            let mut turn = s.turn(12, observed(4, &[k])).unwrap();
            quiet(&mut turn, k.ticket());
            assert!(call(&mut turn, slot, k, 4) == Choice::Hold);
            turn.registered(grant(k, 4)).unwrap();
            assert!(matches!(call(&mut turn, slot, k, 4), Choice::Wifi { .. }));
        }
    }
}

#[test]
fn voice_withdrawal_preserves_the_worker_but_requires_a_fresh_grant() {
    for calls in [Calls::Idle, Calls::Busy, Calls::Unknown] {
        for transport in [
            Access::Switching,
            Access::Cellular,
            Access::CrossSim,
            Access::Unknown,
            Access::Wifi(uplink(9, 5)),
        ] {
            let mut s = Owner::new(nz(1));
            let (k, _peer) = live(&mut s);
            let mut c = observed(4, &[k]);
            c.sample.calls = calls;
            let p = c.status[0].publication.as_mut().unwrap();
            p.access = transport;
            if matches!(transport, Access::Wifi(_)) {
                p.services = Services {
                    mmtel: Some(false),
                    smsip: Some(true),
                };
            }
            let mut turn = s.turn(13, c).unwrap();
            quiet(&mut turn, k.ticket());
            assert!(call(&mut turn, ONE, k, 4) == Choice::Hold);
            assert!(turn.release(ONE, 92).unwrap().is_none());
            assert!(turn.choice(ONE, Destination::Emergency, None) == Choice::CellularOnly);
            let mut turn = s.turn(14, observed(5, &[k])).unwrap();
            quiet(&mut turn, k.ticket());
            assert!(call(&mut turn, ONE, k, 5) == Choice::Hold);
            assert_eq!(turn.registered(grant(k, 3)), Err(Error::Stale));
            turn.registered(grant(k, 5)).unwrap();
            assert!(matches!(call(&mut turn, ONE, k, 5), Choice::Wifi { .. }));
        }
    }
}

#[test]
fn the_effective_voice_window_bounds_the_offer_independently_of_sms() {
    for smsip in [None, Some(false), Some(true)] {
        let mut s = Owner::new(nz(1));
        let (k, _peer) = live(&mut s);
        let mut c = observed(4, &[k]);
        let p = c.status[0].publication.as_mut().unwrap();
        p.until_ns = 14;
        p.services.smsip = smsip;
        let mut turn = s.turn(13, c).unwrap();
        quiet(&mut turn, k.ticket());
        assert!(matches!(
            call(&mut turn, ONE, k, 4),
            Choice::Wifi { until_ns: 14, .. }
        ));
        let mut c = observed(5, &[k]);
        c.status[0].publication.as_mut().unwrap().until_ns = 14;
        let mut turn = s.turn(14, c).unwrap();
        quiet(&mut turn, k.ticket());
        assert!(call(&mut turn, ONE, k, 5) == Choice::Hold);
        assert!(turn.release(ONE, 90).unwrap().is_none());
    }
}

#[test]
fn equal_process_epochs_cannot_move_a_publication_to_another_sim() {
    let mut s = Owner::new(nz(1));
    let mut turn = s.turn(10, empty(1)).unwrap();
    let (a, _ap) = start(&mut turn, ONE);
    let (b, _bp) = start(&mut turn, TWO);
    let mut c = empty(2);
    c.status = [present(a, Worker::VACANT), present(b, Worker::VACANT)];
    let mut turn = s.turn(10, c).unwrap();
    quiet(&mut turn, a);
    quiet(&mut turn, b);
    let (ka, _) = turn
        .admit(a, provider(a), witness(a), scope(a), 65)
        .unwrap();
    let (kb, _) = turn
        .admit(b, provider(b), witness(b), scope(b), 65)
        .unwrap();
    let mut c = observed(3, &[ka, kb]);
    c.status[1].publication = c.status[0].publication;
    let mut turn = s.turn(11, c).unwrap();
    quiet(&mut turn, a);
    quiet(&mut turn, b);
    turn.registered(grant(ka, 3)).unwrap();
    assert_eq!(turn.registered(grant(kb, 3)), Err(Error::InProgress));
    assert!(matches!(call(&mut turn, ONE, ka, 3), Choice::Wifi { .. }));
    assert!(call(&mut turn, TWO, kb, 3) == Choice::Hold);
    let mut c = observed(4, &[ka, kb]);
    c.status[0].publication = c.status[1].publication;
    let mut turn = s.turn(12, c).unwrap();
    quiet(&mut turn, a);
    quiet(&mut turn, b);
    assert!(call(&mut turn, ONE, ka, 4) == Choice::Hold);
    turn.registered(grant(kb, 4)).unwrap();
    assert!(matches!(call(&mut turn, TWO, kb, 4), Choice::Wifi { .. }));
}
