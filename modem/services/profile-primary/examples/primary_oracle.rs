#[path = "../tests/common/mod.rs"]
mod common;
use a22x_profile_primary::{
    secondary::{Initial, Observation},
    *,
};
use common::*;
use std::fmt::Write;
use std::io::{self, BufRead};

fn run(
    svc: &mut Service,
    s: Snapshot,
    c: Clocks,
    input: Inputs<'_>,
    ctl: &str,
    ok: bool,
) -> String {
    let Some(t) = build(svc, s, c, input, ctl) else {
        return String::new();
    };
    let permit = svc.authorize(t, c, s, recheck(input, ctl)).unwrap();
    let mut line = String::new();
    let status = if ok {
        Outcome::Confirmed
    } else {
        Outcome::Rejected
    };
    let completion = match permit {
        Permit::Set { apn, reopen } => {
            let (kind, name, auth) = apn.fields();
            assert!(auth.is_none());
            write!(
                line,
                "{kind} {name} - -{}",
                if reopen { " reopen" } else { "" }
            )
            .unwrap();
            Completion::Set(status)
        }
        Permit::Submit(body) => {
            for byte in body {
                write!(line, "{byte:02x}").unwrap()
            }
            Completion::Submitted(status)
        }
    };
    let _ = svc.complete(t, c, completion, s).unwrap();
    line
}

fn primary(f: &[&str], case: usize) -> usize {
    let mut svc = start();
    let input = Inputs {
        data: match f[1] {
            "0" => POLICY.data,
            "1" => File::Bytes(br#"{"data_profiles_v1":{"00101":["ipv6","Test.invalid"]}}"#),
            "2" => File::Bytes(br#"{"data_profiles_v1":{"00101":null}}"#),
            "3" => File::Bytes(b"{}"),
            "4" => File::Bytes(br#"{"data_profiles_v1":{"00101":["ip","Test.invalid"]}}"#),
            _ => panic!(),
        },
        ..POLICY
    };
    let mut s = active();
    s.session = f[2] == "1";
    s.legacy = Legacy::parse(f[8].as_bytes()).ok();
    let i = &mut s.idle;
    match f[7] {
        "0" => {}
        "1" => i.owns_bus_name = false,
        "2" => i.radio_on = false,
        "3" => i.data_enabled = false,
        "4" => i.no_call = false,
        "5" => i.ims_voice_free = false,
        "6" => i.ims_unregistered = false,
        "7" => i.ims_not_stopping = false,
        "8" => i.voice_idle = false,
        "9" => i.outbox_empty = false,
        "10" => i.mms_idle = false,
        "11" => i.no_ussd = false,
        "12" => i.no_ussi = false,
        "13" => i.ussd_state = 2,
        "14" => i.allowed_modes = 0,
        _ => panic!(),
    }
    let ok = f[3] == "1";
    let first = run(&mut svc, s, now(2 * SEC), input, f[4], ok);
    assert!(
        first == f[10] && svc.initial_pending() == (f[11] == "1"),
        "primary first {case}"
    );
    s.session = f[9] == "1";
    let last = run(&mut svc, s, now(f[6].parse().unwrap()), input, f[5], ok);
    assert!(
        last == f[12] && svc.initial_pending() == (f[13] == "1"),
        "primary second {case}"
    );
    usize::from(last.len() == 640)
}

fn initial(f: &[&str], last: [Observation; 2]) {
    let mask: u16 = f[1].parse().unwrap();
    let yes = |n| mask & (1u16 << n) != 0u16;
    let initial = Initial {
        op: if yes(0) { 2 } else { 1 },
        enabled: Some(if yes(1) { 2 } else { 0 }),
        unfenced: !yes(2),
        domains_current: !yes(3),
        cs: Some((1, if yes(4) { 0 } else { 255 })),
        ps: Some((1, if yes(5) { 0 } else { 255 })),
        open: !yes(7),
        query_idle: !yes(8),
        mode: Some(if yes(9) { 2 } else { 0 }),
    };
    let found = initial
        .dormant(last[usize::from(yes(6))], now(SEC))
        .is_some();
    assert_eq!(found, f[2] == "1");
}
fn advance(f: &[&str], current: Observation) {
    use a22x_profile_primary::secondary::{AutomaticSecond, Line, Snapshot};
    let t = f[1].parse().unwrap();
    let delta: u64 = f[2].parse().unwrap();
    let mask: u8 = f[3].parse().unwrap();
    let mut s = Snapshot {
        current,
        evidence: a22x_profile_service::Evidence {
            current_line: true,
            no_flight: true,
            same_bus_owned: true,
            awake: true,
            objects: true,
            idle: mask & 1 == 0,
            port_ready: mask & 2 == 0,
            observed_generation: Some(1),
            crosscheck: Some(current),
            ..Default::default()
        },
    };
    let mut owner = AutomaticSecond::default();
    let _ = owner.advance(now(SEC), s, None);
    s.evidence.no_flight = mask & 8 == 0;
    s.evidence.awake = mask & 16 == 0;
    let c = Clocks {
        monotonic_ns: t,
        boottime_ns: t + delta,
    };
    let plan = owner.advance(c, s, None);
    assert_eq!(format!("{:?}", plan.poll), f[4]);
    let mut flags = [
        plan.create.is_some(),
        plan.detach,
        plan.interrupt_registration,
        false,
        false,
    ];
    if let Some(selection) = plan.create {
        let dormant = if mask & 4 == 0 {
            None
        } else {
            Initial {
                op: 1,
                enabled: Some(0),
                unfenced: true,
                domains_current: true,
                cs: Some((1, 255)),
                ps: Some((1, 255)),
                mode: Some(0),
                open: true,
                query_idle: true,
            }
            .dormant(current, now(SEC))
        };
        let line = Line {
            selection,
            last: Some(current),
            closed: false,
            spent: false,
            contact: false,
            dormant,
        };
        let after = owner.finish(c, s, line);
        flags[3] = after.track.is_some();
        flags[4] = after.clear_dormant;
    }
    for (flag, value) in flags.iter().zip(&f[5..]) {
        assert_eq!(*flag, *value == "1")
    }
}

fn main() {
    let last=[
        Observation::parse(b"version=2 run_ns=1000000000 channel=195 boundary=1 card_event=1 cs_event=0 ps_event=0 epoch=1 events=1 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1\n").unwrap(),
        Observation::parse(b"version=2 run_ns=1000000000 channel=195 boundary=1 card_event=1 cs_event=2 ps_event=0 epoch=1 events=2 status=READY cs=1 ps=-1 cs_act=255 ps_act=-1\n").unwrap()
    ];
    let (mut p, mut i, mut bodies, mut a) = (0, 0, 0, 0);
    for line in io::stdin().lock().lines() {
        let line = line.unwrap();
        let f: Vec<_> = line.split('\t').collect();
        match f[0] {
            "P" => {
                p += 1;
                bodies += primary(&f, p)
            }
            "A" => {
                a += 1;
                advance(&f, last[0])
            }
            "I" => {
                i += 1;
                initial(&f, last)
            }
            _ => panic!(),
        }
    }
    assert_eq!((p, i, a), (585, 1024, 384));
    assert!(bodies > 0);
    println!("PASS primary_sequences={p} exact_bodies={bodies} automatic_initial={i} automatic_advance={a}");
}
