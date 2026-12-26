// SPDX-License-Identifier: GPL-2.0-or-later
//! Synthetic sysfs trees only. Keep both identities available for inspection.
use super::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

const NOTE: [u8; 36] = *b"\x04\0\0\0\x14\0\0\0\x03\0\0\0GNU\0abcdefghijklmnopqrst";
const OTHER: [u8; 36] = *b"\x04\0\0\0\x14\0\0\0\x03\0\0\0GNU\0abcdefghijklmnopqrsu";
const PIN: ModulePin = ModulePin::build_id(*b"abcdefghijklmnopqrst");
const DIGEST: [u8; 32] = [
    0x1d, 0xaf, 0x1f, 0xce, 0xec, 0x25, 0x79, 0xb6, 0x14, 0xd2, 0x53, 0x36, 0x59, 0xca, 0x8b, 0x0b,
    0x01, 0x65, 0x2d, 0xe7, 0xf2, 0xa6, 0xa1, 0x31, 0x9c, 0x0c, 0x9a, 0x7c, 0x79, 0x69, 0xe5, 0x1d,
];
const DIFFERENT: [u8; 32] = [
    0x9a, 0x16, 0xc6, 0x54, 0x90, 0xcb, 0xee, 0x54, 0xc0, 0x92, 0x7e, 0x47, 0xd9, 0x65, 0x90, 0x84,
    0x55, 0x22, 0xe9, 0xd8, 0xb6, 0x84, 0x3d, 0x7f, 0x9d, 0x02, 0xa5, 0xf0, 0xa2, 0xb1, 0x21, 0x04,
];

fn fixture() -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let id = SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("layout-test-{}-{id}", std::process::id()));
    fs::create_dir(&path).unwrap();
    path
}

fn populate(root: &Path) {
    let module = root.join(MODULE_PATH);
    fs::create_dir_all(module.join("notes")).unwrap();
    fs::write(module.join("initstate"), b"live\n").unwrap();
    fs::write(module.join("notes/.note.gnu.build-id"), NOTE).unwrap();
}

// Known SHA-256 test vectors. The production digest provider belongs to
// the BOOT build. The library must pass all 36 bytes, including the header.
fn digest(bytes: &[u8]) -> [u8; 32] {
    if bytes == NOTE {
        DIGEST
    } else {
        assert_eq!(bytes, OTHER);
        DIFFERENT
    }
}

#[test]
fn explicit_pins_do_not_fall_back_to_another_build() {
    let root = fixture();
    populate(&root);
    let sha = ModulePin::Sha256 {
        expected: DIGEST,
        digest,
    };
    for pin in [PIN, ModulePin::Exact(NOTE), sha] {
        assert_eq!(check_module(&root, pin), Ok(()));
    }
    fs::write(
        root.join(MODULE_PATH).join("notes/.note.gnu.build-id"),
        OTHER,
    )
    .unwrap();
    for pin in [PIN, ModulePin::Exact(NOTE), sha] {
        assert_eq!(
            check_module(&root, pin),
            Err(ModuleError::WrongLoadedModule)
        );
    }
    assert_eq!(check_module(&root, ModulePin::Exact(OTHER)), Ok(()));
    assert_eq!(
        check_module(
            &root,
            ModulePin::Sha256 {
                expected: DIFFERENT,
                digest
            }
        ),
        Ok(())
    );
    println!("MODULE\tpins\t8");
}

#[test]
fn unavailable_or_not_live_fails_before_note_and_second_identity() {
    let root = fixture();
    let path = root.join(MODULE_PATH);
    assert_eq!(check_module(&root, PIN), Err(ModuleError::Unavailable));
    fs::create_dir_all(&path).unwrap();
    assert_eq!(check_module(&root, PIN), Err(ModuleError::Unavailable));
    for raw in [
        b"".as_slice(),
        b"live",
        b"live\r\n",
        b"live\n\0",
        b"live\n\n",
        b"coming\n",
        b"going\n",
    ] {
        fs::write(path.join("initstate"), raw).unwrap();
        assert_eq!(
            inspect(&root, |_| panic!("note was checked before live")),
            Err(ModuleError::NotLive)
        );
    }
    fs::write(path.join("initstate"), b"live\n").unwrap();
    assert_eq!(check_module(&root, PIN), Err(ModuleError::Unavailable));
    println!("MODULE\tstate\t10");
}

#[test]
fn every_note_byte_and_exact_length_are_significant() {
    let root = fixture();
    populate(&root);
    let path = root.join(MODULE_PATH).join("notes/.note.gnu.build-id");
    for i in 0..NOTE.len() {
        let mut wrong = NOTE;
        wrong[i] ^= 1;
        fs::write(&path, wrong).unwrap();
        assert_eq!(
            check_module(&root, PIN),
            Err(ModuleError::WrongLoadedModule)
        );
    }
    for bad in [
        NOTE[16..].to_vec(),
        NOTE[..35].to_vec(),
        [NOTE.as_slice(), &[0]].concat(),
        vec![],
        vec![0; 8192],
    ] {
        fs::write(&path, bad).unwrap();
        assert_eq!(
            inspect(&root, |_| panic!("invalid shape reached digest")),
            Err(ModuleError::WrongLoadedModule)
        );
    }
    println!("MODULE\tnote\t41");
}

#[test]
fn changed_state_or_replaced_directory_invalidates_the_first_read() {
    for case in ["different-state", "gone", "replaced"] {
        let root = fixture();
        populate(&root);
        let path = root.join(MODULE_PATH);
        let before = identity(&path).unwrap();
        let result = inspect(&root, |raw| {
            assert_eq!(raw, NOTE);
            if case == "different-state" {
                fs::write(path.join("initstate"), b"going\n").unwrap();
            } else {
                fs::rename(&path, root.join("previous")).unwrap();
                if case == "replaced" {
                    populate(&root);
                    assert_ne!(before, identity(&path).unwrap());
                }
            }
            true
        });
        assert_eq!(result, Err(ModuleError::Changed));
        if case == "replaced" {
            // Both directories contain the exact same live state and note.
            assert_eq!(check_module(&root, PIN), Ok(()));
        }
    }
    println!("MODULE\tidentity\t3");
}

#[test]
fn the_merged_module_by_its_own_name_and_never_both() {
    let root = fixture();
    let merged = root.join(MERGED_PATH);
    fs::create_dir_all(merged.join("notes")).unwrap();
    fs::write(merged.join("initstate"), b"live\n").unwrap();
    fs::write(merged.join("notes/.note.gnu.build-id"), NOTE).unwrap();
    assert_eq!(check_module(&root, PIN), Ok(()));
    fs::write(merged.join("notes/.note.gnu.build-id"), OTHER).unwrap();
    assert_eq!(
        check_module(&root, PIN),
        Err(ModuleError::WrongLoadedModule)
    );
    fs::write(merged.join("notes/.note.gnu.build-id"), NOTE).unwrap();
    fs::write(merged.join("initstate"), b"coming\n").unwrap();
    assert_eq!(check_module(&root, PIN), Err(ModuleError::NotLive));
    fs::write(merged.join("initstate"), b"live\n").unwrap();
    // Both names at once: not the module this BOOT knows.
    populate(&root);
    assert_eq!(
        check_module(&root, PIN),
        Err(ModuleError::WrongLoadedModule)
    );
    println!("MODULE\tmerged\t4");
}

#[test]
fn the_platform_module_by_its_own_name_and_never_two() {
    // n106: a22x_modem alone is the module; with either older name also
    // loaded it is not the module this BOOT knows.
    for other in [MODULE_PATH, MERGED_PATH] {
        let root = fixture();
        let platform = root.join(PLATFORM_PATH);
        fs::create_dir_all(platform.join("notes")).unwrap();
        fs::write(platform.join("initstate"), b"live\n").unwrap();
        fs::write(platform.join("notes/.note.gnu.build-id"), NOTE).unwrap();
        assert_eq!(check_module(&root, PIN), Ok(()));
        fs::write(platform.join("notes/.note.gnu.build-id"), OTHER).unwrap();
        assert_eq!(
            check_module(&root, PIN),
            Err(ModuleError::WrongLoadedModule)
        );
        fs::write(platform.join("notes/.note.gnu.build-id"), NOTE).unwrap();
        let second = root.join(other);
        fs::create_dir_all(second.join("notes")).unwrap();
        fs::write(second.join("initstate"), b"live\n").unwrap();
        fs::write(second.join("notes/.note.gnu.build-id"), NOTE).unwrap();
        assert_eq!(
            check_module(&root, PIN),
            Err(ModuleError::WrongLoadedModule)
        );
    }
    println!("MODULE\tplatform\t3");
}
