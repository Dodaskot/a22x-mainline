// SPDX-License-Identifier: GPL-2.0-or-later
//! Isolated directories only. No test calls the fixed system entry point.
use super::*;
use std::{
    ffi::OsStr,
    fs::{self, DirBuilder, OpenOptions, Permissions},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
    },
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

const MM: &str = "var/lib/a22x-mm-native";
const INBOX: &str = "var/lib/a22x-mm-native/inbox.v1";
const DIRS: [&str; 8] = [
    "run",
    "var",
    "var/lib",
    MM,
    INBOX,
    "var/lib/a22x-sms",
    "run/a22x-ofono-native",
    "var/lib/a22x-ofono-native",
];
const RECORDS: [&str; 6] = [
    "var/lib/a22x-mm-native/pending.",
    "var/lib/a22x-mm-native/inbox.v1/.unrecognized",
    "var/lib/a22x-sms/confirming.v1",
    "var/lib/a22x-sms/archive-pending.v1",
    "run/a22x-ofono-native/prepared.v1",
    "var/lib/a22x-ofono-native/active.v1",
];

fn directory(path: &Path) {
    DirBuilder::new().mode(0o700).create(path).unwrap();
}

fn empty(path: &Path) {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o000)
        .open(path)
        .unwrap();
}

struct Lab {
    path: PathBuf,
    uid: u32,
}

impl Lab {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("guard-test-{}-{id}", std::process::id()));
        directory(&path);
        let uid = path.symlink_metadata().unwrap().uid();
        Self { path, uid }
    }

    fn full() -> Self {
        let lab = Self::new();
        for name in DIRS {
            directory(&lab.path.join(name));
        }
        lab
    }

    fn snapshot(&self) -> Result<Guards> {
        capture_at(&self.path, self.uid)
    }

    fn walk(&self) -> Walk {
        Walk::read(&self.path, self.uid).unwrap()
    }

    fn move_aside(&self, name: &str) -> PathBuf {
        let path = self.path.join(name);
        let saved = path.with_file_name("previous");
        assert_eq!(
            saved.symlink_metadata().unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
        fs::rename(&path, &saved).unwrap();
        saved
    }
}

fn expected(bits: u8, value: Mark) -> Guards {
    let pick = |flag| {
        if bits & flag != 0 {
            value
        } else {
            Mark::Absent
        }
    };
    Guards {
        mm_pending: pick(1),
        inbox_entry: pick(2),
        confirming: pick(4),
        archive_pending: pick(8),
        prepared: pick(16),
        active: pick(32),
    }
}

fn check_r1(guards: Guards, result: Result<()>) {
    use support::{MM, OTHER, PIN, r1};
    let mut before = r1(false);
    before.store.condition_result = None;
    before.store.conditions = &[];
    before.guards = guards;
    assert_eq!(before.before_selection(PIN, OTHER).map(|_| ()), result);
    let mut start = r1(true);
    start.guards = guards;
    assert_eq!(start.native_start(MM.pid, PIN, OTHER).map(|_| ()), result);
}

#[test]
fn all_six_bits_match_both_r1_decisions() {
    // Check the production signature without invoking it.
    let _: fn() -> a22x_admission_native::Result<a22x_admission_native::Guards> = capture;
    for bits in 0u8..64 {
        let lab = Lab::full();
        for (i, name) in RECORDS.iter().enumerate() {
            if bits & (1 << i) != 0 {
                empty(&lab.path.join(name));
            }
        }
        let got = lab.snapshot().unwrap();
        assert_eq!(got, expected(bits, Mark::Present));
        let result = if bits & 3 != 0 {
            Err("mm-transition-pending")
        } else if bits & 12 != 0 {
            Err("store-transition-pending")
        } else if bits != 0 {
            Err("ofono-transition-pending")
        } else {
            Ok(())
        };
        check_r1(got, result);
        if bits.is_power_of_two() {
            check_r1(expected(bits, Mark::Unknown), result);
        }
    }
}

#[test]
fn only_a_verified_prefix_can_prove_missing_descendants() {
    let lab = Lab::new();
    assert!(capture_at(&lab.path.join("missing-root"), lab.uid).is_err());
    assert!(capture_at(&lab.path, lab.uid.wrapping_add(1)).is_err());
    assert_eq!(lab.snapshot(), Ok(expected(0, Mark::Present)));
    for dir in DIRS {
        directory(&lab.path.join(dir));
        assert_eq!(lab.snapshot(), Ok(expected(0, Mark::Present)));
    }
}

#[test]
fn any_marker_type_blocks_including_a_dangling_link() {
    for link in [true, false] {
        let lab = Lab::full();
        for name in RECORDS {
            if link {
                symlink("no-target", lab.path.join(name)).unwrap();
            } else {
                directory(&lab.path.join(name));
            }
        }
        assert_eq!(lab.snapshot(), Ok(expected(63, Mark::Present)));
    }
}

#[test]
fn matches_raw_basename_prefix_and_every_inbox_entry() {
    let lab = Lab::full();
    for name in [
        "var/lib/a22x-mm-native/pending",
        "var/lib/a22x-mm-native/.pending.test",
        "var/lib/a22x-mm-native/complete.v1",
        "var/lib/a22x-sms/confirming.v10",
        "var/lib/a22x-sms/archive-pending",
        "run/a22x-ofono-native/active.v1",
        "var/lib/a22x-ofono-native/prepared.v1",
    ] {
        empty(&lab.path.join(name));
    }
    let mm = lab.path.join(MM);
    for counter in 0..180 {
        empty(&mm.join(format!("nonmatching-archive-name-{counter}")));
    }
    assert_eq!(lab.snapshot(), Ok(expected(0, Mark::Present)));
    empty(&mm.join(OsStr::from_bytes(b"pending.\xff")));
    assert_eq!(lab.snapshot(), Ok(expected(1, Mark::Present)));
    empty(&lab.path.join(INBOX).join(OsStr::from_bytes(b"\xfe")));
    assert_eq!(lab.snapshot(), Ok(expected(3, Mark::Present)));
}

#[test]
fn every_directory_component_rejects_links_regular_files_and_writable_modes() {
    for dir in DIRS {
        let lab = Lab::full();
        let saved = lab.move_aside(dir);
        symlink(saved, lab.path.join(dir)).unwrap();
        assert_eq!(lab.snapshot(), Err("untrusted-directory"));
        let lab = Lab::full();
        lab.move_aside(dir);
        empty(&lab.path.join(dir));
        assert_eq!(lab.snapshot(), Err("untrusted-directory"));
        let lab = Lab::full();
        for mode in [0o720, 0o702, 0o2700, 0o4700] {
            fs::set_permissions(lab.path.join(dir), Permissions::from_mode(mode)).unwrap();
            assert_eq!(lab.snapshot(), Err("untrusted-directory"));
        }
    }
}

#[test]
fn private_journals_require_exact_mode_and_other_parents_use_selector_policy() {
    for dir in DIRS {
        let lab = Lab::full();
        fs::set_permissions(lab.path.join(dir), Permissions::from_mode(0o755)).unwrap();
        if matches!(dir, MM | INBOX) {
            assert_eq!(lab.snapshot(), Err("mm-state-mode"));
        } else {
            assert_eq!(lab.snapshot(), Ok(expected(0, Mark::Present)));
        }
    }
    let lab = Lab::full();
    empty(&lab.path.join(RECORDS[0]));
    fs::set_permissions(lab.path.join("run"), Permissions::from_mode(0o777)).unwrap();
    // A positive mark on one branch cannot excuse a missing proof elsewhere.
    assert_eq!(lab.snapshot(), Err("untrusted-directory"));
}

#[test]
fn replacing_a_directory_even_with_matching_marks_invalidates_the_snapshot() {
    for name in DIRS {
        let lab = Lab::full();
        let before = lab.walk();
        lab.move_aside(name);
        let prefix = Path::new(name);
        for dir in DIRS {
            if Path::new(dir).starts_with(prefix) {
                directory(&lab.path.join(dir));
            }
        }
        let after = lab.walk();
        assert_eq!(before.guards, after.guards);
        assert_eq!(before.confirm(after), Err("guard-tree-changed"));
    }
}

#[test]
fn new_marker_new_parent_and_late_mode_change_invalidate_capture() {
    for name in RECORDS {
        let lab = Lab::full();
        let before = lab.walk();
        empty(&lab.path.join(name));
        assert_eq!(before.confirm(lab.walk()), Err("guard-tree-changed"));
    }
    let lab = Lab::new();
    let before = lab.walk();
    directory(&lab.path.join("var"));
    assert_eq!(before.confirm(lab.walk()), Err("guard-tree-changed"));

    let lab = Lab::full();
    let (a, b) = (lab.walk(), lab.walk());
    fs::set_permissions(&lab.path, Permissions::from_mode(0o755)).unwrap();
    assert_eq!(a.confirm(b), Err("guard-tree-changed"));
}

#[test]
fn listing_a_descriptor_without_directory_read_access_is_uncertain() {
    let lab = Lab::new();
    let dir = Dir::root(&lab.path, lab.uid).unwrap();
    // O_PATH cannot be enumerated. An error must never become an empty list.
    assert!(matches!(
        Dir::entries(Some(&dir)),
        Err("guard-metadata-unknown")
    ));
}

#[test]
fn no_marker_is_opened_read_or_changed() {
    use std::{
        ffi::CString,
        fs::File,
        io::Read,
        os::fd::{AsRawFd, FromRawFd},
    };
    let lab = Lab::full();
    // A nonblocking observer only on files created inside this synthetic lab.
    // SAFETY: inotify_init1 takes a flags value and returns a fresh descriptor.
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    assert!(fd >= 0);
    // SAFETY: sole owner of a successful inotify_init1 result.
    let mut watch = unsafe { File::from_raw_fd(fd) };
    let add = |path: &Path| {
        let name = CString::new(path.as_os_str().as_bytes()).unwrap();
        let mask = libc::IN_OPEN | libc::IN_ACCESS | libc::IN_MODIFY | libc::IN_ATTRIB;
        // SAFETY: descriptor and synthetic NUL-terminated name are live.
        let wd = unsafe { libc::inotify_add_watch(watch.as_raw_fd(), name.as_ptr(), mask) };
        assert!(wd >= 0);
    };
    for name in RECORDS {
        let path = lab.path.join(name);
        File::create_new(&path).unwrap();
        add(&path);
    }
    let control = lab.path.join("watch-control");
    File::create_new(&control).unwrap();
    add(&control);
    assert_eq!(lab.snapshot(), Ok(expected(63, Mark::Present)));
    let mut events = [0; 512];
    assert_eq!(
        watch.read(&mut events).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    // Positive control, unrelated to any marker.
    drop(File::open(control).unwrap());
    assert!(watch.read(&mut events).unwrap() > 0);
}

#[test]
fn fresh_launch_capture_detects_a_transition_after_selection() {
    use support::{MM, OTHER, PIN, r1};
    for (index, record) in RECORDS.iter().enumerate() {
        let lab = Lab::full();
        let mut idle = r1(false);
        idle.guards = lab.snapshot().unwrap();
        idle.before_selection(PIN, OTHER).unwrap();
        empty(&lab.path.join(record));
        let mut launch = r1(true);
        launch.guards = lab.snapshot().unwrap();
        assert_eq!(launch.guards, expected(1 << index, Mark::Present));
        assert!(launch.native_start(MM.pid, PIN, OTHER).is_err());
    }
}
