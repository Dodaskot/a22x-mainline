use a22x_ims_sms::{
    rp::{self, Kind},
    submit::{path, Act, Event, Line, Path, State, Submission},
    Error,
};

const CENTRE: [u8; 3] = [0x91, 0x21, 0xf3];

#[test]
fn rp_data_round_trip_and_strict_parsing() {
    let body = rp::submit(7, &CENTRE, &[0x01, 0x00]).unwrap();
    assert_eq!(body, [0, 7, 0, 3, 0x91, 0x21, 0xf3, 2, 1, 0]);
    let m = rp::parse(&body).unwrap();
    assert!(m.kind == Kind::Data && !m.from_network && m.reference == 7);
    assert!(m.destination == CENTRE && m.tpdu == [1, 0]);
    for end in 0..body.len() {
        assert_eq!(
            rp::parse(&body[..end]).err(),
            Some(Error::Malformed),
            "{end}"
        );
    }
    let mut extra = body.clone();
    extra.push(0);
    assert!(rp::parse(&extra).is_err());
    assert!(rp::parse(&[6, 1]).is_err(), "SMMA is not handled");
    assert_eq!(rp::submit(1, &[], &[1]).err(), Some(Error::TooLong));
    assert_eq!(
        rp::submit(1, &CENTRE, &[0; 233]).err(),
        Some(Error::TooLong)
    );
}

#[test]
fn rp_ack_error_and_device_answers() {
    let ack = rp::parse(&[3, 9, 0x41, 2, 0, 0]).unwrap();
    assert!(ack.kind == Kind::Ack && ack.from_network && ack.tpdu == [0, 0]);
    let error = rp::parse(&[5, 9, 1, 0x80 | 21]).unwrap();
    assert!(error.kind == Kind::Error && error.cause == Some(21));
    assert!(rp::parse(&[5, 9, 0]).is_err());
    assert_eq!(rp::parse(&rp::ack(9)).unwrap().kind, Kind::Ack);
    assert_eq!(rp::parse(&rp::refuse(9, 22)).unwrap().cause, Some(22));
}

#[test]
fn network_data_becomes_the_inbox_frame() {
    let mut body = vec![1, 3, 3];
    body.extend(CENTRE);
    body.extend([0, 2, 0xaa, 0xbb]);
    let m = rp::parse(&body).unwrap();
    assert_eq!(
        rp::inbox_frame(&m).unwrap(),
        [2, 0, 0, 0, 0, 6, 3, 0x91, 0x21, 0xf3, 0xaa, 0xbb]
    );
    let ours = rp::parse(&rp::submit(1, &CENTRE, &[1]).unwrap()).unwrap();
    assert!(
        rp::inbox_frame(&ours).is_err(),
        "our own direction is not inbound"
    );
}

#[test]
fn the_switch_is_off_by_default_and_needs_the_echoed_tag() {
    assert_eq!(path(Line::default()), Path::Nas);
    let on = Line {
        profile_enabled: true,
        registered_smsip: false,
    };
    assert_eq!(path(on), Path::Nas);
    assert_eq!(
        path(Line {
            registered_smsip: true,
            ..on
        }),
        Path::Ims
    );
}

fn run(events: &[Event]) -> (Submission, Vec<Act>) {
    let mut s = Submission::default();
    let acts = events.iter().map(|&e| s.event(e)).collect();
    (s, acts)
}

#[test]
fn only_proven_not_sent_or_refused_moves_to_nas_and_only_once() {
    use Event::*;
    assert_eq!(run(&[NotWritten]).1, [Act::FallbackNas]);
    assert_eq!(run(&[Lost]).1, [Act::FallbackNas]);
    assert_eq!(
        run(&[Written, Response(403)]).1,
        [Act::Wait, Act::FallbackNas]
    );
    assert_eq!(
        run(&[Written, Response(202), RpError]).1.last(),
        Some(&Act::FallbackNas)
    );
    // A second refusal after the fallback never offers it again.
    let (mut s, _) = run(&[NotWritten]);
    assert_eq!(s.event(RpError), Act::Wait);
    for unsafe_code in [408, 500, 503, 504, 600, 429, 480, 487] {
        let (s, acts) = run(&[Written, Response(unsafe_code)]);
        assert_eq!(
            (s.state(), acts[1]),
            (State::Unknown, Act::Unknown),
            "{unsafe_code}"
        );
    }
    for tail in [vec![Lost], vec![Response(202), Lost]] {
        let mut events = vec![Written];
        events.extend(tail);
        let (mut s, acts) = run(&events);
        assert_eq!(*acts.last().unwrap(), Act::Unknown);
        // Nothing after unknown ever resends.
        for late in [Lost, NotWritten, Written, Response(403), RpError] {
            assert_eq!(s.event(late), Act::Wait, "{late:?}");
            assert_eq!(s.state(), State::Unknown);
        }
        // A late RP-ACK may only upgrade it.
        assert_eq!(s.event(RpAck), Act::Done);
        assert_eq!(s.event(RpError), Act::Wait);
        assert_eq!(s.state(), State::Submitted);
    }
}
