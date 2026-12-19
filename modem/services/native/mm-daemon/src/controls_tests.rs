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
    let second = Secret::secondary(KEY, &pin);
    assert_eq!(second.bytes().len(), 28);
    assert_eq!(second.bytes()[..8], 7u64.to_le_bytes());
    assert_eq!(&second.bytes()[24..], b"0000");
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
        a.step("00101", Some(&want), row, false, true, lte, at)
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
        let step = a.step("00101", Some(&want), &old, true, case != 4, Lte::Ready, SEC);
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
        let step = a.step(home, Some(&want), &new, false, true, lte, SEC);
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
        ("sms_acked=2", "sms_acked=1", Lte::Wait),
        ("stop=0", "stop=1", Lte::Wait),
        ("state=2", "state=3", Lte::Wait),
        ("t_first=1000", "t_first=0", Lte::Wait),
    ] {
        assert_eq!(lte(&good.replace(from, to), 99_000), expected, "{to}");
    }
}

#[test]
fn a_new_card_restarts_the_radio_once_and_always_switches_it_on_again() {
    assert_eq!(tray("SIM1 READY events=1\nSIM2 READY\n"), Some(true));
    assert_eq!(tray("SIM2 READY\nSIM1 CARD_NOT_PRESENT\n"), Some(false));
    assert_eq!(tray("SIM1 LOCK_PN\n"), Some(true));
    for unknown in ["", "SIM1", "SIM2 READY\n", "SIM1 INITIALIZING\n"] {
        assert_eq!(tray(unknown), None);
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
