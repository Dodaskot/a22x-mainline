use a22x_profile_auto::*;

pub const SEC: u64 = 1_000_000_000;
pub const START: u64 = 3 * SEC;
pub const CARD: Binding = Binding {
    slot: Slot::Two,
    generation: 1,
};

pub fn clock(t: u64) -> Clocks {
    Clocks {
        boottime_ns: t,
        monotonic_ns: t,
    }
}

pub fn sample(cs: u8, ps: u8, cs_act: u8, ps_act: u8, cs_event: u64, ps_event: u64) -> Snapshot {
    let events = cs_event.max(ps_event).max(3);
    let row = format!("version=2 run_ns=1000000000 channel=195 boundary=1 card_event=3 cs_event={cs_event} ps_event={ps_event} epoch=1 events={events} status=READY cs={cs} ps={ps} cs_act={cs_act} ps_act={ps_act}\n");
    let current = Observation::parse(row.as_bytes()).unwrap();
    Snapshot {
        current,
        evidence: Evidence {
            current_line: true,
            no_flight: true,
            same_bus_owned: true,
            awake: true,
            query_idle: true,
            objects: true,
            idle: true,
            primary_query_done: true,
            wake_offset_ns: Some(0),
            quiet_since_monotonic_ns: Some(SEC),
            port_ready: true,
            observed_generation: Some(1000),
            line_generation: Some(1000),
            registration_count: Some(1),
            lost: Some(0),
            crosscheck: Some(current),
            mms_idle: true,
            legacy: Legacy {
                flags: Some(0),
                d_run: Some(SEC),
                e_run: Some(SEC),
                no_apn_override: true,
                data_enabled: true,
                ims_unregistered: true,
                no_initial_pending: true,
                allowed_modes: 8,
                attach_exists: Some(false),
                device_present: true,
            },
        },
    }
}

pub fn ready() -> Snapshot {
    sample(2, 2, 3, 3, 4, 5)
}

pub fn cut() -> Cut {
    let card = Card {
        epoch: 1,
        boundary: 1,
        card_event: 3,
        card_ns: SEC,
        status: 2,
    };
    let receipt = Receipt {
        serial: 0,
        phase: 0,
        event: 0,
    };
    Cut {
        run: SEC,
        source: SEC,
        control: 1,
        head: 8,
        cards: [card; 2],
        receipts: [receipt; 2],
        ps: 2,
        ps_event: 5,
    }
}

pub fn reply() -> Cut {
    let mut reply = cut();
    reply.head += 1;
    reply.receipts[1] = Receipt {
        serial: 1,
        phase: 3,
        event: reply.head,
    };
    reply
}

pub fn pair() -> Pair {
    Pair {
        serial: 1,
        event: 9,
        source: SEC,
        control: 1,
    }
}

pub fn home() -> Home {
    Home::new("00101").unwrap()
}

pub fn body() -> [u8; 320] {
    let mut body = [0; 320];
    body[..2].copy_from_slice(&[1, 1]);
    body[4..8].copy_from_slice(b"test");
    body[105..111].copy_from_slice(&[21, 0, 0, 0, 6, 2]);
    body
}

pub fn inspect(state: &mut State) -> Ticket {
    let ticket = state
        .track(CARD, clock(START), ready())
        .unwrap()
        .ticket
        .unwrap();
    assert!(matches!(ticket.effect(), Effect::Inspect));
    assert_eq!(ticket.binding(), CARD);
    assert_eq!(ticket.card(), ready().current.key());
    ticket
}

pub fn lookup(state: &mut State) -> Ticket {
    let t = inspect(state);
    let claim = state
        .complete(
            t,
            clock(START),
            ready(),
            Completion::Inspected {
                cut: cut(),
                lookup: Lookup::Absent,
            },
        )
        .unwrap();
    let t = claim.ticket.unwrap();
    assert!(matches!(t.effect(), Effect::ClaimLookup));
    t
}

pub fn begin(state: &mut State) -> Ticket {
    let t = lookup(state);
    let begin = state
        .complete(
            t,
            clock(START),
            ready(),
            Completion::Claimed(Outcome::Confirmed),
        )
        .unwrap()
        .ticket
        .unwrap();
    assert!(matches!(begin.effect(), Effect::Begin));
    assert!(state.authorize(begin, clock(START), ready(), Recheck::Begin(cut())));
    assert!(!state.authorize(begin, clock(START), ready(), Recheck::Begin(cut())));
    let update = state
        .complete(
            begin,
            clock(START),
            ready(),
            Completion::Begun(Outcome::Confirmed),
        )
        .unwrap();
    assert!(update.ticket.is_none());
    assert_eq!(state.work(), Work::Reading);
    begin
}

pub fn restore(state: &mut State) {
    let t = inspect(state);
    let restored = state
        .complete(
            t,
            clock(START),
            ready(),
            Completion::Inspected {
                cut: reply(),
                lookup: Lookup::Existing(pair()),
            },
        )
        .unwrap()
        .ticket
        .unwrap();
    assert!(matches!(restored.effect(), Effect::Restore(_)));
    let update = state
        .complete(
            restored,
            clock(START),
            ready(),
            Completion::Resolved {
                cut: reply(),
                home: home(),
                allowed: true,
            },
        )
        .unwrap();
    assert!(update.home == HomeChange::Publish(home()));
    assert!(update.close_reader);
    assert_eq!(state.work(), Work::Resolved);
}

pub fn settings(state: &mut State) -> Ticket {
    restore(state);
    let update = state.track(CARD, clock(START + SEC), ready()).unwrap();
    let t = update.ticket.unwrap();
    assert!(matches!(
        t.effect(),
        Effect::ReadSettings { roaming: false }
    ));
    t
}

pub fn submit(state: &mut State) -> (Ticket, Snapshot) {
    let now = clock(START + SEC);
    let t = settings(state);
    let build = state
        .complete(t, now, ready(), Completion::Settings(true))
        .unwrap()
        .ticket
        .unwrap();
    assert!(matches!(build.effect(), Effect::Build));
    let profile = Profile::new(1, &body()).unwrap();
    let claim = state
        .complete(build, now, ready(), Completion::Built(Some(profile)))
        .unwrap()
        .ticket
        .unwrap();
    assert!(matches!(claim.effect(), Effect::ClaimAttach));
    let mut s = ready();
    s.evidence.legacy.attach_exists = Some(true);
    let t = state
        .complete(claim, now, s, Completion::Claimed(Outcome::Confirmed))
        .unwrap()
        .ticket
        .unwrap();
    assert!(matches!(t.effect(),Effect::Submit(p) if p == profile));
    (t, s)
}
