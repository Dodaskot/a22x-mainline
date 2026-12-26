// SPDX-License-Identifier: GPL-2.0-or-later
//! Bytes of the stock RIL, with synthetic numbers.
use a22x_line_services::{
    notice::{self, Kind},
    wire::{answer, Fault, Request, FORWARD_SET},
    Change, Reason, Service, State,
};

fn wish(service: Service, on: bool, number: &str, seconds: u8) -> Change {
    Change {
        service,
        on,
        number: number.into(),
        seconds,
        cost_accepted: true,
        seen: 1,
    }
}

fn row(class: u8, status: u8, seconds: u8, kind: u8, number: &str) -> Vec<u8> {
    let mut out = vec![class, status, seconds, number.len() as u8, kind];
    out.extend(number.bytes());
    out.resize(87, 0);
    out
}

fn reply(reason: u8, rows: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![reason, rows.len() as u8];
    rows.iter().for_each(|r| out.extend(r));
    out
}

#[test]
fn a_reading_asks_only_for_the_voice_class() {
    for (service, sub, body) in [
        (Service::Waiting, 1, &[0x11][..]),
        (Service::Forward(Reason::Always), 5, &[1, 0x11]),
        (Service::Forward(Reason::Busy), 5, &[2, 0x11]),
        (Service::Forward(Reason::NoReply), 5, &[3, 0x11]),
        (Service::Forward(Reason::Unreachable), 5, &[4, 0x11]),
        (Service::HideNumber, 2, &[2]),
        (Service::CallerId, 2, &[1]),
    ] {
        let request = Request::read(service);
        assert_eq!(
            (request.sub, request.set, request.body()),
            (sub, false, body)
        );
        assert_eq!(Service::from_name(service.name()), Some(service));
    }
    assert_eq!(Service::from_name("forward"), None);
}

#[test]
fn a_change_has_the_exact_stock_layout() {
    let on = Request::change(&wish(Service::Waiting, true, "", 0)).unwrap();
    assert_eq!((on.sub, on.set, on.body()), (1, true, &[0x11, 3][..]));
    let off = Request::change(&wish(Service::Waiting, false, "", 0)).unwrap();
    assert_eq!(off.body(), [0x11, 4]);

    let target = "+000123456";
    let set = Request::change(&wish(Service::Forward(Reason::NoReply), true, target, 20)).unwrap();
    assert_eq!((set.sub, set.set, set.body().len()), (5, true, FORWARD_SET));
    assert_eq!(set.body()[..6], [1, 3, 0x11, 20, 10, 0x91]);
    assert_eq!(&set.body()[6..16], target.as_bytes());
    assert!(set.body()[16..].iter().all(|&b| b == 0));
    let national = Request::change(&wish(Service::Forward(Reason::Busy), true, "000123", 0));
    assert_eq!(national.unwrap().body()[..6], [1, 2, 0x11, 0, 6, 0x81]);
    let gone = Request::change(&wish(Service::Forward(Reason::Always), false, "", 0)).unwrap();
    assert_eq!(gone.body()[..3], [4, 1, 0x11]);
    assert!(gone.body()[3..].iter().all(|&b| b == 0));
}

#[test]
fn an_impossible_wish_has_no_bytes() {
    let forward = Service::Forward(Reason::Always);
    for bad in [
        wish(forward, true, "", 0),
        wish(forward, true, "+", 0),
        wish(forward, true, "00 0123", 0),
        wish(forward, true, "*21#", 0),
        wish(forward, true, "000000000000000000000", 0),
        wish(forward, true, "000123", 20),
        wish(forward, false, "000123", 0),
        wish(Service::Forward(Reason::NoReply), true, "000123", 0),
        wish(Service::Forward(Reason::NoReply), true, "000123", 7),
        wish(Service::Forward(Reason::NoReply), true, "000123", 35),
        wish(Service::Waiting, true, "000123", 0),
        wish(Service::HideNumber, true, "", 0),
        wish(Service::CallerId, true, "", 0),
    ] {
        assert!(Request::change(&bad).is_none());
    }
}

#[test]
fn waiting_is_on_off_or_absent_only_for_voice() {
    let read = |data: &[u8]| answer(Service::Waiting, data).map(|r| r.state);
    assert_eq!(read(&[1, 0x11, 2]), Ok(State::On));
    assert_eq!(read(&[1, 0x11, 4]), Ok(State::Off));
    assert_eq!(read(&[1, 0x10, 2]), Ok(State::On));
    // Data and video are active, voice is not mentioned.
    assert_eq!(read(&[2, 0x12, 2, 0x25, 2]), Ok(State::Absent));
    assert_eq!(read(&[2, 0x12, 2, 0x11, 1]), Ok(State::Off));
    assert_eq!(read(&[0]), Ok(State::Absent));
    // Contradiction or truncation is no state at all.
    assert_eq!(read(&[2, 0x11, 2, 0x10, 1]), Err(Fault::Unclear));
    assert_eq!(read(&[2, 0x11, 2]), Err(Fault::Unclear));
    assert_eq!(read(&[]), Err(Fault::Unclear));
}

#[test]
fn a_forwarding_answer_keeps_its_reason_class_target_and_time() {
    let read = |reason, data: &[u8]| answer(Service::Forward(reason), data);
    let on = reply(3, &[row(0x11, 2, 20, 0x11, "000123")]);
    let rule = read(Reason::NoReply, &on).unwrap();
    assert_eq!(rule.state, State::On);
    assert_eq!(rule.number.as_deref(), Some("+000123"));
    assert_eq!(rule.seconds, Some(20));
    assert!(!format!("{rule:?}").contains("000123"));
    // The same bytes never answer for another reason.
    assert_eq!(read(Reason::Always, &on), Err(Fault::Other));

    let off = read(Reason::Always, &reply(1, &[row(0x11, 1, 0, 0, "")])).unwrap();
    assert_eq!(
        (off.state, off.number, off.seconds),
        (State::Off, None, None)
    );
    // Active for video only: nothing is known to be active for voice.
    let video = read(Reason::Always, &reply(1, &[row(0x25, 2, 0, 0x81, "000")])).unwrap();
    assert_eq!((video.state, video.number), (State::Absent, None));
    assert_eq!(read(Reason::Always, &[1, 0]).unwrap().state, State::Absent);
    // A lost time field is not zero seconds.
    let untimed = read(Reason::NoReply, &reply(3, &[row(0x11, 2, 0, 0x81, "000")])).unwrap();
    assert_eq!(
        (untimed.seconds, untimed.number.as_deref()),
        (None, Some("000"))
    );
    // An unreadable target leaves the state and shows no number.
    let odd = read(Reason::Busy, &reply(2, &[row(0x11, 2, 0, 0x81, "00\n1")])).unwrap();
    assert_eq!((odd.state, odd.number), (State::On, None));

    let mut short = on.clone();
    short.pop();
    assert_eq!(read(Reason::NoReply, &short), Err(Fault::Unclear));
    let both = reply(1, &[row(0x11, 2, 0, 0x81, "000"), row(0x10, 1, 0, 0, "")]);
    assert_eq!(read(Reason::Always, &both), Err(Fault::Unclear));
    assert_eq!(read(Reason::Always, &[1, 14]), Err(Fault::Unclear));
    // The ring keeps 600 bytes of an answer: a cut list is not a short list.
    let mut many = reply(1, &vec![row(0x12, 1, 0, 0, ""); 7]);
    many.truncate(600);
    assert_eq!(read(Reason::Always, &many), Err(Fault::Unclear));
}

#[test]
fn caller_id_answers_do_not_mix_and_unknown_is_not_hidden() {
    let hide = |data: &[u8]| answer(Service::HideNumber, data).map(|r| r.state);
    let clip = |data: &[u8]| answer(Service::CallerId, data).map(|r| r.state);
    assert_eq!(hide(&[2, 1]), Ok(State::Absent));
    for hidden in [2, 3, 5] {
        assert_eq!(hide(&[2, hidden]), Ok(State::On));
    }
    assert_eq!(hide(&[2, 6]), Ok(State::Off));
    for unknown in [0, 4, 7, 255] {
        assert_eq!(hide(&[2, unknown]), Err(Fault::Unclear));
    }
    assert_eq!(hide(&[1, 2]), Err(Fault::Other));
    assert_eq!(clip(&[2, 6]), Err(Fault::Other));
    assert_eq!(clip(&[1, 1]), Ok(State::Absent));
    assert_eq!(clip(&[1, 2]), Ok(State::On));
    assert_eq!(clip(&[1, 9]), Err(Fault::Unclear));
    assert_eq!(clip(&[1]), Err(Fault::Unclear));
}

#[test]
fn a_call_notice_names_one_event_and_never_a_service_state() {
    for (code, kind, forwarded) in [
        (0x33, Kind::Forwarded, true),
        (0x35, Kind::Deflected, true),
        (0x02, Kind::PeerWaiting, false),
        (0x04, Kind::PeerForwarded, false),
        (0x0a, Kind::OwnForwardSome, false),
        (0x61, Kind::HeldByPeer, false),
        (0x62, Kind::ResumedByPeer, false),
    ] {
        let seen = notice::parse(&[code, 0, 0, 0]).unwrap();
        assert_eq!((seen, seen.forwarded()), (kind, forwarded));
    }
    for silent in [&[][..], &[0], &[1], &[0x30], &[0xff]] {
        assert_eq!(notice::parse(silent), None);
    }
}

#[test]
fn no_input_panics() {
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..20_000 {
        let size = (next() % 200) as usize;
        let data: Vec<u8> = (0..size).map(|_| (next() % 32) as u8).collect();
        for service in Service::ALL {
            let _ = answer(service, &data);
        }
        let _ = notice::parse(&data);
    }
}
