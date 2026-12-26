// SPDX-License-Identifier: GPL-2.0-or-later
//! Early BOOT conditions are independent of module readiness. The library
//! has no built-in root, build ID, command execution or installation side effect.
#![forbid(unsafe_code)]

mod condition;
mod drop_in;
mod install;
mod module;

pub use condition::{
    check_layout, check_layout_in, exec_condition, LayoutError, Reply, Show, MAX_SHOW,
};
pub use install::{install_conditions, Entry, InstallError, DROPIN, LAYOUT};
pub use module::{
    check_module, ModuleError, ModulePin, MERGED_PATH, MODULE_PATH, NOTE_LEN, PLATFORM_PATH,
};

/// Only these units may request the pre-start condition.
pub const CONDITIONAL: [&str; 10] = [
    "a22x-conn.service",
    "a22x-sram.service",
    "a22x-usbnet.service",
    "a22x-wmt-launcher.service",
    "a22x-charger-mode.service",
    "a22x-deep-sleep.service",
    "t2-powerd.service",
    "a22x-modem.service",
    "a22x-modemd.service",
    "a22x-ofono.service",
];

pub const CONDITION: &str = "00-a22x-boot-layout.conf";
const DIRECTORY: &str = "run/systemd/system/";

/// Our own drop-ins in systemd's DropInPaths form, in priority order.
/// systemd may list a distribution's verified type-wide drop-ins between
/// them (see drop_in); nothing else.
pub fn expected_dropins(name: &str) -> String {
    if !CONDITIONAL.contains(&name) {
        return String::new();
    }
    let base = format!("/{DIRECTORY}{name}.d/");
    let mut paths = format!("{base}{CONDITION}");
    if matches!(name, "a22x-modem.service" | "a22x-conn.service") {
        paths.push(' ');
        paths.push_str(&base);
        paths.push_str("90-e4bt-selection.conf");
    }
    paths
}
