// SPDX-License-Identifier: GPL-2.0-or-later
//! Shared, non-activating admission for the BOOT selector and MM launcher.
#![deny(unsafe_op_in_unsafe_fn)]
pub mod leftovers;
mod providers;
use a22x_admission_native::{Guards, Inventory, Mark, R1Host};
use a22x_bus_snapshot_native::Snapshot as Bus;
pub use a22x_platform_native::{MANAGER, Platform, Result, Root, SELECTOR, need};
use a22x_stock_snapshot_native::Snapshot as Stock;
use a22x_unit_snapshot_native::Snapshot as Units;
use std::fs;
use std::os::unix::fs::MetadataExt;

pub fn credentials() -> (u32, u32) {
    // SAFETY: Linux getuid/geteuid take no pointers and cannot fail.
    unsafe { (libc::getuid(), libc::geteuid()) }
}
pub struct System {
    pub root: Root,
    pub platform: Platform,
}

impl System {
    pub fn open(program: &str) -> Result<Self> {
        need(
            cfg!(all(target_os = "linux", target_arch = "aarch64")) && credentials() == (0, 0),
            "wrong-platform",
        )?;
        need(matches!(program, SELECTOR | MANAGER), "unknown-entry")?;
        let root = Root::system()?;
        let base = fs::metadata("/").map_err(|_| "system-root")?;
        let run = fs::symlink_metadata("/run").map_err(|_| "no-run")?;
        need(
            run.is_dir() && run.dev() != base.dev() && run.uid() == 0 && run.mode() & 0o022 == 0,
            "run-not-mount",
        )?;
        a22x_platform_native::system_kernel()?;
        let platform = Platform::inspect(&root)?;
        let current = fs::metadata("/proc/self/exe").map_err(|_| "cannot-check-self")?;
        let selected = platform
            .held(&root, program)?
            .metadata()
            .map_err(|_| "entry-metadata")?;
        need(
            current.dev() == selected.dev() && current.ino() == selected.ino(),
            "different-entry",
        )?;
        platform.recheck(&root)?;
        Ok(Self { root, platform })
    }

    pub fn module(&self) -> Result<()> {
        a22x_layout_native::check_module(
            "/".as_ref(),
            a22x_layout_native::ModulePin::Sha256 {
                expected: self.platform.module_note,
                digest: |data| a22x_platform_native::sha256(data.to_vec()),
            },
        )
        .map_err(|e| e.code())
    }
}

pub struct Snapshot {
    inventory: Inventory,
    bus: Bus,
    units: Units,
    stock: Stock,
    guards: Guards,
    direct: Mark,
}

impl Snapshot {
    pub fn capture(system: &System) -> Result<Self> {
        system.platform.recheck(&system.root)?;
        let policy = a22x_bus_policy_native::capture_seal()?;
        let inventory = system.platform.inventory(policy)?;
        let (bus, units) = Bus::capture_with(Units::capture_on)?;
        let stock = Stock::capture(bus.manager_activatable(), bus.adapter_activatable())?;
        let direct = providers::competition()?;
        let guards = a22x_guard_snapshot_native::capture()?;
        system.platform.recheck(&system.root)?;
        Ok(Self {
            inventory,
            bus,
            units,
            stock,
            guards,
            direct,
        })
    }

    pub fn view(&self) -> R1Host<'_> {
        R1Host {
            inventory: self.inventory,
            bus: self.bus.bus(),
            manager: self.units.manager(),
            adapter: self.units.adapter(),
            condition: self.units.condition(),
            prevent_exit: self.units.prevent_exit(),
            store: self.units.store(),
            stock: self.stock.stock(),
            legacy: self.stock.legacy(),
            adapter_alias: self.stock.adapter_alias(),
            extra_provider: self.stock.extra_provider(),
            direct_competitor: self.direct,
            guards: self.guards,
            mm_owner: self.bus.mm_owner(),
            ofono_owner: self.bus.ofono_owner(),
        }
    }
}
