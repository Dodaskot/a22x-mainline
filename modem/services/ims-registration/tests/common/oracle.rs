use super::*;
use a22x_ims_registration::timing::{
    Arrival, ArrivalClock, Arrived, DeliveryTimes, Event, Pending, Sample,
};

fn name(event: Option<Event>) -> &'static str {
    match event {
        Some(Event::TcpOpen) => "tcp-open",
        Some(Event::TcpOther) => "tcp-other",
        Some(Event::UdpInvite) => "udp-invite",
        Some(Event::UdpCancel) => "udp-cancel",
        Some(Event::UdpNotify) => "udp-notify",
        Some(Event::UdpSubscribeOk) => "udp-subscribe-ok",
        None => "-",
    }
}

fn reference() -> String {
    if let Some(path) = std::env::var_os("A22X_REGISTRATION_ORACLE") {
        return std::fs::read_to_string(path).unwrap();
    }
    let output = std::process::Command::new("python3")
        .args(["-I", "-B", "tests/oracle.py"])
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap()
}

fn timer(owner: Binding, interval: u64) -> Sim {
    let mut s = Sim::new(owner);
    s.grant(60);
    s.confirm();
    let output = s.start(3, Kind::Refresh);
    let initial = s.confirm_send(&output);
    if interval == 6 {
        let _ = s.handoff(initial.path, 3, 7, 5071);
    }
    s
}
fn queue() -> Vec<u64> {
    let mut pending = Pending::default();
    let mut invite = String::new();
    for (method, call, age) in [
        ("INVITE", "a", 3),
        ("INVITE", "a", 4),
        ("CANCEL", "b", 9),
        ("OPTIONS", "x", 5),
        ("CANCEL", "a", 7),
    ] {
        let text=format!("{method} sip:test@example.invalid SIP/2.0\r\nCall-ID: {call}\r\nVia: SIP/2.0/UDP test;branch=key\r\nCSeq: 1 {method}\r\n\r\n");
        if method == "INVITE" {
            invite = text.clone();
        }
        pending
            .defer_request(Arrived::new(
                text,
                Some(Arrival {
                    received_ns: 10,
                    age_ns: age,
                }),
            ))
            .unwrap();
    }
    let mut ages = vec![
        pending
            .queued_cancel(&invite)
            .unwrap()
            .timing
            .unwrap()
            .age_ns,
    ];
    while let Some(arrived) = pending.pop() {
        ages.push(arrived.timing.map_or(0, |t| t.age_ns));
    }
    ages
}

#[test]
fn original_python_methods_both_slots() {
    let rows = reference();
    let mut total = 0;
    for (owner, lane) in [(A, "a22x-volte"), (B, "a22x-volte2")] {
        let input = rows
            .split_once(&format!("lane\t{lane}\n"))
            .unwrap()
            .1
            .split("lane\t")
            .next()
            .unwrap();
        let mut clock = ArrivalClock::new(Sample::new(0, 100 * SECOND, 0).unwrap());
        let mut delivery = DeliveryTimes::default();
        let mut s = None;
        let mut origin = 0;
        let mut attempts = 0;
        let mut routes = sip::Routes::new(owner, 2);
        for row in input.lines() {
            let v: Vec<_> = row.split('\t').collect();
            let n = |i: usize| v[i].parse::<u64>().unwrap();
            let signed = |i: usize| v[i].parse::<i64>().unwrap();
            match v[0] {
                "sample" => {
                    let right = (100 + signed(1)) as u64;
                    assert_eq!(Sample::new(100, 10 * SECOND, right).is_some(), n(2) == 1);
                }
                "stamp" => {
                    let sample = Sample::new(n(1), n(1) + n(2), n(1));
                    let stamp = [signed(3).to_ne_bytes(), signed(4).to_ne_bytes()].concat();
                    let fields: Vec<&[u8]> = match v[5] {
                        "short" => vec![&stamp[..15]],
                        "none" => vec![],
                        "many" => vec![&stamp, &stamp],
                        _ => vec![&stamp],
                    };
                    let at = clock.observe(sample, &fields, v[5] == "truncated");
                    assert_eq!(at.map_or(-1, |t| t.age_ns as i64), signed(6));
                }
                "emit" => {
                    let timing = (n(2) > 0 || n(3) > 0).then(|| Arrival {
                        received_ns: n(2),
                        age_ns: n(3),
                    });
                    let emitted = delivery.emit(n(1), Event::UdpInvite, timing);
                    assert_eq!(emitted.map_or(-1, |t| i64::from(t.offset_ms)), signed(4));
                }
                "udp" => {
                    let message = [
                        "INVITE ",
                        "CANCEL ",
                        "NOTIFY ",
                        "INFO ",
                        "SIP/2.0 200 OK\r\ncseq:\t123\tSubscribe\r\n\r\n",
                        "SIP/2.0 200 OK\r\n\r\nCSeq: 33 SUBSCRIBE",
                        "SIP/2.0 403 Test\r\nCSeq: 33 SUBSCRIBE\r\n\r\n",
                    ][n(1) as usize];
                    assert_eq!(name(Event::udp(message)), v[2]);
                    let msg = Arrived::new(
                        message.into(),
                        Some(Arrival {
                            received_ns: 3,
                            age_ns: 1,
                        }),
                    );
                    assert_eq!(msg.timing.is_some(), n(3) == 1);
                }
                "tcp" => assert_eq!(
                    name(Event::tcp(
                        n(1) == 1,
                        4 * n(2) as usize,
                        n(3) as usize,
                        n(4) as u8
                    )),
                    v[5]
                ),
                "timer" => {
                    if n(2) == 0 {
                        let sim = timer(owner, n(1));
                        origin = sim.now;
                        attempts = 1;
                        s = Some(sim);
                    }
                    let sim = s.as_mut().unwrap();
                    sim.now = origin + n(2);
                    let out = sim.step(Input::Tick);
                    for event in out {
                        match event {
                            Output::Send { .. } => {
                                let sub = sim.confirm_send(&event);
                                attempts = u64::from(sub.attempt);
                            }
                            Output::Declined(_) => sim.reg.cancel(&event, sim.now).unwrap(),
                            Output::Observe {
                                value:
                                    Feedback::Complete {
                                        result: ResultOf::Unknown,
                                        ..
                                    },
                                ..
                            } => {}
                            _ => panic!("unexpected dispatch action"),
                        }
                    }
                    let done = sim.reg.ticket().is_none();
                    let wait = if done {
                        0
                    } else {
                        sim.reg
                            .read_timeout_ns(sim.now, 90 * SECOND, sim.d.deadline_ns())
                            .unwrap()
                    };
                    assert_eq!((attempts, wait, done), (n(3), n(4), n(5) == 1));
                }
                "paths" => {
                    if n(3) == 0 {
                        routes = sip::Routes::new(owner, 2);
                        if n(2) == 1 {
                            routes.outbound(owner, 0, &packet("INVITE")).unwrap();
                        }
                        routes.adopt(owner, 0, 7, n(1) * SECOND).unwrap();
                    }
                    let now = n(3) * SECOND;
                    routes.expire(owner, now).unwrap();
                    assert_eq!(1 + u64::from(routes.deadline_ns().is_some()), n(4));
                    assert_eq!(
                        routes.deadline_ns().map_or(90 * SECOND, |end| end - now),
                        n(5)
                    );
                }
                "queue" => assert_eq!(queue(), (1..v.len()).map(n).collect::<Vec<_>>()),
                _ => panic!("unknown fixture"),
            }
            total += 1;
        }
    }
    assert_eq!(total, 228);
    println!("original Python reference cases matched {total} (114 per slot)");
}

#[test]
fn pending_queue_is_bounded_and_bad_stamps_are_optional() {
    let mut clock = ArrivalClock::new(Sample::new(0, 0, 0).unwrap());
    assert!(clock.observe(None, &[], false).is_none());
    assert!(Sample::new(u64::MAX, u64::MAX, u64::MAX).is_some());
    let mut pending = Pending::default();
    assert!(!pending
        .defer_request(Arrived::new("SIP/2.0 200 OK\r\n\r\n".into(), None))
        .unwrap());
    for i in 0..sip::MAX_RECORDS {
        assert_eq!(pending.scan_budget(), (sip::MAX_RECORDS - i).min(8));
        pending
            .push(Arrived::new(format!("OPTIONS {i}"), None))
            .unwrap();
    }
    assert_eq!(pending.scan_budget(), 0);
    assert_eq!(
        pending.push(Arrived::new("overflow".into(), None)),
        Err(Error::TooMany)
    );
    for i in 0..sip::MAX_RECORDS {
        assert_eq!(pending.pop().unwrap().message, format!("OPTIONS {i}"));
    }
    assert!(!pending.has_pending());
}
