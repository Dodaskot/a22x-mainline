// SPDX-License-Identifier: GPL-2.0-or-later
//! Files and D-Bus arguments only. No modem node is opened.
use super::*;
use std::{
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    sync::atomic::{AtomicU32, Ordering},
};

struct Root(PathBuf);
impl Root {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "a22x-controls-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(path.join(NODES)).unwrap();
        fs::create_dir_all(path.join("run")).unwrap();
        fs::create_dir_all(path.join("var/lib/a22x-modem")).unwrap();
        Self(path)
    }
    fn node(&self, name: &str, mode: u32) -> PathBuf {
        let path = self.0.join(NODES).join(name);
        fs::write(&path, b"").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }
    fn uid(&self) -> u32 {
        self.0.metadata().unwrap().uid()
    }
}
impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_code_goes_only_into_the_private_node_itself() {
    let root = Root::new();
    let (dir, uid) = (&root.0, root.uid());
    let path = root.node(VERIFY, 0o200);
    assert_eq!(write_node(dir, uid, VERIFY, b"0000"), Ok(true));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"0000");
    assert_eq!(write_node(dir, uid, VERIFY, b"1111"), Err(Error::Rejected));
    assert_eq!(write_node(dir, uid + 1, VERIFY, b""), Err(Error::Rejected));
    fs::remove_file(&path).unwrap();
    assert!(write_node(dir, uid, VERIFY, b"1111").is_err());
    let other = root.node("other", 0o200);
    symlink(&other, &path).unwrap();
    assert!(write_node(dir, uid, VERIFY, b"1111").is_err());
    assert_eq!(other.metadata().unwrap().len(), 0);
}

#[test]
fn markers_and_the_saved_choice_are_whole() {
    let root = Root::new();
    let marker = root.0.join(RADIO_OFF);
    for present in [true, true, false, false] {
        mark(&marker, present).unwrap();
        assert_eq!(marker.exists(), present);
    }
    mark(&marker, true).unwrap();
    assert_eq!(marker.metadata().unwrap().mode() & 0o7777, 0o600);
    let file = root.0.join(NETWORKS);
    for modes in [[14, 30], [30, 30], [2, 6]] {
        save_networks(&file, modes).unwrap();
        let text = fs::read_to_string(&file).unwrap();
        assert_eq!(text, format!("{} {}\n", modes[0], modes[1]));
        assert_eq!(
            crate::admission::service::parse_networks(text.as_bytes()),
            Some(modes)
        );
    }
    assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn only_whole_decimal_codes_leave_a_message() {
    let call =
        |method: &str| Message::new_method_call("a.b", "/", crate::bus::SIM, method).unwrap();
    assert!(codes(&call("SendPin").append1("1234"), "SendPin").is_some());
    for bad in ["", "123", "123456789", "12 4", "+123"] {
        assert!(codes(&call("SendPin").append1(bad), "SendPin").is_none());
        assert!(codes(&call("EnablePin").append2(bad, true), "EnablePin").is_none());
    }
    assert!(codes(&call("SendPuk").append2("12345678", "0000"), "SendPuk").is_some());
    assert!(codes(&call("SendPuk").append2("1234567", "0000"), "SendPuk").is_none());
    assert!(codes(&call("SendPuk").append2("12345678", "000"), "SendPuk").is_none());
    assert!(codes(&call("EnablePin").append2("1234", false), "EnablePin").is_some());
    assert!(codes(&call("ChangePin").append2("1234", "4321"), "ChangePin").is_none());
    assert!(codes(&call("SendPin").append1(1234u32), "SendPin").is_none());
}

#[test]
fn saved_networks_old_and_per_sim_forms() {
    use crate::admission::service::parse_networks as parse;
    assert_eq!(parse(b"30\n"), Some([30, 30]));
    assert_eq!(parse(b"14"), Some([14, 14]));
    assert_eq!(parse(b"2 30\n"), Some([2, 30]));
    assert_eq!(parse(b"30 14"), Some([30, 14]));
    for bad in [
        &b""[..],
        b"\n",
        b"1\n",
        b"31\n",
        b"030\n",
        b"30 7\n",
        b"30  14\n",
        b"30 14 2\n",
        b" 30\n",
        b"30\n\n",
        b"-2\n",
    ] {
        assert_eq!(parse(bad), None, "{bad:?}");
    }
}

#[test]
fn each_sim_gets_its_narrower_choice_once_unless_the_pair_sets_both() {
    use Slot::{One, Two};
    let pair = |saved, data| startup_networks(saved, data);
    // The mode pair gives 5G to the data SIM and LTE to the other one.
    for saved in [[30, 30], [30, 14]] {
        assert!(pair(saved, One).is_empty());
    }
    assert!(pair([14, 30], Two).is_empty());
    assert_eq!(pair([30, 2], One), [(Two, Networks::Only2g)]);
    assert_eq!(
        pair([6, 30], One),
        [(One, Networks::Upto3g), (Two, Networks::Upto4g)]
    );
    assert_eq!(
        pair([14, 6], Two),
        [(One, Networks::Upto4g), (Two, Networks::Upto3g)]
    );
}

/// Image em: with VoLTE registered the profile work never stops, and every
/// mode change was refused at once. Now each waits for its turn: applied
/// while the modem is at rest (a registered client counts as at rest),
/// given up with a clear error after 20 s, refused in flight mode.
#[test]
fn a_mode_change_waits_for_its_turn_instead_of_a_refusal() {
    const S: u64 = 1_000_000_000;
    // Busy for a while (a command or call open), then at rest.
    assert_eq!(mode_turn(0, S, false, false), ModeTurn::Wait);
    assert_eq!(mode_turn(0, 5 * S, false, true), ModeTurn::Apply);
    assert_eq!(mode_turn(0, 20 * S, false, false), ModeTurn::Expired);
    assert_eq!(mode_turn(0, 20 * S, false, true), ModeTurn::Expired);
    assert_eq!(mode_turn(0, S, true, true), ModeTurn::RadioOff);
    // Two calls, SIM2 then SIM1: the queue answers them in that order, one
    // per turn; the second waits while the module still takes the first.
    let mut queue: std::collections::VecDeque<(Slot, u32)> =
        [(Slot::Two, 30), (Slot::One, 14)].into();
    let mut applied = vec![];
    let mut module_free = [true, false, true];
    for turn in 0..3 {
        let Some(&(slot, mask)) = queue.front() else {
            break;
        };
        if mode_turn(0, turn * S, false, true) == ModeTurn::Apply && module_free[turn as usize] {
            applied.push((slot, mask));
            queue.pop_front();
        }
        module_free[turn as usize] = false;
    }
    assert_eq!(applied, [(Slot::Two, 30), (Slot::One, 14)]);
}

/// Image en: every deferred SetCurrentModes aborted MM, because its reply
/// was built from a copy with serial 0. On a private bus: the kept call
/// answers the caller's serial, with a method return and with an error.
#[test]
fn a_deferred_reply_answers_the_callers_own_serial() {
    use dbus::MessageType;
    let bus = crate::startup_tests::Fixture::new().unwrap();
    let wait = |c: &dbus::blocking::Connection, kind: MessageType| -> Message {
        let stop = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            assert!(std::time::Instant::now() < stop, "nothing arrived");
            c.channel()
                .read_write(Some(Duration::from_millis(20)))
                .unwrap();
            if let Some(m) = c.channel().pop_message() {
                if m.msg_type() == kind {
                    return m;
                }
            }
        }
    };
    let call = |mask: u32| {
        Message::new_method_call(
            &*bus.owner.unique_name(),
            "/org/freedesktop/ModemManager1/Modem/0",
            crate::bus::MODEM,
            "SetCurrentModes",
        )
        .unwrap()
        .append1((mask, 0u32))
    };
    for answer_ok in [true, false] {
        let sent = bus.observer.channel().send(call(14)).unwrap();
        bus.observer.channel().flush();
        let received = wait(&bus.owner, MessageType::MethodCall);
        // The fault itself: a plain copy has no serial to answer.
        assert!(received.duplicate().unwrap().get_serial().is_none());
        let kept = keep(&received).unwrap();
        drop(received);
        let reply = if answer_ok {
            kept.method_return()
        } else {
            crate::bus::refused("InProgress", "the modem stayed busy").to_message(&kept)
        };
        bus.owner.channel().send(reply).unwrap();
        bus.owner.channel().flush();
        let kind = if answer_ok {
            MessageType::MethodReturn
        } else {
            MessageType::Error
        };
        let back = wait(&bus.observer, kind);
        assert_eq!(back.get_reply_serial(), Some(sent));
        // The NM reply parked by recovery is matched by its reply serial,
        // which a copy keeps; it is never answered, so it needs no serial.
        assert_eq!(back.duplicate().unwrap().get_reply_serial(), Some(sent));
    }
}

#[test]
fn a_start_never_issues_one_unverified_nr_command() {
    for one in [2, 6, 14, 30] {
        for two in [2, 6, 14, 30] {
            let pair = [one, two];
            for slot in Slot::ALL {
                let startup = startup_networks(pair, slot);
                assert!(startup
                    .iter()
                    .all(|(_, n)| Some(*n) != Networks::from_mask(30)));
                assert_eq!(startup.is_empty(), pair.iter().all(|n| *n >= 14));
            }
        }
    }
}

#[test]
fn the_only_card_gets_its_own_choice_after_a_start() {
    for slot in Slot::ALL {
        for other in [2, 6, 14, 30] {
            for wanted in [2, 6, 14, 30] {
                let mut saved = [other; 2];
                saved[slot as usize] = wanted;
                // All networks is what the modem starts with.
                let expected = Networks::from_mask(wanted).filter(|_| wanted != 30);
                assert_eq!(lone_networks(saved, slot), expected.map(|n| (slot, n)));
            }
        }
    }
}

#[test]
fn changing_data_preserves_both_choices_and_commits_no_unverified_readback() {
    let mut m = crate::modes::Controller::default();
    m.choose(Slot::Two, 30, 30);
    m.choose(Slot::One, 14, 14);
    m.restore([30, 30]);
    m.follow_data();
    for slot in Slot::ALL {
        let shown = m.shown(Some(slot));
        assert_eq!(shown[slot as usize], (30, 0));
        assert_eq!(shown[1 - slot as usize], (14, 0));
        assert_eq!(m.values(), [(0, 0); 2]);
    }
}

#[test]
fn first_hint_needs_an_unambiguous_unused_receipt() {
    let root = Root::new();
    let node = root.node("data_start_v1", 0o600);
    let known = "version=1 staged=1 closed=1 taken=0 rolled1=0 rolled2=0 reassigned1=0 reassigned2=0 denied1=0 denied2=0 early=0 early_ms=0";
    let check = |row: &str| {
        fs::set_permissions(&node, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&node, row).unwrap();
        fs::set_permissions(&node, fs::Permissions::from_mode(0o400)).unwrap();
        first_unused(&root.0, root.uid()).is_some()
    };
    assert!(check(&format!("{known}\n")));
    assert!(check(&format!(
        "{known} first_reason=7 first_age_ms=1234\n"
    )));
    for staged in [0, 1] {
        for closed in [0, 1] {
            for taken in [0, 1] {
                let row = format!("version=1 staged={staged} closed={closed} taken={taken}\n");
                assert_eq!(check(&row), (staged, closed, taken) == (1, 1, 0));
            }
        }
    }
    for raw in [
        known.to_owned(),
        format!("{known}\n\n"),
        format!("{known} taken=0\n"),
        format!("{known} staged=0\n"),
        format!("{known} side=1 side=1\n"),
        format!("{known} broken\n"),
        format!("{known} side=-1\n"),
        format!("{known} extra={}\n", "1".repeat(513)),
        format!("{}\n", known.replace("version=1", "version=2")),
        format!("{}\n", known.replace("closed=1 ", "")),
        format!("{}\n", known.replace("taken=0", "taken=00")),
    ] {
        assert!(!check(&raw));
    }
    fs::set_permissions(&node, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(first_unused(&root.0, root.uid()).is_none());
    fs::remove_file(&node).unwrap();
    assert!(first_unused(&root.0, root.uid()).is_none());
}

#[test]
fn a_present_session_still_blocks_automatic_apn_replacement() {
    let blank = "type=0x06 apn= auth=0x00 user_len=0 pass_len=0 pending=0 set=0 reopen=0\n";
    let mut access = AccessPoint::default();
    for seconds in 0..=120 {
        assert!(access.default_stands(blank, true, true, seconds * 1_000_000_000));
    }
    let lost = 121_000_000_000;
    assert!(access.default_stands(blank, true, false, lost));
    assert!(access.default_stands(blank, true, false, lost + 4_999_999_999));
    assert!(!access.default_stands(blank, true, false, lost + 5_000_000_000));
    assert!(access.default_stands(blank, true, true, lost + 5_000_000_001));
}

#[test]
fn boot_cap_dual_uses_the_pair_without_an_unverified_set() {
    for slot in Slot::ALL {
        let i = slot as usize;
        for peer in [14, 30] {
            let mut saved = [peer; 2];
            saved[i] = 14;
            assert!(startup_networks(saved, slot).is_empty());
        }
    }
}

#[test]
fn session_counters_come_from_one_moment() {
    let root = Root::new();
    let uid = root.uid();
    let row = "v=1 reopen=0\nlane=0 phase=5 cfg4=0 cfg6=1 ra=4\nsame6=867 v4=3\n";
    assert!(data_path(&root.0, uid, Slot::One).is_none());
    let node = root.node(DATA_PATH, 0o600);
    fs::write(&node, row).unwrap();
    fs::set_permissions(&node, fs::Permissions::from_mode(0o400)).unwrap();
    assert!(data_path(&root.0, uid, Slot::One).is_none());
    let file = root.0.join(RECEIVED);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "3\n").unwrap();
    assert!(data_path(&root.0, uid, Slot::One).is_some());
    assert!(data_path(&root.0, uid + 1, Slot::One).is_none());
    fs::write(&file, "\n").unwrap();
    assert!(data_path(&root.0, uid, Slot::One).is_none());
}

/// The time runs for each card, and ends with its registration.
#[test]
fn a_new_card_has_a_limited_time_to_register() {
    let card = |generation| {
        Some(Binding {
            slot: Slot::Two,
            generation,
        })
    };
    let mut here = None;
    assert!(!arrives(&mut here, None, false, 5));
    assert!(arrives(&mut here, card(1), false, 10));
    assert!(arrives(&mut here, card(1), false, 9 + REGISTERS_NS));
    assert!(!arrives(&mut here, card(1), false, 10 + REGISTERS_NS));
    // A loss much later is no arrival.
    assert!(!arrives(&mut here, card(1), true, 11 + REGISTERS_NS));
    assert!(!arrives(&mut here, card(1), false, 12 + REGISTERS_NS));
    let later = 20 + REGISTERS_NS;
    assert!(arrives(&mut here, card(2), false, later));
    assert!(!arrives(&mut here, card(2), true, later + 1));
    assert!(!arrives(&mut here, None, false, later + 2));
}
