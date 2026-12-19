// SPDX-License-Identifier: GPL-2.0-or-later
//! Read-only stock-provider evidence for one R1 boundary. The owner supplies
//! activation flags from its own guarded bus capture and separately proves
//! the system bus configuration, R1 launchers and live process inventory.
#![cfg(target_os = "linux")]
#![deny(unsafe_op_in_unsafe_fn)]

mod files;
mod inventory;

use a22x_admission_native::{
    Activation, FileState, Mark, Result, Stock, StockUnit, DEBIAN_FILE, DEBIAN_MM, MM_ALIAS,
    R1_LEGACY, R1_OFONO_ALIAS, STOCK_MM, STOCK_OFONO,
};
use a22x_provider_native::{unit_records, Systemctl, Units};
use a22x_provision_native::Root;
use files::Tree;
use inventory::Inventory;
use std::path::Path;

const NAMES: [&str; 5] = [STOCK_MM, MM_ALIAS, STOCK_OFONO, R1_LEGACY, R1_OFONO_ALIAS];
const FIELDS: [&str; 6] = [
    "Id",
    "LoadState",
    "ActiveState",
    "FragmentPath",
    "DropInPaths",
    "Names",
];
const COMPETING: &str = "competing-stock-unit";
const UNVERIFIED: &str = "r1-unverified-provider";
const CHANGED: &str = "stock-inventory-changed";

struct Observation {
    path: String,
    /// The alias names the masked manager, whose mask systemd then reports
    /// as the alias's fragment: Some(manager's mask path).
    follows: Option<String>,
    /// Drop-ins the scan found for this masked stock unit. Any other entry
    /// of systemd's DropInPaths is a conflict.
    drops: Vec<String>,
    fields: [String; FIELDS.len()],
}

impl Observation {
    /// Verify systemd's view, then keep only the drop-ins the admission
    /// view compares: verified type-wide ones are listed on every service
    /// (Fedora) and enter no transcript.
    fn check(&mut self, name: &str, shared: &[String]) -> Result<()> {
        let [id, load, active, fragment, drops, names] = &self.fields;
        let expected = if self.path.is_empty() {
            "not-found"
        } else {
            "masked"
        };
        let (loaded, origin) = match &self.follows {
            Some(mask) => (matches!(load.as_str(), "error" | "masked"), mask),
            None => (load == expected, &self.path),
        };
        if id != name
            || names != name
            || !loaded
            || active != "inactive"
            || fragment != origin
            || !(drops.is_empty()
                || drops
                    .split(' ')
                    .all(|d| self.drops.iter().chain(shared).any(|f| f == d)))
        {
            return Err(COMPETING);
        }
        let own: Vec<&str> = drops
            .split(' ')
            .filter(|d| !d.is_empty() && !shared.iter().any(|f| f == d))
            .collect();
        self.fields[4] = own.join(" ");
        Ok(())
    }

    fn unit(&self) -> StockUnit<'_> {
        let [id, load, active, fragment, drop_ins, _] = &self.fields;
        StockUnit {
            file: if self.follows.is_some() {
                FileState::NamesManager(&self.path)
            } else if self.path.is_empty() {
                FileState::Absent
            } else {
                FileState::Masked(&self.path)
            },
            id,
            load,
            active,
            fragment,
            drop_ins,
        }
    }
}

/// Repeat only a reading which changed under the hand, for two seconds.
fn settled<T>(mut read: impl FnMut() -> Result<T>) -> Result<T> {
    const PAUSE: std::time::Duration = std::time::Duration::from_millis(50);
    for _ in 0..40 {
        match read() {
            Err(CHANGED) => std::thread::sleep(PAUSE),
            other => return other,
        }
    }
    read()
}

/// All borrows refer to this capture. Retain the snapshot until admission
/// finishes, then capture anew at the next boundary.
pub struct Snapshot {
    units: [Observation; NAMES.len()],
    manager_descriptor: Activation<'static>,
    manager_activatable: bool,
    adapter_activatable: bool,
    extra: Mark,
}

impl Snapshot {
    /// System entry point. Never query either competing service directly.
    pub fn capture(manager_activatable: bool, adapter_activatable: bool) -> Result<Self> {
        // During a start other services still write their units. Two unequal
        // readings are no finding about the provider, so read again.
        settled(|| {
            Self::capture_with(
                Path::new("/"),
                0,
                &mut Systemctl,
                manager_activatable,
                adapter_activatable,
            )
        })
    }

    /// The caller can supply a synthetic root and manager port. Every check
    /// runs against that root and port, with no system fallback.
    pub fn capture_with(
        root: &Path,
        owner: u32,
        units: &mut impl Units,
        manager_activatable: bool,
        adapter_activatable: bool,
    ) -> Result<Self> {
        if adapter_activatable {
            return Err("activatable-org.ofono");
        }
        let tree = Tree::open(root, owner)?;
        let checked = Root::from_open(tree.duplicate()?, owner)?;
        let before = Inventory::read(&tree, &checked)?;
        let manager_descriptor = if before.debian {
            Activation::Single {
                path: DEBIAN_FILE,
                sha256: DEBIAN_MM,
            }
        } else {
            Activation::Absent
        };
        if manager_activatable != before.debian {
            return Err("unexpected-activation");
        }
        let rows = unit_records(units, &NAMES, &FIELDS).map_err(|_| "stock-manager-unavailable")?;
        let after = Inventory::read(&tree, &checked)?;
        if before != after || !tree.still_root(root)? {
            return Err(CHANGED);
        }
        let mut fields: [[String; FIELDS.len()]; NAMES.len()] =
            rows.try_into().map_err(|_| "incomplete-unit")?;
        let follows = before.aliased.then(|| before.masks[0].clone());
        let mut drops = before.drops;
        let followed = if follows.is_some() {
            drops[0].clone()
        } else {
            Vec::new()
        };
        drops[1].extend(followed);
        let mut paths = before.masks;
        let shared = before.shared;
        let mut observations: [Observation; NAMES.len()] =
            std::array::from_fn(|index| Observation {
                path: std::mem::take(&mut paths[index]),
                follows: if index == 1 { follows.clone() } else { None },
                drops: drops.get_mut(index).map(std::mem::take).unwrap_or_default(),
                fields: std::mem::take(&mut fields[index]),
            });
        for (observation, name) in observations.iter_mut().zip(NAMES) {
            observation.check(name, &shared)?;
        }
        Ok(Self {
            units: observations,
            manager_descriptor,
            manager_activatable,
            adapter_activatable,
            extra: before.extra,
        })
    }

    pub fn stock(&self) -> Stock<'_> {
        Stock {
            manager: self.units[0].unit(),
            alias: self.units[1].unit(),
            adapter: self.units[2].unit(),
            manager_descriptor: self.manager_descriptor,
            adapter_descriptor: Activation::Absent,
            manager_activatable: Some(self.manager_activatable),
            adapter_activatable: Some(self.adapter_activatable),
        }
    }

    pub fn legacy(&self) -> StockUnit<'_> {
        self.units[3].unit()
    }

    pub fn adapter_alias(&self) -> StockUnit<'_> {
        self.units[4].unit()
    }

    pub fn extra_provider(&self) -> Mark {
        self.extra
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod settled_tests {
    use super::*;

    #[test]
    fn only_a_changing_reading_is_repeated() {
        let mut n = 0;
        let ok = settled(|| {
            n += 1;
            if n < 3 {
                Err(CHANGED)
            } else {
                Ok(n)
            }
        });
        assert_eq!(ok, Ok(3));
        let mut n = 0;
        let refused: Result<()> = settled(|| {
            n += 1;
            Err(COMPETING)
        });
        assert_eq!((refused, n), (Err(COMPETING), 1));
    }
}
