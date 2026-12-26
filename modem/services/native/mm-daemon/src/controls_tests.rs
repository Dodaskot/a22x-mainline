// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;

const KEY: CardKey = CardKey {
    run_ns: 7,
    epoch: 2,
    card_event: 4,
};

fn at(ms: u64) -> Switches {
    Switches {
        now_ns: 100 * SEC + ms * 1_000_000,
        blocked: false,
        data_off: false,
        mobile: None,
        radio_off: false,
        ims_busy: false,
        second_ready: true,
    }
}

#[test]
fn airplane_mode_switches_both_sims_once_and_back() {
    for data_first in [false, true] {
        let mut f = FlightMode::default();
        assert_eq!(f.step(at(0)), Flight::Keep);
        let one = Switches {
            blocked: !data_first,
            data_off: data_first,
            ..at(1000)
        };
        assert_eq!(f.step(one), Flight::Keep);
        let mut s = Switches {
            blocked: true,
            data_off: true,
            ..at(6000)
        };
        assert_eq!(f.step(s), Flight::Primary { off: true });
        f.switched(true, s.now_ns);
        s.radio_off = true;
        s.now_ns += FOLLOW_NS - 1;
        assert_eq!(f.step(s), Flight::Keep);
        s.now_ns += 1;
        assert_eq!(f.step(s), Flight::Secondary { off: true });
        s.now_ns += SEC;
        assert_eq!(f.step(s), Flight::Keep);
        // Mobile data returning ends it, whatever Wi-Fi does.
        s.data_off = false;
        s.now_ns += 60 * SEC;
        assert_eq!(f.step(s), Flight::Primary { off: false });
        f.switched(false, s.now_ns);
        s.radio_off = false;
        s.now_ns += FOLLOW_NS;
        assert_eq!(f.step(s), Flight::Secondary { off: false });
        assert_eq!(f.step(s), Flight::Keep);
    }
}

/// On 23 December the radio came back as soon as Wi-Fi was on, so there was
/// no way to call over Wi-Fi in flight mode.
#[test]
fn wifi_or_bluetooth_alone_do_not_end_flight_mode() {
    let mut f = FlightMode::default();
    let _ = f.step(at(0));
    let mut s = Switches {
        blocked: true,
        data_off: true,
        ..at(1000)
    };
    assert_eq!(f.step(s), Flight::Primary { off: true });
    f.switched(true, s.now_ns);
    s.radio_off = true;
    s.now_ns += FOLLOW_NS;
    assert_eq!(f.step(s), Flight::Secondary { off: true });
    for blocked in [false, true, false] {
        s.blocked = blocked;
        s.now_ns += 60 * SEC;
        assert_eq!(f.step(s), Flight::Keep);
    }
    // The service was restarted meanwhile: its marker is enough.
    let mut f = FlightMode::default();
    assert_eq!(f.step(s), Flight::Keep);
    s.data_off = false;
    assert_eq!(f.step(s), Flight::Primary { off: false });
}

/// As in Android: the radio comes on for the call and stays on. Wi-Fi and the
/// switches may show flight mode for as long as nobody touches them.
#[test]
fn a_call_for_help_ends_flight_mode_until_the_user_chooses_it_again() {
    let mut f = FlightMode::default();
    let _ = f.step(at(0));
    let mut s = Switches {
        blocked: true,
        data_off: true,
        ..at(1000)
    };
    assert_eq!(f.step(s), Flight::Primary { off: true });
    f.switched(true, s.now_ns);
    s.radio_off = true;
    s.now_ns += 60 * SEC;
    assert_eq!(f.step(s), Flight::Keep);
    f.for_help();
    // Both radios, and at once: IMS has nothing to sign off.
    s.ims_busy = true;
    assert_eq!(f.step(s), Flight::Primary { off: false });
    f.switched(false, s.now_ns);
    s.radio_off = false;
    s.now_ns += FOLLOW_NS;
    assert_eq!(f.step(s), Flight::Secondary { off: false });
    for blocked in [true, false, true] {
        s.blocked = blocked;
        s.now_ns += 2 * SEC;
        assert_eq!(f.step(s), Flight::Keep);
    }
    // The user switches it off and on again.
    (s.ims_busy, s.data_off, s.blocked) = (false, false, false);
    s.now_ns += 60 * SEC;
    assert_eq!(f.step(s), Flight::Keep);
    (s.data_off, s.blocked) = (true, true);
    s.now_ns += 60 * SEC;
    assert_eq!(f.step(s), Flight::Primary { off: true });
}

#[test]
fn a_phone_which_went_off_in_flight_mode_starts_in_it() {
    let start = |mobile, wait: u64| {
        let mut f = FlightMode::default();
        f.resume(at(0).now_ns);
        // Wi-Fi is on already, and NetworkManager is not there yet.
        assert_eq!(f.step(at(0)), Flight::Keep);
        assert!(f.resuming());
        let mut s = Switches { mobile, ..at(wait) };
        (f.step(s), f.resuming(), {
            f.switched(true, s.now_ns);
            // Its marker for mobile data can come later than the word.
            (s.radio_off, s.data_off) = (true, true);
            s.now_ns += FOLLOW_NS;
            f.step(s)
        })
    };
    let off = Flight::Primary { off: true };
    let second = Flight::Secondary { off: true };
    assert_eq!(start(Some(false), 9000), (off, true, second));
    // Ended by somebody else before the start, or nobody to ask.
    assert_eq!(start(Some(true), 9000).0, Flight::Keep);
    assert!(!start(Some(true), 9000).1);
    assert_eq!(start(None, 9000).0, Flight::Keep);
    assert!(start(None, 9000).1 && !start(None, 90_000).1);
}

#[test]
fn the_data_tile_alone_and_old_switches_keep_the_radio() {
    let mut f = FlightMode::default();
    let _ = f.step(at(0));
    let off = Switches {
        data_off: true,
        ..at(1000)
    };
    assert_eq!(f.step(off), Flight::Keep);
    // Wi-Fi and Bluetooth go off separately, long after the data tile.
    let late = Switches {
        blocked: true,
        data_off: true,
        ..at(7000)
    };
    assert_eq!(f.step(late), Flight::Keep);
    // A restarted MM finds both already off without knowing when.
    let mut f = FlightMode::default();
    assert_eq!(f.step(late), Flight::Keep);
    // With its own marker it keeps the radio off and repeats nothing.
    let mut f = FlightMode::default();
    let marked = Switches {
        radio_off: true,
        ..late
    };
    assert_eq!(f.step(marked), Flight::Keep);
}

/// 24.12.: Wi-Fi was switched on again 3 s after flight mode, while IMS still
/// signed off. The radio stayed on although nobody had ended flight mode.
#[test]
fn flight_mode_begins_whenever_wifi_comes_back() {
    // When everything is blocked, mobile data off and Wi-Fi on, in ms.
    for (blocked, data_off, wifi) in [
        (0, 100, 1000),
        (0, 100, 2999),
        (0, 1500, 700),
        (400, 0, 900),
    ] {
        for ims_busy in [false, true] {
            let mut f = FlightMode::default();
            let _ = f.step(at(0));
            let mut off_at = None;
            for ms in (0..8000).step_by(50) {
                let s = Switches {
                    blocked: (blocked..wifi).contains(&ms),
                    data_off: ms >= data_off,
                    // The clients need longer than the radio waits for them.
                    ims_busy,
                    radio_off: off_at.is_some(),
                    ..at(1000 + ms)
                };
                match f.step(s) {
                    Flight::Primary { off } => {
                        assert!(off && off_at.is_none());
                        off_at = Some(ms);
                        f.switched(true, s.now_ns);
                    }
                    Flight::Secondary { off } => assert!(off),
                    _ => (),
                }
            }
            let grace = if ims_busy { 3000 } else { 0 };
            let late = off_at.unwrap() - data_off.max(blocked) - grace;
            assert!(late <= 50, "{blocked} {data_off} {wifi}: {late}");
        }
    }
    // Ended before the radio went: it stays on.
    let mut f = FlightMode::default();
    let _ = f.step(at(0));
    let mut s = Switches {
        blocked: true,
        data_off: true,
        ims_busy: true,
        ..at(1000)
    };
    assert_eq!(f.step(s), Flight::AwaitIms);
    (s.blocked, s.data_off) = (false, false);
    for _ in 0..10 {
        s.now_ns += SEC;
        assert_eq!(f.step(s), Flight::Keep);
    }
}

#[test]
fn ims_gets_a_short_grace_and_never_blocks_the_flight() {
    let mut f = FlightMode::default();
    let _ = f.step(at(0));
    let mut s = Switches {
        blocked: true,
        data_off: true,
        ims_busy: true,
        ..at(1000)
    };
    assert_eq!(f.step(s), Flight::AwaitIms);
    s.now_ns += IMS_GRACE_NS - 1;
    assert_eq!(f.step(s), Flight::AwaitIms);
    s.now_ns += 1;
    assert_eq!(f.step(s), Flight::Primary { off: true });
}

#[test]
fn a_reversed_late_or_absent_second_sim_gets_no_command() {
    for case in 0..3 {
        let mut f = FlightMode::default();
        let _ = f.step(at(0));
        f.switched(true, at(0).now_ns);
        let mut s = Switches {
            blocked: true,
            data_off: true,
            radio_off: true,
            ..at(400)
        };
        match case {
            0 => s.second_ready = false,
            1 => s.now_ns += FOLLOW_AGE_NS,
            _ => {
                s = Switches {
                    radio_off: true,
                    ..at(400)
                }
            }
        }
        assert!(!matches!(f.step(s), Flight::Secondary { .. }), "{case}");
    }
}

#[test]
fn codes_are_checked_and_packed_like_the_modem_expects() {
    for bad in ["", "123", "123456789", "12a4", "１２３４", "12 4"] {
        assert!(Secret::digits(bad, 4..=8).is_none(), "{bad}");
    }
    let pin = Secret::digits("0000", 4..=8).unwrap();
    assert_eq!(
        Secret::primary(&pin, None).bytes(),
        [3, 4, 0, 48, 48, 48, 48, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
    );
    let puk = Secret::digits("11111111", 8..=8).unwrap();
    let body = Secret::primary(&puk, Some(&pin));
    assert_eq!(body.bytes()[..3], [3, 8, 4]);
    assert_eq!(body.bytes()[3..11], [49; 8]);
    assert_eq!(body.bytes()[11..], [48, 48, 48, 48, 0, 0, 0, 0]);
    let second = Secret::secondary(KEY, &pin, None);
    assert_eq!(second.bytes().len(), 28);
    assert_eq!(second.bytes()[..8], 7u64.to_le_bytes());
    assert_eq!(&second.bytes()[24..], b"0000");
    // Longer than any PIN alone: the driver tells the two by the length.
    let second = Secret::secondary(KEY, &puk, Some(&pin));
    assert_eq!(&second.bytes()[24..], b"111111110000");
}

/// The kernel's side of sim2_settings_v1 and sim2_result_v1.
struct Kernel {
    now: u64,
    enabled: bool,
    last: Option<(u64, u64)>,
    frames: Vec<Vec<u8>>,
    refuse: usize,
    wrong: bool,
    gone: bool,
    silent: bool,
}

impl Kernel {
    fn new(enabled: bool) -> Self {
        Self {
            now: 100 * SEC,
            enabled,
            last: None,
            frames: vec![],
            refuse: 0,
            wrong: false,
            gone: false,
            silent: false,
        }
    }

    fn run(&mut self, target: bool) -> (Progress, bool) {
        let code = Secret::digits("1234", 4..=8).unwrap();
        let mut f = Facility::new(KEY, target, code, self.now);
        for _ in 0..400 {
            let progress = f.step(self);
            if progress != Progress::Wait {
                return (progress, f.spent());
            }
            self.now += 20_000_000;
        }
        panic!("no end");
    }
}

impl SettingsPort for Kernel {
    fn now_ns(&self) -> u64 {
        self.now
    }
    fn alive(&mut self) -> bool {
        !self.gone
    }
    fn write(&mut self, frame: &[u8]) -> Result<bool> {
        if self.refuse > 0 {
            self.refuse -= 1;
            return Ok(false);
        }
        let word = |i: usize| u64::from_le_bytes(frame[i * 8..][..8].try_into().unwrap());
        assert_eq!([word(0), word(1), word(2), word(3)], [1, 7, 2, 4]);
        let (issued, op, based) = (word(4), word(5), word(6));
        if op >= 4 {
            assert_eq!((Some((based, 1)), &frame[56..]), (self.last, &b"1234"[..]));
            if !self.wrong {
                self.enabled = op == 5;
            }
        } else {
            assert_eq!((op, based, frame.len()), (1, 0, 56));
        }
        self.last = Some((issued, op));
        self.frames.push(frame.to_vec());
        Ok(true)
    }
    fn read(&mut self) -> Result<Vec<u8>> {
        let (issued, op) = self.last.unwrap();
        let waiting = self.silent || self.now - issued < 200_000_000;
        let (phase, observed) = if waiting { (1, 0) } else { (2, self.now) };
        let enabled = match (waiting, op) {
            (false, 1) => i32::from(self.enabled),
            _ => -1,
        };
        Ok(format!(
            "version=1 channel=195 run_ns=7 epoch=2 card_event=4 issued={issued} op={op} phase={phase} observed={observed} enabled={enabled} reg=-1 act=-1 fenced={}\n",
            u8::from(op >= 4)
        )
        .into_bytes())
    }
}

#[test]
fn the_pin_request_changes_only_after_a_second_reading() {
    for target in [false, true] {
        let mut kernel = Kernel::new(!target);
        kernel.refuse = 2;
        assert_eq!(kernel.run(target), (Progress::Done, true));
        assert_eq!(kernel.enabled, target);
        assert_eq!(kernel.frames.len(), 3);
    }
}

#[test]
fn a_wrong_code_is_sent_once_and_reported() {
    let mut kernel = Kernel::new(true);
    kernel.wrong = true;
    assert_eq!(kernel.run(false), (Progress::Failed, true));
    let changes = kernel.frames.iter().filter(|f| f.len() > 56).count();
    assert_eq!(changes, 1);
}

#[test]
fn no_code_leaves_without_a_fresh_matching_reading() {
    // Already in the wanted state, refused for too long, silent, or gone.
    for case in 0..4 {
        let mut kernel = Kernel::new(case != 0);
        match case {
            1 => kernel.refuse = usize::MAX,
            2 => kernel.silent = true,
            3 => kernel.gone = true,
            _ => (),
        }
        assert_eq!(kernel.run(false), (Progress::Failed, false), "{case}");
        assert!(kernel.frames.iter().all(|f| f.len() == 56));
    }
}

#[test]
fn only_the_next_reported_lock_answers_an_unlock() {
    assert_eq!(unlocked(Some(PIN), 10, 11, 5), Unlock::Wait);
    assert_eq!(unlocked(None, 10, 14, 5), Unlock::Wait);
    assert_eq!(unlocked(Some(READY), 10, 99, 5), Unlock::Done);
    assert_eq!(unlocked(Some(PIN), 10, 15, 5), Unlock::StillLocked);
    assert_eq!(unlocked(Some(PUK), 10, 15, 5), Unlock::StillLocked);
}

fn row(kind: u8, name: &str, user: usize, pending: u8, set: u32) -> String {
    format!(
        "type=0x{kind:02x} apn={name} auth=0x{:02x} user_len={user} pass_len={user} pending={pending} set={set} reopen=0\n",
        u8::from(user > 0)
    )
}

fn text(step: ApnStep) -> Option<String> {
    match step {
        ApnStep::Write(s) => Some(String::from_utf8(s.bytes().to_vec()).unwrap()),
        _ => None,
    }
}

#[test]
fn a_different_access_point_is_written_once_and_then_attached_once() {
    let want = Wanted::manual("ipv4v6 internet").unwrap();
    let mut a = AccessPoint::default();
    let old = row(6, "old", 0, 0, 4);
    let mut now = 100 * SEC;
    let go = |a: &mut AccessPoint, row: &str, lte, at| {
        a.step(
            "00101",
            Some(&want),
            row,
            false,
            AttachState { body: true, lte },
            at,
        )
    };
    assert_eq!(
        text(go(&mut a, &old, Lte::Ready, now)).unwrap(),
        "ipv4v6 internet - -"
    );
    // The same refused or slow change waits a whole minute.
    now += APN_REPEAT_NS - 1;
    assert!(matches!(go(&mut a, &old, Lte::Ready, now), ApnStep::Keep));
    now += 1;
    assert!(text(go(&mut a, &old, Lte::Ready, now)).is_some());
    let pending = row(6, "internet", 0, 1, 5);
    assert!(matches!(
        go(&mut a, &pending, Lte::Ready, now),
        ApnStep::Keep
    ));
    let new = row(6, "internet", 0, 0, 5);
    assert!(matches!(go(&mut a, &new, Lte::Wait, now), ApnStep::Keep));
    assert!(matches!(go(&mut a, &new, Lte::Ready, now), ApnStep::Attach));
    assert!(matches!(go(&mut a, &new, Lte::Ready, now), ApnStep::Keep));
}

#[test]
fn foreign_changes_lte_and_refusals_never_attach() {
    let want = Wanted::manual("ipv4v6 internet").unwrap();
    for case in 0..5 {
        let mut a = AccessPoint::default();
        let old = row(6, "old", 0, 0, 4);
        let step = a.step(
            "00101",
            Some(&want),
            &old,
            true,
            AttachState {
                body: case != 4,
                lte: Lte::Ready,
            },
            SEC,
        );
        assert!(text(step).unwrap().ends_with(" reopen"));
        let (home, set, lte) = match case {
            0 => ("00102", 5, Lte::Ready),
            1 => ("00101", 6, Lte::Ready),
            2 => ("00101", 5, Lte::Done),
            3 => {
                a.refused();
                ("00101", 5, Lte::Ready)
            }
            _ => ("00101", 5, Lte::Ready),
        };
        let new = row(6, "internet", 0, 0, set);
        let step = a.step(
            home,
            Some(&want),
            &new,
            false,
            AttachState { body: true, lte },
            SEC,
        );
        assert!(matches!(step, ApnStep::Keep), "{case}");
    }
}

#[test]
fn a_manual_access_point_keeps_its_credentials_and_spelling() {
    let w = Wanted::manual("ip Net.Example user pass\n").unwrap();
    assert_eq!(w.line(false).unwrap(), "ip Net.Example user pass");
    let current = row(2, "Net.Example", 4, 0, 1);
    assert!(Current::parse(&current).unwrap().same(&w));
    let other = row(2, "Net.Example", 5, 0, 1);
    assert!(!Current::parse(&other).unwrap().same(&w));
    let w = Wanted::manual("ipv6 x - -").unwrap();
    assert_eq!(w.line(true).unwrap(), "ipv6 x - - reopen");
    for bad in ["", "ip", "ip a b", "ppp a", "ip a b c d", "ip ä"] {
        assert!(Wanted::manual(bad).is_none(), "{bad}");
    }
}

#[test]
fn only_a_settled_older_network_asks_for_lte() {
    let good = "t_first=1000 state=2 act=3 registered=12 pdn=5 blocked=0 stop=0 finished=0 error=0 sms_bad=0 sms_seen=2 sms_acked=2";
    assert_eq!(lte(good, 17_000), Lte::Ready);
    assert_eq!(lte(good, 16_999), Lte::Wait);
    for (from, to, expected) in [
        ("act=3 registered=12", "act=33 registered=12", Lte::Done),
        ("pdn=5", "pdn=4", Lte::Wait),
        ("pdn=5", "pdn=0", Lte::Ready),
        ("registered=12", "registered=4", Lte::Ready),
        ("registered=12", "registered=0", Lte::Wait),
        ("sms_acked=2", "sms_acked=1", Lte::Wait),
        ("stop=0", "stop=1", Lte::Wait),
        ("state=2", "state=3", Lte::Wait),
        ("t_first=1000", "t_first=0", Lte::Wait),
    ] {
        assert_eq!(lte(&good.replace(from, to), 99_000), expected, "{to}");
    }
}

#[test]
fn each_card_on_an_older_network_gets_one_attach_profile() {
    let mut attach = CardAttach::default();
    let s = |n: u64| n * SEC;
    // A card on LTE is never touched.
    assert!((0..100).all(|n| !attach.due(1, false, s(n))));
    // The next one is on 2G. It has to stand still for a moment.
    assert!(!attach.due(2, true, s(100)));
    assert!(!attach.due(2, true, s(104)));
    assert!(!attach.due(2, false, s(105)));
    assert!(!attach.due(2, true, s(106)));
    assert!(attach.due(2, true, s(111)));
    // Not handed over: again. Handed over: never again for this card.
    assert!(attach.due(2, true, s(112)));
    attach.sent();
    assert!((112..9000).all(|n| !attach.due(2, true, s(n))));
    // The first card comes back.
    assert!(!attach.due(3, true, s(9000)));
    assert!(attach.due(3, true, s(9005)));
}

/// Read, asked and given at once, whether its radio is on or not.
#[test]
fn a_new_card_is_asked_for_its_network_once_it_can_be_read() {
    let s = |n: u64| n * SEC;
    let mut card = NewCard::default();
    // Nothing was put in: a card which was there keeps the ordinary way.
    assert_eq!(card.step(true, false, s(1)), NewCardStep::Keep);
    card.put();
    // Not announced yet, or it waits for its code, as long as it takes.
    assert_eq!(card.step(false, false, s(1367)), NewCardStep::Keep);
    assert_eq!(card.step(false, false, s(1500)), NewCardStep::Keep);
    assert_eq!(card.step(true, false, s(1501)), NewCardStep::Ask);
    // Not handed over: again.
    assert_eq!(card.step(true, false, s(1501)), NewCardStep::Ask);
    card.asked(41, s(1501));
    assert_eq!(card.step(true, false, s(1502)), NewCardStep::Look(41));
    card.done();
    assert_eq!(card.step(true, false, s(1502)), NewCardStep::Keep);
    // No answer.
    card.asked(41, s(10));
    assert_eq!(card.step(true, false, s(12)), NewCardStep::Keep);
    assert_eq!(card.step(true, false, s(10)), NewCardStep::Keep);
    // Registered before the profile was there: the ordinary way.
    card.put();
    assert_eq!(card.step(true, true, s(20)), NewCardStep::Keep);
    assert_eq!(card.step(true, false, s(21)), NewCardStep::Keep);
}

#[test]
fn a_card_put_into_the_second_slot_is_told_once_and_apart_from_the_first() {
    let report = |two: &str| present(&format!("SIM1 CARD_NOT_PRESENT\nSIM2 {two}\n"), "SIM2");
    let mut slot = Inserted::default();
    // There from the start, an unreadable report, taken out, put in.
    assert!(!slot.step(report("READY")));
    assert!(!slot.step(None));
    assert!(!slot.step(report("CARD_NOT_PRESENT")));
    assert!(!slot.step(None));
    assert!(slot.step(report("PIN_REQUIRED")));
    assert!(!slot.step(report("READY")));
    assert_eq!(
        present("SIM1 CARD_NOT_PRESENT\nSIM2 READY\n", "SIM1"),
        Some(false)
    );
}

#[test]
fn a_new_card_restarts_the_radio_once_and_always_switches_it_on_again() {
    assert_eq!(
        present("SIM1 READY events=1\nSIM2 READY\n", "SIM1"),
        Some(true)
    );
    assert_eq!(
        present("SIM2 READY\nSIM1 CARD_NOT_PRESENT\n", "SIM1"),
        Some(false)
    );
    assert_eq!(present("SIM1 LOCK_PN\n", "SIM1"), Some(true));
    for unknown in ["", "SIM1", "SIM2 READY\n", "SIM1 INITIALIZING\n"] {
        assert_eq!(present(unknown, "SIM1"), None);
    }
    let mut t = Tray::default();
    assert_eq!(t.step(Some(true), false, 0), Reselect::Keep);
    assert_eq!(t.step(Some(false), false, SEC), Reselect::Keep);
    assert_eq!(t.step(None, false, 2 * SEC), Reselect::Keep);
    assert_eq!(t.step(Some(true), false, 3 * SEC), Reselect::Off);
    t.switched(Reselect::Off, true, 3 * SEC);
    assert_eq!(t.step(Some(true), false, 6 * SEC - 1), Reselect::Keep);
    assert_eq!(t.step(Some(true), false, 6 * SEC), Reselect::On);
    t.switched(Reselect::On, false, 6 * SEC);
    assert_eq!(t.step(Some(true), false, 6 * SEC), Reselect::On);
    t.switched(Reselect::On, true, 6 * SEC);
    assert_eq!(t.step(Some(true), false, 99 * SEC), Reselect::Keep);
    // The modem says "no card" for a moment because its radio was switched:
    // that is no new card, or the radio would go off and on for ever.
    let mut t = Tray::default();
    let _ = t.step(Some(false), false, 0);
    assert_eq!(t.step(Some(true), false, SEC), Reselect::Off);
    t.switched(Reselect::Off, true, SEC);
    assert_eq!(t.step(Some(false), false, 2 * SEC), Reselect::Keep);
    assert_eq!(t.step(Some(true), false, 3 * SEC), Reselect::Keep);
    assert_eq!(t.step(Some(true), false, 4 * SEC), Reselect::On);
    t.switched(Reselect::On, true, 4 * SEC);
    assert_eq!(t.step(Some(false), false, 5 * SEC), Reselect::Keep);
    assert_eq!(t.step(Some(true), false, 6 * SEC), Reselect::Keep);
    // One which is really pulled stays away, and the next one counts.
    assert_eq!(t.step(Some(false), false, 18 * SEC), Reselect::Keep);
    assert_eq!(t.step(Some(false), false, 19 * SEC), Reselect::Keep);
    assert_eq!(t.step(Some(true), false, 30 * SEC), Reselect::Off);
    // In flight mode a card changes nothing.
    let mut t = Tray::default();
    let _ = t.step(Some(false), true, 0);
    assert_eq!(t.step(Some(true), true, 1), Reselect::Keep);
}

#[test]
fn the_second_sim_reports_ready_once_per_card_and_registration() {
    use Service::{Calls, Messages};
    let mut ready = Ready::default();
    let other = CardKey { epoch: 3, ..KEY };
    assert_eq!(ready.step(None, SEC), None);
    // A refused write repeats, an accepted one leads to the next frame.
    assert_eq!(ready.step(Some(KEY), 2 * SEC), Some(Messages));
    assert_eq!(ready.step(Some(KEY), 3 * SEC), Some(Messages));
    ready.sent(Messages);
    assert_eq!(ready.step(Some(KEY), 4 * SEC), Some(Calls));
    ready.sent(Calls);
    assert_eq!(ready.step(Some(KEY), 5 * SEC), None);
    assert_eq!(ready.step(Some(KEY), 500 * SEC), None);
    // A new registration repeats it, but not within 30 s.
    assert_eq!(ready.step(None, 501 * SEC), None);
    assert_eq!(ready.step(Some(KEY), 502 * SEC), Some(Messages));
    ready.sent(Messages);
    ready.sent(Calls);
    assert_eq!(ready.step(None, 510 * SEC), None);
    assert_eq!(ready.step(Some(KEY), 520 * SEC), None);
    assert_eq!(ready.step(Some(KEY), 531 * SEC), None);
    // The early one is only late, not lost.
    assert_eq!(ready.step(Some(KEY), 532 * SEC), Some(Messages));
    ready.sent(Messages);
    ready.sent(Calls);
    assert_eq!(ready.step(Some(KEY), 600 * SEC), None);
    // Another card never waits, and losing it drops the second frame.
    assert_eq!(ready.step(Some(other), 601 * SEC), Some(Messages));
    ready.sent(Messages);
    assert_eq!(ready.step(None, 602 * SEC), None);
    assert_eq!(ready.step(Some(other), 640 * SEC), Some(Messages));
}

#[test]
fn a_modem_which_kept_its_radio_off_is_switched_on_once() {
    const S: u64 = 1_000_000_000;
    let mut a = Asleep::default();
    // No card, an unreadable state or a wanted flight mode: nothing.
    assert!(!a.step(false, false, Some(false), 0));
    assert!(!a.step(false, true, None, 20 * S));
    assert!(!a.step(true, true, Some(false), 40 * S));
    assert!(!a.step(false, true, Some(false), 60 * S));
    assert!(!a.step(false, true, Some(false), 67 * S));
    assert!(a.step(false, true, Some(false), 68 * S));
    // A refused command is tried again after the same time.
    a.switched(false, 68 * S);
    assert!(!a.step(false, true, Some(false), 70 * S));
    assert!(a.step(false, true, Some(false), 76 * S));
    a.switched(true, 76 * S);
    assert!(!a.step(false, true, Some(false), 900 * S));

    // A modem which searches by itself is left alone for good.
    let mut a = Asleep::default();
    assert!(!a.step(false, true, Some(false), 0));
    assert!(!a.step(false, true, Some(true), 3 * S));
    assert!(!a.step(false, true, Some(false), 100 * S));
}

/// 23.12., r7.9, a start with SIM2 alone. SIM2 had its data and its IMS session
/// when the rule switched the radio at +9 s.
#[test]
fn a_registered_sim2_alone_is_no_modem_which_kept_its_radio_off() {
    const S: u64 = 1_000_000_000;
    let state = "stop=0 registered=0 domain=0 state=0 act=255 scg=255\n";
    let row = |events: [u64; 3], codes: &str| {
        let [cs, ps, all] = events;
        let text = format!(
            "version=2 run_ns=8000000 channel=195 boundary=3 card_event=3 cs_event={cs} \
             ps_event={ps} epoch=1 events={all} status=READY {codes}\n"
        );
        a22x_profile_native::Snapshot::parse(text.as_bytes()).unwrap()
    };
    let silent = row([0, 0, 3], "cs=-1 ps=-1 cs_act=-1 ps_act=-1");
    let nothing = row([4, 5, 5], "cs=0 ps=0 cs_act=255 ps_act=255");
    let roaming = row([4, 5, 5], "cs=6 ps=6 cs_act=33 ps_act=33");

    let mut a = Asleep::default();
    for at in 0..20 {
        let sample = if at < 3 { silent } else { roaming };
        let seen = searching(state, false, Some(sample));
        assert!(!a.step(false, true, seen, at * S), "+{at} s");
    }
    // The purpose of the rule stays, for this slot as well.
    for sample in [silent, nothing] {
        let mut a = Asleep::default();
        let mut ask = |at| a.step(false, true, searching(state, false, Some(sample)), at * S);
        assert!(!ask(0) && !ask(7) && ask(8));
    }
    // With SIM1 there nothing has changed, and no record is no answer.
    assert_eq!(searching(state, true, Some(roaming)), Some(false));
    assert_eq!(searching(state, false, None), None);
    let on = state.replace("act=255", "act=33");
    assert_eq!(searching(&on, true, None), Some(true));
}

#[test]
fn a_silent_session_is_opened_again_with_the_named_profile_and_nothing_else() {
    let want = Wanted::manual("ipv4v6 internet").unwrap();
    let blank = "type=0x06 apn= auth=0x00 user_len=0 pass_len=0 pending=0 set=0 reopen=0\n";
    let mut a = AccessPoint::default();
    // Before: an open session keeps the blank access point for ever.
    assert!(a.default_stands(blank, true, true, 0));
    assert!(a.default_stands(blank, true, true, 3_600 * SEC));
    let sent = a.renew(Some(&want), blank, false, 0).unwrap();
    assert_eq!(sent.bytes(), b"ipv4v6 internet - - reopen");
    // The same name again is the whole purpose for a named session.
    let named = blank
        .replace("apn=", "apn=internet")
        .replace("set=0", "set=1");
    assert!(a.renew(Some(&want), &named, false, SEC).is_some());
    // It is no first attach, and `step` does not repeat it.
    assert!(a.attach.is_none());
    assert!(matches!(
        a.step(
            "00101",
            Some(&want),
            &named,
            true,
            AttachState {
                body: true,
                lte: Lte::Ready
            },
            2 * SEC
        ),
        ApnStep::Keep
    ));
    assert!(a.renew(None, blank, false, 0).is_none());
    // With the newer count the number of all changes is no limit.
    let many = named.replace("set=1", "set=30");
    assert!(a.renew(Some(&want), &many, false, SEC).is_none());
    assert!(a.renew(Some(&want), &many, true, SEC).is_some());
    for bad in [
        String::new(),
        blank.replace("pending=0", "pending=1"),
        blank.replace("reopen=0", "reopen=1"),
        blank.replace("set=0", "set=3"),
        blank.replace("set=0 ", ""),
        blank.replace(" reopen=0", ""),
        blank.replace("apn=", "apn=other"),
        named.replace("type=0x06", "type=0x02"),
    ] {
        assert!(a.renew(Some(&want), &bad, false, 0).is_none(), "{bad}");
    }
}
