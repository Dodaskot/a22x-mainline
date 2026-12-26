//! Root and group 0 are synthetic inside the private MM suite.
use super::*;
use std::fs::{self, DirBuilder, Permissions};
use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};

fn directory_at(path: &Path) {
    DirBuilder::new().mode(0o700).create(path).unwrap();
}

fn fixture(tag: &str) -> Profile {
    let tmp = PathBuf::from(std::env::var_os("TMPDIR").expect("private TMPDIR"));
    let md = tmp.symlink_metadata().unwrap();
    assert!(tmp.is_absolute() && md.is_dir());
    assert_eq!((md.uid(), md.gid(), md.mode() & 0o7777), (0, 0, 0o700));
    let root = tmp.join(format!("journal-{}-{tag}", std::process::id()));
    directory_at(&root);
    for name in ["run", "var", "var/lib"] {
        directory_at(&root.join(name));
    }
    Profile {
        root,
        cs_multi: false,
        mode_read: false,
        paired: true,
        masks: Default::default(),
        uid: 0,
        tracked: vec![],
        mutable_dirs: vec![],
        absent: vec![],
        writer_lock: None,
        inbox_dirs: Default::default(),
        interface: None,
    }
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn optional_cb_pair_cannot_select_a_fixture_helper_or_create_an_unowned_journal() {
    let mut profile = fixture("cb");
    profile.observe_journal().unwrap();
    assert!(profile.selected_cb().is_err());
    profile.acquire_writer().unwrap();
    profile.paired = false;
    assert!(profile.selected_cb().is_err());
    profile.paired = true;
    let journal = profile.root.join("var/lib/a22x-mm-native-cb.v1");
    let nodes = profile.root.join("sys/kernel/debug/a22x_sms");
    for path in [
        "sys",
        "sys/kernel",
        "sys/kernel/debug",
        "sys/kernel/debug/a22x_sms",
    ] {
        directory_at(&profile.root.join(path));
    }
    let file = |path, mode| {
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(mode)
            .open(path)
            .unwrap()
    };
    file(profile.root.join("run/cb-test-only"), 0o700);
    assert!(profile.selected_cb().unwrap().is_none());
    file(nodes.join("cb_heads"), 0o400);
    assert!(profile.selected_cb().unwrap().is_none());
    assert!(missing(&journal));
    file(nodes.join("cb0"), 0o400);
    assert!(profile.selected_cb().is_err());
    assert!(missing(&journal));
    profile.confirm().unwrap();
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn secondary_claims_survive_owner_change_and_duplicate_ready() {
    let mut profile = fixture("secondary");
    profile.observe_journal().unwrap();
    assert!(profile.claim_secondary(88, Some(1)).is_err());
    profile.acquire_writer().unwrap();
    use a22x_telephony::subscription::Slot;
    directory_at(&profile.root.join("var/lib/a22x-modem"));
    let path = profile.root.join(NETWORK_MODE);
    fs::write(&path, "30 14\n").unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
    profile.mode_read = true;
    let apply = |p: &Profile, sw, saved| p.claim_mode_apply(Slot::Two, 88, sw, saved);
    let read = |p: &Profile, sw, saved| p.claim_mode_read(Slot::Two, 88, sw, saved);
    assert!(apply(&profile, 0, [30, 14]).is_err());
    assert!(apply(&profile, 3, [14, 14]).is_err());
    assert!(read(&profile, 3, [30, 30]).is_err());
    apply(&profile, 3, [30, 14]).unwrap();
    read(&profile, 3, [30, 14]).unwrap();
    fs::write(&path, "30 30\n").unwrap();
    assert!(apply(&profile, 3, [30, 30]).is_err());
    assert!(read(&profile, 3, [30, 30]).is_err());
    apply(&profile, 4, [30, 30]).unwrap();
    fs::write(&path, "30 14\n").unwrap();
    assert!(apply(&profile, 4, [30, 14]).is_err());
    for (run, epoch) in [
        (0, None),
        (u64::MAX, None),
        (88, Some(0)),
        (88, Some(u64::MAX)),
    ] {
        assert!(profile.claim_secondary(run, epoch).is_err());
    }
    let run = profile.root.join("run");
    symlink("absent", run.join("a22x-secondary-reads-88-9")).unwrap();
    assert!(profile.claim_secondary(88, Some(9)).is_err());
    assert!(missing(&run.join("absent")));
    profile.claim_secondary(88, Some(1)).unwrap();
    assert!(profile.claim_secondary(88, Some(1)).is_err());
    profile.claim_secondary(88, None).unwrap();
    let md = run
        .join("a22x-secondary-normal-88")
        .symlink_metadata()
        .unwrap();
    assert_eq!((md.mode() & 0o7777, md.len(), md.nlink()), (0o600, 0, 1));
    drop(profile.writer_lock.take());
    assert!(apply(&profile, 5, [30, 14]).is_err());
    profile.acquire_writer().unwrap();
    assert!(apply(&profile, 3, [30, 14]).is_err());
    assert!(read(&profile, 3, [30, 14]).is_err());
    apply(&profile, 5, [30, 14]).unwrap();
    assert!(profile.claim_secondary(88, None).is_err());
    assert!(profile.claim_secondary(88, Some(1)).is_err());
    profile.claim_secondary(88, Some(2)).unwrap();
    assert!(profile.claim_secondary(88, None).is_err());
    symlink("missing", run.join("a22x-radio-off")).unwrap();
    assert!(profile.claim_secondary(89, Some(1)).is_err());
    assert!(profile.claim_secondary(89, None).is_err());
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn cold_journal_is_created_only_by_the_verified_writer() {
    // First installation has no journal. Admission is read-only until
    // acquiring the exclusive writer. A concurrent writer makes no journal.
    let mut p = fixture("first");
    let path = p.root.join(JOURNAL);
    p.observe_journal().unwrap();
    p.confirm().unwrap();
    assert!(missing(&path));
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(p.root.join(WRITER_LOCK))
        .unwrap();
    lock.try_lock().unwrap();
    assert!(p.acquire_writer().is_err());
    assert!(missing(&path));
    drop(lock);
    p.acquire_writer().unwrap();
    let m = path.symlink_metadata().unwrap();
    assert_eq!((m.uid(), m.gid(), m.mode() & 0o7777), (0, 0, 0o700));
    assert!(path.read_dir().unwrap().next().is_none());
    p.inbox_files().unwrap();
    p.confirm().unwrap();
    assert!(path.join("inbox.v1").is_dir());
    // Replacing a directory with the correct modes cannot change authority.
    fs::rename(&path, p.root.join("var/lib/saved")).unwrap();
    directory_at(&path);
    assert!(p.confirm().is_err());

    let mut warm = fixture("warm");
    let root = warm.root.join(JOURNAL);
    directory_at(&root);
    directory_at(&root.join("inbox.v1"));
    let lock = root.join("n084.lock");
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&lock)
        .unwrap();
    let ino = root.metadata().unwrap().ino();
    warm.observe_journal().unwrap();
    warm.acquire_writer().unwrap();
    warm.confirm().unwrap();
    assert_eq!(root.metadata().unwrap().ino(), ino);
    // A prior admission cannot certify a later retirement. Keep both FDs
    // alive while changing the names, as in the actual inbox receiver.
    assert!(warm.no_pending_effects().is_err());
    let _held = warm.inbox_files().unwrap();
    assert!(warm.inbox_files().is_err());
    warm.no_pending_effects().unwrap();
    for (n, marker) in [
        root.join("pending.17"),
        root.join("unrecognized"),
        root.join("inbox.v1/pending.inbox"),
        warm.root.join(SPOOL).join("confirming.v1"),
        warm.root.join(SPOOL).join("archive-pending.v1"),
    ]
    .into_iter()
    .enumerate()
    {
        fs::write(&marker, b"held").unwrap();
        assert!(warm.no_pending_effects().is_err());
        assert_eq!(fs::read(&marker).unwrap(), b"held");
        fs::rename(&marker, warm.root.join(format!("receipt-{n}"))).unwrap();
        warm.no_pending_effects().unwrap();
    }
    for name in [RX_JOURNAL, SPOOL] {
        let original = warm.root.join(name);
        let saved = warm.root.join("saved-dir");
        fs::rename(&original, &saved).unwrap();
        directory_at(&original);
        assert!(warm.no_pending_effects().is_err());
        fs::rename(&original, warm.root.join(original.file_name().unwrap())).unwrap();
        fs::rename(&saved, &original).unwrap();
        warm.no_pending_effects().unwrap();
    }
    let _lock = warm.writer_lock.take();
    assert!(warm.no_pending_effects().is_err());

    let mut race = fixture("race");
    race.observe_journal().unwrap();
    directory_at(&race.root.join(JOURNAL));
    assert!(race.acquire_writer().is_err());
    let mut parent = fixture("parent");
    parent.observe_journal().unwrap();
    fs::rename(parent.root.join("var/lib"), parent.root.join("var/old")).unwrap();
    directory_at(&parent.root.join("var/lib"));
    assert!(parent.acquire_writer().is_err());
    assert!(missing(&parent.root.join(JOURNAL)));

    for tag in ["link", "unsafe", "file"] {
        let mut p = fixture(tag);
        let path = p.root.join(JOURNAL);
        match tag {
            "link" => symlink("not-present", &path).unwrap(),
            "file" => fs::write(&path, b"").unwrap(),
            _ => {
                directory_at(&path);
                fs::set_permissions(&path, Permissions::from_mode(0o755)).unwrap();
            }
        }
        assert!(p.observe_journal().is_err(), "{tag}");
        assert!(path.symlink_metadata().is_ok());
    }
    // Another live writer keeps its markers. Only the lock holder moves them.
    let mut p = fixture("held");
    let path = p.root.join(JOURNAL);
    directory_at(&path);
    fs::write(path.join("pending.88"), b"held").unwrap();
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(p.root.join(WRITER_LOCK))
        .unwrap();
    lock.try_lock().unwrap();
    p.observe_journal().unwrap();
    assert!(p.acquire_writer().is_err());
    assert_eq!(fs::read(path.join("pending.88")).unwrap(), b"held");
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn leftovers_of_a_crashed_owner_are_kept_as_evidence_and_never_block_the_start() {
    let mut profile = fixture("leftover");
    let journal = profile.root.join(JOURNAL);
    for dir in [
        &journal,
        &journal.join("inbox.v1"),
        &profile.root.join(SPOOL),
    ] {
        directory_at(dir);
    }
    let put = |path: PathBuf| {
        fs::write(&path, b"MMIO02").unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
    };
    put(journal.join("pending.0000001d00000008"));
    put(journal.join("inbox.v1/7"));
    directory_at(&profile.root.join(SPOOL).join("inbox"));
    put(profile.root.join(SPOOL).join("inbox/message"));
    directory_at(&profile.root.join(SPOOL).join("confirming.v1"));
    profile.observe_journal().unwrap();
    profile.acquire_writer().unwrap();
    assert!(missing(&journal.join("pending.0000001d00000008")));
    assert_eq!(journal.join("inbox.v1").read_dir().unwrap().count(), 0);
    assert!(missing(&profile.root.join(SPOOL).join("confirming.v1")));
    assert!(!missing(&profile.root.join(SPOOL).join("inbox/message")));
    let kept = profile.root.join(RETIRED);
    assert_eq!(kept.read_dir().unwrap().count(), 3);
    // The evidence is bounded. An unknown file still refuses the start.
    for n in 0..80 {
        let path = journal.join(format!("pending.{n:016x}"));
        put(path.clone());
        profile.retire(&path).unwrap();
    }
    assert!(kept.read_dir().unwrap().count() <= RETIRED_MAX);
    put(journal.join("unknown"));
    assert!(profile.scan_journal(&journal).is_err());
}

/// Mobian: the package's vendor unit and its enabled alias in /etc, with
/// BOOT's runtime mask of the manager in /run when `masked`.
fn mobian(tag: &str, alias: Option<&str>, masked: bool) -> Profile {
    use super::super::paired::STOCK;
    let profile = fixture(tag);
    for path in [
        "etc",
        "etc/systemd",
        "etc/systemd/system",
        "run/systemd",
        "run/systemd/system",
        "usr",
        "usr/lib",
        "usr/lib/systemd",
        "usr/lib/systemd/system",
    ] {
        directory_at(&profile.root.join(path));
    }
    let vendor = profile.root.join("usr/lib/systemd/system").join(STOCK[0]);
    fs::write(&vendor, b"[Service]\nExecStart=/usr/sbin/ModemManager\n").unwrap();
    if masked {
        symlink(
            "/dev/null",
            profile.root.join("run/systemd/system").join(STOCK[0]),
        )
        .unwrap();
    }
    if let Some(target) = alias {
        symlink(
            target,
            profile.root.join("etc/systemd/system").join(STOCK[1]),
        )
        .unwrap();
    }
    profile
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn stock_alias_may_name_only_the_masked_manager() {
    use super::super::paired::{StockFile, STOCK};
    for (n, target) in [
        "ModemManager.service",
        "/usr/lib/systemd/system/ModemManager.service",
    ]
    .into_iter()
    .enumerate()
    {
        let mut profile = mobian(&format!("alias-{n}"), Some(target), true);
        profile.stock_units().unwrap();
        assert_eq!(
            profile.masks,
            [
                StockFile::Masked(format!("/run/systemd/system/{}", STOCK[0])),
                StockFile::NamesManager(format!("/etc/systemd/system/{}", STOCK[1])),
                StockFile::Absent,
            ]
        );
    }
    // The manager is not masked: only its vendor unit, or nothing at all.
    let mut profile = mobian("unmasked", Some("ModemManager.service"), false);
    assert!(profile.stock_units().is_err());
    let mut profile = mobian("nothing", Some("ModemManager.service"), false);
    fs::remove_file(profile.root.join("usr/lib/systemd/system").join(STOCK[0])).unwrap();
    assert!(profile.stock_units().is_err());
    for (n, target) in [
        "other.service",
        "/lib/systemd/system/ModemManager.service",
        "../../../usr/lib/systemd/system/ModemManager.service",
        "/usr/lib/systemd/system/ModemManager.service/",
    ]
    .into_iter()
    .enumerate()
    {
        let mut profile = mobian(&format!("other-{n}"), Some(target), true);
        assert!(profile.stock_units().is_err(), "{target}");
    }
    // A hard link, or a regular file in the alias's place.
    let mut profile = mobian("hardlink", Some("ModemManager.service"), true);
    let alias = profile.root.join("etc/systemd/system").join(STOCK[1]);
    fs::hard_link(&alias, profile.root.join("run/second")).unwrap();
    assert!(profile.stock_units().is_err());
    let mut profile = mobian("file", None, true);
    fs::write(profile.root.join("etc/systemd/system").join(STOCK[1]), b"x").unwrap();
    assert!(profile.stock_units().is_err());
    // oFono's unit may never name anything but /dev/null.
    let mut profile = mobian("ofono", None, true);
    symlink(
        "/usr/lib/systemd/system/ofono.service",
        profile.root.join("etc/systemd/system").join(STOCK[2]),
    )
    .unwrap();
    assert!(profile.stock_units().is_err());
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn closed_cid6_spends_distinct_stage_claims_and_preserves_every_predecessor() {
    use a22x_ims_runtime::{
        iface::{Action, Generation, Intent},
        Binding, Slot,
    };
    let mut profile = fixture("closed-cid6");
    profile.observe_journal().unwrap();
    let intent = |action| Intent {
        binding: Binding {
            slot: Slot::Two,
            generation: 1,
        },
        generation: Generation {
            run_ns: 81,
            epoch: 3,
            card_event: 1,
        },
        serial: 1,
        action,
    };
    let d = intent(Action::Define);
    let a = intent(Action::Activate);
    assert!(profile.claim_pdn(d, Some(1), 0).is_err());
    profile.acquire_writer().unwrap();
    let run = profile.root.join("run");
    assert!(profile.claim_pdn(d, Some(1), 0).is_err());
    profile.claim_pdn(d, None, 0).unwrap();
    assert!(profile.claim_pdn(d, Some(1), 0).is_err());
    profile.claim_pdn(a, None, 0).unwrap();
    let original = ["define", "activate"].map(|step| run.join(format!("a22x-ims2-81-3-{step}")));
    let old = original.each_ref().map(|p| stamp(p).unwrap());
    for bad in [0, 2, u32::MAX] {
        assert!(profile.claim_pdn(d, Some(bad), 0).is_err());
    }
    for n in 1..=2 {
        assert!(profile.claim_pdn(a, Some(n), 0).is_err());
        assert!(profile
            .claim_pdn(intent(Action::Configure), Some(n), 0)
            .is_err());
        let mut other = d;
        other.binding.slot = Slot::One;
        assert!(profile.claim_pdn(other, Some(n), 0).is_err());
        profile.claim_pdn(d, Some(n), 0).unwrap();
        assert!(profile.claim_pdn(d, Some(n), 0).is_err());
        profile.claim_pdn(a, Some(n), 0).unwrap();
        drop(profile.writer_lock.take());
        profile.acquire_writer().unwrap();
        for action in [a, d] {
            for value in [None, Some(n)] {
                assert!(profile.claim_pdn(action, value, 0).is_err());
            }
        }
        for step in ["define", "activate"] {
            let path = run.join(format!("a22x-ims2-81-3-closed-{n}-{step}"));
            let md = path.symlink_metadata().unwrap();
            assert_eq!((md.mode() & 0o7777, md.len(), md.nlink()), (0o600, 0, 1));
        }
    }
    assert!(old == original.each_ref().map(|p| stamp(p).unwrap()));
    symlink("missing", run.join("a22x-radio-off")).unwrap();
    assert!(profile.claim_pdn(d, Some(3), 0).is_err());
    assert!(missing(&run.join("a22x-ims2-81-3-closed-3-define")));
}

/// 24.12.: flight mode ends a session without a word, and the claim of the
/// first one refused every next one until the phone was started again.
#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn a_session_can_always_begin_again_under_a_new_number() {
    use a22x_ims_runtime::{
        iface::{Action, Generation, Intent},
        Binding, Slot,
    };
    let mut profile = fixture("begin-again");
    profile.observe_journal().unwrap();
    profile.acquire_writer().unwrap();
    let intent = |action| Intent {
        binding: Binding {
            slot: Slot::Two,
            generation: 1,
        },
        generation: Generation {
            run_ns: 81,
            epoch: 3,
            card_event: 1,
        },
        serial: 1,
        action,
    };
    let both = |profile: &Profile, closed, again| {
        profile
            .claim_pdn(intent(Action::Define), closed, again)
            .and_then(|()| profile.claim_pdn(intent(Action::Activate), closed, again))
    };
    let spent = |profile: &Profile, closed, again| profile.pdn_spent(81, 3, closed, again);
    // Whenever the claims refuse, they name a number which they allow.
    assert_eq!(spent(&profile, None, 0), None);
    both(&profile, None, 0).unwrap();
    both(&profile, Some(1), 0).unwrap();
    // Not told of the end, or of more ends than there were sessions.
    for (closed, again) in [(None, 1), (Some(1), 2), (Some(4), 3)] {
        assert!(both(&profile, closed, 0).is_err());
        assert_eq!(spent(&profile, closed, 0), Some(again));
        both(&profile, closed, again).unwrap();
        assert_eq!(spent(&profile, closed, again), Some(again + 1));
    }
    // Its next ends are counted as before.
    for n in 5..8 {
        assert_eq!(spent(&profile, Some(n), 3), None);
        both(&profile, Some(n), 3).unwrap();
        assert!(both(&profile, Some(n), 3).is_err());
    }
    // A card with another epoch has nothing of it.
    assert_eq!(profile.pdn_spent(81, 4, None, 0), None);
    // The next one in the ordinary way is no reason to begin again.
    assert_eq!(spent(&profile, Some(2), 0), None);
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn boot_cap_shares_the_switch_marker_with_the_ordinary_change() {
    use a22x_telephony::subscription::Slot;
    let mut profile = fixture("boot-cap");
    profile.observe_journal().unwrap();
    directory_at(&profile.root.join("var/lib/a22x-modem"));
    let path = profile.root.join(NETWORK_MODE);
    fs::write(&path, "14 14\n").unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
    let claim =
        |value: &Profile, slot, run, sw, saved| value.claim_mode_boot_cap(slot, run, sw, saved);
    profile.mode_read = true;
    assert!(claim(&profile, Slot::One, 88, 0, [14, 14]).is_err());
    profile.acquire_writer().unwrap();
    for slot in Slot::ALL {
        let sw = slot as u64;
        for run in [0, u64::MAX] {
            assert!(claim(&profile, slot, run, sw, [14, 14]).is_err());
        }
        assert!(claim(&profile, slot, 88, 1 - sw, [14, 14]).is_err());
        assert!(claim(&profile, slot, 88, sw + 2, [14, 14]).is_err());
        assert!(claim(&profile, slot, 88, sw, [30, 14]).is_err());
        profile.mode_read = false;
        assert!(claim(&profile, slot, 88, sw, [14, 14]).is_err());
        profile.mode_read = true;
        profile.paired = false;
        assert!(claim(&profile, slot, 88, sw, [14, 14]).is_err());
        profile.paired = true;
        claim(&profile, slot, 88, sw, [14, 14]).unwrap();
        assert!(claim(&profile, slot, 88, sw, [14, 14]).is_err());
        fs::write(&path, "30 30\n").unwrap();
        assert!(profile.claim_mode_apply(slot, 88, sw, [30, 30]).is_err());
        profile.claim_mode_apply(slot, 89, sw, [30, 30]).unwrap();
        fs::write(&path, "14 14\n").unwrap();
        assert!(claim(&profile, slot, 89, sw, [14, 14]).is_err());
    }
}
