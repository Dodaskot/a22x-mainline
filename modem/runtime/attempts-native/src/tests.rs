// SPDX-License-Identifier: GPL-2.0-or-later
//! All paths are under newly created, mode-0700 synthetic directories.
//! The production adapter for global sync is excluded from this test binary.
use super::files::Op;
use super::*;
use a22x_boot_state_native as boot;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{symlink, DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Event {
    Attempt(u8),
    Charge(Vec<u8>),
    Shrink(usize),
    Persist,
    ChargePersist,
    Global,
}
use Event::*;
#[derive(Default)]
pub(super) struct Changes {
    events: Vec<Event>,
    fail: Option<(usize, bool)>,
    replace: Option<(usize, PathBuf)>,
    corrupt: Option<usize>,
}
impl Changes {
    fn before(&mut self, action: Event) -> Result<()> {
        self.events.push(action);
        if self.fail == Some((self.events.len(), false)) {
            return Err(Error::Unknown);
        }
        Ok(())
    }
    fn after(&mut self) -> Result<()> {
        if let Some((at, name)) = &self.replace {
            if *at == self.events.len() {
                fs::rename(name, name.with_extension("old")).unwrap();
                put(name, b"2", 0o644);
            }
        }
        if self.fail == Some((self.events.len(), true)) {
            return Err(Error::Unknown);
        }
        Ok(())
    }
    pub(super) fn apply(&mut self, kind: Kind, file: &File, op: Op<'_>) -> Result<()> {
        let action = match (kind, op) {
            (Kind::Attempts, Op::Put([value])) => Attempt(*value),
            (Kind::Charging, Op::Put(bytes)) => Charge(bytes.to_owned()),
            (Kind::Charging, Op::Shorten(n)) => Shrink(n),
            (Kind::Attempts, Op::Persist) => Persist,
            (Kind::Charging, Op::Persist) => ChargePersist,
            _ => panic!("only a one-byte pwrite can change attempts"),
        };
        self.before(action)?;
        let op = if self.corrupt == Some(self.events.len()) {
            Op::Put(b"9")
        } else {
            op
        };
        files::apply(file, op)?;
        self.after()
    }
    pub(super) fn global(&mut self) -> Result<()> {
        self.before(Global)?;
        self.after()
    }
}

fn put(path: &Path, bytes: &[u8], mode: u32) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}
fn read(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap()
}
static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
struct Fixture {
    root: PathBuf,
    store: PathBuf,
    attempts: PathBuf,
    charge: PathBuf,
}
impl Fixture {
    fn new(a: Option<&[u8]>, c: Option<&[u8]>) -> Self {
        let root = std::env::temp_dir().join(format!(
            "attempts-{}-{}-{}",
            std::env::consts::ARCH,
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        DirBuilder::new().mode(0o700).create(&root).unwrap();
        let store = root.join("var/lib/a22x-modem");
        fs::create_dir_all(&store).unwrap();
        fs::set_permissions(&store, Permissions::from_mode(0o755)).unwrap();
        let attempts = store.join("attempts");
        let charge = store.join("charging-mode-starts");
        if let Some(bytes) = a {
            put(&attempts, bytes, 0o644)
        }
        if let Some(bytes) = c {
            put(&charge, bytes, 0o644)
        }
        Self {
            root,
            store,
            attempts,
            charge,
        }
    }
    fn directory(&self, other_group: bool) -> Result<Directory> {
        let meta = fs::metadata(&self.root).unwrap();
        let open = |p: &str| {
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_DIRECTORY)
                .open(self.root.join(p))
                .map_err(|_| Error::Unknown)
        };
        Directory::held(
            open("var")?,
            open("var/lib")?,
            open("var/lib/a22x-modem")?,
            meta.uid(),
            meta.gid() ^ u32::from(other_group),
        )
    }
    fn open(&self) -> Result<Attempts> {
        Attempts::acquire(self.directory(false)?)
    }
}

fn cycle(a: &mut Attempts) -> Result<()> {
    let n = a.read()?;
    a.write(n + 1)?;
    assert_eq!(a.read()?, n + 1);
    a.sync()?;
    assert_eq!(a.read()?, n + 1);
    a.write(0)?;
    assert_eq!(a.read()?, 0);
    Ok(())
}
#[test]
fn increments_and_resets_keep_inode_lf_and_mode() {
    for mode in [0o600, 0o644] {
        for n in 0..=2 {
            for tail in ["", "\n"] {
                let f = Fixture::new(None, None);
                put(&f.attempts, format!("{n}{tail}").as_bytes(), mode);
                let before = fs::metadata(&f.attempts).unwrap();
                let mut a = f.open().unwrap();
                cycle(&mut a).unwrap();
                assert_eq!(
                    a.changes.events,
                    [Attempt(b'1' + n), Persist, Global, Attempt(b'0'), Persist]
                );
                let after = fs::metadata(&f.attempts).unwrap();
                assert_eq!(
                    (after.dev(), after.ino(), after.mode()),
                    (before.dev(), before.ino(), before.mode())
                );
                assert_eq!(read(&f.attempts), format!("0{tail}").as_bytes());
                assert!(!f.charge.exists());
                println!(
                    "ATTEMPTS\t{mode:o}\t{n}\t{}\t{:?}",
                    tail.len(),
                    a.changes.events
                );
            }
        }
    }
}
#[test]
fn single_charging_write_then_exact_shrink_and_fsync() {
    for body in ["0", "2", "10", "4294967295"] {
        for tail in ["", "\n"] {
            let initial = format!("{body}{tail}");
            let f = Fixture::new(Some(b"0"), Some(initial.as_bytes()));
            let ino = fs::metadata(&f.charge).unwrap().ino();
            let mut a = f.open().unwrap();
            cycle(&mut a).unwrap();
            let expected = format!("0{tail}").into_bytes();
            assert_eq!(read(&f.charge), expected);
            assert_eq!(fs::metadata(&f.charge).unwrap().ino(), ino);
            let mut actions = vec![Attempt(b'1'), Persist, Charge(expected.clone())];
            if body.len() > 1 {
                actions.push(Shrink(expected.len()))
            }
            actions.extend([ChargePersist, Global, Attempt(b'0'), Persist]);
            assert_eq!(a.changes.events, actions);
            println!("CHARGING\t{body}\t{}\t{actions:?}", tail.len());
        }
    }
}

#[test]
fn refuses_missing_or_ambiguous_values_without_creation_or_normalization() {
    let missing = Fixture::new(None, Some(b"2"));
    assert!(missing.open().is_err());
    assert!(!missing.attempts.exists());
    assert_eq!(read(&missing.charge), b"2");
    for invalid in [
        "", "4", "0\n\n", "1\r\n", "01", " 0", "1 ", "+1", "-1", "9", "x", "\0",
    ] {
        let f = Fixture::new(Some(invalid.as_bytes()), None);
        assert!(f.open().is_err());
        assert_eq!(read(&f.attempts), invalid.as_bytes());
        assert!(!f.charge.exists());
    }
    for invalid in [
        "",
        "00",
        "02\n",
        " 1",
        "1 ",
        "-1",
        "+2",
        "2\n0",
        "1\r\n",
        "\0",
        "4294967296",
        "12345678901",
        "4294967295\n\n",
    ] {
        let f = Fixture::new(Some(b"1"), Some(invalid.as_bytes()));
        assert!(f.open().is_err());
        assert_eq!(read(&f.attempts), b"1");
        assert_eq!(read(&f.charge), invalid.as_bytes());
    }
}

#[test]
fn only_a_fresh_read_allows_one_increment_then_one_synchronized_reset() {
    for n in 0..=3u8 {
        for next in [0, 1, 2, 3, 4, 255] {
            let f = Fixture::new(Some(&[b'0' + n]), None);
            let mut a = f.open().unwrap();
            assert_eq!(a.read(), Ok(n));
            let success = n < 3 && next == n + 1;
            assert_eq!(a.write(next).is_ok(), success);
            assert_eq!(a.changes.events.len(), usize::from(success));
            assert!(a.write(next).is_err());
            assert!(a.read().is_err());
            assert!(a.sync().is_err());
            assert_eq!(a.changes.events.len(), usize::from(success));
            assert_eq!(read(&f.attempts), [b'0' + if success { next } else { n }]);
        }
    }
    for phase in [
        "no-read",
        "no-sync",
        "no-read-after-sync",
        "double-sync",
        "double-reset",
        "double-increment",
    ] {
        let f = Fixture::new(Some(b"0"), None);
        let mut a = f.open().unwrap();
        if phase == "no-read" {
            assert!(a.write(1).is_err());
            assert!(a.changes.events.is_empty());
            continue;
        }
        a.read().unwrap();
        a.write(1).unwrap();
        a.read().unwrap();
        if phase == "no-sync" {
            assert!(a.write(0).is_err());
            continue;
        }
        a.sync().unwrap();
        match phase {
            "no-read-after-sync" => assert!(a.write(0).is_err()),
            "double-sync" => assert!(a.sync().is_err()),
            "double-reset" => {
                a.read().unwrap();
                a.write(0).unwrap();
                a.read().unwrap();
                assert!(a.write(0).is_err())
            }
            _ => {
                a.read().unwrap();
                assert!(a.write(2).is_err())
            }
        }
        assert_eq!(
            read(&f.attempts),
            if phase == "double-reset" { b"0" } else { b"1" }
        );
    }
}
#[test]
fn locks_are_nonblocking_until_drop_for_both_names() {
    let f = Fixture::new(Some(b"0"), Some(b"2"));
    let other = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&f.charge)
        .unwrap();
    // SAFETY: other owns the open synthetic file in this fixture.
    assert_eq!(
        unsafe { libc::flock(other.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    assert_eq!(f.open().err(), Some(Error::Unknown));
    drop(other);
    let mut a = f.open().unwrap();
    assert_eq!(f.open().err(), Some(Error::Unknown));
    cycle(&mut a).unwrap();
    assert_eq!(f.open().err(), Some(Error::Unknown));
    for path in [&f.attempts, &f.charge] {
        let other = File::open(path).unwrap();
        // SAFETY: this is a distinct description of an inert fixture.
        assert_eq!(
            unsafe { libc::flock(other.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            -1
        );
        assert_eq!(
            std::io::Error::last_os_error().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
    drop(a);
    assert!(f.open().is_ok());
}

#[test]
fn reject_links_pipes_directories_permissions_and_foreign_group_before_writes() {
    for charge in [false, true] {
        for choice in [
            "symlink",
            "hard-link",
            "fifo",
            "dir",
            "world",
            "execute",
            "suid",
            "readonly",
            "group",
        ] {
            let f = Fixture::new(Some(b"0"), Some(b"7"));
            let file = if charge { &f.charge } else { &f.attempts };
            let old = f.store.join("source");
            fs::rename(file, &old).unwrap();
            let original = read(&old);
            match choice {
                "symlink" => symlink(&old, file).unwrap(),
                "hard-link" => fs::hard_link(&old, file).unwrap(),
                "fifo" => {
                    let c = std::ffi::CString::new(file.as_os_str().as_encoded_bytes()).unwrap();
                    // SAFETY: newly allocated NUL-terminated synthetic pathname.
                    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
                }
                "dir" => fs::create_dir(file).unwrap(),
                _ => put(
                    file,
                    &original,
                    match choice {
                        "world" => 0o666,
                        "execute" => 0o755,
                        "suid" => 0o4644,
                        "readonly" => 0o444,
                        _ => 0o644,
                    },
                ),
            }
            assert!(Attempts::acquire(f.directory(choice == "group").unwrap()).is_err());
            assert_eq!(read(&old), original);
            if charge {
                assert_eq!(read(&f.attempts), b"0")
            } else {
                assert_eq!(read(&f.charge), b"7")
            }
        }
    }
}

#[test]
fn rechecks_the_current_path_and_trusted_metadata_between_observations() {
    for event in [
        "attempt",
        "metadata",
        "append",
        "stale-byte",
        "new-hardlink",
        "charging",
        "charge-mode",
        "vanished",
        "appeared",
        "directory",
        "parent",
        "unsafe-parent",
    ] {
        let f = Fixture::new(Some(b"1"), (event != "appeared").then_some(b"7"));
        let mut a = f.open().unwrap();
        assert_eq!(a.read(), Ok(1));
        match event {
            "attempt" => {
                fs::rename(&f.attempts, f.store.join("first")).unwrap();
                put(&f.attempts, b"1", 0o644);
            }
            "metadata" => fs::set_permissions(&f.attempts, Permissions::from_mode(0o600)).unwrap(),
            "append" => put(&f.attempts, b"1\n", 0o644),
            "stale-byte" => put(&f.attempts, b"2", 0o644),
            "new-hardlink" => fs::hard_link(&f.attempts, f.store.join("other")).unwrap(),
            "charging" => {
                fs::rename(&f.charge, f.store.join("first")).unwrap();
                put(&f.charge, b"7", 0o644);
            }
            "charge-mode" => fs::set_permissions(&f.charge, Permissions::from_mode(0o666)).unwrap(),
            "vanished" => fs::rename(&f.charge, f.store.join("first")).unwrap(),
            "appeared" => put(&f.charge, b"7", 0o644),
            "directory" | "parent" => {
                let path = if event == "directory" {
                    f.store.clone()
                } else {
                    f.root.join("var/lib")
                };
                fs::rename(&path, f.root.join("before")).unwrap();
                fs::create_dir_all(&f.store).unwrap();
                put(&f.attempts, b"1", 0o644);
                put(&f.charge, b"7", 0o644);
            }
            _ => {
                fs::set_permissions(f.root.join("var/lib"), Permissions::from_mode(0o777)).unwrap()
            }
        }
        assert!(a.write(2).is_err(), "{event}");
        assert!(a.read().is_err());
        assert!(a.changes.events.is_empty());
        println!("STALE\t{event}\t0");
    }
}
#[test]
fn never_retry_on_lost_or_failed_acknowledgment() {
    for n in 1..=8 {
        for after in [false, true] {
            let f = Fixture::new(Some(b"0\n"), Some(b"15\n"));
            let mut a = f.open().unwrap();
            a.changes.fail = Some((n, after));
            assert_eq!(cycle(&mut a), Err(Error::Unknown));
            assert!(a.read().is_err());
            assert!(a.write(0).is_err());
            assert!(a.sync().is_err());
            assert_eq!(a.changes.events.len(), n);
            println!("FAIL\t{n}\t{after}\t{:?}", a.changes.events);
        }
    }
    for n in [1, 3, 7] {
        let f = Fixture::new(Some(b"0\n"), Some(b"15\n"));
        let mut a = f.open().unwrap();
        a.changes.corrupt = Some(n);
        assert!(cycle(&mut a).is_err());
        assert_eq!(a.changes.events.len(), n);
        assert!(a.sync().is_err());
    }
}

#[test]
fn replace_during_an_action_invalidates_both_following_reads_and_writes() {
    for n in 1..=8 {
        let f = Fixture::new(Some(b"0"), Some(b"10"));
        let mut a = f.open().unwrap();
        let name = if (3..=5).contains(&n) {
            f.charge.clone()
        } else {
            f.attempts.clone()
        };
        a.changes.replace = Some((n, name.clone()));
        assert!(cycle(&mut a).is_err());
        assert_eq!(a.changes.events.len(), n);
        assert!(a.read().is_err());
        assert!(a.write(0).is_err());
        assert!(a.sync().is_err());
        assert_eq!(read(&name), b"2");
    }
    let f = Fixture::new(Some(b"0"), Some(b"9"));
    let mut a = f.open().unwrap();
    a.read().unwrap();
    a.write(1).unwrap();
    put(&f.charge, b"3", 0o644);
    assert!(a.sync().is_err());
    assert_eq!(read(&f.charge), b"3");
    assert_eq!(read(&f.attempts), b"1");
    assert_eq!(a.changes.events, [Attempt(b'1'), Persist]);
}

struct Owner {
    a: Attempts,
    choice: Option<boot::Runtime>,
    ticks: u32,
}
impl boot::Ports for Owner {
    fn preflight(&mut self) -> Result<()> {
        Ok(())
    }
    fn mode(&mut self) -> Result<boot::Mode> {
        Ok(boot::Mode::Normal0)
    }
    fn count(&mut self) -> Result<u8> {
        self.a.read()
    }
    fn write_count(&mut self, value: u8) -> Result<()> {
        self.a.write(value)
    }
    fn sync(&mut self) -> Result<()> {
        self.a.sync()
    }
    fn prepare(&mut self) -> Result<()> {
        assert_eq!(self.a.changes.events.last(), Some(&Global));
        Ok(())
    }
    fn activate(&mut self, runtime: boot::Runtime) -> Result<()> {
        assert!(self.choice.replace(runtime).is_none());
        Ok(())
    }
    fn ready(&mut self) -> Result<()> {
        Ok(())
    }
    fn tick(&mut self, period: Duration) -> Result<Duration> {
        assert_eq!(period, boot::PERIOD);
        self.ticks += 1;
        match self.ticks {
            1 => Ok(boot::STABLE),
            2 => Ok(boot::STABLE + period),
            _ => Err(Error::Clock),
        }
    }
    fn finished(&mut self) -> Result<bool> {
        Ok(false)
    }
    fn stopping(&mut self) -> Result<bool> {
        Ok(self.ticks == 3)
    }
    fn fs_ready(&mut self) -> Result<bool> {
        assert_eq!(self.ticks, 2);
        Ok(true)
    }
    fn mark_stopping(&mut self) -> Result<()> {
        unreachable!()
    }
    fn links(&mut self) -> Result<boot::Links> {
        unreachable!()
    }
    fn down(&mut self, _: usize, _: u32) -> Result<()> {
        unreachable!()
    }
    fn stop_available(&mut self) -> Result<bool> {
        unreachable!()
    }
    fn request_stop(&mut self) -> Result<()> {
        unreachable!()
    }
    fn wait_finished(&mut self, _: Duration) -> Result<()> {
        unreachable!()
    }
    fn parked(&mut self) -> Result<bool> {
        unreachable!()
    }
    fn power_off(&mut self) -> Result<bool> {
        unreachable!()
    }
    fn park(&mut self) -> Result<()> {
        unreachable!()
    }
}

#[test]
fn uses_real_boot_state_order_with_synthetic_owner() {
    for n in 0..=3 {
        for reserve in [false, true] {
            let f = Fixture::new(Some(&[b'0' + n]), Some(b"2"));
            let mut p = Owner {
                a: f.open().unwrap(),
                choice: None,
                ticks: 0,
            };
            let status = boot::start(&mut p, reserve);
            match (n, reserve) {
                (0..=2, false) | (1 | 2, true) => {
                    assert_eq!(status, Ok(boot::Exit::ExecStop));
                    assert_eq!(
                        p.choice,
                        Some(if !reserve {
                            boot::Runtime::Primary
                        } else {
                            boot::Runtime::Reserve
                        })
                    );
                    assert_eq!(read(&f.attempts), b"0");
                    assert_eq!(read(&f.charge), b"0");
                    assert_eq!(
                        p.a.changes.events,
                        [
                            Attempt(b'1' + n),
                            Persist,
                            Charge(vec![b'0']),
                            ChargePersist,
                            Global,
                            Attempt(b'0'),
                            Persist
                        ]
                    );
                }
                _ => {
                    assert!(p.choice.is_none());
                    assert!(p.a.changes.events.is_empty());
                    assert_eq!(
                        status,
                        Err(if n == 3 { Error::Limit } else { Error::Consent })
                    );
                    assert_eq!(read(&f.attempts), [b'0' + n]);
                    assert_eq!(read(&f.charge), b"2");
                }
            }
            println!("BOOT\t{n}\t{reserve}\t{status:?}\t{:?}", p.a.changes.events);
        }
    }
}

#[test]
fn no_launch_after_unknown_sync_and_no_restart_after_unknown_reset() {
    for step in 1..=8 {
        for after in [false, true] {
            let f = Fixture::new(Some(b"0"), Some(b"44"));
            let mut p = Owner {
                a: f.open().unwrap(),
                choice: None,
                ticks: 0,
            };
            p.a.changes.fail = Some((step, after));
            let result = boot::start(&mut p, false);
            if step <= 6 {
                assert_eq!(result, Err(Error::Unknown));
                assert!(p.choice.is_none());
                assert_eq!(p.ticks, 0);
            } else {
                assert_eq!(result, Ok(boot::Exit::ExecStop));
                assert_eq!(p.choice, Some(boot::Runtime::Primary));
                assert_eq!(p.ticks, 3);
            }
            assert_eq!(p.a.changes.events.len(), step);
            assert!(p.a.read().is_err());
            println!("SUPERVISE\t{step}\t{after}\t{result:?}\t{:?}", p.choice);
        }
    }
}

#[test]
fn a_deliberate_stop_is_forgiven_once_and_only_from_a_fresh_lock() {
    for (before, events) in [(b"2", vec![Attempt(b'0'), Persist]), (b"0", vec![])] {
        let f = Fixture::new(Some(before), Some(b"7"));
        let mut a = f.open().unwrap();
        a.forgive().unwrap();
        assert_eq!(a.changes.events, events);
        assert_eq!(read(&f.attempts), b"0");
        assert_eq!(read(&f.charge), b"7");
        assert!(a.forgive().is_err());
    }
    let f = Fixture::new(Some(b"1"), None);
    let mut a = f.open().unwrap();
    assert_eq!(a.read(), Ok(1));
    a.write(2).unwrap();
    assert!(a.forgive().is_err());
    assert_eq!(read(&f.attempts), b"2");
}

#[test]
fn charging_path_must_remain_bound_even_when_initially_absent() {
    for absent in [false, true] {
        let f = Fixture::new(Some(b"2"), if absent { None } else { Some(b"8") });
        let mut a = f.open().unwrap();
        assert_eq!(a.read(), Ok(2));
        a.write(3).unwrap();
        if !absent {
            fs::rename(&f.charge, f.store.join("previous")).unwrap();
        }
        put(&f.charge, b"8", 0o644);
        assert!(a.sync().is_err());
        assert_eq!(a.changes.events, [Attempt(b'3'), Persist]);
        assert_eq!(read(&f.charge), b"8");
        assert_eq!(read(&f.attempts), b"3");
    }
}

#[test]
fn a_new_system_gets_a_counter_at_zero_once() {
    let base = std::env::temp_dir().join(format!("a22x-prepare-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(&base)
        .unwrap();
    let lib = File::open(&base).unwrap();
    let uid = fs::metadata(&base).unwrap().uid();
    assert_eq!(super::files::prepare_in(&lib, uid), Ok(true));
    let store = base.join("a22x-modem");
    assert_eq!(fs::metadata(&store).unwrap().mode() & 0o777, 0o700);
    let counter = store.join("attempts");
    assert_eq!(fs::read(&counter).unwrap(), b"0\n");
    assert_eq!(fs::metadata(&counter).unwrap().mode() & 0o777, 0o644);
    // Present: never touched, whatever it holds.
    fs::write(&counter, b"2\n").unwrap();
    assert_eq!(super::files::prepare_in(&lib, uid), Ok(false));
    assert_eq!(fs::read(&counter).unwrap(), b"2\n");
    // A link in its place is not followed and not replaced.
    fs::remove_file(&counter).unwrap();
    symlink("/nonexistent", &counter).unwrap();
    assert_eq!(super::files::prepare_in(&lib, uid), Ok(false));
    assert!(fs::symlink_metadata(&counter)
        .unwrap()
        .file_type()
        .is_symlink());
    // A store that others may write is refused.
    fs::remove_file(&counter).unwrap();
    fs::set_permissions(&store, Permissions::from_mode(0o777)).unwrap();
    assert!(super::files::prepare_in(&lib, uid).is_err());
    assert!(fs::symlink_metadata(&counter).is_err());
    fs::remove_dir_all(&base).unwrap();
}
