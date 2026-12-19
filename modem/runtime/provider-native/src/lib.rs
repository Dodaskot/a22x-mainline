// SPDX-License-Identifier: GPL-2.0-or-later
//! Read-only admission checks for the one-shot BOOT selector.
//! The caller supplies one existing bus, a query port and its verified stock
//! file reader. A failure is terminal for this invocation.
#![deny(unsafe_op_in_unsafe_fn)]
mod bus;
mod process;
mod units;
pub use bus::{Bus, DBUS, SYSTEMD};
pub use process::system_bus_activation;
pub use units::{unit_fields, unit_records, Output, Show, Systemctl, Units};

use std::{borrow::Cow, fmt, path::Path};
pub type Result<T> = std::result::Result<T, Error>;

/// Only fixed refusal categories and trusted unit names are returned.
/// Never include command output, descriptor contents or process arguments.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Error(Cow<'static, str>);
impl Error {
    pub fn reason(&self) -> &str {
        &self.0
    }
    fn named(category: &str, trusted_name: &str) -> Self {
        Self(Cow::Owned(format!("{category}-{trusted_name}")))
    }
}
impl From<&'static str> for Error {
    fn from(reason: &'static str) -> Self {
        Self(Cow::Borrowed(reason))
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.reason())
    }
}
impl std::error::Error for Error {}

pub const MM: &str = "org.freedesktop.ModemManager1";
pub const OFONO: &str = "org.ofono";
pub const MM_ALIAS: &str = "dbus-org.freedesktop.ModemManager1.service";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Mm,
    Ofono,
}
impl Provider {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Mm => MM,
            Self::Ofono => OFONO,
        }
    }
    pub const fn unit(self) -> &'static str {
        match self {
            Self::Mm => "ModemManager.service",
            Self::Ofono => "ofono.service",
        }
    }
}

/// A conflict in an earlier gate must not be hidden by a later one.
pub fn check_provider(
    provider: Provider,
    load: &str,
    active: &str,
    owned: bool,
    activatable: bool,
    systemd_activation: bool,
) -> Result<()> {
    let name = provider.name();
    if owned {
        return Err(Error::named("occupied", name));
    }
    if active != "inactive" || !matches!(load, "masked" | "not-found") {
        return Err(Error::named("competing", name));
    }
    if activatable && !(load == "masked" && systemd_activation) {
        return Err(Error::named("activatable", name));
    }
    Ok(())
}

/// Receipt of the separate stock_files check, on the same trusted root.
/// Empty path = absent. Only MM has an alias entry, even when absent.
/// The activation value is the exact vetted descriptor's SystemdService.
#[derive(Clone, PartialEq, Eq)]
pub struct StockFiles {
    pub activation: Option<&'static str>,
    pub primary: String,
    pub alias: Option<Alias>,
}

/// The first effective entry of the MM alias, as stock_files found it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Alias {
    /// The /dev/null mask at this path; empty path = absent.
    Mask(String),
    /// A root-owned symlink at this path naming ModemManager.service (an
    /// enabled distribution package, Mobian). Valid only while the manager
    /// itself is masked: systemd then shows the alias inactive with load
    /// "error" (or "masked") and the manager's mask as its fragment.
    NamesManager(String),
}

const UNIT_DIRS: [&str; 12] = [
    "/etc/systemd/system.control",
    "/run/systemd/system.control",
    "/run/systemd/transient",
    "/run/systemd/generator.early",
    "/etc/systemd/system",
    "/etc/systemd/system.attached",
    "/run/systemd/system",
    "/run/systemd/system.attached",
    "/run/systemd/generator",
    "/usr/local/lib/systemd/system",
    "/usr/lib/systemd/system",
    "/run/systemd/generator.late",
];

/// DropInPaths of a masked stock unit: each a `.conf` in
/// `<unit directory>/<name>.d`. systemd never starts a masked unit, so a
/// distribution's drop-in there (Mobian's mobile-tweaks.conf) is inert.
fn inert_drop_ins(paths: &str, names: &[&str]) -> bool {
    paths.is_empty()
        || paths.split(' ').all(|path| {
            path.rsplit_once('/').is_some_and(|(dir, leaf)| {
                leaf.len() > ".conf".len()
                    && leaf.ends_with(".conf")
                    && dir.rsplit_once('/').is_some_and(|(folder, stem)| {
                        UNIT_DIRS.contains(&folder)
                            && stem
                                .strip_suffix(".d")
                                .is_some_and(|unit| names.contains(&unit))
                    })
            })
        })
}
pub trait Stock {
    fn stock_files(&mut self, provider: Provider) -> Result<StockFiles>;
}
impl<F> Stock for F
where
    F: FnMut(Provider) -> Result<StockFiles>,
{
    fn stock_files(&mut self, provider: Provider) -> Result<StockFiles> {
        self(provider)
    }
}

fn load(path: &str) -> &'static str {
    if path.is_empty() {
        "not-found"
    } else {
        "masked"
    }
}

pub fn stock_units(
    units: &mut impl Units,
    stock: &mut impl Stock,
    provider: Provider,
) -> Result<(Option<&'static str>, &'static str)> {
    let files = stock.stock_files(provider)?;
    if files.alias.is_some() != (provider == Provider::Mm)
        || files.activation.is_some()
            && (provider != Provider::Mm
                || files.activation != Some(MM_ALIAS)
                || files.primary.is_empty())
    {
        return Err(Error::named("stock-activation", provider.unit()));
    }
    let manager = provider.unit();
    let primary = files.primary.as_str();
    // (unit, fragment, follows the masked manager)
    let entries = [
        Some((manager, primary, false)),
        match &files.alias {
            None => None,
            Some(Alias::Mask(path)) => Some((MM_ALIAS, path.as_str(), false)),
            Some(Alias::NamesManager(_)) if !primary.is_empty() => Some((MM_ALIAS, primary, true)),
            Some(Alias::NamesManager(_)) => {
                return Err(Error::named("stock-unit", MM_ALIAS));
            }
        },
    ];
    for (unit, fragment, follows) in entries.into_iter().flatten() {
        let actual = unit_fields(
            units,
            unit,
            &["LoadState", "ActiveState", "FragmentPath", "DropInPaths"],
        )?;
        let loaded = if follows {
            matches!(actual[0].as_str(), "error" | "masked")
        } else {
            actual[0] == load(fragment)
        };
        let names: &[&str] = if follows {
            &[manager, MM_ALIAS]
        } else {
            &[unit]
        };
        // Drop-ins only on a masked unit, never on an absent one.
        let drop_ins =
            actual[3].is_empty() || !fragment.is_empty() && inert_drop_ins(&actual[3], names);
        if !loaded || actual[1] != "inactive" || actual[2] != fragment || !drop_ins {
            return Err(Error::named("competing", unit));
        }
    }
    Ok((files.activation, load(primary)))
}

/// Use one captured list of activatable names. Do not query or contact
/// either competing service. Resolve PIDs only for a verified activation.
pub fn check_names(
    bus: &mut impl Bus,
    units: &mut impl Units,
    stock: &mut impl Stock,
    root: &Path,
    owner: u32,
    enable_ofono: bool,
) -> Result<()> {
    let names = bus.list_activatable_names()?;
    for provider in [Provider::Mm, Provider::Ofono] {
        if provider == Provider::Ofono && !enable_ofono {
            break;
        }
        let owned = bus.name_has_owner(provider)?;
        if owned {
            return Err(Error::named("occupied", provider.name()));
        }
        let (activation, load) = stock_units(units, stock, provider)?;
        let listed = names.iter().any(|name| name == provider.name());
        if activation.is_some() != listed {
            return Err(Error::named("unexpected-activation", provider.name()));
        }
        if activation.is_some() {
            let daemon = bus.pid_of(DBUS)?;
            let manager = bus.pid_of(SYSTEMD)?;
            system_bus_activation(units, root, owner, daemon, manager)?;
        }
        check_provider(
            provider,
            load,
            "inactive",
            owned,
            listed,
            activation.is_some(),
        )?;
    }
    Ok(())
}
