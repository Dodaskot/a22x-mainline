//! Synthetic HOME observations only. No bus, device or live journal.
use super::*;
use crate::profiles::{primary_home::Begin, secondary_crosscheck};

const ROW: &[u8] = b"version=2 run_ns=1000000 channel=195 boundary=2 card_event=3 cs_event=0 ps_event=4 epoch=1 events=4 status=READY cs=-1 ps=2 cs_act=-1 ps_act=33\n";

fn transient() -> Snapshot {
    Snapshot {
        current: profile::Observation::parse(ROW).unwrap(),
        evidence: profile::Evidence {
            current_line: true,
            same_bus_owned: true,
            no_flight: true,
            idle: true,
            objects: true,
            query_idle: true,
            port_ready: true,
            mms_idle: true,
            lost: Some(0),
            observed_generation: Some(1),
            line_generation: Some(1),
            crosscheck: secondary_crosscheck(Err(Error::InProgress), true).unwrap(),
            ..Default::default()
        },
    }
}

#[test]
fn would_block_before_handoff_consumes_the_paired_begin_without_a_write() {
    let mut p = Primary::default();
    p.bind(OWNER, RUN, 3).unwrap();
    let peer = profile::Service::new(true);
    let mut data = Synthetic {
        primary_event: 5,
        ..Default::default()
    };
    let mut raw = [0; 1600];
    let n = home::Source::read(&mut data, home::Node::Dual, &mut raw).unwrap();
    let proof = sim::PrimaryPair::from_dual(3, RUN, now(NOW).monotonic_ns, &raw[..n]).unwrap();
    let frame = || Sample {
        proof: Some(proof),
        ..sample(&peer)
    };

    let inspect = p.plan(frame(), now(data.t)).unwrap().unwrap();
    p.finish(inspect, now(data.t), frame(), &mut data, no_write)
        .unwrap();
    data.t += STEP;
    let ticket = p.plan(frame(), now(data.t)).unwrap().unwrap();
    assert!(ticket.begin());
    let mut checked = 0;
    let mut admission = Err(Error::Protocol);
    let result = p.finish(ticket, now(data.t), frame(), &mut data, |effect| {
        assert!(matches!(effect, Effect::HomeBegin(_)));
        admission = Begin::verified(transient(), true, |decision| {
            assert_eq!(decision, Begin::RefusedBeforeWrite);
            checked += 1;
            Ok(())
        });
        Begin::handoff(&admission, || {
            panic!("a missing cross-check cannot issue HOME")
        })
    });
    assert_eq!(checked, 1);
    assert_eq!(result, Ok(()));
    assert!(p.held && !p.reading() && !p.uncertain());
    assert!(!p.home_fenced(ticket, &admission, false, &result, Outcome::Rejected));
    assert!(p.home_fenced(inspect, &admission, false, &result, Outcome::Rejected));
    assert!(p.home_fenced(ticket, &admission, true, &result, Outcome::Rejected));
    assert!(p.home_fenced(
        ticket,
        &admission,
        false,
        &Err(Error::Protocol),
        Outcome::Rejected
    ));
    for outcome in [Outcome::Confirmed, Outcome::Unknown] {
        assert!(p.home_fenced(ticket, &admission, false, &result, outcome));
    }
    let mut foreign = ticket;
    foreign.key.owner.generation += 1;
    assert!(p.home_fenced(foreign, &admission, false, &result, Outcome::Rejected));
    assert_eq!(
        p.finish(ticket, now(data.t), frame(), &mut data, no_write),
        Err(Error::Stale)
    );
    for _ in 0..8 {
        data.t += STEP;
        if let Some(t) = p.plan(frame(), now(data.t)).unwrap() {
            assert!(!t.mutating());
            p.finish(t, now(data.t), frame(), &mut data, no_write)
                .unwrap();
        }
        assert!(p.confirmed_home(OWNER).is_none());
    }
}

#[test]
fn missing_crosscheck_does_not_mask_any_other_failed_guard() {
    assert!(matches!(
        secondary_crosscheck(Err(Error::InProgress), false),
        Err(Error::InProgress)
    ));
    assert!(matches!(
        secondary_crosscheck(Ok(b"invalid".to_vec()), true),
        Err(Error::Protocol)
    ));
    for error in [
        Error::Stale,
        Error::Aborted,
        Error::Protocol,
        Error::NotFound,
    ] {
        assert!(matches!(secondary_crosscheck(Err(error), true), Err(e) if e == error));
    }
    for case in 0..14 {
        let mut s = transient();
        let e = &mut s.evidence;
        match case {
            0 => e.port_ready = false,
            1 => e.current_line = false,
            2 => e.objects = false,
            3 => e.no_flight = false,
            4 => e.lost = Some(1),
            5 => e.lost = None,
            6 => e.query_idle = false,
            7 => e.mms_idle = false,
            8 => e.same_bus_owned = false,
            9 => e.idle = false,
            10 => e.observed_generation = None,
            11 => e.line_generation = Some(2),
            12 => e.crosscheck = Some(profile::Observation::parse(b"version=2 run_ns=8000000 channel=195 boundary=1 card_event=2 cs_event=0 ps_event=0 epoch=1 events=2 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1\n").unwrap()),
            _ => {}
        }
        let admission = Begin::verified(s, case != 13, |_| panic!("bad observation"));
        assert!(admission.is_err(), "case {case}");
        assert!(Begin::handoff(&admission, || panic!("unexpected write")) == Outcome::Rejected);
    }
}

#[test]
fn failed_final_confirmation_retains_the_fence_and_known_delivery_is_unchanged() {
    for error in [
        Error::InProgress,
        Error::Aborted,
        Error::Stale,
        Error::Protocol,
    ] {
        let (mut p, peer, mut data) = inspect();
        let ticket = p.plan(sample(&peer), now(data.t)).unwrap().unwrap();
        let admission = Begin::verified(transient(), true, |_| Err(error));
        assert_eq!(admission, Err(error));
        let result = p.finish(ticket, now(data.t), sample(&peer), &mut data, |_| {
            Begin::handoff(&admission, || panic!("failed confirmation"))
        });
        // The handoff was never entered. On one radio for two cards that is
        // an ordinary moment, only a broken confirmation keeps the fence.
        let transient = matches!(error, Error::InProgress | Error::Stale);
        assert_eq!(
            p.home_fenced(ticket, &admission, false, &result, Outcome::Rejected),
            !transient
        );
        assert!(p.home_fenced(ticket, &admission, true, &result, Outcome::Rejected));
        assert!(p.home_fenced(ticket, &admission, false, &result, Outcome::Unknown));
    }
    for issued in [Outcome::Unknown, Outcome::Confirmed] {
        let (mut p, peer, mut data) = inspect();
        let ticket = p.plan(sample(&peer), now(data.t)).unwrap().unwrap();
        let mut s = transient();
        s.evidence.crosscheck = secondary_crosscheck(Ok(ROW.to_vec()), true).unwrap();
        let admission = Begin::verified(s, true, |_| Ok(()));
        assert_eq!(admission, Ok(Begin::Ready));
        let mut writes = 0;
        let result = p.finish(ticket, now(data.t), sample(&peer), &mut data, |_| {
            Begin::handoff(&admission, || {
                writes += 1;
                issued
            })
        });
        assert_eq!(writes, 1);
        assert_eq!(
            p.home_fenced(ticket, &admission, false, &result, issued),
            issued == Outcome::Unknown
        );
        assert_eq!(p.uncertain(), issued == Outcome::Unknown);
        assert_eq!(p.reading(), issued == Outcome::Confirmed);
        assert!(p
            .finish(ticket, now(data.t), sample(&peer), &mut data, no_write)
            .is_err());
    }
}
