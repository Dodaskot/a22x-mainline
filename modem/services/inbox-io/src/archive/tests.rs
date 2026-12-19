//! All directories, staging files and receipts are fresh synthetic fixtures.
use super::*;
use crate::{MAX_BATCH, PRODUCER_MARKER};
use a22x_telephony::sms_store::file_name;
use std::fs::{FileTimes, Permissions};
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const TWO: Binding = Binding {
    slot: Slot::Two,
    generation: 2,
};
static TEMP: AtomicU64 = AtomicU64::new(0);

fn dir(path: &Path) {
    DirBuilder::new().mode(0o700).create(path).unwrap();
}
fn write(path: &Path, bytes: &[u8], mtime: u64) {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    f.write_all(bytes).unwrap();
    f.set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_nanos(mtime)))
        .unwrap();
}
fn hex(tag: u16) -> String {
    format!("020100000011000002810000086221512143650002{tag:04x}")
}
fn name(slot: Option<Slot>, tag: u16) -> String {
    file_name(slot, &hex(tag)).unwrap()
}

struct Fixture {
    base: PathBuf,
    root: PathBuf,
    inbox: PathBuf,
    read: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let temp = std::env::var_os("EVIDENCE")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let base = temp.join(format!(
            "sms-io-{}-{}",
            std::process::id(),
            TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        let root = base.join("root");
        let inbox = root.join("inbox");
        let read = root.join("read");
        for p in [&base, &root, &inbox] {
            dir(p)
        }
        Self {
            base,
            root,
            inbox,
            read,
        }
    }
    fn add(&self, slot: Option<Slot>, tag: u16, mtime: u64) -> String {
        let n = name(slot, tag);
        write(
            &self.inbox.join(&n),
            format!("{}\n", hex(tag)).as_bytes(),
            mtime,
        );
        n
    }
    fn open(&self) -> Spool {
        Spool::open(&self.root).unwrap()
    }
    fn marker(&self) -> PathBuf {
        self.root.join(ARCHIVE_MARKER)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.base).unwrap();
    }
}

#[test]
fn separate_reader_lock_and_lazy_read_directory() {
    let f = Fixture::new();
    let writer = File::open(&f.root).unwrap();
    writer.try_lock().unwrap();
    let mut spool = Spool::from_file(File::open(&f.root).unwrap()).unwrap();
    assert!(matches!(Spool::open(&f.root), Err(Error::Busy)));
    assert!(spool.scan(Folder::Read).unwrap().is_empty());
    assert!(!f.read.exists());
    drop(spool);
    assert!(Spool::open(&f.root).is_ok());
}

#[test]
fn cursor_keeps_backdated_and_equal_mtimes_between_batches() {
    let f = Fixture::new();
    let mut s = f.open();
    assert!(!s.has_new(Folder::Inbox).unwrap());
    write(&f.inbox.join("scratch.hex.rust-v1.tmp"), b"synthetic", 1);
    let mut order = vec![
        f.add(Some(ONE.slot), 1, 100),
        f.add(Some(TWO.slot), 1, 100),
        f.add(None, 1, 100),
    ];
    order.sort();
    assert!(s.has_new(Folder::Inbox).unwrap());
    assert!(matches!(
        s.scan_batch(Folder::Inbox, 0),
        Err(Error::InvalidArgs)
    ));
    assert!(matches!(
        s.scan_batch(Folder::Inbox, MAX_BATCH + 1),
        Err(Error::InvalidArgs)
    ));
    let first = s.scan_batch(Folder::Inbox, 1).unwrap();
    assert_eq!(first[0].name, order.remove(0));
    assert_eq!(first[0].id, 1);
    let late = f.add(Some(TWO.slot), 2, 90);
    let more = s.scan_batch(Folder::Inbox, 2).unwrap();
    assert_eq!(more[0].name, late);
    assert_eq!(more[0].mtime_ns, 90);
    assert_eq!(more[1].name, order.remove(0));
    assert!(s.has_new(Folder::Inbox).unwrap());
    let last = s.scan(Folder::Inbox).unwrap();
    assert_eq!(last[0].id, 4);
    assert_eq!(last[0].name, order.remove(0));
    assert!(s.scan(Folder::Inbox).unwrap().is_empty());
    assert!(!s.has_new(Folder::Inbox).unwrap());
}

#[test]
fn owned_scan_rejects_unconfirmed_loss_or_replacement_before_advancing() {
    for replace in [false, true] {
        let f = Fixture::new();
        let mut spool = f.open();
        let name = f.add(Some(TWO.slot), 65, 1);
        let seen = spool.scan_owned_inbox().unwrap();
        assert_eq!(seen.len(), 1);
        fs::rename(f.inbox.join(&name), f.base.join("old")).unwrap();
        if replace {
            // Same lane, payload, basename and mtime are insufficient.
            assert_eq!(f.add(Some(TWO.slot), 65, 1), name);
        }
        f.add(Some(ONE.slot), 66, 2);
        assert!(matches!(spool.scan_owned_inbox(), Err(Error::Changed)));
        assert_eq!(spool.last_id, seen[0].id);
        assert_eq!(spool.cursor[Folder::Inbox as usize].len(), 1);
        assert!(!f.marker().exists());
    }
}

#[test]
fn owned_scan_accepts_an_archived_source_and_keeps_its_sibling() {
    let f = Fixture::new();
    let mut spool = f.open();
    f.add(Some(TWO.slot), 65, 1);
    f.add(Some(ONE.slot), 66, 2);
    let seen = spool.scan_owned_inbox().unwrap();
    assert_eq!(seen.len(), 2);
    assert!(matches!(
        spool.archive(TWO, 1, &[&seen[0]]),
        Ok(Receipt::Archived { moved: 1, .. })
    ));
    assert!(spool.scan_owned_inbox().unwrap().is_empty());
    assert_eq!(spool.cursor[Folder::Inbox as usize].len(), 1);
    assert!(matches!(
        spool.archive(ONE, 2, &[&seen[1]]),
        Ok(Receipt::Archived { moved: 1, .. })
    ));
    assert!(spool.scan_owned_inbox().unwrap().is_empty());
}

#[test]
fn failed_batch_never_consumes_the_good_prefix() {
    let f = Fixture::new();
    let mut s = f.open();
    let a = f.add(Some(ONE.slot), 65, 1);
    let invalid = f.inbox.join(name(Some(ONE.slot), 66));
    write(&invalid, format!("{}\n", hex(67)).as_bytes(), 2);
    assert!(matches!(s.scan(Folder::Inbox), Err(Error::Changed)));
    fs::remove_file(invalid).unwrap();
    let b = f.add(Some(ONE.slot), 66, 2);
    let records = s.scan(Folder::Inbox).unwrap();
    assert_eq!((records[0].id, records[1].id), (1, 2));
    assert_eq!(records[0].name, a);
    assert_eq!(records[1].name, b);
    assert_eq!(records[0].entry().unwrap().unwrap().message.text, "A");
}

#[test]
fn changed_inode_with_restored_mtime_invalidates_old_record() {
    let f = Fixture::new();
    let mut s = f.open();
    let n = f.add(Some(ONE.slot), 65, 1);
    let old = s.scan(Folder::Inbox).unwrap();
    let new = f.inbox.join("scratch");
    write(&new, format!("{}\n", hex(65)).as_bytes(), 1);
    fs::rename(new, f.inbox.join(&n)).unwrap();
    assert!(matches!(s.archive(ONE, 1, &[&old[0]]), Err(Error::Changed)));
    assert!(!f.marker().exists());
    let fresh = s.scan(Folder::Inbox).unwrap();
    assert!(fresh[0].id > old[0].id);
    assert!(matches!(s.archive(ONE, 2, &[&old[0]]), Err(Error::Stale)));
    assert!(matches!(
        s.archive(ONE, 3, &[&fresh[0]]),
        Ok(Receipt::Archived { moved: 1, .. })
    ));
}

#[test]
fn preflight_refuses_stale_serial_wrong_slot_untrusted_data_and_duplicate_ids() {
    let f = Fixture::new();
    let mut s = f.open();
    let n = f.add(Some(TWO.slot), 65, 1);
    let mut records = s.scan(Folder::Inbox).unwrap();
    let r = &mut records[0];
    assert!(matches!(s.archive(TWO, 0, &[r]), Err(Error::Stale)));
    assert!(matches!(s.archive(ONE, 1, &[r]), Err(Error::Stale)));
    assert!(matches!(s.archive(TWO, 1, &[r]), Err(Error::Stale)));
    assert!(matches!(
        s.archive(TWO, 2, &[r, r]),
        Err(Error::InvalidArgs)
    ));
    assert!(matches!(s.archive(TWO, 3, &[]), Err(Error::InvalidArgs)));
    r.raw[3] = 9;
    assert!(matches!(s.archive(TWO, 4, &[r]), Err(Error::Changed)));
    r.raw[3] = 0;
    r.name = "../untrusted.hex".into();
    assert!(matches!(s.archive(TWO, 5, &[r]), Err(Error::Stale)));
    r.name = n.clone();
    drop(s);
    let mut another = f.open();
    let _ = another.scan(Folder::Inbox).unwrap();
    assert!(matches!(another.archive(TWO, 6, &[r]), Err(Error::Stale)));
    assert!(f.inbox.join(n).exists());
    assert!(!f.read.exists() && !f.marker().exists());
}

#[test]
fn malformed_frames_and_names_never_become_records() {
    for bad in [
        "\n".to_string(),
        hex(65),
        format!("{}\n\n", hex(65)),
        format!("{}\n", hex(0xabcd).to_uppercase()),
        format!("{}\n", "01".repeat(262)),
        "020100000002zzzz\n".to_string(),
        "0201000000033132\n".to_string(),
    ] {
        let f = Fixture::new();
        write(&f.inbox.join(name(None, 65)), bad.as_bytes(), 1);
        assert!(f.open().scan(Folder::Inbox).is_err());
    }
    for bad in [
        "a.hex",
        ".sim2.hex",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.sim3.hex",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaé.hex",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaé.hex",
    ] {
        let f = Fixture::new();
        write(&f.inbox.join(bad), format!("{}\n", hex(65)).as_bytes(), 1);
        assert!(matches!(
            f.open().scan(Folder::Inbox),
            Err(Error::UnsafePath)
        ));
    }
}

#[test]
fn reject_directory_aliases_and_wrong_modes() {
    let f = Fixture::new();
    let link = f.base.join("alias");
    symlink(&f.root, &link).unwrap();
    assert!(matches!(Spool::open(&link), Err(Error::UnsafePath)));
    fs::set_permissions(&f.root, Permissions::from_mode(0o750)).unwrap();
    assert!(matches!(Spool::open(&f.root), Err(Error::UnsafePath)));
    fs::set_permissions(&f.root, Permissions::from_mode(0o700)).unwrap();
    symlink(&f.inbox, &f.read).unwrap();
    assert!(matches!(Spool::open(&f.root), Err(Error::UnsafePath)));
    fs::remove_file(&f.read).unwrap();
    let mut s = f.open();
    let old = f.base.join("old");
    fs::rename(&f.inbox, &old).unwrap();
    dir(&f.inbox);
    assert!(matches!(s.scan(Folder::Inbox), Err(Error::Changed)));
}

#[test]
fn alias_and_permissions_are_checked_on_every_file() {
    for kind in 0..4 {
        let f = Fixture::new();
        let other = f.base.join("sentinel");
        write(&other, b"unchanged", 1);
        let path = f.inbox.join(name(None, 65));
        match kind {
            0 => symlink(&other, &path).unwrap(),
            1 => fs::hard_link(&other, &path).unwrap(),
            2 => dir(&path),
            _ => {
                f.add(None, 65, 1);
                fs::set_permissions(&path, Permissions::from_mode(0o640)).unwrap();
            }
        }
        assert!(matches!(
            f.open().scan(Folder::Inbox),
            Err(Error::UnsafePath)
        ));
        assert_eq!(fs::read(other).unwrap(), b"unchanged");
    }
}

#[test]
fn existing_archive_checks_the_complete_key_and_preserves_the_original() {
    let f = Fixture::new();
    dir(&f.read);
    let first = f.add(Some(ONE.slot), 65, 1);
    let second = f.add(Some(ONE.slot), 66, 2);
    let original = format!("{}\n", hex(65).replacen("0201000000", "0201010203", 1));
    write(&f.read.join(&first), original.as_bytes(), 3);
    let inode = fs::metadata(f.read.join(&first)).unwrap().ino();
    let mut s = f.open();
    let records = s.scan(Folder::Inbox).unwrap();
    let receipt = s.archive(ONE, 1, &[&records[1], &records[0]]).unwrap();
    assert!(
        matches!(receipt,Receipt::Archived{owner:ONE,serial:1,ids,moved:1,duplicates:1} if ids==[2,1])
    );
    assert_eq!(fs::metadata(f.read.join(&first)).unwrap().ino(), inode);
    assert_eq!(fs::read(f.read.join(first)).unwrap(), original.as_bytes());
    assert_eq!(
        fs::read(f.read.join(second)).unwrap(),
        format!("{}\n", hex(66)).as_bytes()
    );
    assert!(!f.marker().exists());
    assert!(s.scan(Folder::Inbox).unwrap().is_empty());
    let history = s.scan(Folder::Read).unwrap();
    assert_eq!(history.len(), 2);
    assert!(matches!(
        s.archive(ONE, 2, &[&history[0]]),
        Err(Error::Stale)
    ));
    assert!(matches!(
        s.archive(ONE, 3, &[&records[0]]),
        Err(Error::Stale)
    ));
}

#[test]
fn failure_on_last_record_cannot_move_a_valid_first_record() {
    for case in 0..3 {
        let f = Fixture::new();
        dir(&f.read);
        let a = f.add(Some(ONE.slot), 65, 1);
        let b = f.add(Some(ONE.slot), 66, 2);
        let mut s = f.open();
        let records = s.scan(Folder::Inbox).unwrap();
        match case {
            0 => write(&f.read.join(&b), format!("{}\n", hex(67)).as_bytes(), 2),
            1 => symlink(f.inbox.join(&a), f.read.join(&b)).unwrap(),
            _ => fs::set_permissions(f.inbox.join(&b), Permissions::from_mode(0o644)).unwrap(),
        }
        assert!(s.archive(ONE, 5, &[&records[0], &records[1]]).is_err());
        assert_eq!(s.uncertain(), None);
        assert!(f.inbox.join(&a).exists() && f.inbox.join(&b).exists());
        assert!(!f.read.join(&a).exists());
        assert!(!f.marker().exists());
    }
}

#[test]
fn unknown_after_publication_retains_every_source_and_fences_reopen() {
    let f = Fixture::new();
    let a = f.add(Some(TWO.slot), 65, 1);
    let b = f.add(Some(TWO.slot), 66, 2);
    let mut s = f.open();
    let records = s.scan(Folder::Inbox).unwrap();
    let group = [&records[0], &records[1]];
    let receipt = s
        .archive_using(TWO, 88, &group, || {
            for name in [&a, &b] {
                let input = fs::metadata(f.inbox.join(name)).unwrap();
                let read = fs::metadata(f.read.join(name)).unwrap();
                assert!(same(&input, &read));
                assert_eq!(read.nlink(), 2);
            }
            Err(Error::Storage)
        })
        .unwrap();
    assert!(matches!(
        receipt,
        Receipt::Unknown {
            owner: TWO,
            serial: 88
        }
    ));
    assert_eq!(s.uncertain(), Some((TWO, 88)));
    assert_eq!(fs::read(f.marker()).unwrap(), b"pending-v1\n");
    assert_eq!(fs::metadata(f.marker()).unwrap().mode() & 0o7777, 0o600);
    assert!(matches!(
        s.archive(TWO, 89, &group),
        Err(Error::ArchivePending)
    ));
    assert!(matches!(s.scan(Folder::Inbox), Err(Error::ArchivePending)));
    drop(s);
    assert!(matches!(Spool::open(&f.root), Err(Error::ArchivePending)));
    assert!(f.inbox.join(a).exists() && f.inbox.join(b).exists());
}

#[test]
fn source_or_destination_replacement_before_unlink_is_fenced() {
    for target in [Folder::Inbox, Folder::Read] {
        let f = Fixture::new();
        let n = f.add(Some(ONE.slot), 65, 1);
        let mut s = f.open();
        let records = s.scan(Folder::Inbox).unwrap();
        let dest = f.root.join(target.name()).join(&n);
        let receipt = s
            .archive_using(ONE, 1, &[&records[0]], || {
                let new = f.base.join("replacement");
                write(&new, b"replacement", 1);
                fs::rename(new, &dest).unwrap();
                Ok(())
            })
            .unwrap();
        assert!(matches!(
            receipt,
            Receipt::Unknown {
                owner: ONE,
                serial: 1
            }
        ));
        assert_eq!(fs::read(&dest).unwrap(), b"replacement");
        assert!(f.marker().exists() && f.inbox.join(n).exists());
    }
}

#[test]
fn producer_fence_is_never_consumed_or_overridden() {
    let f = Fixture::new();
    let n = f.add(Some(TWO.slot), 65, 1);
    let mut s = f.open();
    let records = s.scan(Folder::Inbox).unwrap();
    let path = f.root.join(PRODUCER_MARKER);
    write(&path, b"pending-v1\n", 3);
    assert!(matches!(
        s.archive(TWO, 1, &[&records[0]]),
        Err(Error::IngressPending)
    ));
    assert!(matches!(s.scan(Folder::Read), Err(Error::IngressPending)));
    drop(s);
    assert!(matches!(Spool::open(&f.root), Err(Error::IngressPending)));
    assert_eq!(fs::read(path).unwrap(), b"pending-v1\n");
    assert!(f.inbox.join(n).exists() && !f.read.exists());
}

#[test]
fn archived_slot_and_history_remain_independent_for_identical_payloads() {
    let f = Fixture::new();
    for slot in [Some(ONE.slot), Some(TWO.slot), None] {
        f.add(slot, 65, 123);
    }
    let mut s = f.open();
    let records = s.scan(Folder::Inbox).unwrap();
    let two = records.iter().find(|r| r.slot() == Some(TWO.slot)).unwrap();
    assert!(matches!(
        s.archive(TWO, 1, &[two]),
        Ok(Receipt::Archived { moved: 1, .. })
    ));
    let history = s.scan(Folder::Read).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].slot(), Some(TWO.slot));
    assert_ne!(history[0].id, two.id);
    assert_eq!(history[0].stamp.ino, two.stamp.ino);
    assert_eq!(history[0].mtime_ns, 123);
    assert_eq!(fs::read_dir(&f.inbox).unwrap().count(), 2);
    assert!(!s.has_new(Folder::Read).unwrap());
    assert!(!s.has_new(Folder::Inbox).unwrap());
}

#[test]
fn strict_bounds_on_pdu_length_and_id_exhaustion() {
    let f = Fixture::new();
    let mut s = f.open();
    let raw = format!("0201000000ff{}", "00".repeat(255));
    let n = file_name(None, &raw).unwrap();
    write(&f.inbox.join(&n), format!("{raw}\n").as_bytes(), 1);
    s.last_id = u64::MAX;
    assert!(matches!(s.scan(Folder::Inbox), Err(Error::TooMany)));
    assert!(s.has_new(Folder::Inbox).unwrap());
    s.last_id = u64::MAX - 1;
    let records = s.scan(Folder::Inbox).unwrap();
    assert_eq!(records[0].raw.len(), 261);
    assert_eq!(records[0].id, u64::MAX);
    assert!(matches!(
        s.archive(ONE, 1, &vec![&records[0]; 256]),
        Err(Error::InvalidArgs)
    ));
    assert!(!f.marker().exists());
}

#[test]
fn replacing_last_staged_record_does_not_remove_any_sources() {
    let f = Fixture::new();
    let first = f.add(Some(ONE.slot), 65, 1);
    let last = f.add(Some(ONE.slot), 66, 2);
    let mut s = f.open();
    let records = s.scan(Folder::Inbox).unwrap();
    let receipt = s
        .archive_using(ONE, 1, &[&records[0], &records[1]], || {
            let changed = f.base.join("late");
            write(&changed, b"replacement", 1);
            fs::rename(changed, f.read.join(&last)).unwrap();
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        receipt,
        Receipt::Unknown {
            owner: ONE,
            serial: 1
        }
    ));
    assert!(f.inbox.join(first).exists() && f.inbox.join(last).exists());
}

#[test]
fn full_group_fits_bounded_pages_and_one_archive() {
    let f = Fixture::new();
    for tag in 1..=255 {
        f.add(Some(TWO.slot), tag, 256 - u64::from(tag));
    }
    let mut s = f.open();
    let mut rows = Vec::new();
    for _ in 0..15 {
        let page = s.scan_batch(Folder::Inbox, 17).unwrap();
        assert_eq!(page.len(), 17);
        rows.extend(page);
    }
    assert!(rows
        .windows(2)
        .all(|p| p[0].mtime_ns < p[1].mtime_ns && p[0].id < p[1].id));
    assert!(!s.has_new(Folder::Inbox).unwrap());
    let group = rows.iter().collect::<Vec<_>>();
    assert!(matches!(
        s.archive(TWO, 1, &group),
        Ok(Receipt::Archived {
            moved: 255,
            duplicates: 0,
            ..
        })
    ));
    assert!(s.scan(Folder::Inbox).unwrap().is_empty());
    assert_eq!(s.scan(Folder::Read).unwrap().len(), 255);
    assert!(!f.marker().exists());
}
