// SPDX-License-Identifier: GPL-2.0-or-later
use crate::files::{Directory, Entry, Stamp, Tree};
use crate::{Mark, Result, Root, CHANGED, COMPETING, DEBIAN_FILE, MM_ALIAS, NAMES, UNVERIFIED};
use a22x_admission_native::{drop_in, sha256, R1_DROP_IN};
use a22x_provision_native::{names_manager, Alias, MM, OFONO};

const UNITS: [&str; 12] = [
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
const ACTIVATION: [&str; 5] = [
    "etc/dbus-1/system-services",
    "run/dbus-1/system-services",
    "usr/local/share/dbus-1/system-services",
    "usr/share/dbus-1/system-services",
    "lib/dbus-1/system-services",
];
const RUNTIME: [&str; 2] = ["a22x-modemd.service", "a22x-ofono.service"];
const RUNTIME_DIR: &str = "run/systemd/system";
const GATES: [(&str, &str); 2] = [
    (
        "a22x-ofono-start.service",
        "e4cbc402c67af4ad018f76e73ed1dfa63503094add34a467940695edbb364df5",
    ),
    (
        "a22x-ofono-prepare.service",
        "ae90b5dc7c3dbd7bb3b712b927041b55cb364a13fd61d3efe9b97dd99b365898",
    ),
];
const SHARED_DROPS: [&str; 4] = [
    "service.d",
    "dbus-.service.d",
    "a22x-.service.d",
    "a22x-ofono-.service.d",
];
/// The administrator's mask, or the runtime mask that BOOT places.
const STOCK_MASKS: [&str; 2] = [
    "/etc/systemd/system/ModemManager.service",
    "/run/systemd/system/ModemManager.service",
];
const MAX_BYTES: usize = 16 << 20;
const MAX_RECORDS: usize = 16_384;
const EXTENSIONS: [&str; 4] = [".service", ".socket", ".timer", ".path"];

/// The distribution's provider units (manager, its alias, oFono) at the
/// start of NAMES. Only these may have drop-ins, and only while masked.
pub(super) const STOCK: usize = 3;

#[derive(PartialEq, Eq)]
pub(super) struct Inventory {
    pub masks: [String; NAMES.len()],
    /// The alias's first entry names the masked manager (masks[1] is its
    /// path), as an enabled distribution package leaves it (Mobian).
    pub aliased: bool,
    /// Drop-ins in `<unit directory>/<stock name>.d`, per stock unit.
    pub drops: [Vec<String>; STOCK],
    /// Verified type-wide drop-ins in `<unit directory>/service.d`
    /// (Fedora's 10-timeout-abort.conf). systemd lists them on every
    /// service, ours and the stock ones; see admission's drop_in rule.
    pub shared: Vec<String>,
    pub debian: bool,
    pub extra: Mark,
    stamps: Vec<Stamp>,
    gates: [bool; GATES.len()],
    bytes: usize,
}

fn matches_hash(data: Vec<u8>, pin: &str) -> bool {
    use std::fmt::Write;
    let mut measured = String::with_capacity(64);
    for b in sha256(data) {
        if write!(measured, "{b:02x}").is_err() {
            return false;
        }
    }
    measured == pin
}

fn watched(name: &str) -> bool {
    NAMES.contains(&name) || RUNTIME.contains(&name) || GATES.iter().any(|(id, _)| *id == name)
}

fn relevant_drop(name: &str) -> bool {
    SHARED_DROPS.contains(&name) || name.strip_suffix(".d").is_some_and(watched)
}

fn references_provider(text: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '.' | '-' | '_'))
        .any(|token| {
            let token = token.trim_start_matches('-');
            watched(token)
                || matches!(
                    token,
                    MM | OFONO
                        | "ModemManager"
                        | "ofonod"
                        | "a22x-modemd"
                        | "a22x-modemd.py"
                        | "a22x-ofono-owner"
                        | "ofono-keep"
                        | "a22x-ofono.py"
                        | "a22x-mm-launch"
                        | "mm-launch"
                        | "mm-exec"
                )
        })
}

/// Inspect only launch and identity directives. Descriptions, comments and
/// dependency ordering are not launchers. Never log or retain the file body.
fn examine(data: &[u8], activation: bool) -> Result<()> {
    let text = std::str::from_utf8(data).map_err(|_| UNVERIFIED)?;
    if text.contains('\0') {
        return Err(UNVERIFIED);
    }
    let mut seen_name = false;
    let mut continuation = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        let (key, value) = if continuation {
            ("Exec", line)
        } else if let Some((key, value)) = line.split_once('=') {
            (key.trim(), value.trim())
        } else {
            continue;
        };
        let relevant = match key {
            "Name" if activation => {
                if seen_name || value.is_empty() || value.contains('\\') {
                    return Err(UNVERIFIED);
                }
                seen_name = true;
                true
            }
            "SystemdService" | "BusName" | "Exec" | "ExecStart" | "ExecStartPre"
            | "ExecStartPost" | "ExecCondition" | "Service" | "Unit" | "Alias" => true,
            _ => false,
        };
        continuation = relevant && value.ends_with('\\');
        if relevant && references_provider(value) {
            return Err(UNVERIFIED);
        }
    }
    if continuation || (activation && !seen_name) {
        return Err(UNVERIFIED);
    }
    Ok(())
}

impl Inventory {
    pub fn read(tree: &Tree, root: &Root) -> Result<Self> {
        // The established reader owns the stock mask rules and exact Debian
        // bytes. The independent enumeration also catches noncanonical names.
        let manager = root.stock_files(MM)?;
        let adapter = root.stock_files(OFONO)?;
        let mut scan = Self {
            masks: Default::default(),
            aliased: false,
            drops: Default::default(),
            shared: Vec::new(),
            debian: false,
            extra: Mark::Unknown,
            stamps: Vec::new(),
            gates: [false; GATES.len()],
            bytes: 0,
        };
        for path in UNITS {
            if let Some(dir) = tree.directory(path)? {
                scan.units(tree, path, dir)?;
            }
        }
        // A partial automatic lifecycle cannot substitute for either the
        // initial manual R1 profile or the complete start/prepare pair.
        if scan.gates[0] != scan.gates[1] {
            return Err(UNVERIFIED);
        }
        for path in ACTIVATION {
            if let Some(dir) = tree.activation(path)? {
                scan.services(path, dir)?;
            }
        }
        // An alias may name the manager only while the manager is masked,
        // and a stock unit may have drop-ins only while it is masked:
        // systemd never starts a masked unit, so they are inert.
        if scan.aliased && scan.masks[0].is_empty() {
            return Err(COMPETING);
        }
        if (0..STOCK).any(|i| !scan.drops[i].is_empty() && scan.masks[i].is_empty()) {
            return Err(UNVERIFIED);
        }
        let alias = if scan.aliased {
            Alias::NamesManager(scan.masks[1].clone())
        } else {
            Alias::Mask(scan.masks[1].clone())
        };
        if manager.primary != scan.masks[0]
            || manager.alias != Some(alias)
            || adapter.primary != scan.masks[2]
            || adapter.alias.is_some()
            || adapter.activation.is_some()
            || manager.activation != scan.debian.then_some(MM_ALIAS)
        {
            return Err(CHANGED);
        }
        // R1 is stricter than the general provisioning contract.
        if scan.debian
            && (!STOCK_MASKS.contains(&scan.masks[0].as_str())
                || !scan.masks[1].is_empty() && !scan.aliased)
        {
            return Err("stock-activation-ModemManager.service");
        }
        scan.extra = Mark::Absent;
        Ok(scan)
    }

    fn record(&mut self, stamp: Stamp) -> Result<()> {
        if self.stamps.len() >= MAX_RECORDS {
            return Err(UNVERIFIED);
        }
        self.stamps.push(stamp);
        Ok(())
    }

    fn content(
        &mut self,
        dir: &Directory,
        name: &str,
        entry: &Entry,
        limit: u64,
    ) -> Result<Vec<u8>> {
        let data = dir.read(name, entry, limit)?;
        self.bytes = self
            .bytes
            .checked_add(data.len())
            .filter(|n| *n <= MAX_BYTES)
            .ok_or(UNVERIFIED)?;
        Ok(data)
    }

    fn units(&mut self, tree: &Tree, path: &str, mut dir: Directory) -> Result<()> {
        self.record(dir.stamp)?;
        for name in dir.names()? {
            let watched_drop = relevant_drop(&name);
            if watched_drop
                || name
                    .strip_suffix(".d")
                    .is_some_and(|stem| EXTENSIONS.iter().any(|suffix| stem.ends_with(suffix)))
            {
                let folder = format!("{path}/{name}");
                let stock = name
                    .strip_suffix(".d")
                    .and_then(|stem| NAMES[..STOCK].iter().position(|n| *n == stem));
                self.drop_ins(
                    &folder,
                    tree.directory(&folder)?.ok_or(CHANGED)?,
                    watched_drop,
                    stock,
                )?;
                continue;
            }
            if !EXTENSIONS.iter().any(|suffix| name.ends_with(suffix)) {
                continue;
            }
            let entry = dir.entry(&name)?;
            self.record(entry.stamp)?;
            if let Some(i) = NAMES.iter().position(|&n| n == name) {
                // A higher-priority mask can shadow a vendor installation.
                if self.masks[i].is_empty() {
                    let link = entry.link.as_deref();
                    if link != Some("/dev/null") {
                        // The enabled package's alias naming the manager.
                        if name != MM_ALIAS || !link.is_some_and(|t| names_manager(t.as_bytes())) {
                            return Err(COMPETING);
                        }
                        self.aliased = true;
                    }
                    self.masks[i] = format!("/{path}/{name}");
                }
                continue;
            }
            // Only these two exact runtime files may arrange the delayed
            // start. The general directive scanner still rejects all other
            // attempts to activate a provider, including a renamed copy.
            if let Some((i, (_, pin))) = GATES.iter().enumerate().find(|(_, (id, _))| *id == name) {
                if path != RUNTIME_DIR
                    || self.gates[i]
                    || !entry.single()
                    || !dir.exact_unit(&entry)
                    || !matches_hash(self.content(&dir, &name, &entry, 2048)?, pin)
                {
                    return Err(UNVERIFIED);
                }
                self.gates[i] = true;
                continue;
            }
            if RUNTIME.contains(&name.as_str()) {
                // R1's own unit hashes and loaded commands are verified by
                // the R1 layout collector. An alternate fragment is a conflict.
                if path != RUNTIME_DIR || entry.link.is_some() || !entry.single() {
                    return Err(UNVERIFIED);
                }
                continue;
            }
            if let Some(target) = entry.link {
                if target.rsplit('/').next().is_some_and(watched) {
                    return Err(UNVERIFIED);
                }
            } else {
                let content = self.content(&dir, &name, &entry, 256 << 10)?;
                examine(&content, false)?;
            }
        }
        dir.finish()
    }

    fn drop_ins(
        &mut self,
        path: &str,
        mut dir: Directory,
        watched_drop: bool,
        stock: Option<usize>,
    ) -> Result<()> {
        self.record(dir.stamp)?;
        for name in dir.names()? {
            if !name.ends_with(".conf") {
                continue;
            }
            let entry = dir.entry(&name)?;
            self.record(entry.stamp)?;
            // The type-wide directory of every service: a regular file
            // (Directory::entry checked owner, links and mode) with only
            // the reviewed settings. Anything else there still refuses.
            if path.rsplit('/').next() == Some("service.d") {
                let full = format!("/{path}/{name}");
                if entry.link.is_some() || !entry.single() || !drop_in::shared_service(&full) {
                    return Err(UNVERIFIED);
                }
                let data = self.content(&dir, &name, &entry, drop_in::MAX_BYTES)?;
                if !drop_in::inert_settings(&data) {
                    return Err(UNVERIFIED);
                }
                self.shared.push(full);
                continue;
            }
            if !watched_drop {
                if entry.link.as_deref() != Some("/dev/null") {
                    let data = self.content(&dir, &name, &entry, 256 << 10)?;
                    examine(&data, false)?;
                }
                continue;
            }
            // A distribution's drop-in of its own provider unit (Mobian's
            // mobile-tweaks.conf): inert under that unit's mask, which the
            // whole scan must find. Its content is not examined.
            if let Some(i) = stock {
                self.drops[i].push(format!("/{path}/{name}"));
                continue;
            }
            if path != "run/systemd/system/a22x-modemd.service.d"
                || name != "00-a22x-boot-layout.conf"
                || !entry.single()
            {
                return Err(UNVERIFIED);
            }
            if !matches_hash(self.content(&dir, &name, &entry, 4096)?, R1_DROP_IN) {
                return Err(UNVERIFIED);
            }
        }
        dir.finish()
    }

    fn services(&mut self, path: &str, mut dir: Directory) -> Result<()> {
        self.record(dir.stamp)?;
        for name in dir.names()? {
            if !name.ends_with(".service") {
                continue;
            }
            let entry = dir.entry(&name)?;
            self.record(entry.stamp)?;
            let raw = self.content(&dir, &name, &entry, 8192)?;
            if format!("/{path}/{name}") == DEBIAN_FILE {
                if self.debian
                    || !entry.single()
                    || !a22x_provision_native::manager_descriptor(&raw)
                {
                    return Err(UNVERIFIED);
                }
                self.debian = true;
            } else {
                examine(&raw, true)?;
            }
        }
        dir.finish()
    }
}
