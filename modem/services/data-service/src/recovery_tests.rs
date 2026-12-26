use super::*;

const B: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const PEER: Binding = Binding {
    slot: Slot::Two,
    generation: 5,
};

fn service(up: bool) -> Service {
    let mut s = Service::default();
    let lines = [B, PEER].map(|b| {
        let _ = s.bind(b).unwrap();
        let mut line = Line::new(b);
        line.visible = true;
        line.ready = true;
        line.present = true;
        line.unlock_required = 1;
        line.state = 8;
        line.modem.device_id = DEVICE_IDS[b.slot as usize].into();
        Some(line)
    });
    let files = Files {
        lane: Some(net::Lane {
            slot: Slot::One,
            phase: 5,
            want: 0,
            step: 0,
            fail: 0,
            switches: 1,
        }),
        explicit: Some(Slot::One),
        selected: Some(Slot::One),
        owner: Some(Slot::One),
        radio_on: true,
        mobile_enabled: true,
        session: up.then(|| bearer::Session::parse("test 2001:db8::1 v4=192.0.2.1").unwrap()),
        status: net::Status {
            pdn: Some(if up { 5 } else { 0 }),
            ..Default::default()
        },
        now_ns: SEC,
        monotonic_ms: 1000,
        ..Default::default()
    };
    let update = s.observe(B, SEC, Snapshot { lines, files }).unwrap();
    assert!(update.effects.is_empty());
    s
}

#[test]
fn cached_wwan_without_the_current_directed_owner_cannot_rearm_recovery() {
    for session in [true, false] {
        let mut s = service(session);
        assert!(s.recovery_idle(B, session));
        s.monitor.active = true;
        s.wwan = Some(true);
        assert!(!s.recovery_idle(B, session));
        assert!(s.pending().is_none() && s.uncertain().is_none());
    }
}

#[test]
fn observed_primary_session_must_match_current_ownership() {
    for up in [false, true] {
        let mut s = service(up);
        assert!(s.recovery_idle(B, up));
        assert!(!s.recovery_idle(B, !up));
        assert!(!s.recovery_idle(PEER, up));
        assert!(!s.recovery_idle(Binding { generation: 2, ..B }, up));
        let _ = s.interrupt_at(PEER, 1000).unwrap();
        assert!(!s.recovery_idle(B, up));
    }
}

#[test]
fn no_recovery_over_user_choice_hold_or_directed_work() {
    for up in [false, true] {
        for case in 0..15 {
            let mut s = service(up);
            let f = s.current.as_mut().unwrap();
            let [Some(one), Some(two)] = &mut f.lines else {
                unreachable!()
            };
            match case {
                0 => s.wwan = Some(false),
                1 => s.old_peer = Some(PEER),
                2 => s.reconnect = Some(B),
                3 => s.primary.removed(1000),
                4 => f.files.explicit = None,
                5 => f.files.selected = Some(Slot::Two),
                6 => f.files.owner = None,
                7 => f.files.radio_on = false,
                8 => f.files.mobile_enabled = false,
                9 => one.managed = true,
                10 => one.held = true,
                11 => one.mms_present = true,
                12 => two.ready = false,
                13 => two.visible = false,
                _ => s.queue(Task {
                    op: Operation {
                        binding: B,
                        serial: 1,
                    },
                    work: Work::Choice,
                }),
            }
            assert!(!s.recovery_idle(B, up), "{case}");
        }
    }
}

/// SIM2 is not needed for the reconnect of SIM1. A card there that is not
/// at rest still holds it up.
#[test]
fn the_only_card_can_be_resumed_and_a_busy_neighbour_holds_it_up() {
    for session in [true, false] {
        let mut s = service(session);
        let mut current = s.current.take().unwrap();
        current.lines[1].as_mut().unwrap().mms_present = true;
        s.current = Some(current);
        assert!(!s.recovery_idle(B, session));
        // The slot is empty now, but its line has not been withdrawn yet.
        s.current.as_mut().unwrap().lines[1] = None;
        assert!(!s.recovery_idle(B, session));
        s.cards[1] = None;
        assert!(s.recovery_idle(B, session));
        assert!(!s.recovery_idle(B, !session));
        assert!(!s.recovery_idle(PEER, session));
    }
}
