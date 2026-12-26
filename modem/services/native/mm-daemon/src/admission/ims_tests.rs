//! Synthetic files only. No worker, network helper, bus or service is run.
use super::super::JOURNAL;
use super::*;
use std::fs::{self, DirBuilder, Permissions};
use std::io::{Read, Write};
use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

// Share the private root and inert ELF fixture with data admission.
#[path = "data_link_tests.rs"]
mod data_link_tests;

fn dir(path: &Path) {
    DirBuilder::new().mode(0o700).create(path).unwrap();
}

fn put(path: &Path, mode: u32, data: &[u8]) -> File {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    f.write_all(data).unwrap();
    f.set_permissions(Permissions::from_mode(mode)).unwrap();
    f
}

fn root() -> Profile {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let tmp = PathBuf::from(std::env::var_os("TMPDIR").expect("isolated synthetic TMPDIR"));
    let md = tmp.symlink_metadata().unwrap();
    assert!(tmp.is_absolute() && md.is_dir());
    assert_eq!((md.uid(), md.gid(), md.mode() & 0o7777), (0, 0, 0o700));
    let path = tmp.join(format!(
        "a22x-mm-admission-{}-{}",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ));
    dir(&path);
    for name in [
        "run",
        "run/a22x",
        "run/a22x/libexec",
        "var",
        "var/lib",
        JOURNAL,
    ] {
        dir(&path.join(name));
    }
    let md = path.metadata().unwrap();
    let uid = md.uid();
    assert_eq!((uid, md.gid()), (0, 0));
    let mut profile = Profile {
        root: path,
        cs_multi: false,
        mode_read: false,
        paired: true,
        masks: Default::default(),
        uid,
        tracked: vec![],
        mutable_dirs: vec![],
        absent: vec![],
        writer_lock: None,
        inbox_dirs: Default::default(),
        interface: None,
    };
    for name in ["run/a22x", "run/a22x/libexec"] {
        let path = profile.root.join(name);
        let m = path.metadata().unwrap();
        profile
            .mutable_dirs
            .push((path, m.dev(), m.ino(), m.mode(), m.gid()));
    }
    profile.acquire_writer().unwrap();
    profile
}

// Minimal ARM64 header with an inert synthetic load range.
fn image(label: u8) -> [u8; 128] {
    let mut data = [0; 128];
    data[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    for (i, v) in [
        (16, 3),
        (18, 183),
        (20, 1),
        (24, 64),
        (32, 64),
        (52, 64),
        (54, 56),
        (56, 1),
        (64, 1),
        (68, 5),
        (96, 128),
        (104, 128),
        (127, label),
    ] {
        data[i] = v;
    }
    data
}

fn proof(worker: &[u8], net: &[u8]) -> String {
    format!("R1 {} {}\n", digest(worker), digest(net))
}

fn with_images(worker: &[u8], net: &[u8], line: &[u8]) -> Profile {
    let profile = root();
    put(&profile.root.join(WORKER), 0o755, worker);
    put(&profile.root.join(NET), 0o755, net);
    put(&profile.root.join(PROOF), 0o644, line);
    profile
}

fn valid() -> Profile {
    with_images(&image(1), &image(2), proof(&image(1), &image(2)).as_bytes())
}

fn state(profile: &Profile) -> PathBuf {
    let path = profile.root.join(STATE);
    dir(&path);
    path
}

fn deny(p: &Profile) {
    for slot in Slot::ALL {
        assert!(p.ims_worker_for(slot, false).is_err());
        assert!(p.ims_net_for(slot).is_err());
    }
}

fn file_is(mut file: File, path: &Path, expected: &[u8]) {
    assert!(mark(&file.metadata().unwrap()) == stamp(path).unwrap());
    // Offset zero confirms that the hash used a positioned read.
    let mut content = Vec::new();
    file.read_to_end(&mut content).unwrap();
    assert_eq!(content, expected);
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn paired_descriptors_are_pinned_to_the_original_inodes_for_both_slots() {
    let p = valid();
    let private = p.root.join(STATE);
    assert!(!private.exists());
    for slot in Slot::ALL {
        let wake = slot == Slot::One;
        let config = p.ims_worker_for(slot, wake).unwrap();
        assert_eq!(config.wake, wake);
        let hex = digest(&image(1));
        for (i, byte) in config.digest.iter().enumerate() {
            assert_eq!(u8::from_str_radix(&hex[2 * i..2 * i + 2], 16), Ok(*byte));
        }
        file_is(config.worker, &p.root.join(WORKER), &image(1));
        file_is(p.ims_net_for(slot).unwrap(), &p.root.join(NET), &image(2));
        let m = config.marker_dir.metadata().unwrap();
        assert_eq!(m.mode() & 0o7777, 0o700);
        assert!(mark(&m) == stamp(&private).unwrap());
        assert!(private.read_dir().unwrap().next().is_none());
    }
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn both_programs_require_the_exact_canonical_line() {
    let canonical = proof(&image(1), &image(2));
    for line in [
        canonical.to_uppercase(),
        canonical.trim_end().to_owned(),
        canonical.replace('\n', "\r\n"),
        canonical.replace("R1 ", "R2 "),
        canonical.replacen(' ', "  ", 1),
        format!("{canonical}{canonical}"),
        proof(&image(2), &image(1)),
        proof(&image(3), &image(2)),
        proof(&image(1), &image(3)),
    ] {
        let p = with_images(&image(1), &image(2), line.as_bytes());
        deny(&p);
        assert!(!p.root.join(STATE).exists());
    }
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn metadata_and_elf_header_must_match_even_with_a_matching_digest() {
    for n in [0, 4, 16, 18] {
        let mut bad = image(1);
        bad[n] = 0;
        let p = with_images(&bad, &image(2), proof(&bad, &image(2)).as_bytes());
        deny(&p);
    }
    for name in [WORKER, NET, PROOF] {
        let p = valid();
        fs::set_permissions(p.root.join(name), Permissions::from_mode(0o777)).unwrap();
        deny(&p);
        let p = valid();
        fs::hard_link(p.root.join(name), p.root.join("alias")).unwrap();
        deny(&p);
    }
    for name in [WORKER, NET] {
        let p = valid();
        OpenOptions::new()
            .write(true)
            .open(p.root.join(name))
            .unwrap()
            .set_len(MAX_WORKER + 1)
            .unwrap();
        deny(&p);
        assert!(!p.root.join(STATE).exists());
    }
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn exact_image_limit_is_inclusive_for_both_pinned_descriptors() {
    let p = root();
    let padded = |name, label| {
        let header = image(label);
        put(&p.root.join(name), 0o755, &header)
            .set_len(MAX_WORKER)
            .unwrap();
        let mut bytes = header.to_vec();
        bytes.resize(MAX_WORKER as usize, 0);
        digest(&bytes)
    };
    let line = format!("R1 {} {}\n", padded(WORKER, 1), padded(NET, 2));
    put(&p.root.join(PROOF), 0o644, line.as_bytes());
    let config = p.ims_worker_for(Slot::One, true).unwrap();
    let net = p.ims_net_for(Slot::Two).unwrap();
    assert_eq!(config.worker.metadata().unwrap().len(), MAX_WORKER);
    assert_eq!(net.metadata().unwrap().len(), MAX_WORKER);
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn symlinked_files_and_marker_directory_are_not_followed() {
    for bad in [PROOF, WORKER, NET] {
        let p = root();
        for (name, mode, data) in [
            (PROOF, 0o644, proof(&image(1), &image(2)).into_bytes()),
            (WORKER, 0o755, image(1).to_vec()),
            (NET, 0o755, image(2).to_vec()),
        ] {
            let path = p.root.join(name);
            if name == bad {
                let local = p.root.join("synthetic");
                put(&local, mode, &data);
                symlink(local, path).unwrap();
            } else {
                put(&path, mode, &data);
            }
        }
        deny(&p);
    }
    let p = valid();
    symlink(p.root.join(JOURNAL), p.root.join(STATE)).unwrap();
    deny(&p);
    let p = valid();
    let target = p.root.join("unrelated");
    put(&target, 0o600, b"ttl 5\n");
    symlink(&target, state(&p).join("volte-registered2")).unwrap();
    deny(&p);
    assert_eq!(fs::read(target).unwrap(), b"ttl 5\n");
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn admission_requires_the_selected_writer_and_unchanged_profile() {
    let mut p = valid();
    p.uid = 1;
    deny(&p);
    let mut p = valid();
    p.paired = false;
    deny(&p);
    let mut p = valid();
    p.writer_lock = None;
    deny(&p);
    let mut p = valid();
    p.writer_lock = Some(put(&p.root.join("other-lock"), 0o600, b""));
    deny(&p);
    let mut p = valid();
    p.absent.push(p.root.join(PROOF));
    deny(&p);
    assert!(!p.root.join(STATE).exists());
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn stale_program_or_proof_cannot_pass_the_final_recheck() {
    for name in [WORKER, NET, PROOF] {
        let p = valid();
        let pair = Pair::open(&p).unwrap();
        fs::hard_link(p.root.join(name), p.root.join("late-alias")).unwrap();
        assert!(pair.confirm(&p).is_err());
    }
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn an_earlier_trace_without_its_owner_blocks_no_line_and_is_never_rewritten() {
    for (trace, old) in ["ttl 180\n", "unknown\n"]
        .into_iter()
        .flat_map(|t| Slot::ALL.map(|s| (t, s)))
    {
        let p = valid();
        let path = state(&p).join(if old == Slot::One {
            "volte-registered"
        } else {
            "volte-registered2"
        });
        put(&path, 0o600, trace.as_bytes());
        let before = stamp(&path).unwrap();
        for slot in Slot::ALL {
            assert!(p.ims_worker_for(slot, true).is_ok());
            assert!(p.ims_net_for(slot).is_ok());
        }
        assert!(stamp(&path).unwrap() == before);
        assert_eq!(fs::read(path).unwrap(), trace.as_bytes());
    }
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn malformed_or_incomplete_state_stays_in_place_and_blocks_both_slots() {
    for (name, data) in [
        ("volte-registered", "unknown"),
        ("volte-registered2", ""),
        ("volte-registered", "ttl 0\n"),
        ("volte-registered2", "ttl 01\n"),
        ("volte-registered", "ttl 8"),
        ("volte-registered2", "ttl 12345678901\n"),
        (".ims-1-2-3", "ttl 5\n"),
        (".a22x-ims-1.lock", "busy"),
        ("unrelated", ""),
    ] {
        let p = valid();
        let path = state(&p).join(name);
        put(&path, 0o600, data.as_bytes());
        let before = stamp(&path).unwrap();
        deny(&p);
        assert!(stamp(&path).unwrap() == before);
        assert_eq!(fs::read(path).unwrap(), data.as_bytes());
    }
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn existing_ownership_precedes_registration_and_never_uses_another_lock() {
    for [old, other] in [Slot::ALL, [Slot::Two, Slot::One]] {
        let p = valid();
        let path = state(&p).join(format!(".a22x-ims-{}.lock", old.number()));
        let fd = put(&path, 0o600, b"");
        fd.try_lock().unwrap();
        let before = stamp(&path).unwrap();
        assert!(matches!(p.ims_worker_for(old, true), Err(Fail::Conflict)));
        assert!(matches!(p.ims_net_for(old), Err(Fail::Conflict)));
        assert!(p.ims_worker_for(other, false).is_ok());
        drop(fd);
        assert!(p.ims_worker_for(old, false).is_ok());
        assert!(stamp(&path).unwrap() == before);
    }
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn private_directory_and_markers_require_strict_ownership_and_mode() {
    let p = valid();
    fs::set_permissions(state(&p), Permissions::from_mode(0o755)).unwrap();
    deny(&p);
    let p = valid();
    let path = state(&p).join("volte-registered");
    put(&path, 0o644, b"ttl 5\n");
    deny(&p);
    let p = valid();
    let path = state(&p).join("volte-registered2");
    put(&path, 0o600, b"ttl 5\n");
    fs::hard_link(&path, p.root.join("alias")).unwrap();
    deny(&p);
}

#[test]
fn positive_lifetimes_match_only_the_worker_marker_grammar() {
    for s in ["ttl 1\n", "ttl 180\n", "ttl 9999999999\n"] {
        assert!(valid_ttl(s.as_bytes()));
    }
    for s in [
        "",
        "unknown\n",
        "ttl \n",
        "ttl 0\n",
        "ttl 01\n",
        "ttl +1\n",
        "ttl 1\n\n",
        "ttl 1\n\0",
        "ttl 1\r\n",
        "ttl 10000000000\n",
    ] {
        assert!(!valid_ttl(s.as_bytes()));
    }
}
