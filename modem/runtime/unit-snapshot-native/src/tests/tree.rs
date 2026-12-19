// SPDX-License-Identifier: GPL-2.0-or-later
use crate::files::{Files, hash};
use crate::{DROP_IN, MM, OFONO, STORE, WRITER_PATH};
use a22x_admission_native::{GENERATION, LAUNCHER, R1_READY};
use std::fs::{self, File, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

pub const READER: &str = "/run/a22x/native-r.reader";
pub const MODEM_POLICY: &[u8] = include_bytes!("../../../portable/policy/a22x-modemd.conf");
pub const ADAPTER_POLICY: &[u8] = include_bytes!("../../../portable/policy/a22x-ofono.conf");
pub const MM_CONFIG: &str = "/etc/dbus-1/system.d/a22x-modemd.conf";
pub const OFONO_CONFIG: &str = "/usr/share/dbus-1/system.d/a22x-ofono.conf";
pub const LAUNCH: &[u8] = b"synthetic launcher";
pub const READY: &[u8] = b"synthetic helper";
pub const WRITER: &[u8] = b"synthetic writer";

pub struct Tree(PathBuf);

impl Tree {
    pub fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "a22x-units-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, Permissions::from_mode(0o700)).unwrap();
        Self(root)
    }

    pub fn path(&self, path: &str) -> PathBuf {
        assert!(!path.contains("..") && !path.starts_with("//"));
        self.0.join(path.strip_prefix('/').unwrap())
    }

    pub fn files(&self) -> Files {
        Files::fixture(File::open(&self.0).unwrap())
    }

    pub fn put(&self, path: &str, data: impl AsRef<[u8]>, mode: u32) {
        let path = self.path(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, data).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
    }

    pub fn base(&self) {
        let unit = include_str!("../../../portable/units/a22x-modemd-r1.service.in");
        let path = |id| format!("/run/systemd/system/{id}");
        self.put(&path(MM), unit, 0o644);
        self.put(
            &path(OFONO),
            include_bytes!("../../../portable/units/a22x-ofono-r1.service.in"),
            0o644,
        );
        self.put(
            &path(STORE),
            include_bytes!("../../../portable/profiles/mm-inbox-v2/a22x-sms-store.service"),
            0o644,
        );
        self.put(
            DROP_IN,
            b"[Service]\nExecCondition=/run/a22x/libexec/a22x-layout %n\n",
            0o644,
        );
        self.put(LAUNCHER, LAUNCH, 0o755);
        self.put(R1_READY[0][0], READY, 0o755);
        self.put(WRITER_PATH, WRITER, 0o755);
        self.put(
            READER,
            format!(
                "R1 {} {GENERATION} {}\n",
                env!("A22X_READER_SOURCE"),
                hash(LAUNCH.to_vec())
            ),
            0o644,
        );
        self.put(
            "/run/a22x/share/dbus-1/system.d/a22x-modemd.conf",
            MODEM_POLICY,
            0o644,
        );
        self.put(
            "/run/a22x/share/dbus-1/system.d/a22x-ofono.conf",
            ADAPTER_POLICY,
            0o644,
        );
    }

    pub fn populated() -> Self {
        let tree = Self::new();
        tree.base();
        tree.put(MM_CONFIG, MODEM_POLICY, 0o644);
        tree.put(OFONO_CONFIG, ADAPTER_POLICY, 0o644);
        tree
    }
}

#[test]
fn each_policy_has_one_location_and_matches_boot_and_reference() {
    for name in ["a22x-modemd.conf", "a22x-ofono.conf"] {
        let adapter = name == "a22x-ofono.conf";
        let data = if adapter {
            ADAPTER_POLICY
        } else {
            MODEM_POLICY
        };
        let primary = if adapter { OFONO_CONFIG } else { MM_CONFIG };
        let alternative = if adapter {
            "/etc/dbus-1/system.d/a22x-ofono.conf"
        } else {
            "/usr/share/dbus-1/system.d/a22x-modemd.conf"
        };
        let other = if adapter {
            (MM_CONFIG, MODEM_POLICY)
        } else {
            (OFONO_CONFIG, ADAPTER_POLICY)
        };
        let t = Tree::new();
        t.base();
        t.put(other.0, other.1, 0o644);
        assert_eq!(t.files().measure().err(), Some("unit-policy-count"));
        t.put(alternative, data, 0o644);
        t.files().measure().unwrap();
        t.put(primary, data, 0o644);
        assert_eq!(t.files().measure().err(), Some("unit-policy-count"));
        let t = Tree::populated();
        t.put(primary, b"different policy", 0o644);
        assert_eq!(t.files().measure().err(), Some("unit-pin"));
        t.put(
            &format!("/run/a22x/share/dbus-1/system.d/{name}"),
            b"different policy",
            0o644,
        );
        assert_eq!(t.files().measure().err(), Some("unit-pin"));
    }
}

#[test]
fn pin_unit_and_drop_in_bytes() {
    for path in [
        DROP_IN,
        "/run/systemd/system/a22x-modemd.service",
        "/run/systemd/system/a22x-ofono.service",
        "/run/systemd/system/a22x-sms-store.service",
    ] {
        let t = Tree::populated();
        let mut bytes = fs::read(t.path(path)).unwrap();
        bytes.push(b'\n');
        t.put(path, bytes, 0o644);
        assert_eq!(t.files().measure().err(), Some("unit-pin"));
    }
}

#[test]
fn exact_reader_framing_rust_source_reference_and_launched_tool() {
    let t = Tree::populated();
    let reader = fs::read(t.path(READER)).unwrap();
    assert_eq!(reader.len(), 198);
    for offset in [0, 2, 3, 66, 67, 68, 131, 132, 133, 196, 197] {
        let mut bytes = reader.clone();
        bytes[offset] ^= 1;
        t.put(READER, bytes, 0o644);
        assert_eq!(t.files().measure().err(), Some("unit-reader"), "{offset}");
    }
    t.put(READER, &reader[..197], 0o644);
    assert_eq!(t.files().measure().err(), Some("unit-reader"));
    t.put(READER, [reader.as_slice(), b"\n"].concat(), 0o644);
    assert_eq!(t.files().measure().err(), Some("unit-file"));
    t.put(READER, reader, 0o644);
    t.put(LAUNCHER, b"changed launcher", 0o755);
    assert_eq!(t.files().measure().err(), Some("unit-reader"));
}

#[test]
fn no_links_special_files_untrusted_parents_or_oversized_input() {
    use std::os::unix::fs::symlink;
    let t = Tree::populated();
    fs::hard_link(t.path(LAUNCHER), t.path("/second-launcher")).unwrap();
    assert_eq!(t.files().measure().err(), Some("unit-file"));
    let t = Tree::new();
    t.base();
    t.put(MM_CONFIG, MODEM_POLICY, 0o644);
    fs::create_dir_all(t.path(OFONO_CONFIG).parent().unwrap()).unwrap();
    symlink(
        t.path("/run/a22x/share/dbus-1/system.d/a22x-ofono.conf"),
        t.path(OFONO_CONFIG),
    )
    .unwrap();
    assert_eq!(t.files().measure().err(), Some("unit-file"));
    let t = Tree::new();
    t.base();
    symlink(t.path("/run/a22x/share"), t.path("/etc")).unwrap();
    assert_eq!(t.files().measure().err(), Some("unit-lookup"));
    let t = Tree::new();
    t.base();
    fs::create_dir_all(t.path(MM_CONFIG)).unwrap();
    assert_eq!(t.files().measure().err(), Some("unit-file"));
    let t = Tree::populated();
    fs::set_permissions(t.path("/run/a22x"), Permissions::from_mode(0o775)).unwrap();
    assert_eq!(t.files().measure().err(), Some("unit-parent"));
    for (path, mode, limit) in [
        (LAUNCHER, 0o755, 16 << 20),
        (WRITER_PATH, 0o755, 1 << 20),
        (OFONO_CONFIG, 0o644, 8192),
        (DROP_IN, 0o644, 4096),
    ] {
        let t = Tree::populated();
        fs::set_permissions(t.path(path), Permissions::from_mode(mode ^ 0o020)).unwrap();
        assert_eq!(t.files().measure().err(), Some("unit-file"));
        t.put(path, [], mode);
        assert_eq!(t.files().measure().err(), Some("unit-file"));
        // Sparse fixture exercises the bound without reading a large file.
        fs::OpenOptions::new()
            .write(true)
            .open(t.path(path))
            .unwrap()
            .set_len(limit + 1)
            .unwrap();
        assert_eq!(t.files().measure().err(), Some("unit-file"));
    }
}

#[test]
fn rechecks_same_bytes_new_inode_absence_and_changed_data_after_read() {
    for change in 0..3 {
        let t = Tree::populated();
        let mut files = t.files();
        files.measure().unwrap();
        files.recheck().unwrap();
        match change {
            0 => {
                fs::rename(t.path(OFONO_CONFIG), t.path("/first-policy")).unwrap();
                t.put(OFONO_CONFIG, ADAPTER_POLICY, 0o644);
            }
            1 => t.put(
                "/etc/dbus-1/system.d/a22x-ofono.conf",
                ADAPTER_POLICY,
                0o644,
            ),
            _ => t.put(R1_READY[0][0], b"modified helper", 0o755),
        }
        assert_eq!(files.recheck(), Err("unit-tree-changed"));
    }
}

#[test]
fn other_programs_may_use_the_shared_directories_but_not_replace_them() {
    let t = Tree::populated();
    let mut files = t.files();
    files.measure().unwrap();
    for dir in ["/run", "/run/systemd/system", "/etc", "/etc/dbus-1/system.d"] {
        fs::create_dir_all(t.path(dir)).unwrap();
        fs::write(t.path(&format!("{dir}/other-program")), b"x").unwrap();
        fs::create_dir(t.path(&format!("{dir}/other-directory"))).unwrap();
        files.recheck().unwrap();
        fs::remove_file(t.path(&format!("{dir}/other-program"))).unwrap();
        files.recheck().unwrap();
    }
    fs::set_permissions(t.path("/run/a22x"), Permissions::from_mode(0o711)).unwrap();
    assert_eq!(files.recheck(), Err("unit-tree-changed"));
    let t = Tree::populated();
    let mut files = t.files();
    files.measure().unwrap();
    fs::rename(t.path("/run/a22x"), t.path("/run/old")).unwrap();
    fs::create_dir(t.path("/run/a22x")).unwrap();
    assert!(files.recheck().is_err());
}
