// SPDX-License-Identifier: GPL-2.0-or-later
//! Verify the actual paired dispatcher over the private bus, including
//! discard-only frames which do not add a ModemManager SMS object.
use super::*;
use dbus::message::MatchRule;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

fn text(c: u8) -> String {
    format!("02010000001100000281000008622151214365000200{c:02x}")
}
// Reuse the synthetic sender and timestamp used throughout this suite.
// The header in text() has the PID at offset 11 and the DCS at 12.
fn indicator(dcs: u8, header: Option<(u8, u8)>) -> String {
    let mut pdu = text(b'V');
    assert_eq!(pdu.len(), 46);
    assert_eq!(&pdu[24..26], "08");
    pdu.replace_range(24..26, &format!("{dcs:02x}"));
    if let Some((kind, count)) = header {
        pdu.replace_range(14..16, "40");
        pdu.replace_range(40..42, &format!("07040102{kind:02x}{count:02x}"));
    } else if dcs == 0xc0 || dcs == 0xc8 {
        pdu.truncate(40);
        pdu.push_str("00");
    }
    pdu.replace_range(10..12, &format!("{:02x}", pdu.len() / 2 - 6));
    pdu
}
type Status = (bool, bool, i32);
type Rows = HashMap<Object<'static>, (Object<'static>, u32, u64, bool, bool, i32)>;
const UNKNOWN: Status = (false, false, -1);
const WAITING: Status = (true, true, -1);
const CLEAR: Status = (true, false, 0);

fn check(bus: &Connection, expected: [Status; 2]) -> [u64; 2] {
    let mm = bus.with_proxy(MM, ROOT, TIMEOUT);
    let (version, lines): (u32, Lines) = mm.method_call(AUTH, "GetMobileLines", ()).unwrap();
    let (policy,): (u32,) = mm.method_call(AUTH, "GetDataPreferencePolicy", ()).unwrap();
    assert_eq!(policy, 1);
    let (again, bound): (u32, Lines) = mm.method_call(AUTH, "GetMobileLines", ()).unwrap();
    assert_eq!(again, version);
    assert_eq!(bound, lines);
    // The local pair has two usable lines, no cellular IMS worker.
    let (api, reg): (u32, Lines) = mm
        .method_call(AUTH, "GetImsRegistration", ())
        .expect("registration not available");
    assert_eq!((api, reg.len()), (1, lines.len()));
    for (key, (sim, slot, epoch, _)) in &lines {
        assert_eq!(reg[key], (sim.clone(), *slot, *epoch, 0));
    }
    let (protocol, rows): (u32, Rows) = mm.method_call(AUTH, "GetVoicemail", ()).unwrap();
    assert_eq!((version, protocol), (1, 1));
    assert_eq!((lines.len(), rows.len()), (2, 2));
    std::array::from_fn(|i| {
        let key = Object::from(format!("{ROOT}/Modem/{i}"));
        let (sim, slot, epoch, known, waiting, count) = &rows[&key];
        let reference = &lines[&key];
        assert_eq!(
            (sim, *slot, *epoch),
            (&reference.0, reference.1, reference.2)
        );
        assert_eq!(*slot, (i + 1) as u32);
        assert_eq!((*known, *waiting, *count), expected[i]);
        *epoch
    })
}

fn receive(f: &Fixture, fd: &mut File, seq: u32, lane: u8, frame: &str) {
    let target = f.root.join("n084/inbox2");
    let put = |bytes: &[u8]| {
        let write = target.with_extension("writing");
        files::put(&write, bytes, 0o600);
        fs::rename(write, &target).unwrap();
    };
    put(format!("{seq} {lane} {frame}\n").as_bytes());
    read_one(fd, format!("{seq}\n").as_bytes());
    put(b"");
    quiet(fd);
}

fn process(bus: &Connection, count: &Arc<AtomicUsize>, expected: usize) {
    let t = Instant::now();
    while count.load(Ordering::Acquire) < expected && t.elapsed() < TIMEOUT {
        bus.process(Duration::from_millis(20)).unwrap();
    }
    let settle = Instant::now();
    while settle.elapsed() < Duration::from_millis(70) {
        bus.process(Duration::from_millis(10)).unwrap();
    }
    assert_eq!(count.load(Ordering::Acquire), expected);
}

#[test]
fn voicemail_on_paired_private_bus() {
    super::isolated::run(
        "invoke::voicemail::voicemail_on_paired_private_bus",
        exercise_voicemail,
    );
}

fn exercise_voicemail() {
    let f = fixture(761, true, None);
    let mut fifo = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(f.root.join("n084/inbox"))
        .unwrap();
    let mm = Worker::run(&mut selected(&f.image, &f.root), &f.root, "READY");
    // A desktop reader can start before this fixture's normal activation.
    // Observe read availability through the public extension only.
    let (observed_owner,): (String,) = daemon(&f.bus)
        .method_call(DBUS, "GetNameOwner", (MM,))
        .unwrap();
    let owner = observed_owner.clone();
    let changes = Arc::new(AtomicUsize::new(0));
    let observed = changes.clone();
    let watch = f
        .bus
        .add_match(
            MatchRule::new_signal(AUTH, "Changed"),
            move |(): (), _, message| {
                if message.sender().as_deref() == Some(owner.as_str())
                    && message.path().as_deref() == Some(ROOT)
                {
                    assert_eq!(message.iter_init().arg_type(), dbus::arg::ArgType::Invalid);
                    observed.fetch_add(1, Ordering::Release);
                }
                true
            },
        )
        .unwrap();
    let early: Result<(u32, Lines), dbus::Error> =
        f.bus
            .with_proxy(MM, ROOT, TIMEOUT)
            .method_call(AUTH, "GetMobileLines", ());
    assert!(early.is_err());
    let before: Result<(u32, Rows), dbus::Error> =
        f.bus
            .with_proxy(MM, ROOT, TIMEOUT)
            .method_call(AUTH, "GetVoicemail", ());
    assert!(before.is_err());
    // Both desktop reads require an established pairing. A version
    // request cannot activate it, change a line or create an object.
    let denied: Result<(u32,), dbus::Error> =
        f.bus
            .with_proxy(MM, ROOT, TIMEOUT)
            .method_call(AUTH, "GetDataPreferencePolicy", ());
    assert!(denied.is_err());
    process(&f.bus, &changes, 0);
    let _guard = activate(&f, &mm);
    let (_, objects) = snapshot(&f.bus);
    assert!(objects.is_empty());
    let initial = check(&f.bus, [UNKNOWN, UNKNOWN]);
    let (current_owner,): (String,) = daemon(&f.bus)
        .method_call(DBUS, "GetNameOwner", (MM,))
        .unwrap();
    assert!(current_owner == observed_owner);
    let deadline = Instant::now() + TIMEOUT;
    while changes.load(Ordering::Acquire) == 0 && Instant::now() < deadline {
        f.bus.process(Duration::from_millis(10)).unwrap();
    }
    assert!(
        changes.load(Ordering::Acquire) > 0,
        "PUBLIC_START missing Changed after denied reads became a verified pair on same owner"
    );
    check(&f.bus, [UNKNOWN, UNKNOWN]);
    process(&f.bus, &changes, 1);
    f.bus.remove_match(watch).unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let pending = count.clone();
    let rule = MatchRule::new_signal(AUTH, "VoicemailChanged");
    f.bus
        .add_match(rule, move |(): (), _, message| {
            assert_eq!(message.path().as_deref(), Some(ROOT));
            assert_eq!(message.iter_init().arg_type(), dbus::arg::ArgType::Invalid);
            pending.fetch_add(1, Ordering::Release);
            true
        })
        .unwrap();
    for (i, (lane, frame, expected, notices)) in [
        (0, indicator(0xc8, None), [WAITING, UNKNOWN], 1),
        (1, indicator(8, Some((0, 4))), [WAITING, (true, true, 4)], 2),
        (0, indicator(0xc8, None), [WAITING, (true, true, 4)], 2),
        (1, indicator(0xc0, None), [WAITING, CLEAR], 3),
        (
            1,
            indicator(8, Some((0, 255))),
            [WAITING, (true, true, 255)],
            4,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        receive(&f, &mut fifo, i as u32 + 1, lane, &frame);
        process(&f.bus, &count, notices);
        assert_eq!(check(&f.bus, expected), initial);
        assert!(snapshot(&f.bus).1.is_empty());
    }
    files::replace(&f.root);
    process(&f.bus, &count, 5);
    let after = check(&f.bus, [WAITING, UNKNOWN]);
    assert_eq!(after[0], initial[0]);
    assert!(after[1] > initial[1]);
    receive(&f, &mut fifo, 6, 0, &indicator(0xc0, None));
    process(&f.bus, &count, 6);
    check(&f.bus, [CLEAR, UNKNOWN]);
    receive(&f, &mut fifo, 7, 1, &text(b'X'));
    process(&f.bus, &count, 6);
    check(&f.bus, [CLEAR, UNKNOWN]);
    assert_eq!(snapshot(&f.bus).1.len(), 1);
    quiet(&mut fifo);
}
