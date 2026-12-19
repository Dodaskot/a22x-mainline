// SPDX-License-Identifier: GPL-2.0-or-later
//! All tests use fresh unprivileged directories. Never call capture() here.
use super::*;
use std::fs::{self, DirBuilder, Permissions};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

const MM: &[u8] = include_bytes!("../../portable/policy/a22x-modemd.conf");
const OFONO: &[u8] = include_bytes!("../../portable/policy/a22x-ofono.conf");
/// What the ModemManager package of the distributions grants (shape only).
const STOCK_MM: &str = r#"<busconfig>
  <policy user="root"><allow own="org.freedesktop.ModemManager1"/></policy>
  <policy context="default"><allow send_destination="org.freedesktop.ModemManager1"/></policy>
</busconfig>"#;
const MAIN: &str = r#"<busconfig>
  <policy context="default"><deny own="*"/><allow send_type="method_call"/></policy>
  <includedir>system.d</includedir>
</busconfig>"#;

struct Tree(PathBuf);
impl Tree {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "bus-policy-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        DirBuilder::new().mode(0o755).create(&path).unwrap();
        let tree = Self(path);
        for dir in [BOOT, DIRECTORIES[0], DIRECTORIES[1]] {
            DirBuilder::new()
                .recursive(true)
                .mode(0o755)
                .create(tree.0.join(dir))
                .unwrap();
        }
        tree.put(&format!("{BOOT}/{}", OWN[0]), MM);
        tree.put(&format!("{BOOT}/{}", OWN[1]), OFONO);
        tree.put("usr/share/dbus-1/system.conf", MAIN.as_bytes());
        tree
    }
    fn put(&self, path: &str, data: &[u8]) {
        let path = self.0.join(path);
        fs::write(&path, data).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
    }
    fn check(&self) -> Result<Seal> {
        let uid = fs::metadata(&self.0).unwrap().uid();
        verified(&Dir::root(&self.0, uid)?)
    }
}
impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn debian_fedora_and_arch_layouts_pass() {
    // Debian: own rules in /etc, the package's in /usr/share.
    let debian = Tree::new();
    debian.put("etc/dbus-1/system.d/a22x-modemd.conf", MM);
    debian.put("etc/dbus-1/system.d/a22x-ofono.conf", OFONO);
    debian.put(
        "usr/share/dbus-1/system.d/org.freedesktop.ModemManager1.conf",
        STOCK_MM.as_bytes(),
    );
    debian.put(
        "usr/share/dbus-1/system.d/org.freedesktop.login1.conf",
        b"<busconfig/>",
    );
    let seal = debian.check().unwrap();
    assert_eq!(seal.expected, seal.measured);
    assert_ne!(seal.measured, [0; 32]);
    // Fedora/Arch: no /etc/selinux, other package files, /etc empty.
    let other = Tree::new();
    other.put(
        "usr/share/dbus-1/system.d/org.freedesktop.ModemManager1.conf",
        STOCK_MM.as_bytes(),
    );
    other.put(
        "usr/share/dbus-1/system.d/net.reactivated.Fprint.conf",
        b"<busconfig/>",
    );
    other.put("usr/share/dbus-1/system.d/README", b"not read by the bus");
    assert!(other.check().is_ok());
    // Nothing installed but the BOOT sources.
    assert!(Tree::new().check().is_ok());
    // Different contents, different digest.
    assert_ne!(debian.check().unwrap(), other.check().unwrap());
}

#[test]
fn a_foreign_owner_of_either_name_is_refused() {
    for rule in [
        r#"<policy context="default"><allow own="org.ofono"/></policy>"#,
        r#"<policy user="mallory"><allow own="org.freedesktop.ModemManager1"/></policy>"#,
        r#"<policy group="users"><allow own_prefix="org.freedesktop"/></policy>"#,
        r#"<policy at_console="true"><allow own="*"/></policy>"#,
        r#"<policy context="mandatory"><allow own_prefix="org.ofono"/></policy>"#,
        r#"<policy user='nobody'><allow   own = 'org.ofono'/></policy>"#,
    ] {
        let tree = Tree::new();
        tree.put(
            "etc/dbus-1/system.d/evil.conf",
            format!("<busconfig>{rule}</busconfig>").as_bytes(),
        );
        assert_eq!(tree.check(), Err("policy-foreign-owner"), "{rule}");
    }
    // Look-alike names and commented rules are not grants.
    let tree = Tree::new();
    tree.put(
        "etc/dbus-1/system.d/fine.conf",
        br#"<busconfig>
  <policy context="default"><allow own="org.ofonox"/><allow own_prefix="org.ofono2"/></policy>
  <!-- <policy context="default"><allow own="org.ofono"/></policy> -->
  <policy user="0"><allow own="*"/></policy>
</busconfig>"#,
    );
    assert!(tree.check().is_ok());
}

#[test]
fn unsafe_files_or_unreadable_rules_are_refused() {
    let tree = Tree::new();
    tree.put("etc/dbus-1/system.d/open.conf", b"<busconfig/>");
    fs::set_permissions(
        tree.0.join("etc/dbus-1/system.d/open.conf"),
        Permissions::from_mode(0o666),
    )
    .unwrap();
    assert!(tree.check().is_err(), "writable by others");

    let tree = Tree::new();
    symlink("/etc/passwd", tree.0.join("etc/dbus-1/system.d/link.conf")).unwrap();
    assert!(tree.check().is_err(), "link");

    let tree = Tree::new();
    tree.put(
        "etc/dbus-1/system.d/broken.conf",
        b"<busconfig><allow own=\"org.ofono\"",
    );
    assert!(tree.check().is_err(), "cut element");

    let tree = Tree::new();
    tree.put(
        "etc/dbus-1/system.d/stray.conf",
        b"<allow own=\"org.ofono\"/>",
    );
    assert_eq!(tree.check(), Err("policy-syntax"), "grant outside a policy");

    let tree = Tree::new();
    fs::remove_file(tree.0.join(BOOT).join(OWN[1])).unwrap();
    assert!(tree.check().is_err(), "own BOOT rule missing");

    let tree = Tree::new();
    fs::set_permissions(tree.0.join(DIRECTORIES[1]), Permissions::from_mode(0o777)).unwrap();
    assert!(tree.check().is_err(), "directory writable by others");
}
