//! Public, read-only inputs. No application, transport or profile lookup.
#[allow(dead_code)]
mod common;

use a22x_profile_service::*;
use common::{clock, snapshot, OWNER, SEC};

const T: u64 = 685 * SEC;
const LATE: u64 = 1527 * SEC;

fn current(row: &[u8]) -> Snapshot {
    let mut s = snapshot();
    s.current = Observation::parse(row).unwrap();
    s.evidence.crosscheck = Some(s.current);
    s.evidence.observed_generation = Some(1000);
    s.evidence.line_generation = Some(1000);
    s.evidence.quiet_since_monotonic_ns = None;
    s
}

fn ready() -> Snapshot {
    let mut s = current(b"version=2 run_ns=1000000000 channel=195 boundary=3 card_event=5 cs_event=0 ps_event=0 epoch=3 events=5 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1\n");
    s.evidence.registration_count = Some(0);
    s
}

fn packet() -> Snapshot {
    current(b"version=2 run_ns=1000000000 channel=195 boundary=3 card_event=5 cs_event=0 ps_event=6 epoch=3 events=6 status=READY cs=-1 ps=2 cs_act=-1 ps_act=33\n")
}

fn observe(service: &mut Service, owner: Binding, at: u64, s: Snapshot) {
    let update = service.observe(owner, clock(at), s).unwrap();
    assert!(update.ticket.is_none() && update.cancel.is_none());
    assert!(service.pending().is_none() && service.home().is_none());
}

#[test]
fn late_start_does_not_turn_missing_domain_events_into_a_profile() {
    let mut s = ready();
    let key = s.current.key();
    let mut service = Service::new(true);
    let _ = service.bind(OWNER).unwrap();
    for at in [T, LATE] {
        observe(&mut service, OWNER, at, s);
        assert_eq!(service.gate(), Gate::Registration);
        assert_eq!(service.registration(), Registration::Wait);
        assert_eq!(
            service.why(OWNER, key, clock(at), s, false),
            Diagnosis::Reason(Gate::Reg1)
        );
        assert_eq!(service.diagnosis(), Some(Diagnosis::Reason(Gate::Reg1)));
    }
    // A counter alone supplies neither domain. A diagnostic does not
    // replace the last real gate, start CS grace or assign a profile.
    s.evidence.registration_count = Some(1);
    assert_eq!(
        service.why(OWNER, key, clock(LATE), s, false),
        Diagnosis::Registration {
            packet: None,
            circuit: None
        }
    );
    assert_eq!(service.diagnosis(), Some(Diagnosis::Reason(Gate::Reg1)));
    assert!(service.registration_for(OWNER, s).is_none());
    assert!(service.pending().is_none() && service.home().is_none());
}

#[test]
fn both_domain_events_must_have_reached_the_same_owner_before_why() {
    let mut service = Service::new(false);
    let _ = service.bind(OWNER).unwrap();
    let first = ready();
    let key = first.current.key();
    observe(&mut service, OWNER, T, first);
    let ps = packet();
    let cs = current(b"version=2 run_ns=1000000000 channel=195 boundary=3 card_event=5 cs_event=7 ps_event=6 epoch=3 events=7 status=READY cs=2 ps=2 cs_act=3 ps_act=33\n");
    let later_ps = current(b"version=2 run_ns=1000000000 channel=195 boundary=3 card_event=5 cs_event=7 ps_event=8 epoch=3 events=8 status=READY cs=2 ps=2 cs_act=3 ps_act=33\n");
    for (n, (mut previous, next)) in [(first, ps), (ps, cs), (cs, later_ps)]
        .into_iter()
        .enumerate()
    {
        let at = LATE + n as u64;
        let why = |service: &Service, s, legacy| service.why(OWNER, key, clock(at), s, legacy);
        let before = service.diagnosis();
        for legacy in [false, true] {
            assert_eq!(
                why(&service, next, legacy),
                Diagnosis::Reason(Gate::Witness)
            );
        }
        let mut busy = next;
        busy.evidence.idle = false;
        assert_eq!(why(&service, busy, false), Diagnosis::Reason(Gate::Idle));
        let mut other = next;
        other.evidence.line_generation = Some(1001);
        assert_eq!(
            why(&service, other, false),
            Diagnosis::Reason(Gate::Generation)
        );
        assert_eq!(service.diagnosis(), before);
        assert_eq!(service.registration_for(OWNER, next), None);
        observe(&mut service, OWNER, at, next);
        // Check an older report against the same current port counters.
        previous.evidence.registration_count = next.evidence.registration_count;
        assert_eq!(
            why(&service, previous, false),
            Diagnosis::Reason(Gate::Witness)
        );
        assert_eq!(why(&service, next, false), Diagnosis::Reason(Gate::Open));
        assert_eq!(why(&service, next, true), Diagnosis::Reason(Gate::Legacy));
        assert_eq!(
            service.registration_for(OWNER, next),
            Some(Registration::Packet)
        );
    }
}

#[test]
fn a_late_generation_must_be_observed_even_when_the_report_is_identical() {
    let s = packet();
    let mut unbound = s;
    unbound.evidence.line_generation = None;
    unbound.evidence.observed_generation = None;
    for previously_live in [false, true] {
        let mut service = Service::new(true);
        let _ = service.bind(OWNER).unwrap();
        if previously_live {
            observe(&mut service, OWNER, T, s);
        }
        observe(&mut service, OWNER, T + 1, unbound);
        let why = |service: &Service, sample| {
            service.why(OWNER, s.current.key(), clock(LATE), sample, false)
        };
        assert_eq!(why(&service, unbound), Diagnosis::Reason(Gate::Generation));
        assert_eq!(why(&service, s), Diagnosis::Reason(Gate::Witness));
        assert_eq!(service.registration_for(OWNER, s), None);
        observe(&mut service, OWNER, LATE, s);
        assert_eq!(why(&service, s), Diagnosis::Reason(Gate::Open));
    }
}

#[test]
fn interrupted_failed_or_replaced_owner_cannot_reuse_a_report() {
    let mut service = Service::new(true);
    let _ = service.bind(OWNER).unwrap();
    let s = packet();
    let key = s.current.key();
    let why = |service: &Service, binding| service.why(binding, key, clock(LATE), s, false);
    observe(&mut service, OWNER, T, s);
    let replaced = Binding {
        generation: 2,
        ..OWNER
    };
    for peer in [
        Binding {
            slot: Slot::One,
            ..OWNER
        },
        replaced,
    ] {
        assert_eq!(why(&service, peer), Diagnosis::Reason(Gate::Line));
    }
    service.interrupt_registration(OWNER).unwrap();
    assert_eq!(why(&service, OWNER), Diagnosis::Reason(Gate::Witness));
    observe(&mut service, OWNER, T + 1, s);
    assert_eq!(why(&service, OWNER), Diagnosis::Reason(Gate::Open));
    assert!(matches!(
        service.observe(OWNER, clock(T + 2), ready()),
        Err(Error::Stale)
    ));
    assert_eq!(why(&service, OWNER), Diagnosis::Reason(Gate::Witness));
    assert!(service.registration_for(OWNER, s).is_none());
    let _ = service.bind(replaced).unwrap();
    assert_eq!(why(&service, replaced), Diagnosis::Reason(Gate::Card));
    observe(&mut service, replaced, LATE, s);
    assert_eq!(why(&service, OWNER), Diagnosis::Reason(Gate::Line));
    assert_eq!(why(&service, replaced), Diagnosis::Reason(Gate::Open));
}
