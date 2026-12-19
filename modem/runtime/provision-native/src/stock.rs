// SPDX-License-Identifier: GPL-2.0-or-later
use crate::{files::target, Error, Result, Root};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

pub const MM: &str = "org.freedesktop.ModemManager1";
pub const OFONO: &str = "org.ofono";
pub const MM_UNIT: &str = "ModemManager.service";
pub const OFONO_UNIT: &str = "ofono.service";
pub const MM_ALIAS: &str = "dbus-org.freedesktop.ModemManager1.service";

const UNIT_DIRS: [&str; 12] = [
    "etc/systemd/system.control",
    "run/systemd/system.control",
    "run/systemd/transient",
    "run/systemd/generator.early",
    "etc/systemd/system",
    "etc/systemd/system.attached",
    "run/systemd/system",
    "run/systemd/system.attached",
    "run/systemd/generator",
    "usr/local/lib/systemd/system",
    "usr/lib/systemd/system",
    "run/systemd/generator.late",
];
const ACTIVATION_DIRS: [&str; 5] = [
    "etc/dbus-1/system-services",
    "run/dbus-1/system-services",
    "usr/local/share/dbus-1/system-services",
    "usr/share/dbus-1/system-services",
    "lib/dbus-1/system-services",
];
const APPROVED_DIR: &str = "usr/share/dbus-1/system-services";
// The same 467 reviewed bytes used by native/src/bin/ofono_owner.
// SHA-256 6f31e0d8a0ee5d95fc6f4d2efa54321ee7bddc034fda8d3128ed06c97ad5ead9.
#[cfg(test)]
const DEBIAN_MM: &[u8] = include_bytes!("../../native/tests/debian13-mm-activation.fixture");

/// A missing mask has an empty path. Only oFono omits the alias altogether.
/// Compare these exact paths against the manager's actual FragmentPath.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StockFiles {
    pub activation: Option<&'static str>,
    pub primary: String,
    pub alias: Option<Alias>,
}

/// The first effective entry of the manager's D-Bus alias.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Alias {
    /// The /dev/null mask at this path; empty when there is no entry, as for
    /// the primary unit. systemd reports this path as its FragmentPath.
    Mask(String),
    /// The alias an enabled distribution package leaves (Mobian, Debian):
    /// a symlink at this path naming ModemManager.service. Valid only while
    /// the manager itself is masked; systemd then resolves the alias to the
    /// manager's mask (load "error" or "masked", that FragmentPath).
    NamesManager(String),
}

/// An alias target naming the manager: its bare unit name or its path in
/// one of the unit directories. No other spelling qualifies.
pub fn names_manager(target: &[u8]) -> bool {
    target == MM_UNIT.as_bytes()
        || target
            .strip_prefix(b"/")
            .and_then(|t| t.strip_suffix(b"/ModemManager.service"))
            .is_some_and(|folder| UNIT_DIRS.iter().any(|d| d.as_bytes() == folder))
}

fn provider(name: &str) -> Result<&'static str> {
    match name {
        MM => Ok(MM_UNIT),
        OFONO => Ok(OFONO_UNIT),
        _ => Err("invalid-provider"),
    }
}

fn activation_error(unit: &str) -> Error {
    match unit {
        MM_UNIT => "stock-activation-ModemManager.service",
        OFONO_UNIT => "stock-activation-ofono.service",
        _ => "invalid-provider",
    }
}

/// The distribution's own activation file. It hands the start over to the
/// systemd alias, which is masked here. Comments and the directory of the
/// program differ between distributions and have no effect.
pub fn manager_descriptor(raw: &[u8]) -> bool {
    let Ok(s) = std::str::from_utf8(raw) else {
        return false;
    };
    let mut rows = s
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    s.is_ascii()
        && rows.next() == Some("[D-BUS Service]")
        && rows.next() == Some("Name=org.freedesktop.ModemManager1")
        && rows.next().is_some_and(|line| {
            line.strip_prefix("Exec=/").is_some_and(|path| {
                path.rsplit('/').next() == Some("ModemManager")
                    && path
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"/-_.".contains(&c))
            })
        })
        && rows.next() == Some("User=root")
        && rows.next() == Some("SystemdService=dbus-org.freedesktop.ModemManager1.service")
        && rows.next().is_none()
}

const ALIAS_ERROR: Error = "stock-unit-dbus-org.freedesktop.ModemManager1.service";

impl Root {
    /// The first effective entry, including a dangling symlink: its path
    /// and target. Only a single-link symlink of the owner qualifies.
    fn first_link(&self, unit: &str, reason: Error) -> Result<Option<(String, Vec<u8>)>> {
        for folder in UNIT_DIRS {
            let path = format!("{folder}/{unit}");
            let Some(entry) = self.entry(&path)? else {
                continue;
            };
            let info = entry.metadata().map_err(|_| reason)?;
            if !info.is_symlink() || info.uid() != self.owner || info.nlink() != 1 {
                return Err(reason);
            }
            return Ok(Some((format!("/{path}"), target(&entry)?)));
        }
        Ok(None)
    }

    /// Stop at the first effective entry, including a dangling symlink.
    pub fn unit_mask(&self, unit: &str) -> Result<String> {
        let reason = match unit {
            MM_UNIT => "stock-unit-ModemManager.service",
            MM_ALIAS => ALIAS_ERROR,
            OFONO_UNIT => "stock-unit-ofono.service",
            _ => return Err("invalid-unit"),
        };
        match self.first_link(unit, reason)? {
            None => Ok(String::new()),
            Some((path, target)) if target == b"/dev/null" => Ok(path),
            Some(_) => Err(reason),
        }
    }

    /// The alias is absent, masked, or names the manager while the
    /// manager's own first entry (`primary`) is its /dev/null mask.
    pub fn alias_file(&self, primary: &str) -> Result<Alias> {
        match self.first_link(MM_ALIAS, ALIAS_ERROR)? {
            None => Ok(Alias::Mask(String::new())),
            Some((path, target)) if target == b"/dev/null" => Ok(Alias::Mask(path)),
            Some((path, target)) if names_manager(&target) && !primary.is_empty() => {
                Ok(Alias::NamesManager(path))
            }
            Some(_) => Err(ALIAS_ERROR),
        }
    }

    /// The one reviewed descriptor is a systemd handoff. No direct Exec,
    /// alternate path, duplicate or unreviewed content qualifies.
    pub fn systemd_activation(&self, name: &str, unit: &str) -> Result<Option<&'static str>> {
        let reason = activation_error(unit);
        if provider(name)? != unit {
            return Err(reason);
        }
        let mut found = None;
        for folder in ACTIVATION_DIRS {
            let path = format!("{folder}/{name}.service");
            if self.entry(&path)?.is_none() {
                continue;
            }
            if name != MM || folder != APPROVED_DIR || found.is_some() {
                return Err(reason);
            }
            found = Some(path);
        }
        let Some(path) = found else {
            return Ok(None);
        };
        let raw = self.read(&path, 8192)?;
        if !manager_descriptor(&raw) {
            return Err(reason);
        }
        Ok(Some(MM_ALIAS))
    }

    pub fn stock_files(&self, name: &str) -> Result<StockFiles> {
        let unit = provider(name)?;
        let primary = self.unit_mask(unit)?;
        let alias = (name == MM)
            .then(|| self.alias_file(&primary))
            .transpose()?;
        let activation = self.systemd_activation(name, unit)?;
        // An absent alias is valid. The main unit must actually be masked
        // whenever an activation descriptor points at its alias.
        if activation.is_some() && (primary.is_empty() || alias.is_none()) {
            return Err(activation_error(unit));
        }
        Ok(StockFiles {
            activation,
            primary,
            alias,
        })
    }
}

/// Path-based adapter for callers without an already open root.
pub fn stock_files(root: &Path, name: &str, owner: u32) -> Result<StockFiles> {
    Root::open(root, owner)?.stock_files(name)
}

#[cfg(test)]
#[test]
fn other_distributions_differ_only_in_comments_and_the_program_directory() {
    let debian = std::str::from_utf8(DEBIAN_MM).unwrap();
    assert!(manager_descriptor(DEBIAN_MM));
    let plain: String = debian
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| format!("{line}\n"))
        .collect();
    assert!(manager_descriptor(plain.as_bytes()));
    for program in ["/usr/bin/ModemManager", "/usr/libexec/ModemManager"] {
        let other = plain.replace("/usr/sbin/ModemManager", program);
        assert!(manager_descriptor(other.as_bytes()));
    }
    for program in [
        "/usr/bin/other",
        "/usr/sbin/ModemManager --debug",
        "ModemManager",
    ] {
        let other = plain.replace("/usr/sbin/ModemManager", program);
        assert!(!manager_descriptor(other.as_bytes()));
    }
    for line in plain.lines().filter(|line| !line.is_empty()) {
        assert!(!manager_descriptor(plain.replace(line, "").as_bytes()));
    }
    assert!(!manager_descriptor(format!("{plain}Extra=1\n").as_bytes()));
}

#[test]
fn active_fields_ignore_only_comments_and_blank_lines() {
    assert!(manager_descriptor(DEBIAN_MM));
    let descriptor = std::str::from_utf8(DEBIAN_MM).unwrap();
    for (old, new) in [
        ("[D-BUS Service]", "[Service]"),
        ("Name=org.freedesktop.ModemManager1", "Name=org.ofono"),
        ("Exec=/usr/sbin/ModemManager", "Exec=/bin/false"),
        ("User=root", "User=other"),
        ("User=root\n", ""),
        (MM_ALIAS, MM_UNIT),
        ("User=root", "User=root\nUser=root"),
        ("User=root", "User=root\n # comment"),
    ] {
        assert!(!manager_descriptor(descriptor.replace(old, new).as_bytes()));
    }
}
