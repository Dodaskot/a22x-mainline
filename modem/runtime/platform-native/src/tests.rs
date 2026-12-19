// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink};

#[test]
fn ims_inputs_are_distinct_and_ordered() {
    let pins = ims_pair([1; 32], [2; 32]).unwrap();
    assert_eq!(pins.len(), 133);
    assert_eq!(
        pins,
        format!("R1 {} {}\n", "01".repeat(32), "02".repeat(32)).as_bytes()
    );
    assert_ne!(pins, ims_pair([2; 32], [1; 32]).unwrap());
    for (a, b) in [(0, 2), (1, 0), (1, 1)] {
        assert!(ims_pair([a; 32], [b; 32]).is_err());
    }
}

#[test]
fn fixed_files_are_unique_known_paths_without_a_hash_index() {
    for (i, &(p, mode, max)) in FILES.iter().enumerate() {
        assert!(!FILES[..i].iter().any(|&(v, _, _)| v == p));
        assert!(p.starts_with("run/") && !p.contains(".."));
        assert!(matches!(mode, 0o600 | 0o644 | 0o755) && max <= PROGRAM);
        assert!(!p.ends_with("kernel-set.json") && !p.ends_with("native-r.kernel"));
    }
    assert!(COMPLETE.ends_with(b"\n") && COMPLETE.len() < 64);
}

#[test]
fn no_unverified_build_input_or_stale_kernel_is_accepted() {
    assert_eq!(
        check_inputs(|_| Ok((0o644, vec![]))).unwrap_err(),
        "platform-input"
    );
    assert_eq!(
        check_inputs(|_| Ok((0o777, vec![42]))).unwrap_err(),
        "platform-input"
    );
    // Only the release counts; another build of the same release is accepted.
    assert_eq!(check_kernel(RELEASE.as_bytes()), Ok(()));
    assert_eq!(
        check_kernel(b"older"),
        Err("no-modem-modules-for-this-kernel")
    );
    for bad in [
        "0".repeat(64),
        "f".repeat(63),
        "A".repeat(64),
        "⽜".repeat(21),
    ] {
        assert!(decode(&bad).is_err());
    }
}

#[test]
fn trusted_file_rejects_aliases_other_modes_and_replaced_inode() {
    let mut scratch = std::env::temp_dir();
    scratch.push(format!(
        "a22x-platform-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&scratch)
        .unwrap();
    let directory = File::open(&scratch).unwrap();
    let uid = directory.metadata().unwrap().uid();
    let root = Root::new(directory, uid).unwrap();
    let make = |name: &str| {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(scratch.join(name))
            .unwrap();
        f.write_all(b"registration\n").unwrap();
    };
    make("file");
    let (held, v, idx) = root.checked("file", 0o600, 13).unwrap();
    assert_eq!(&v, b"registration\n");
    assert!(root.checked("file", 0o644, 16).is_err());
    assert!(root.checked("file", 0o600, 12).is_err());
    for bad in [
        "",
        "/",
        "../file",
        "./file",
        "file/",
        "file//file",
        "foo\0bar",
        "missing",
    ] {
        assert!(root.open(bad).is_err());
    }
    symlink("file", scratch.join("pointer")).unwrap();
    assert!(root.open("pointer").is_err());
    std::fs::create_dir(scratch.join("group")).unwrap();
    symlink("group", scratch.join("alias")).unwrap();
    assert!(root.open_dir("group").unwrap().metadata().unwrap().is_dir());
    assert!(root.open("group").is_err());
    for bad in ["alias", "file", ".", "..", "group/", "group/..", ""] {
        assert!(root.open_dir(bad).is_err());
    }
    std::fs::set_permissions(
        scratch.join("group"),
        std::fs::Permissions::from_mode(0o770),
    )
    .unwrap();
    assert!(root.open_dir("group").is_err());
    std::fs::rename(scratch.join("file"), scratch.join("prior")).unwrap();
    make("file");
    assert!(Identity::from(&root.open("file").unwrap().metadata().unwrap()) != idx);
    assert_eq!(held.metadata().unwrap().len(), 13);
    std::fs::hard_link(scratch.join("file"), scratch.join("other")).unwrap();
    assert!(root.open("file").is_err());
    std::fs::set_permissions(
        scratch.join("prior"),
        std::fs::Permissions::from_mode(0o622),
    )
    .unwrap();
    assert!(root.open("prior").is_err());
}

#[test]
fn inventory_requires_measured_policy_and_rechecks_independent_seals() {
    let seal = Seal {
        expected: [1; 32],
        measured: [1; 32],
    };
    let pf = Platform {
        pins: [0; 32],
        media: [[0; 32]; 2],
        catalog: vec![],
        module_note: [0; 32],
        selector: seal,
        layout: seal,
        guard: seal,
        identities: vec![],
    };
    assert!(pf.inventory(seal).is_ok());
    assert!(
        pf.inventory(Seal {
            measured: [2; 32],
            ..seal
        })
        .is_err()
    );
    assert!(
        pf.inventory(Seal {
            measured: [0; 32],
            expected: [0; 32]
        })
        .is_err()
    );
}
