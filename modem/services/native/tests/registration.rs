use a22x_telephony::registration::{
    BadRecord, Observer, Registration::*, Snapshot, Status, CS_GRACE_NS,
};

const CS: &str = "version=2 run_ns=58 channel=195 boundary=9 card_event=9 cs_event=16 ps_event=19 epoch=5 events=19 status=READY cs=6 ps=1 cs_act=3 ps_act=1\n";

fn change(line: &str, from: &str, to: &str) -> String {
    assert!(line.contains(from));
    line.replacen(from, to, 1)
}

#[test]
fn preview_cannot_start_cancel_or_backdate_an_observation() {
    let circuit = Snapshot::parse(CS.as_bytes()).unwrap();
    let packet = CS
        .replace("ps=1", "ps=6")
        .replace("ps_event=19", "ps_event=20")
        .replace("events=19", "events=20");
    let packet = Snapshot::parse(packet.as_bytes()).unwrap();
    let other = Snapshot::parse(change(CS, "run_ns=58", "run_ns=57").as_bytes()).unwrap();
    let mut observer = Observer::default();
    assert_eq!(observer.preview(0, circuit), Ok(Wait));
    let start = CS_GRACE_NS;
    let due = start + CS_GRACE_NS;
    assert_eq!(observer.observe_snapshot(start, circuit), Ok(Wait));
    assert_eq!(observer.preview(start - 1, circuit), Err(BadRecord::Clock));
    assert_eq!(observer.preview(due + 1, other), Err(BadRecord::Regression));
    assert_eq!(observer.preview(due + 2, packet), Ok(Packet));
    assert_eq!(observer.preview(due, circuit), Ok(Circuit));
    assert_eq!(observer.observe_snapshot(due - 1, circuit), Ok(Wait));
    assert_eq!(observer.observe_snapshot(due, circuit), Ok(Circuit));
    observer.interrupt();
    assert_eq!(observer.preview(due + 1, circuit), Ok(Wait));
    assert_eq!(
        observer.observe_snapshot(due + CS_GRACE_NS + 1, circuit),
        Ok(Wait)
    );
}

#[test]
fn parsed_and_raw_observations_share_the_clock_and_card_guard() {
    let mut observer = Observer::default();
    let sample = Snapshot::parse(CS.as_bytes()).unwrap();
    assert_eq!(observer.observe_snapshot(3, sample), Ok(Wait));
    assert_eq!(
        observer.observe(CS_GRACE_NS + 3, CS.as_bytes()),
        Ok(Circuit)
    );
    assert_eq!(observer.observe_snapshot(1, sample), Err(BadRecord::Clock));
    assert_eq!(observer.observe_snapshot(CS_GRACE_NS + 4, sample), Ok(Wait));
    let stale = change(CS, "run_ns=58", "run_ns=57");
    let stale = Snapshot::parse(stale.as_bytes()).unwrap();
    assert_eq!(
        observer.observe_snapshot(2 * CS_GRACE_NS + 4, stale),
        Err(BadRecord::Regression)
    );
    assert_eq!(observer.observe(3 * CS_GRACE_NS, CS.as_bytes()), Ok(Wait));
    assert_eq!(
        observer.observe(3 * CS_GRACE_NS + 1, b""),
        Err(BadRecord::Format)
    );
    assert_eq!(observer.observe_snapshot(4 * CS_GRACE_NS, sample), Ok(Wait));
}

#[test]
fn full_frame_or_no_frame() {
    let sample = Snapshot::parse(CS.as_bytes()).unwrap();
    assert_eq!(sample.status(), Status::Ready);
    assert_eq!(sample.key().card_event, 9);
    assert!(sample.cs().unwrap().registered());
    assert!(!sample.ps().unwrap().registered());
    for end in 0..CS.len() {
        assert!(Snapshot::parse(&CS.as_bytes()[..end]).is_err());
    }
    for (from, to) in [
        ("=2 ", "=1 "),
        ("195", "196"),
        ("=58", "=058"),
        ("=58", "=0"),
        ("=58", "=18446744073709551615"),
        ("=58", "=18446744073709551616"),
        ("=58", "=+58"),
        ("=58", "=58 "),
        ("=58", "=58\r"),
        ("READY", "ready"),
        ("READY", "LOCKED"),
        ("READY", "PIN_REQUIRED"),
        ("READY", "NEW_STATUS"),
        ("card_event=9", "card_event=16"),
        ("card_event=9", "card_event=8"),
        ("cs_event=16", "cs_event=19"),
        ("cs_event=16", "cs_event=9"),
        ("cs_event=16", "cs_event=0"),
        ("ps_event=19", "ps_event=20"),
        ("events=19", "events=18446744073709551615"),
        ("epoch=5", "epoch=10"),
        ("cs=6", "cs=-1"),
        ("cs=6", "cs=256"),
        ("ps_act=1", "ps_act=-1"),
        ("\n", "\r\n"),
        ("\n", "\n\n"),
        ("act=3", "act=３"),
    ] {
        assert!(
            Snapshot::parse(change(CS, from, to).as_bytes()).is_err(),
            "{from:?} -> {to:?}"
        );
    }
    assert!(Snapshot::parse(&[0xff; 513]).is_err());
}

#[test]
fn initial_and_locked_states() {
    let initial = b"version=2 run_ns=1 channel=195 boundary=0 card_event=0 cs_event=0 ps_event=0 epoch=0 events=0 status=NO_REPORT cs=-1 ps=-1 cs_act=-1 ps_act=-1\n";
    let pin = b"version=2 run_ns=1 channel=195 boundary=1 card_event=1 cs_event=0 ps_event=0 epoch=1 events=1 status=PIN_REQUIRED cs=-1 ps=-1 cs_act=-1 ps_act=-1\n";
    let first = Snapshot::parse(initial).unwrap();
    let second = Snapshot::parse(pin).unwrap();
    assert!(second.follows(first));
    assert!(!first.follows(second));
    assert_eq!(second.status(), Status::Pin);
    let mut observer = Observer::default();
    assert_eq!(observer.observe(0, initial), Ok(Wait));
    assert_eq!(observer.observe(u64::MAX, pin), Ok(Wait));
}

#[test]
fn event_reset_requires_evidence() {
    let old = Snapshot::parse(CS.as_bytes()).unwrap();
    let missing = "version=2 run_ns=58 channel=195 boundary=9 card_event=9 cs_event=0 ps_event=0 epoch=5 events=20 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1\n";
    let cleared = Snapshot::parse(missing.as_bytes()).unwrap();
    assert!(cleared.follows(old));
    let reused = change(missing, "events=20", "events=19");
    assert!(!Snapshot::parse(reused.as_bytes()).unwrap().follows(old));
    let mixed = change(missing, "card_event=9", "card_event=20");
    assert!(!Snapshot::parse(mixed.as_bytes()).unwrap().follows(old));
    let large = change(missing, "events=20", "events=18446744073709551614");
    let last = Snapshot::parse(large.as_bytes()).unwrap();
    assert!(last.follows(last));
    assert!(!cleared.follows(last));
}

#[test]
fn registration_requires_same_card_and_monotonic_time() {
    let mut observer = Observer::default();
    assert_eq!(observer.observe(0, CS.as_bytes()), Ok(Wait));
    assert_eq!(observer.observe(CS_GRACE_NS - 1, CS.as_bytes()), Ok(Wait));
    assert_eq!(observer.observe(CS_GRACE_NS, CS.as_bytes()), Ok(Circuit));
    assert_eq!(observer.observe(1, CS.as_bytes()), Err(BadRecord::Clock));
    assert_eq!(observer.observe(CS_GRACE_NS, CS.as_bytes()), Ok(Wait));
    let bad = change(CS, "cs=6", "cs=2");
    assert_eq!(
        observer.observe(CS_GRACE_NS + 1, bad.as_bytes()),
        Err(BadRecord::Regression)
    );
    let changed = change(CS, "run_ns=58", "run_ns=59");
    assert_eq!(
        observer.observe(CS_GRACE_NS * 2, changed.as_bytes()),
        Err(BadRecord::Regression)
    );
    assert_eq!(observer.observe(CS_GRACE_NS * 2, CS.as_bytes()), Ok(Wait));
    let new = b"version=2 run_ns=58 channel=195 boundary=20 card_event=20 cs_event=21 ps_event=22 epoch=6 events=22 status=READY cs=6 ps=1 cs_act=3 ps_act=1\n";
    assert_eq!(observer.observe(CS_GRACE_NS * 3, new), Ok(Wait));
    let ps = b"version=2 run_ns=58 channel=195 boundary=20 card_event=20 cs_event=21 ps_event=23 epoch=6 events=23 status=READY cs=6 ps=6 cs_act=3 ps_act=33\n";
    assert_eq!(observer.observe(CS_GRACE_NS * 3, ps), Ok(Packet));
}

#[test]
fn broken_cs_evidence_resets_the_grace_period() {
    let mut observer = Observer::default();
    let lost = b"version=2 run_ns=58 channel=195 boundary=9 card_event=9 cs_event=20 ps_event=19 epoch=5 events=20 status=READY cs=1 ps=1 cs_act=3 ps_act=1\n";
    let back = b"version=2 run_ns=58 channel=195 boundary=9 card_event=9 cs_event=21 ps_event=19 epoch=5 events=21 status=READY cs=6 ps=1 cs_act=3 ps_act=1\n";
    assert_eq!(observer.observe(0, CS.as_bytes()), Ok(Wait));
    assert_eq!(observer.observe(CS_GRACE_NS - 1, lost), Ok(Wait));
    assert_eq!(observer.observe(CS_GRACE_NS, back), Ok(Wait));
    assert_eq!(observer.observe(CS_GRACE_NS * 2, back), Ok(Circuit));
    observer.interrupt();
    assert_eq!(observer.observe(CS_GRACE_NS * 2, back), Ok(Wait));
}
