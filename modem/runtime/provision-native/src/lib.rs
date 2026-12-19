// SPDX-License-Identifier: GPL-2.0-or-later
//! Standalone pre-bus provisioning under an explicit Linux directory.
//! The caller owns the outer platform, selection, service and approval checks.
//! The system group adapter accepts one qualified BOOT declaration.
#![cfg(target_os = "linux")]

mod files;
mod group;
mod stock;

pub use files::Root;
pub use group::{GroupRunner, SystemGroup};
use std::time::Duration;
pub use stock::{
    manager_descriptor, names_manager, stock_files, Alias, StockFiles, MM, MM_ALIAS, MM_UNIT,
    OFONO, OFONO_UNIT,
};

pub type Error = &'static str;
pub type Result<T> = std::result::Result<T, Error>;

const ATTEMPTS: &str = "var/lib/a22x-modem/attempts";
const SYSUSERS: &str = "run/a22x/share/sysusers.d/a22x-modem.conf";
const GROUP_LINE: &[u8] = b"g a22x-phone -\n";
const POLICY_SOURCE: &str = "run/a22x/share/dbus-1/system.d";
const POLICY_DIR: &str = "etc/dbus-1/system.d";
const SETTINGS_DIR: &str = "etc/a22x";
const VENDOR_DIR: &str = "usr/share/dbus-1/system.d";
const POLICY_LIMIT: u64 = 8192;
const POLICIES: [(&str, &[u8]); 2] = [
    (
        "a22x-modemd.conf",
        include_bytes!("../../portable/policy/a22x-modemd.conf"),
    ),
    (
        "a22x-ofono.conf",
        include_bytes!("../../portable/policy/a22x-ofono.conf"),
    ),
];

/// A narrow adapter for the fixed a22x-phone group only. An unavailable
/// lookup is an error. Only a definitive absence maps to Ok(false).
pub trait Group {
    fn present(&mut self) -> Result<bool>;

    /// Compatibility hook for injected group models. A direct, unqualified
    /// call never gives the system adapter authority to run a command.
    fn declare_phone(&mut self, _timeout: Duration) -> Result<()> {
        Err("unqualified-group")
    }

    fn declare_checked(&mut self, request: GroupDeclaration<'_>) -> Result<()> {
        self.declare_phone(request.timeout())
    }
}

/// One non-cloneable permit borrowed for a single qualified group request.
/// Only group_check can issue it, after verifying the root and BOOT bytes.
pub struct GroupDeclaration<'a> {
    _permit: &'a mut (),
}

impl GroupDeclaration<'_> {
    pub fn argv(&self) -> [&'static str; 2] {
        [
            "/usr/bin/systemd-sysusers",
            "/run/a22x/share/sysusers.d/a22x-modem.conf",
        ]
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_secs(15)
    }
}

fn group_check(
    group: &mut dyn Group,
    system: bool,
    owner: u32,
    declaration: impl FnOnce() -> Result<Vec<u8>>,
) -> Result<()> {
    if group.present()? {
        return Ok(());
    }
    if !system || owner != 0 || declaration()? != GROUP_LINE {
        return Err("unqualified-group");
    }
    let mut permit = ();
    group.declare_checked(GroupDeclaration {
        _permit: &mut permit,
    })?;
    if !group.present()? {
        return Err("missing-group");
    }
    Ok(())
}

impl Root {
    /// This counter belongs to the modem starter, which makes it on the first
    /// start of a newly installed system. Never create or reset it here.
    pub fn check_counter(&self) -> Result<()> {
        let data = match self.read(ATTEMPTS, 2) {
            Err("missing-file") => return Ok(()),
            other => other?,
        };
        match data.as_slice() {
            [b'0'..=b'2'] | [b'0'..=b'2', b'\n'] => Ok(()),
            _ => Err("attempt-limit-or-unknown"),
        }
    }

    /// Only the explicit system root with owner 0 may request a declaration.
    /// A descriptor passed to from_open never grants that authority.
    pub fn ensure_group(&self, group: &mut dyn Group) -> Result<()> {
        group_check(group, self.system, self.owner, || self.read(SYSUSERS, 128))
    }

    /// For each own rule: None when installed and current, Some(false) when
    /// missing, Some(true) when an older copy of it is in /etc.
    fn plan(&self, enable_ofono: bool) -> Result<[Option<bool>; 2]> {
        self.check_counter()?;
        self.stock_files(MM)?;
        if enable_ofono {
            self.stock_files(OFONO)?;
        }
        let mut missing = [None; 2];
        for (index, &(name, approved)) in POLICIES
            .iter()
            .take(1 + usize::from(enable_ofono))
            .enumerate()
        {
            let source = self.read(&format!("{POLICY_SOURCE}/{name}"), POLICY_LIMIT)?;
            // BOOT and the independently built reference must agree. Never
            // promote arbitrary data (including a changed BOOT policy).
            if source != approved {
                return Err("different-bus-policy");
            }
            let local = format!("{POLICY_DIR}/{name}");
            let vendor = format!("{VENDOR_DIR}/{name}");
            match (
                self.entry(&local)?.is_some(),
                self.entry(&vendor)?.is_some(),
            ) {
                (true, true) => return Err("different-bus-policy"),
                // This stack's own place: an older BOOT's copy is replaced.
                (true, false) => {
                    if self.read(&local, POLICY_LIMIT)? != approved {
                        missing[index] = Some(true);
                    }
                }
                // A package's copy is not ours to change.
                (false, true) => {
                    if self.read(&vendor, POLICY_LIMIT)? != approved {
                        return Err("different-bus-policy");
                    }
                }
                (false, false) => missing[index] = Some(false),
            }
        }
        Ok(missing)
    }

    /// Run once after the caller has validated the entire chosen layout.
    /// Publication is atomic per policy. After a late error an earlier
    /// complete file may already be visible. Never undo or retry an action.
    pub fn prepare(&self, enable_ofono: bool, group: &mut dyn Group) -> Result<()> {
        let missing = self.plan(enable_ofono)?;
        self.ensure_group(group)?;
        // An external group backend may have handed control to another
        // process. Revalidate before creating anything in the destination.
        if self.plan(enable_ofono)? != missing {
            return Err("different-bus-policy");
        }
        let folder = self.directory(POLICY_DIR, true)?;
        for ((name, bytes), publish) in POLICIES.into_iter().zip(missing) {
            if let Some(replace) = publish {
                self.publish(&folder, name, bytes, replace)?;
            }
        }
        // The place for the user's own modem choices; empty is valid, every
        // choice has its default in the code (W08). Nothing is written in it.
        self.directory(SETTINGS_DIR, true)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
