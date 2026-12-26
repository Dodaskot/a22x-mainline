// SPDX-License-Identifier: GPL-2.0-or-later
//! Synthetic fixtures only. No system root, kernel images, real mounts,
//! programs, device nodes or production release digests are needed.
use super::*;
use crate::index::{BASE, COLD, DIR, MEMBERS, OWNER, POWER, Set};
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

fn data(set: Set) -> BTreeMap<String, Vec<u8>> {
    let mut bytes = BTreeMap::new();
    for e in entries(set) {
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
        Self::of(Set::Five)
    }

    fn of(set: Set) -> Self {
        let root = scratch();
        let m = root.metadata().unwrap();
        let bytes = data(set);
        for e in entries(set) {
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
    assert_eq!(paths(Set::Five).len(), 29);
    assert_eq!(paths(Set::Three).len(), 27);
    assert_eq!(paths(Set::Two).len(), 26);
    assert_eq!(paths(Set::One).len(), 25);
    for set in [Set::Five, Set::Three, Set::Two, Set::One] {
        assert!(paths(set).iter().all(|p| !p.starts_with('/')));
        assert!(!paths(set).iter().any(|p| p.ends_with("kernel-set.json")));
        assert_eq!(
            entries(set).iter().filter(|e| e.mode() == 0o644).count(),
            21
        );
        assert_eq!(entries(set).iter().filter(|e| e.mode() == 0o755).count(), 3);
    }
    // The three are the five without the owner, in the same order.
    let three: Vec<String> = paths(Set::Five)
        .into_iter()
        .filter(|p| !OWNER.iter().any(|o| p.ends_with(&format!("/{o}"))))
        .collect();
    assert_eq!(three, paths(Set::Three));
    assert_eq!(
        Set::Three.members(),
        ["runtime.ko", "power-restore.ko", "cold-initializer.ko"]
    );
    assert_eq!(Set::Five.members(), MEMBERS);
    // The two are the three without the cold initializer, in the same order.
    let two: Vec<String> = paths(Set::Three)
        .into_iter()
        .filter(|p| !p.ends_with(&format!("/{COLD}")))
        .collect();
    assert_eq!(two, paths(Set::Two));
    assert_eq!(Set::Two.members(), ["runtime.ko", "power-restore.ko"]);
    // The one is the two without the power restore, in the same order.
    let one: Vec<String> = paths(Set::Two)
        .into_iter()
        .filter(|p| !p.ends_with(&format!("/{POWER}")))
        .collect();
    assert_eq!(one, paths(Set::One));
    assert_eq!(Set::One.members(), ["runtime.ko"]);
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
    for name in [
        "",
        "a22x-modem",
        "kernel-set.json",
        "../runtime.ko",
        "runtime.ko/",
    ] {
        assert!(result.get(name).is_err());
    }
    result.recheck_from(&tree).unwrap();
}

#[test]
fn another_build_of_a_member_is_accepted_by_structure() {
    let tree = Tree::new();
    write(
        tree.path(&format!("{DIR}/runtime.ko")),
        b"another build",
        0o600,
    );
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
    for e in entries(Set::Five) {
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
        tree.replace = Some((
            format!("run/a22x/modules/{RELEASE}/modules.weakdep"),
            target.clone(),
        ));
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

#[test]
fn the_three_module_set_with_the_owner_inside_runtime() {
    let tree = Tree::of(Set::Three);
    let result = verify_from(&tree).unwrap();
    assert_eq!(result.set(), Set::Three);
    assert_eq!(result.files.iter().filter(|e| e.held.is_some()).count(), 3);
    for name in Set::Three.members() {
        assert_eq!(result.get(name).unwrap().stream_position().unwrap(), 0);
    }
    for name in OWNER {
        assert!(matches!(result.get(name), Err("kernel-name")));
    }
    result.recheck_from(&tree).unwrap();
    // An owner module appearing later is a changed directory.
    write(tree.path(&format!("{DIR}/{}", OWNER[1])), b"late", 0o600);
    assert!(result.recheck_from(&tree).is_err());
    assert_eq!(verify_from(&Tree::new()).unwrap().set(), Set::Five);
}

#[test]
fn no_mix_of_the_two_sets() {
    // The five without the second owner module: incomplete.
    let tree = Tree::new();
    fs::rename(
        tree.path(&format!("{DIR}/{}", OWNER[1])),
        tree.root.join("away"),
    )
    .unwrap();
    assert!(matches!(verify_from(&tree), Err("kernel-list")));
    // The five without the first: read as three, the second is one too many.
    let tree = Tree::new();
    fs::rename(
        tree.path(&format!("{DIR}/{}", OWNER[0])),
        tree.root.join("away"),
    )
    .unwrap();
    assert!(matches!(verify_from(&tree), Err("kernel-entry")));
    // The three plus either owner module.
    for name in OWNER {
        let tree = Tree::of(Set::Three);
        write(tree.path(&format!("{DIR}/{name}")), b"extra", 0o600);
        assert!(verify_from(&tree).is_err());
    }
    // The first owner module as a symbolic link is not a reason to read three.
    let tree = Tree::new();
    let path = tree.path(&format!("{DIR}/{}", OWNER[0]));
    fs::rename(&path, tree.root.join("ordinary")).unwrap();
    symlink(tree.root.join("ordinary"), &path).unwrap();
    assert!(verify_from(&tree).is_err());
}

#[test]
fn the_two_module_set_with_the_cold_initializer_inside_runtime() {
    let tree = Tree::of(Set::Two);
    let result = verify_from(&tree).unwrap();
    assert_eq!(result.set(), Set::Two);
    assert_eq!(result.files.iter().filter(|e| e.held.is_some()).count(), 2);
    for name in Set::Two.members() {
        assert_eq!(result.get(name).unwrap().stream_position().unwrap(), 0);
    }
    for name in OWNER.into_iter().chain([COLD]) {
        assert!(matches!(result.get(name), Err("kernel-name")));
    }
    result.recheck_from(&tree).unwrap();
    // A cold initializer appearing later is a changed directory.
    write(tree.path(&format!("{DIR}/{COLD}")), b"late", 0o600);
    assert!(result.recheck_from(&tree).is_err());
    assert_eq!(
        verify_from(&Tree::of(Set::Three)).unwrap().set(),
        Set::Three
    );
}

#[test]
fn no_mix_with_the_two_set() {
    // The two plus an owner module: read as five, incomplete.
    for name in OWNER {
        let tree = Tree::of(Set::Two);
        write(tree.path(&format!("{DIR}/{name}")), b"extra", 0o600);
        assert!(verify_from(&tree).is_err());
    }
    // The five without the cold initializer: incomplete.
    let tree = Tree::new();
    fs::rename(tree.path(&format!("{DIR}/{COLD}")), tree.root.join("away")).unwrap();
    assert!(matches!(verify_from(&tree), Err("kernel-list")));
    // The three without the cold initializer and with an owner module: no set.
    let tree = Tree::of(Set::Three);
    fs::rename(tree.path(&format!("{DIR}/{COLD}")), tree.root.join("away")).unwrap();
    write(tree.path(&format!("{DIR}/{}", OWNER[1])), b"extra", 0o600);
    assert!(verify_from(&tree).is_err());
    // The cold initializer as a symbolic link is not a reason to read three.
    let tree = Tree::of(Set::Three);
    let path = tree.path(&format!("{DIR}/{COLD}"));
    fs::rename(&path, tree.root.join("ordinary")).unwrap();
    symlink(tree.root.join("ordinary"), &path).unwrap();
    assert!(verify_from(&tree).is_err());
}

#[test]
fn the_one_module_set_with_everything_inside_runtime() {
    let tree = Tree::of(Set::One);
    let result = verify_from(&tree).unwrap();
    assert_eq!(result.set(), Set::One);
    assert_eq!(result.files.iter().filter(|e| e.held.is_some()).count(), 1);
    assert_eq!(
        result.get("runtime.ko").unwrap().stream_position().unwrap(),
        0
    );
    for name in OWNER.into_iter().chain([COLD, POWER]) {
        assert!(matches!(result.get(name), Err("kernel-name")));
    }
    result.recheck_from(&tree).unwrap();
    // A power restore appearing later is a changed directory.
    write(tree.path(&format!("{DIR}/{POWER}")), b"late", 0o600);
    assert!(result.recheck_from(&tree).is_err());
    // The other sets still verify as themselves.
    for set in [Set::Five, Set::Three, Set::Two] {
        assert_eq!(verify_from(&Tree::of(set)).unwrap().set(), set);
    }
}

#[test]
fn no_mix_with_the_one_set() {
    // The one plus an owner module: read as five, incomplete.
    for name in OWNER {
        let tree = Tree::of(Set::One);
        write(tree.path(&format!("{DIR}/{name}")), b"extra", 0o600);
        assert!(verify_from(&tree).is_err());
    }
    // The one plus the cold initializer: read as three, without power-restore.ko.
    let tree = Tree::of(Set::One);
    write(tree.path(&format!("{DIR}/{COLD}")), b"extra", 0o600);
    assert!(verify_from(&tree).is_err());
    // The three without the power restore: incomplete.
    let tree = Tree::of(Set::Three);
    fs::rename(tree.path(&format!("{DIR}/{POWER}")), tree.root.join("away")).unwrap();
    assert!(verify_from(&tree).is_err());
    // The two without the power restore but with the cold initializer: three,
    // incomplete.
    let tree = Tree::of(Set::Two);
    fs::rename(tree.path(&format!("{DIR}/{POWER}")), tree.root.join("away")).unwrap();
    write(tree.path(&format!("{DIR}/{COLD}")), b"extra", 0o600);
    assert!(verify_from(&tree).is_err());
    // The power restore as a symbolic link is not a reason to read two.
    let tree = Tree::of(Set::Two);
    let path = tree.path(&format!("{DIR}/{POWER}"));
    fs::rename(&path, tree.root.join("ordinary")).unwrap();
    symlink(tree.root.join("ordinary"), &path).unwrap();
    assert!(verify_from(&tree).is_err());
}
