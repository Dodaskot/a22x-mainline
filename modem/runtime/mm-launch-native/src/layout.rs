// SPDX-License-Identifier: GPL-2.0-or-later
//! R1 inventory shared by the read-only collector and Image::check.
//! The selector independently qualifies all ELFs before issuing a receipt.
pub const HELPERS: [&str; 7] = [
    "bin/a22x-sim",
    "lib/a22x-modem/a22x-callaudio",
    "lib/a22x-modem/a22x-notify",
    "lib/a22x-modem/a22x-sim2-kick",
    "lib/a22x-modem/a22x-voice",
    "libexec/a22x-hfp/a22x-hfp-bridge",
    "libexec/a22x-hfp/hfp-select",
];
pub const MM: &str = "libexec/a22x-mm/a22x-modemd";
pub const ADAPTER: &str = "libexec/a22x-ofono/a22x-ofono-owner";
/// (descriptor, executable) in manager, adapter order.
pub const COMPONENTS: [(&str, &str); 2] = [
    ("libexec/a22x-mm/component.json", MM),
    ("libexec/a22x-ofono/component.json", ADAPTER),
];
pub const MEDIA: [&str; 2] = [
    "lib/a22x-volte/media-stock.json",
    "lib/a22x-volte2/media-stock.json",
];
pub const MARKERS: [&str; 5] = [
    "mm.native",
    "mm.inbox.native",
    "mm.data.native",
    "ofono.enabled",
    "ofono.native",
];
pub const LOCK: &str = "/run/a22x-selector.lock";
pub const STATUS: &str = "selection.json";
pub const RUNTIME: &str = "runtime.json";
pub const MAX_FILE: usize = 4 << 20;
/// One program. BOOT has room for it, and MAX_SET still bounds all of them.
pub const MAX_ELF: usize = 6 << 20;
pub const MAX_SET: usize = 16 << 20;
pub const MAX_RECEIPT: usize = 2048;
pub const MAX_DESCRIPTOR: usize = 4096;
pub const MAX_MANIFEST: usize = 32768;
pub const FILES: usize = 20;
