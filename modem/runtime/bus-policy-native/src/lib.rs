// SPDX-License-Identifier: GPL-2.0-or-later
//! Check the system bus rules for the two names this stack owns, on any
//! distribution and with either bus (dbus-daemon or dbus-broker; both read the
//! same files). Earlier versions compared every file with the bytes of one
//! Debian release; now only what matters is checked: no rule anywhere lets
//! anybody but root own `org.freedesktop.ModemManager1` or `org.ofono`, and
//! the rule files are root's own. The result is the digest of what was read,
//! taken twice; a change between the two readings is refused.
#![cfg(target_os = "linux")]
mod files;
mod scan;
#[cfg(test)]
mod tests;

use a22x_admission_native::{Result, Seal, sha256};
use files::Dir;
use std::path::Path;

/// Rule directories the buses read, relative to the root. Missing ones are
/// skipped; Debian, Fedora and Arch use the first two.
pub(crate) const DIRECTORIES: [&str; 3] = [
    "usr/share/dbus-1/system.d",
    "etc/dbus-1/system.d",
    "usr/local/share/dbus-1/system.d",
];
/// Single files that may hold rules, relative to the root.
pub(crate) const SINGLE: [&str; 4] = [
    "usr/share/dbus-1/system.conf",
    "usr/share/dbus-1/system-local.conf",
    "etc/dbus-1/system.conf",
    "etc/dbus-1/system-local.conf",
];
/// The stack's own rules, from BOOT.
pub(crate) const BOOT: &str = "run/a22x/share/dbus-1/system.d";
pub(crate) const OWN: [&str; 2] = ["a22x-modemd.conf", "a22x-ofono.conf"];
pub(crate) const NAMES: [&str; 2] = ["org.freedesktop.ModemManager1", "org.ofono"];

fn read(dir: &Dir, place: &str, name: &str, out: &mut Vec<u8>) -> Result<()> {
    let (text, digest) = dir.text(name)?;
    scan::check(&text, &NAMES)?;
    out.extend_from_slice(place.as_bytes());
    out.push(b'/');
    out.extend_from_slice(name.as_bytes());
    out.push(b' ');
    for b in digest {
        out.extend_from_slice(format!("{b:02x}").as_bytes());
    }
    out.push(b'\n');
    Ok(())
}

fn observe(root: &Dir) -> Result<Vec<u8>> {
    let mut out = b"a22x-system-policy-v2\n".to_vec();
    let boot = root.dir(BOOT)?;
    for name in OWN {
        read(&boot, BOOT, name, &mut out)?;
    }
    for path in SINGLE {
        let (parent, name) = path.rsplit_once('/').ok_or("policy-path")?;
        if let Some(dir) = root.dir_if(parent)? {
            if dir.has(name)? {
                read(&dir, parent, name, &mut out)?;
            }
        }
    }
    for place in DIRECTORIES {
        let Some(dir) = root.dir_if(place)? else {
            continue;
        };
        for name in dir.names()? {
            // The buses read only these.
            if name.ends_with(".conf") {
                read(&dir, place, &name, &mut out)?;
            }
        }
    }
    Ok(out)
}

fn verified(root: &Dir) -> Result<Seal> {
    let expected = sha256(observe(root)?);
    let measured = sha256(observe(root)?);
    if expected != measured {
        return Err("policy-changed");
    }
    Ok(Seal { expected, measured })
}

/// Check the root-owned rules of the running system. No path, expected
/// digest or fallback is supplied by the request. An error is final for
/// this attempt.
pub fn capture_seal() -> Result<Seal> {
    verified(&Dir::root(Path::new("/"), 0)?)
}

/// Digest for callers which store their expected inventory separately.
pub fn capture() -> Result<[u8; 32]> {
    Ok(capture_seal()?.measured)
}
