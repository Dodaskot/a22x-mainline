use a22x_mms_core::{Unavailable::*, *};

mod differential;

const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const TWO: Binding = Binding {
    slot: Slot::Two,
    generation: 1,
};
const REPLACED: Binding = Binding {
    slot: Slot::One,
    generation: 2,
};
const SECOND: u64 = 1_000_000_000;
const APNS: &[u8] = br#"<apns><apn mcc="001" mnc="01" type="mms"
    apn="mms.test" mmsc="https://mms.example/submit" protocol="IP"
    roaming_protocol="IPV6" /></apns>"#;
const PAYLOAD: &[u8] = &[1, 6, 1, 0xbe, 0x8c, 0x82, 0];
const PORT: &[u8] = &[5, 4, 0x0b, 0x84, 0x12, 0x34];

fn registration() -> Registration<'static> {
    Registration {
        present: true,
        session: true,
        identity_received: true,
        ready: true,
        connected: true,
        modem_connected: true,
        unlock_required: 1,
        primary_slot: 1,
        single_slot: true,
        active: true,
        home: "00101",
        operator: "00101",
        packet_service_state: 2,
        registration_state: 1,
        primary_apn: Some("data.test"),
    }
}

fn request(existing: &[FileId]) -> Request<'_> {
    Request {
        registration: registration(),
        providers: Database::Missing,
        apns: Database::Bytes(APNS),
        existing,
    }
}

fn context(intent: Intent, expires_at_ns: u64) -> Box<Context> {
    Box::new(Context {
        request: intent,
        slot: Slot::One,
        cid: 4,
        interface: "mms0".into(),
        role: "mms".into(),
        confirmed: true,
        isolated_routes: true,
        apn: "MMS.TEST".into(),
        expires_at_ns,
        v4: Some(Family {
            address: "192.0.2.2".into(),
            prefix: 24,
            dns: vec!["192.0.2.53".into()],
            gateway: "192.0.2.1".into(),
        }),
        v6: None,
    })
}

fn v6() -> Family {
    Family {
        address: "2001:db8::2".into(),
        prefix: 64,
        dns: vec!["2001:db8::53".into()],
        gateway: "fe80::1".into(),
    }
}

fn confirm(link: Box<Context>) -> Event<'static> {
    Event::Confirm {
        registration: registration(),
        link,
        internet: "data0",
        ims: "ims0",
        path_in_use: false,
    }
}

fn exported(token: ExportToken, success: bool) -> Event<'static> {
    Event::Exported {
        registration: registration(),
        token,
        success,
    }
}

fn stage(state: &mut State, intent: Intent, now: u64, expiry: u64) -> ExportToken {
    let update = state
        .observe(intent.binding(), now, confirm(context(intent, expiry)))
        .unwrap();
    let Change::Export(token) = update.change else {
        panic!("expected an export")
    };
    token
}

fn publish(state: &mut State, intent: Intent, now: u64, expiry: u64) -> ExportToken {
    let token = stage(state, intent, now, expiry);
    let update = state
        .observe(intent.binding(), now, exported(token, true))
        .unwrap();
    assert!(matches!(update.change, Change::Advertise));
    token
}

fn frame(header: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut raw = vec![0; 6];
    raw.extend([0, 0x40, 2, 0x81, 0x21, 0, 4]);
    raw.extend([0; 7]);
    raw.push((header.len() + 1 + payload.len()) as u8);
    raw.push(header.len() as u8);
    raw.extend(header);
    raw.extend(payload);
    raw[5] = (raw.len() - 6) as u8;
    raw
}

fn part(index: u8, payload: &[u8]) -> Vec<u8> {
    frame(&[PORT, &[0, 3, 5, 2, index]].concat(), payload)
}

fn stamp(time: i64) -> Stamp {
    Stamp {
        dev: 1,
        ino: 1,
        mtime_ns: time,
        size: 32,
    }
}

fn collect<'a>(state: &mut State, file: FileId, raw: &'a [u8]) -> Incoming<'a> {
    match state.collect(ONE, file, stamp(1), raw) {
        Collection::Part(item) => item,
        _ => panic!("expected eligible fragment"),
    }
}

#[test]
fn slot_one_only_and_explicit_registration_witnesses() {
    let mut state = State::default();
    assert!(matches!(
        state.prepare(TWO, 1, 0, request(&[])),
        Err(SimUnavailable)
    ));
    for index in 0..15 {
        let mut req = request(&[]);
        let reg = &mut req.registration;
        match index {
            0 => reg.present = false,
            1 => reg.session = false,
            2 => reg.identity_received = false,
            3 => reg.ready = false,
            4 => reg.connected = false,
            5 => reg.modem_connected = false,
            6 => reg.unlock_required = 2,
            7 => reg.primary_slot = 2,
            8 => reg.single_slot = false,
            9 => reg.active = false,
            10 => reg.home = "",
            11 => reg.operator = "00102",
            12 => reg.packet_service_state = 1,
            13 => reg.registration_state = 2,
            _ => reg.primary_apn = Some("MMS.test"),
        }
        let expected = if index == 14 {
            AmbiguousBearer
        } else {
            SimUnavailable
        };
        assert_eq!(state.prepare(ONE, 1, 0, req).err(), Some(expected));
    }
    let intent = state.prepare(ONE, 1, 0, request(&[])).unwrap();
    assert!(state.intent() == Some(intent));
    assert_eq!(state.roaming(), Some(false));
    assert_eq!(intent.serial(), 1);
    assert_eq!(
        state.prepare(ONE, 2, 0, request(&[])).err(),
        Some(InProgress)
    );
    assert!(!state.interrupt(TWO).withdraw);
    assert!(state.intent() == Some(intent));
}

#[test]
fn export_success_renewal_expiry_and_interrupt() {
    let mut state = State::default();
    let intent = state.prepare(ONE, 7, 0, request(&[])).unwrap();
    let token = stage(&mut state, intent, 0, MAX_LIFETIME_NS);
    assert!(state.published().is_none());
    assert_eq!(state.deadline_ns(), Some(MAX_LIFETIME_NS));
    assert_eq!(state.capacity(), 1);
    assert!(state.paths(true, "a", "b").eq(["a"]));
    let props = state.staged(token).unwrap();
    assert!(props.apn == "mms.test" && props.interface == "mms0");
    assert_eq!(Bearer::ip_method(props.v4), 2);
    assert_eq!(Bearer::ip_method(props.v6), 0);
    assert_eq!(Bearer::APN_TYPE, 8);
    assert_eq!(Bearer::PROFILE_ID, -1);
    assert_eq!(Bearer::IP_TIMEOUT, 20);
    assert_eq!(
        state
            .observe(ONE, SECOND, confirm(context(intent, MAX_LIFETIME_NS)))
            .err()
            .unwrap()
            .reason,
        InProgress
    );
    let update = state.observe(ONE, SECOND, exported(token, true)).unwrap();
    assert!(matches!(update.change, Change::Advertise) && !update.withdraw);
    assert!(state.staged(token).is_none());
    assert!(state.published().is_some());
    assert_eq!(state.capacity(), 2);
    assert!(state.paths(true, "a", "b").eq(["a", "b"]));
    assert!(state.paths(false, "a", "b").next().is_none());
    let expiry = MAX_LIFETIME_NS + SECOND;
    for deadline in [MAX_LIFETIME_NS, expiry] {
        let update = state
            .observe(ONE, SECOND, confirm(context(intent, deadline)))
            .unwrap();
        assert!(matches!(update.change, Change::Refresh) && !update.withdraw);
    }
    let mut stale = context(intent, expiry);
    stale.cid += 1;
    assert_eq!(
        state.observe(ONE, SECOND, confirm(stale)).err(),
        Some(Rejection {
            reason: StaleConfirmation,
            withdraw: false
        })
    );
    assert!(!state.check(ONE, expiry - 1, registration()).withdraw);
    assert!(state.check(ONE, expiry, registration()).withdraw);
    assert!(state.published().is_none() && state.intent() == Some(intent));
    assert_eq!(state.deadline_ns(), None);
    assert_eq!(state.capacity(), 1);
    let renewed = publish(&mut state, intent, expiry, expiry + SECOND);
    assert!(renewed != token);
    assert!(state.interrupt(ONE).withdraw);
    assert!(!state.interrupt(ONE).withdraw);
    assert!(state.intent().is_none());
    assert_eq!(
        state.prepare(ONE, 7, expiry, request(&[])).err(),
        Some(StaleRequest)
    );
}

#[test]
fn path_in_use_failed_export_delayed_success_and_generation_change() {
    let mut state = State::default();
    let intent = state.prepare(ONE, 1, 0, request(&[])).unwrap();
    let mut event = confirm(context(intent, SECOND));
    if let Event::Confirm { path_in_use, .. } = &mut event {
        *path_in_use = true;
    }
    assert_eq!(
        state.observe(ONE, 0, event).err().unwrap().reason,
        PathInUse
    );
    assert!(state.intent() == Some(intent) && state.context().is_none());
    let first = stage(&mut state, intent, 0, SECOND);
    assert_eq!(
        state
            .observe(ONE, SECOND, exported(first, true))
            .err()
            .unwrap()
            .reason,
        ExpiredContext
    );
    let next = stage(&mut state, intent, SECOND, 2 * SECOND);
    assert!(next != first);
    assert_eq!(
        state
            .observe(ONE, SECOND, exported(first, true))
            .err()
            .unwrap()
            .reason,
        StaleRequest
    );
    assert!(state.staged(next).is_some());
    assert_eq!(
        state
            .observe(ONE, SECOND, exported(next, false))
            .err()
            .unwrap()
            .reason,
        ExportFailed
    );
    assert!(state.intent().is_none() && state.published().is_none());

    let replacement = state.prepare(REPLACED, 1, SECOND, request(&[])).unwrap();
    publish(&mut state, replacement, SECOND, 3 * SECOND);
    assert_eq!(
        state
            .observe(ONE, SECOND, confirm(context(intent, 2 * SECOND)))
            .err()
            .unwrap()
            .reason,
        StaleRequest
    );
    assert!(!state.check(ONE, SECOND, Registration::default()).withdraw);
    assert!(!state.interrupt(ONE).withdraw);
    assert!(state.context().is_some());
    assert!(
        state
            .check(
                Binding {
                    generation: 3,
                    ..ONE
                },
                SECOND,
                registration()
            )
            .withdraw
    );
    assert!(state.intent().is_none());
    assert_eq!(
        state.prepare(ONE, 99, SECOND, request(&[])).err(),
        Some(StaleRequest)
    );
}

#[test]
fn invalid_renewal_resets_but_stale_callback_does_not() {
    for expected in [LinkChanged, NotReady, SimUnavailable] {
        let mut state = State::default();
        let intent = state.prepare(ONE, 1, 0, request(&[])).unwrap();
        publish(&mut state, intent, 0, SECOND);
        let mut event = confirm(context(intent, 2 * SECOND));
        if let Event::Confirm {
            registration, link, ..
        } = &mut event
        {
            match expected {
                LinkChanged => link.interface = "other".into(),
                NotReady => link.isolated_routes = false,
                _ => registration.registration_state = 5,
            }
        }
        assert_eq!(
            state.observe(ONE, 1, event).err(),
            Some(Rejection {
                reason: expected,
                withdraw: true
            })
        );
        assert!(state.intent().is_none() && state.context().is_none());
    }
}

#[test]
fn context_family_roles_and_reserved_sessions() {
    for (index, expected) in [
        WrongRole,
        WrongRole,
        NotReady,
        NotReady,
        ExpiredContext,
        ExpiredContext,
        ReservedSession,
        ReservedSession,
        ReservedInterface,
        ReservedInterface,
        ReservedInterface,
        ReservedInterface,
        ReservedInterface,
        WrongApn,
        NoAddress,
        WrongFamily,
        BadPrefix,
        BadDns,
        BadAddress,
        BadAddress,
        BadAddress,
        BadAddress,
        BadAddress,
        BadAddress,
    ]
    .into_iter()
    .enumerate()
    {
        let mut state = State::default();
        let intent = state.prepare(ONE, 1, 0, request(&[])).unwrap();
        let mut link = context(intent, SECOND);
        let family = link.v4.as_mut().unwrap();
        match index {
            0 => link.slot = Slot::Two,
            1 => link.role = "ims".into(),
            2 => link.confirmed = false,
            3 => link.isolated_routes = false,
            4 => link.expires_at_ns = 0,
            5 => link.expires_at_ns = MAX_LIFETIME_NS + 1,
            6 => link.cid = 3,
            7 => link.cid = 256,
            8 => link.interface = "lo".into(),
            9 => link.interface = "data0".into(),
            10 => link.interface = "ims0".into(),
            11 => link.interface = ".hidden".into(),
            12 => link.interface = "x".repeat(16),
            13 => link.apn = "wrong.test".into(),
            14 => link.v4 = None,
            15 => link.v6 = Some(v6()),
            16 => family.prefix = 33,
            17 => family.dns = vec!["192.0.2.3".into(); 4],
            18 => family.address = "0.0.0.0".into(),
            19 => family.gateway = "127.0.0.1".into(),
            20 => family.dns = vec!["224.0.0.1".into()],
            21 => family.dns = vec!["::1".into()],
            22 => family.address = "192.0.2.2%1".into(),
            _ => family.gateway = " ".into(),
        }
        assert_eq!(
            state.observe(ONE, 0, confirm(link)).err().unwrap().reason,
            expected
        );
        assert!(state.intent().is_none());
    }
    let mut state = State::default();
    let mut req = request(&[]);
    req.registration.registration_state = 5;
    let reg = req.registration;
    let intent = state.prepare(ONE, 1, 0, req).unwrap();
    let mut link = context(intent, SECOND);
    link.v4 = None;
    link.v6 = Some(v6());
    link.cid = 255;
    let event = Event::Confirm {
        registration: reg,
        link,
        internet: "data0",
        ims: "ims0",
        path_in_use: false,
    };
    let Change::Export(token) = state.observe(ONE, 0, event).unwrap().change else {
        panic!()
    };
    assert!(state.staged(token).unwrap().v6.is_some());
}

#[test]
fn dedicated_operations_never_fall_through_to_internet() {
    let mut state = State::default();
    assert!(state.reserved(Method::Bearer { primary: false }));
    assert!(!state.reserved(Method::Bearer { primary: true }));
    assert!(state.reserved(Method::Disconnect {
        all_or_primary: false
    }));
    assert!(!state.reserved(Method::Disconnect {
        all_or_primary: true
    }));
    assert!(state.reserved(Method::Connect {
        apn_type: 9,
        apn: None
    }));
    assert!(!state.reserved(Method::Other));
    let same = || Method::Connect {
        apn_type: 0,
        apn: Some("MMS.TEST"),
    };
    assert!(!state.reserved(same()));
    state.prepare(ONE, 1, 0, request(&[])).unwrap();
    assert!(state.reserved(same()));
    state.interrupt(ONE);
    let combined = String::from_utf8_lossy(APNS).replace("type=\"mms\"", "type=\"mms,default\"");
    let mut req = request(&[]);
    req.apns = Database::Bytes(combined.as_bytes());
    state.prepare(ONE, 2, 0, req).unwrap();
    assert!(!state.reserved(same()));
}

#[test]
fn old_files_are_held_and_delivery_requires_same_live_link() {
    let raw = frame(PORT, PAYLOAD);
    let mut state = State::default();
    assert!(matches!(
        state.collect(ONE, 1, stamp(1), &raw),
        Collection::Sms
    ));
    let intent = state.prepare(ONE, 1, 0, request(&[1])).unwrap();
    assert!(matches!(
        state.collect(ONE, 2, stamp(1), &raw),
        Collection::Held
    ));
    publish(&mut state, intent, 0, SECOND);
    assert!(matches!(
        state.collect(ONE, 1, stamp(1), &raw),
        Collection::Held
    ));
    assert!(matches!(
        state.collect(TWO, 2, stamp(1), &raw),
        Collection::Sms
    ));
    assert!(matches!(
        state.collect(ONE, 3, stamp(1), b"ordinary"),
        Collection::Sms
    ));
    let row = collect(&mut state, 2, &raw);
    let (update, messages) = state.deliver(ONE, 1, registration(), vec![row]);
    assert!(!update.withdraw && messages.len() == 1);
    assert!(messages[0].files == [2] && messages[0].payload.as_ref() == PAYLOAD);
    let changed = collect(&mut state, 4, &raw);
    let _ = state.collect(ONE, 4, stamp(2), &raw);
    assert!(state
        .deliver(ONE, 2, registration(), vec![changed])
        .1
        .is_empty());
    let forgotten = collect(&mut state, 5, &raw);
    state.forget(&[5]);
    assert!(state
        .deliver(ONE, 3, registration(), vec![forgotten])
        .1
        .is_empty());
    let row = collect(&mut state, 2, &raw);
    let old = collect(&mut state, 6, &raw);
    let (update, messages) = state.deliver(ONE, SECOND, registration(), vec![row]);
    assert!(update.withdraw && messages.is_empty());
    publish(&mut state, intent, SECOND, 2 * SECOND);
    assert!(state
        .deliver(ONE, SECOND, registration(), vec![old])
        .1
        .is_empty());
    state.interrupt(ONE);
    assert!(matches!(
        state.collect(ONE, 2, stamp(1), &raw),
        Collection::Held
    ));
    assert!(matches!(
        state.collect(ONE, 2, stamp(2), &raw),
        Collection::Sms
    ));
    state.forget(&[2]);
    assert!(matches!(
        state.collect(ONE, 2, stamp(1), &raw),
        Collection::Sms
    ));
    let intent = state
        .prepare(REPLACED, 2, SECOND, request(&[1, 4, 6]))
        .unwrap();
    publish(&mut state, intent, SECOND, 2 * SECOND);
    assert!(matches!(
        state.collect(REPLACED, 6, stamp(1), &raw),
        Collection::Held
    ));
}

#[test]
fn groups_keep_all_identical_files_but_do_not_mix_senders_or_references() {
    let first = part(1, &PAYLOAD[..3]);
    let second = part(2, &PAYLOAD[3..]);
    let different = part(1, &[2, 6, 1]);
    let p1 = push_part(&first).unwrap();
    let p2 = push_part(&second).unwrap();
    let ordered = messages([(1, p2, 0), (2, p1, MAX_GROUP_SPAN_NS as i64), (3, p1, 0)])
        .next()
        .unwrap();
    assert!(ordered.files == [2, 3, 1] && ordered.payload.as_ref() == PAYLOAD);
    assert!(messages([(1, p1, i64::MIN), (2, p2, i64::MAX)])
        .next()
        .is_none());
    assert!(messages([
        (1, p2, 0),
        (2, p1, 0),
        (3, push_part(&different).unwrap(), 0)
    ])
    .next()
    .is_none());
    assert!(messages([(1, p1, 0)]).next().is_none());
    for idx in [10, 12, 27] {
        let mut other = second.clone();
        other[idx] ^= 1;
        let p2 = push_part(&other).unwrap();
        assert!(messages([(1, p2, 0), (2, p1, 0)]).next().is_none());
    }
    let long = frame(&[PORT, &[8, 4, 0, 5, 2, 2]].concat(), &PAYLOAD[3..]);
    let p2 = push_part(&long).unwrap();
    assert!(matches!(p2.reference(), Some(Reference::Long(5))));
    assert!(messages([(1, p2, 0), (2, p1, 0)]).next().is_none());
    let single = frame(PORT, PAYLOAD);
    let one = push_part(&single).unwrap();
    assert_eq!(messages([(9, one, 1), (10, one, 2)]).count(), 2);
}

#[test]
fn checked_push_lengths_and_wsp_media_boundaries() {
    let raw = frame(PORT, PAYLOAD);
    for len in 0..raw.len() {
        assert!(push_part(&raw[..len]).is_none());
    }
    for len in 0..PAYLOAD.len() {
        assert!(!is_mms_push(&PAYLOAD[..len]));
    }
    assert!(push_part(&raw).is_some());
    assert!(push_part(&frame(&[PORT, PORT].concat(), PAYLOAD)).is_none());
    assert!(push_part(&frame(&[PORT, &[1, 0]].concat(), PAYLOAD)).is_none());
    assert!(push_part(&frame(PORT, &[0; 133])).is_some());
    assert!(push_part(&frame(PORT, &[0; 134])).is_none());
    assert!(is_mms_push(&[1, 6, 3, 31, 1, 0xbe, 0x8c, 0x86, 0]));
    assert!(!is_mms_push(&[1, 6, 3, 31, 2, 0xbe, 0x8c, 0x86, 0]));
    assert!(!is_mms_push(&[1, 6, 2, 0, 0xbe, 0x8c, 0x82, 0]));
    assert!(!is_mms_push(&[
        1, 6, 255, 255, 255, 255, 127, 0x8c, 0x82, 0
    ]));
    let media = b"Application/Vnd.Wap.MMS-Message\0";
    let textual = [&[1, 6, media.len() as u8][..], media, &[0x8c, 0x86, 0]].concat();
    assert!(is_mms_push(&textual));
}

#[test]
fn mbpi_priority_and_malformed_input_leave_no_selection() {
    let mbpi = br#"<?xml version="1.0"?>
    <!DOCTYPE serviceproviders SYSTEM "serviceproviders.2.dtd">
    <serviceproviders><gsm><apn value="multimedia.test">
    <usage type="mms-internet-hipri"/><mmsc>https://carrier.example/path?a=1&amp;b=2</mmsc>
    </apn><network-id mcc="001" mnc="01"/></gsm></serviceproviders>"#;
    let profile =
        select_profile("00101", Database::Bytes(mbpi), Database::Unreadable, false).unwrap();
    assert!(profile.apn == "multimedia.test" && profile.combined);
    assert!(profile.mmsc == "https://carrier.example/path?a=1&b=2");
    assert!(profile.settings()[2].1 == "NULL");
    let fallback = select_profile(
        "00101",
        Database::Bytes(b"<gsm/>"),
        Database::Bytes(APNS),
        true,
    )
    .unwrap();
    assert_eq!(fallback.protocol, Protocol::Ipv6);
    for bad in [
        &mbpi[..mbpi.len() - 1],
        b"<!DOCTYPE x [<!ENTITY x 'test'>]><x/>",
        b"<a/> <b/>",
        &[0xff],
    ] {
        let rejected = select_profile("00101", Database::Bytes(bad), Database::Bytes(APNS), false);
        assert_eq!(rejected.err(), Some(MalformedDatabase));
    }
    assert_eq!(
        select_profile("00101", Database::Unreadable, Database::Bytes(APNS), false).err(),
        Some(UnreadableDatabase)
    );
    let large = vec![0; MAX_DATABASE_SIZE + 1];
    assert_eq!(
        select_profile("00101", Database::Bytes(&large), Database::Missing, false).err(),
        Some(DatabaseSize)
    );
    assert_eq!(
        select_profile("00101", Database::Missing, Database::Missing, false).err(),
        Some(NoProfile)
    );
    assert_eq!(
        select_profile("0010", Database::Missing, Database::Bytes(APNS), false).err(),
        Some(MissingHome)
    );
}

#[test]
fn generation_witness_outlives_context_and_failed_selection() {
    for active in [true, false] {
        let mut state = State::default();
        if active {
            let intent = state.prepare(ONE, 1, 0, request(&[])).unwrap();
            publish(&mut state, intent, 0, SECOND);
        }
        let update = state.check(REPLACED, 1, registration());
        assert_eq!(update.withdraw, active);
        assert!(state.intent().is_none());
        assert_eq!(
            state.prepare(ONE, u64::MAX, 1, request(&[])).err(),
            Some(StaleRequest)
        );
        state.prepare(REPLACED, 1, 1, request(&[])).unwrap();
    }
    let mut state = State::default();
    let mut req = request(&[]);
    req.apns = Database::Missing;
    assert_eq!(state.prepare(REPLACED, 1, 0, req).err(), Some(NoProfile));
    assert_eq!(
        state.prepare(ONE, 2, 0, request(&[])).err(),
        Some(StaleRequest)
    );
}

#[test]
fn maximum_reference_and_reverse_order_do_not_overflow() {
    let chunks: Vec<_> = (1..=255)
        .rev()
        .map(|part| {
            let mut content = vec![part; 127];
            if part == 1 {
                content[..PAYLOAD.len()].copy_from_slice(PAYLOAD);
            }
            frame(&[PORT, &[8, 4, 255, 255, 255, part]].concat(), &content)
        })
        .collect();
    let rows = chunks
        .iter()
        .enumerate()
        .map(|(i, raw)| (i as u64, push_part(raw).unwrap(), 0));
    let msg = messages(rows).next().unwrap();
    assert_eq!(msg.payload.len(), 255 * 127);
    assert_eq!(msg.files.len(), 255);
    assert!(msg.files.into_iter().eq((0..255).rev()));
    assert!(msg.payload.as_ref().ends_with(&[255; 127]));
}
