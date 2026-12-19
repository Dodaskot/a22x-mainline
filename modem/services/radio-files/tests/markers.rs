mod support;
use a22x_radio_core::{Event, Ims, Intent as RadioIntent, Request, State, Update};
use a22x_radio_files::*;
use std::fs::{self, File, OpenOptions, Permissions};
use std::os::unix::fs::{symlink, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use support::Stage;

const A: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const B: Binding = Binding {
    slot: Slot::Two,
    generation: 1,
};
const NEW: Binding = Binding { generation: 2, ..A };
const DATA: &str = "a22x-data-off";
const FLIGHT: &str = "a22x-radio-off";
const DISABLE: Intent = Intent::Data(DataChange::Disable);
const ENABLE: Intent = Intent::Data(DataChange::Enable);
const OFF: Intent = Intent::Flight(Power::Off);
const ON: Intent = Intent::Flight(Power::On);

fn empty(path: &Path) -> File {
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .unwrap()
}

fn observe(files: &Files, at: u64) -> Snapshot {
    files
        .snapshot(at, at - 2, true, false, DataChange::None)
        .unwrap()
}

fn exact(path: &Path) {
    let m = fs::symlink_metadata(path).unwrap();
    assert!(m.is_file());
    assert_eq!(m.mode() & 0o7777, 0o600);
    assert_eq!(m.nlink(), 1);
    assert_eq!(m.len(), 0);
}

#[test]
fn data_and_flight_markers_feed_real_radio_core_independently() {
    let stage = Stage::new();
    let mut files = Files::open(stage.directory()).unwrap();
    let mut policy = State::default();
    files.bind(A).unwrap();
    let start = files
        .snapshot(10, 8, false, false, DataChange::None)
        .unwrap();
    assert!(!start.data_off);
    assert_eq!(start.radio, Power::On);
    assert!(!start.blocked && !start.idle);
    policy.observe(A, 10, Event::Sample(start)).unwrap();
    assert_eq!(files.apply(A, 1, 10, DISABLE), Ok(Outcome::Confirmed));
    exact(&stage.root.join(DATA));
    assert!(!stage.root.join(FLIGHT).exists());
    let data = files
        .snapshot(11, 9, true, false, DataChange::Disable)
        .unwrap();
    assert!(data.data_off);
    policy.observe(A, 11, Event::Sample(data)).unwrap();
    assert_eq!(
        files.snapshot(11, 9, true, false, DataChange::Disable),
        Err(Error::Stale)
    );
    let flight = Request::Flight {
        ims: Ims::Down,
        automatic_second: true,
    };
    assert!(matches!(
        policy.prepare(A, 80, 11, flight),
        Ok(RadioIntent::Switch {
            power: Power::Off,
            ..
        })
    ));
    // Independent synthetic confirmation provided by the test owner.
    observe(&files, 12);
    assert_eq!(files.apply(A, 2, 12, OFF), Ok(Outcome::Confirmed));
    exact(&stage.root.join(FLIGHT));
    let event = Event::Result {
        serial: 80,
        outcome: Outcome::Confirmed,
    };
    assert!(matches!(
        policy.observe(A, 12, event),
        Ok(Update::FlightChanged { .. })
    ));
    files.interrupt(A).unwrap();
    files.bind(NEW).unwrap();
    let off = observe(&files, 13);
    assert!(off.data_off);
    assert_eq!(off.radio, Power::Off);
    assert_eq!(files.apply(NEW, 3, 13, ENABLE), Ok(Outcome::Confirmed));
    let enabled = files
        .snapshot(14, 12, false, true, DataChange::Enable)
        .unwrap();
    assert!(!enabled.data_off);
    assert_eq!(enabled.radio, Power::Off);
    assert_eq!(files.apply(NEW, 4, 14, ON), Ok(Outcome::Confirmed));
    assert_eq!(observe(&files, 15).radio, Power::On);
    assert_eq!(fs::read_dir(&stage.root).unwrap().count(), 0);
}

#[test]
fn no_implicit_slot_and_no_cross_generation_receipt() {
    let stage = Stage::new();
    let mut files = Files::open(stage.directory()).unwrap();
    assert_eq!(
        files.bind(Binding { generation: 0, ..A }),
        Err(Error::Stale)
    );
    assert_eq!(files.apply(A, 1, 10, DISABLE), Err(Error::Stale));
    files.bind(A).unwrap();
    files.bind(B).unwrap();
    observe(&files, 10);
    assert_eq!(files.apply(B, 1, 10, OFF), Err(Error::InvalidIntent));
    observe(&files, 11);
    assert_eq!(files.apply(A, 2, 11, DISABLE), Ok(Outcome::Confirmed));
    files.bind(NEW).unwrap();
    assert_eq!(
        files.snapshot(12, 10, true, false, DataChange::Disable),
        Err(Error::Stale)
    );
    assert_eq!(files.bind(A), Err(Error::Stale));
    assert_eq!(files.interrupt(A), Err(Error::Stale));
    observe(&files, 13);
    assert_eq!(files.apply(B, 3, 13, ENABLE), Ok(Outcome::Confirmed));
    files.interrupt(B).unwrap();
    assert_eq!(files.bind(B), Err(Error::Stale));
    observe(&files, 14);
    assert_eq!(
        files.apply(Scope::Global, 4, 14, DISABLE),
        Ok(Outcome::Confirmed)
    );
    assert_eq!(files.apply(NEW, 4, 14, ENABLE), Err(Error::Stale));
}

#[test]
fn clock_and_observation_are_checked_before_any_change() {
    let stage = Stage::new();
    let mut files = Files::open(stage.directory()).unwrap();
    assert_eq!(
        files.apply(Scope::Global, 1, 12, DISABLE),
        Err(Error::Stale)
    );
    observe(&files, 20);
    assert_eq!(
        files.apply(Scope::Global, 2, 21, DISABLE),
        Err(Error::Clock)
    );
    assert_eq!(
        files.snapshot(21, 22, false, true, DataChange::None),
        Err(Error::Clock)
    );
    assert_eq!(
        files.snapshot(21, 17, false, true, DataChange::None),
        Err(Error::Clock)
    );
    assert_eq!(
        files.snapshot(19, 18, false, true, DataChange::None),
        Err(Error::Clock)
    );
    observe(&files, 22);
    assert_eq!(
        files.apply(Scope::Global, 3, 22, Intent::Data(DataChange::None)),
        Err(Error::InvalidIntent)
    );
    observe(&files, 23);
    assert_eq!(
        files.apply(Scope::Global, 4, 23, ENABLE),
        Err(Error::NoChange)
    );
    assert_eq!(files.uncertain(), None);
    assert!(!stage.root.join(DATA).exists());
}

#[test]
fn rejects_symlinks_hardlinks_nonempty_wrong_mode_and_nondirectory_roots() {
    for name in [DATA, FLIGHT] {
        let stage = Stage::new();
        let marker = stage.root.join(name);
        let target = stage.root.join("ordinary");
        let file = empty(&target);
        assert!(matches!(Files::open(file), Err(Error::Root)));
        symlink(&target, &marker).unwrap();
        assert!(matches!(Files::open(stage.directory()), Err(Error::Marker)));
        fs::remove_file(&marker).unwrap();
        fs::hard_link(&target, &marker).unwrap();
        assert!(matches!(Files::open(stage.directory()), Err(Error::Marker)));
        fs::remove_file(&marker).unwrap();
        fs::create_dir(&marker).unwrap();
        assert!(matches!(Files::open(stage.directory()), Err(Error::Marker)));
        fs::remove_dir(&marker).unwrap();
        empty(&marker);
        for mode in [0o400, 0o644, 0o700] {
            fs::set_permissions(&marker, Permissions::from_mode(mode)).unwrap();
            assert!(matches!(Files::open(stage.directory()), Err(Error::Marker)));
        }
        fs::set_permissions(&marker, Permissions::from_mode(0o600)).unwrap();
        fs::write(&marker, b"x").unwrap();
        assert!(matches!(Files::open(stage.directory()), Err(Error::Marker)));
        exact(&target);
    }
}

#[test]
fn changed_parent_or_substituted_marker_aborts_without_unlink() {
    let stage = Stage::new();
    let marker = stage.root.join(DATA);
    empty(&marker);
    let mut files = Files::open(stage.directory()).unwrap();
    observe(&files, 20);
    fs::rename(&marker, stage.root.join("prior")).unwrap();
    empty(&marker);
    assert_eq!(
        files.apply(Scope::Global, 1, 20, ENABLE),
        Err(Error::Changed)
    );
    exact(&marker);
    observe(&files, 21);
    fs::set_permissions(&stage.root, Permissions::from_mode(0o750)).unwrap();
    assert!(matches!(Files::open(stage.directory()), Err(Error::Root)));
    assert_eq!(files.apply(Scope::Global, 2, 21, ENABLE), Err(Error::Root));
    assert_eq!(files.uncertain(), None);
    exact(&marker);
    fs::set_permissions(&stage.root, Permissions::from_mode(0o700)).unwrap();
    observe(&files, 22);
    fs::remove_file(&marker).unwrap();
    symlink(stage.root.join("prior"), &marker).unwrap();
    assert_eq!(
        files.apply(Scope::Global, 3, 22, ENABLE),
        Err(Error::Marker)
    );
    assert!(marker.is_symlink());
    exact(&stage.root.join("prior"));
}

#[test]
fn descriptor_stays_in_the_supplied_private_directory() {
    let stage = Stage::new();
    let a = stage.root.join("original");
    let b = stage.root.join("moved");
    fs::DirBuilder::new().create(&a).unwrap();
    fs::set_permissions(&a, Permissions::from_mode(0o700)).unwrap();
    let mut files = Files::open(File::open(&a).unwrap()).unwrap();
    fs::rename(&a, &b).unwrap();
    fs::create_dir(&a).unwrap();
    observe(&files, 12);
    assert_eq!(
        files.apply(Scope::Global, 1, 12, DISABLE),
        Ok(Outcome::Confirmed)
    );
    exact(&b.join(DATA));
    assert!(!a.join(DATA).exists());
    fs::remove_file(b.join(DATA)).unwrap();
    fs::remove_dir(&b).unwrap();
    assert_eq!(
        files.snapshot(13, 11, true, false, DataChange::None),
        Err(Error::Root)
    );
}

#[test]
fn disabling_data_after_a_preexisting_block_does_not_signal_flight() {
    let stage = Stage::new();
    let mut files = Files::open(stage.directory()).unwrap();
    let mut policy = State::default();
    files.bind(A).unwrap();
    policy
        .observe(A, 10, Event::Sample(observe(&files, 10)))
        .unwrap();
    assert_eq!(files.apply(A, 1, 10, DISABLE), Ok(Outcome::Confirmed));
    let now = 12_000_000_010;
    let data = files
        .snapshot(now, now - 2, true, true, DataChange::Disable)
        .unwrap();
    policy.observe(A, now, Event::Sample(data)).unwrap();
    let flight = Request::Flight {
        ims: Ims::Down,
        automatic_second: true,
    };
    assert_eq!(policy.prepare(A, 80, now, flight), Ok(RadioIntent::Idle));
    exact(&stage.root.join(DATA));
    assert!(!stage.root.join(FLIGHT).exists());
}

#[test]
fn an_old_data_receipt_cannot_be_forged_after_an_ordinary_poll() {
    let stage = Stage::new();
    let mut files = Files::open(stage.directory()).unwrap();
    observe(&files, 10);
    files.apply(Scope::Global, 1, 10, DISABLE).unwrap();
    assert!(observe(&files, 11).data_off);
    assert_eq!(
        files.snapshot(12, 10, true, false, DataChange::Disable),
        Err(Error::Stale)
    );
    observe(&files, 13);
    files.apply(Scope::Global, 2, 13, ENABLE).unwrap();
    empty(&stage.root.join(FLIGHT));
    assert_eq!(
        files.snapshot(14, 12, true, false, DataChange::Enable),
        Err(Error::Changed)
    );
    assert_eq!(
        files.snapshot(14, 12, true, false, DataChange::Enable),
        Err(Error::Stale)
    );
}
