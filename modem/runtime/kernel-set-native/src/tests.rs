// SPDX-License-Identifier: GPL-2.0-or-later
//! Synthetic fixtures only. No system root, kernel images, real mounts,
//! programs, device nodes or production release digests are needed.
use super::*;
use crate::index::{BASE, DIR, MEMBERS};
use a22x_platform_native::RELEASE;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions, Permissions};
use std::io::Seek;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

fn synthetic_elf() -> Vec<u8> {
    let mut bytes = vec![0; 64];
    bytes[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    bytes[16..21].copy_from_slice(&[3, 0, 183, 0, 1]);
    bytes[24] = 1;
    bytes[52] = 64;
    bytes
}

fn data() -> BTreeMap<String, Vec<u8>> {
    let mut bytes = BTreeMap::new();
    for e in entries() {
        let raw = match e.kind {
            Kind::Member(name) => format!("fixture-{name}").into_bytes(),
            Kind::Launcher | Kind::BoundLauncher | Kind::Selector => synthetic_elf(),
            Kind::Companion => b"fixture".to_vec(),
            Kind::OptionalEmpty => Vec::new(),
        };
        bytes.insert(e.path, raw);
    }
    bytes
}

fn scratch() -> PathBuf {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let n = SERIAL.fetch_add(1, Ordering::Relaxed);
    let p = std::env::temp_dir().join(format!("synthetic-group-{time}-{n}"));
    fs::DirBuilder::new().mode(0o700).create(&p).unwrap();
    p
}

fn chmod(path: impl AsRef<Path>, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

fn write(path: impl AsRef<Path>, data: &[u8], mode: u32) {
    let path = path.as_ref();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
    chmod(path, mode);
}

fn bound() -> String {
    format!("{DIR}/{RELEASE}/a22x-modem")
}
fn launcher() -> String {
    format!("{BASE}/a22x-modem")
}

struct Tree {
    root: PathBuf,
    owner: (u32, u32),
    aliases: BTreeMap<String, String>,
    calls: RefCell<Vec<String>>,
    replace: Option<(String, String)>,
}

impl Tree {
    fn new() -> Self {
        let root = scratch();
        let m = root.metadata().unwrap();
        let bytes = data();
        for e in entries() {
            write(root.join(&e.path), &bytes[&e.path], e.mode());
        }
        chmod(root.join(DIR), 0o700);
        chmod(root.join(DIR).join(RELEASE), 0o700);
        // Model the two names of a bind by returning an independent open of
        // the launcher for both paths. Neither descriptor uses a hard link.
        Self {
            root,
            owner: (m.uid(), m.gid()),
            aliases: BTreeMap::from([(bound(), launcher())]),
            calls: RefCell::new(Vec::new()),
            replace: None,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn swap(&self, name: &str) {
        let file = self.path(name);
        let mode = file.metadata().unwrap().mode() & 0o7777;
        let copy = self.root.join("new");
        write(&copy, &fs::read(&file).unwrap(), mode);
        fs::rename(copy, file).unwrap();
    }

    fn file(&self, name: &str, flags: i32) -> Result<File> {
        OpenOptions::new()
            .read(true)
            .custom_flags(flags | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.path(name))
            .map_err(|_| "fixture-open")
    }
}

impl FileSource for Tree {
    fn open(&self, path: &str) -> Result<File> {
        self.calls.borrow_mut().push(path.to_owned());
        if let Some((trigger, name)) = &self.replace
            && path == trigger
        {
            self.swap(name);
        }
        let name = self.aliases.get(path).map(String::as_str).unwrap_or(path);
        self.file(name, 0)
    }
    fn open_dir(&self, path: &str) -> Result<File> {
        self.file(path, libc::O_DIRECTORY)
    }
    fn owner(&self) -> (u32, u32) {
        self.owner
    }
}

#[test]
fn canonical_inventory_without_any_hash_list() {
    assert_eq!(paths().len(), 29);
    assert!(paths().iter().all(|p| !p.starts_with('/')));
    assert!(!paths().iter().any(|p| p.ends_with("kernel-set.json")));
    assert_eq!(entries().iter().filter(|e| e.mode() == 0o644).count(), 21);
    assert_eq!(entries().iter().filter(|e| e.mode() == 0o755).count(), 3);
    assert!(DIR.ends_with(RELEASE));
}

#[test]
fn initial_success_keeps_only_the_five_group_files() {
    let tree = Tree::new();
    let result = verify_from(&tree).unwrap();
    assert_eq!(result.files.iter().filter(|e| e.held.is_some()).count(), 5);
    for name in MEMBERS {
        let mut f = result.get(name).unwrap();
        assert_eq!(f.stream_position().unwrap(), 0);
        let group = tree.path(&format!("{DIR}/{name}")).metadata().unwrap();
        let actual = f.metadata().unwrap();
        assert!(Identity::from(&actual) == Identity::from(&group));
    }
    for name in ["", "a22x-modem", "kernel-set.json", "../runtime.ko", "runtime.ko/"] {
        assert!(result.get(name).is_err());
    }
    result.recheck_from(&tree).unwrap();
}

#[test]
fn another_build_of_a_member_is_accepted_by_structure() {
    let tree = Tree::new();
    write(tree.path(&format!("{DIR}/runtime.ko")), b"another build", 0o600);
    verify_from(&tree).unwrap();
}

#[test]
fn size_limits_still_apply() {
    let tree = Tree::new();
    write(tree.path(&format!("{DIR}/runtime.ko")), b"", 0o600);
    assert!(matches!(verify_from(&tree), Err("kernel-size")));
    let tree = Tree::new();
    write(tree.path(&launcher()), &synthetic_elf()[..32], 0o755);
    assert!(matches!(verify_from(&tree), Err("kernel-size")));
}

#[test]
fn same_content_is_insufficient_for_launcher_bind() {
    let mut tree = Tree::new();
    tree.aliases.clear();
    assert!(matches!(verify_from(&tree), Err("kernel-bind")));
    let tree = Tree::new();
    fs::hard_link(tree.path(&launcher()), tree.root.join("hard")).unwrap();
    assert!(matches!(verify_from(&tree), Err("kernel-metadata")));
}

#[test]
fn metadata_each_path_and_both_directories() {
    let mut tree = Tree::new();
    for e in entries() {
        let path = if e.kind == Kind::BoundLauncher {
            tree.path(&launcher())
        } else {
            tree.path(&e.path)
        };
        chmod(&path, e.mode() ^ 0o001);
        assert!(verify_from(&tree).is_err());
        chmod(&path, e.mode());
    }
    for path in [tree.path(DIR), tree.path(DIR).join(RELEASE)] {
        chmod(&path, 0o750);
        assert!(verify_from(&tree).is_err());
        chmod(&path, 0o700);
    }
    tree.owner.0 ^= 1;
    assert!(verify_from(&tree).is_err());
    tree.owner.0 ^= 1;
    tree.owner.1 ^= 1;
    assert!(verify_from(&tree).is_err());
    tree.owner.1 ^= 1;
    verify_from(&tree).unwrap();
}

#[test]
fn exact_inventory_directory_and_member_names() {
    for parent in [DIR.to_owned(), format!("{DIR}/{RELEASE}")] {
        let tree = Tree::new();
        write(tree.path(&parent).join("unlisted"), b"extra", 0o600);
        assert!(matches!(verify_from(&tree), Err("kernel-entry")));
        let tree = Tree::new();
        let name = if parent == DIR {
            "runtime.ko"
        } else {
            "a22x-modem"
        };
        fs::rename(tree.path(&parent).join(name), tree.root.join("absent")).unwrap();
        assert!(matches!(verify_from(&tree), Err("kernel-list")));
    }
}

#[test]
fn symlink_refused() {
    let tree = Tree::new();
    let path = tree.path(&format!("{DIR}/runtime.ko"));
    let moved = tree.root.join("ordinary");
    fs::rename(&path, &moved).unwrap();
    symlink(moved, path).unwrap();
    assert!(verify_from(&tree).is_err());
}

#[test]
fn executable_paths_require_elf_identification() {
    for name in [launcher(), "run/a22x/conn/a22x-conn-select".to_owned()] {
        let tree = Tree::new();
        let mut raw = synthetic_elf();
        raw[18] ^= 1;
        fs::write(tree.path(&name), &raw).unwrap();
        assert!(matches!(verify_from(&tree), Err("kernel-elf")));
    }
}

#[test]
fn reject_change_before_return_and_after_capture() {
    for target in [
        format!("{DIR}/runtime.ko"),
        format!("run/a22x/modules/{RELEASE}/modules.dep"),
    ] {
        let mut tree = Tree::new();
        tree.replace = Some((format!("run/a22x/modules/{RELEASE}/modules.weakdep"), target.clone()));
        assert!(verify_from(&tree).is_err());
        let tree = Tree::new();
        let result = verify_from(&tree).unwrap();
        tree.swap(&target);
        assert!(result.recheck_from(&tree).is_err());
        if target.ends_with("runtime.ko") {
            assert!(result.get("runtime.ko").is_err());
        }
    }
    let tree = Tree::new();
    let result = verify_from(&tree).unwrap();
    write(tree.path(DIR).join("unlisted"), b"extra", 0o600);
    assert!(result.recheck_from(&tree).is_err());
}
