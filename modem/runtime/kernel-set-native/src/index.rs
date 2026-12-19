// SPDX-License-Identifier: GPL-2.0-or-later
//! One fixed inventory for the offline packager and the read-only verifier.
use a22x_platform_native::{KERNEL_DIR, RELEASE};

pub(crate) const BASE: &str = "run/a22x/lib/a22x-modem";
pub(crate) const DIR: &str = KERNEL_DIR;
pub(crate) const MEMBERS: [&str; 5] = [
    "runtime.ko",
    "power-restore.ko",
    "a22x_ccci_memory_prep.ko",
    "a22x_ccci_first_hs1.ko",
    "cold-initializer.ko",
];
const MAX_FILE: u64 = 128 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Member(&'static str),
    Launcher,
    BoundLauncher,
    Selector,
    Companion,
    OptionalEmpty,
}

pub(crate) struct Entry {
    pub path: String,
    pub kind: Kind,
}

impl Entry {
    pub fn mode(&self) -> u32 {
        match self.kind {
            Kind::Launcher | Kind::BoundLauncher | Kind::Selector => 0o755,
            Kind::Companion | Kind::OptionalEmpty => 0o644,
            _ => 0o600,
        }
    }

    pub(crate) fn accepts(&self, len: u64) -> bool {
        match self.kind {
            Kind::Launcher | Kind::BoundLauncher | Kind::Selector => (64..=MAX_FILE).contains(&len),
            Kind::OptionalEmpty => len <= MAX_FILE,
            _ => (1..=MAX_FILE).contains(&len),
        }
    }
}

pub(crate) fn entries() -> Vec<Entry> {
    let mut list = Vec::with_capacity(34);
    let mut add = |path, kind| list.push(Entry { path, kind });
    for name in MEMBERS {
        add(format!("{DIR}/{name}"), Kind::Member(name));
    }
    add(format!("{BASE}/a22x-modem"), Kind::Launcher);
    add(format!("{DIR}/{RELEASE}/a22x-modem"), Kind::BoundLauncher);
    for name in [
        "btif.ko",
        "btmtk_stp.ko",
        "wlan_6833_axi.ko",
        "wmt_chrdev_wifi.ko",
        "wmt_drv.ko",
    ] {
        add(
            format!("run/a22x/conn/kernels/{RELEASE}/{name}"),
            Kind::Companion,
        );
    }
    add("run/a22x/conn/a22x-conn-select".to_owned(), Kind::Selector);
    for name in ["a22x-conn", "a22x-modem"] {
        add(
            format!("run/systemd/system/{name}.service.d/90-e4bt-selection.conf"),
            Kind::Companion,
        );
    }
    for suffix in [
        "alias",
        "alias.bin",
        "builtin",
        "builtin.alias.bin",
        "builtin.bin",
        "builtin.modinfo",
        "dep",
        "dep.bin",
        "devname",
        "order",
        "softdep",
        "symbols",
        "symbols.bin",
        "weakdep",
    ] {
        let kind = if matches!(suffix, "dep" | "devname" | "order") {
            Kind::OptionalEmpty
        } else {
            Kind::Companion
        };
        add(format!("run/a22x/modules/{RELEASE}/modules.{suffix}"), kind);
    }
    list
}

/// Stable relative paths, checked by structure (W07: no list of hashes).
pub fn paths() -> Vec<String> {
    entries().into_iter().map(|e| e.path).collect()
}
