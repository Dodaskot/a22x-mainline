// SPDX-License-Identifier: GPL-2.0-or-later
//! R1 private BOOT runtime. The outer initramfs checks the SHA-256 of the
//! complete compressed runtime before it unpacks it, and publishes it only
//! after the marker below was unpacked (W07: that is the integrity of the
//! BOOT itself; no second list of file hashes is kept in it). Each fixed file
//! is checked for owner, mode and size, and its digest is measured for the
//! later stages. A package never supplies any target-specific value.
#![deny(unsafe_op_in_unsafe_fn)]
mod files;
pub use a22x_admission_native::{Digest, Inventory, Result, Seal, sha256, sha256_blocks};
use a22x_release_pins as release;
pub use files::{Identity, Root};
use std::fmt::Write;

/// Unpacked last by the outer init's check (`test -s`); its exact content
/// says the runtime was unpacked completely.
pub const INDEX: &str = "run/a22x/native-r.platform";
pub const COMPLETE: &[u8] = b"a22x-runtime-r2 unpacked completely\n";
pub const RELEASE: &str = "7.2.0-a22x-camid-r1-e4bt";
pub const SELECTOR: &str = "run/a22x/libexec/a22x-runtime";
pub const MANAGER: &str = "run/a22x/libexec/a22x-mm-launch";
pub const READY: &str = "run/a22x/libexec/a22x-ofono-ready";
pub const IMS: &str = "run/a22x/libexec/a22x-ims";
pub const IMS_NET: &str = "run/a22x/libexec/a22x-ims-net";
pub const IMS_PAIR: &str = "run/a22x/native-r.ims";
/// The modules for one kernel live in a directory named as `uname -r` names it.
pub const KERNEL_DIR: &str = "run/a22x/lib/a22x-modem/7.2.0-a22x-camid-r1-e4bt";
pub const MODULE_NOTE: &str = "run/a22x/native-r.note";
pub const SYSTEM: &str = "run/a22x/libexec/a22x-system";
const PINS: &str = "run/a22x/native-r.pins";
const MEDIA: [&str; 2] = [
    "run/a22x/lib/a22x-volte/media-stock.json",
    "run/a22x/lib/a22x-volte2/media-stock.json",
];
const PROGRAM: usize = 4 << 20;
type Spec = (&'static str, u32, usize);
const FILES: &[Spec] = &[
    (PINS, 0o644, release::MAX_BYTES),
    (SYSTEM, 0o755, PROGRAM),
    (MODULE_NOTE, 0o600, 36),
    (MEDIA[0], 0o600, 256 << 10),
    (MEDIA[1], 0o600, 256 << 10),
    (SELECTOR, 0o755, PROGRAM),
    (MANAGER, 0o755, PROGRAM),
    (READY, 0o755, PROGRAM),
    (IMS, 0o755, PROGRAM),
    (IMS_NET, 0o755, PROGRAM),
    (IMS_PAIR, 0o644, 133),
    ("run/systemd/system/a22x-ims-net.service", 0o644, 8192),
    ("run/a22x/libexec/a22x-layout", 0o755, PROGRAM),
    ("run/a22x/libexec/a22x-sms-writer", 0o755, PROGRAM),
    ("run/a22x/native-r.reader", 0o644, 256),
    (
        "run/a22x/share/dbus-1/system.d/a22x-modemd.conf",
        0o644,
        16384,
    ),
    (
        "run/a22x/share/dbus-1/system.d/a22x-ofono.conf",
        0o644,
        16384,
    ),
    ("run/a22x/share/sysusers.d/a22x-modem.conf", 0o644, 1024),
    ("run/systemd/system/a22x-binding.service", 0o644, 8192),
    ("run/systemd/system/a22x-provision.service", 0o644, 8192),
    ("run/systemd/system/a22x-select.service", 0o644, 8192),
    ("run/systemd/system/a22x-uapi.service", 0o644, 8192),
    ("run/systemd/system/a22x-sim2-kick.service", 0o644, 8192),
    ("run/systemd/system/a22x-sim2-kick.timer", 0o644, 8192),
    ("run/systemd/system/a22x-sms-store.service", 0o644, 8192),
    ("run/systemd/system/a22x-modem.service", 0o644, 8192),
    (
        "run/systemd/system/a22x-modem.service.d/90-e4bt-selection.conf",
        0o644,
        4096,
    ),
    ("run/systemd/system/a22x-modemd.service", 0o644, 8192),
    (
        "run/systemd/system/a22x-modemd.service.d/00-a22x-boot-layout.conf",
        0o644,
        4096,
    ),
    ("run/systemd/system/a22x-ofono.service", 0o644, 8192),
    ("run/systemd/system/a22x-ofono-start.service", 0o644, 8192),
    ("run/systemd/system/a22x-ofono-prepare.service", 0o644, 8192),
];

pub fn need(ok: bool, code: &'static str) -> Result<()> {
    if ok { Ok(()) } else { Err(code) }
}

pub fn hex(d: &[u8]) -> String {
    let mut dst = String::with_capacity(d.len() * 2);
    for b in d {
        write!(dst, "{b:02x}").unwrap();
    }
    dst
}

pub fn decode(text: &str) -> Result<Digest> {
    need(release::digest(text), "invalid-platform-hash")?;
    let mut digest = [0; 32];
    for (i, b) in digest.iter_mut().enumerate() {
        *b =
            u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).map_err(|_| "invalid-platform-hash")?;
    }
    Ok(digest)
}

/// The service receives exactly the two worker hashes in this order.
pub fn ims_pair(worker: Digest, net: Digest) -> Result<Vec<u8>> {
    need(
        worker != [0; 32] && net != [0; 32] && net != worker,
        "ims-identities",
    )?;
    Ok(format!("R1 {} {}\n", hex(&worker), hex(&net)).into_bytes())
}

/// The packer checks every fixed file the same way before it writes the
/// marker: present, the exact mode, not empty and within its read limit.
pub fn check_inputs(mut fetch: impl FnMut(&'static str) -> Result<(u32, Vec<u8>)>) -> Result<()> {
    for &(path, mode, cap) in FILES {
        let (actual, data) = fetch(path)?;
        need(
            mode == actual && !data.is_empty() && data.len() <= cap,
            "platform-input",
        )?;
    }
    Ok(())
}

pub struct Platform {
    pub pins: Digest,
    pub media: [Digest; 2],
    pub module_note: Digest,
    pub catalog: Vec<u8>,
    selector: Seal,
    guard: Seal,
    layout: Seal,
    identities: Vec<Identity>,
}

impl Platform {
    pub fn inspect(root: &Root) -> Result<Self> {
        let (_, marker, source) = root.checked(INDEX, 0o600, COMPLETE.len())?;
        need(marker == COMPLETE, "runtime-incomplete")?;
        let mut identities = vec![source];
        let mut actual = Vec::with_capacity(FILES.len());
        let mut catalog = Vec::new();
        for &(path, mode, cap) in FILES {
            let (_, data, id) = root.checked(path, mode, cap)?;
            need(!data.is_empty(), "platform-empty")?;
            if path == PINS {
                catalog.clone_from(&data);
            }
            actual.push(sha256(data));
            identities.push(id);
        }
        // The files come from the BOOT whose archive the init checked; what
        // was measured now is what the later stages bind to.
        let get = |key| -> Result<Seal> {
            let i = FILES
                .iter()
                .position(|(p, _, _)| *p == key)
                .ok_or("platform-key")?;
            Ok(Seal {
                expected: actual[i],
                measured: actual[i],
            })
        };
        let approved = release::parse(&catalog)?;
        let pair = ims_pair(get(IMS)?.measured, get(IMS_NET)?.measured)?;
        need(sha256(pair) == get(IMS_PAIR)?.measured, "ims-pair")?;
        for row in [Some(approved.boot()), approved.package()]
            .into_iter()
            .flatten()
        {
            need(
                decode(row.mm_launch)? == get(MANAGER)?.measured
                    && decode(row.ready)? == get(READY)?.measured,
                "catalog-tool-mismatch",
            )?;
        }
        let layout = Seal {
            expected: sha256(actual.concat()),
            measured: sha256(actual.concat()),
        };
        Ok(Self {
            pins: get(PINS)?.measured,
            media: [get(MEDIA[0])?.measured, get(MEDIA[1])?.measured],
            module_note: get(MODULE_NOTE)?.measured,
            catalog,
            selector: get(SELECTOR)?,
            guard: get(SYSTEM)?,
            layout,
            identities,
        })
    }

    /// The observer has independently validated the standard service dirs,
    /// installed policies and both originals. Its digest is included in the
    /// transcript, so an otherwise accepted change between phases is fatal.
    pub fn inventory(&self, policy: Seal) -> Result<Inventory> {
        need(
            policy.expected != [0; 32] && policy.expected == policy.measured,
            "unverified-policy",
        )?;
        Ok(Inventory {
            selector: self.selector,
            guard: self.guard,
            layout: self.layout,
            policy,
        })
    }

    /// Validate the actual retained descriptor, even if a named file
    /// changed twice between inspection and exec.
    pub fn held(&self, root: &Root, name: &str) -> Result<std::fs::File> {
        let expected = FILES
            .iter()
            .position(|spec| spec.0 == name)
            .and_then(|i| self.identities.get(i + 1))
            .ok_or("platform-entry")?;
        let file = root.open(name)?;
        let info = file.metadata().map_err(|_| "platform-stat")?;
        need(Identity::from(&info) == *expected, "platform-held")?;
        Ok(file)
    }

    pub fn recheck(&self, root: &Root) -> Result<()> {
        need(
            self.identities.len() == FILES.len() + 1,
            "platform-identity-count",
        )?;
        for (path, id) in std::iter::once(INDEX)
            .chain(FILES.iter().map(|x| x.0))
            .zip(&self.identities)
        {
            let metadata = root.open(path)?.metadata().map_err(|_| "platform-stat")?;
            need(Identity::from(&metadata) == *id, "platform-replaced")?;
        }
        Ok(())
    }
}

/// Only the kernel release counts: the modules carry the same one in their
/// vermagic and the kernel itself refuses a module built for another. The
/// build number and the kernel's notes are no longer compared (W07).
pub fn check_kernel(release: &[u8]) -> Result<()> {
    need(release == RELEASE.as_bytes(), "no-modem-modules-for-this-kernel")
}

pub fn system_kernel() -> Result<()> {
    use std::{ffi::CStr, mem::MaybeUninit};
    let mut uname = MaybeUninit::<libc::utsname>::uninit();
    // SAFETY: uname initializes all fields on zero return. Both fields are
    // NUL terminated by the kernel on Linux.
    let uname = unsafe {
        need(libc::uname(uname.as_mut_ptr()) == 0, "kernel-unavailable")?;
        uname.assume_init()
    };
    // SAFETY: the field belongs to the initialized uname above and is NUL
    // terminated by the kernel.
    unsafe { check_kernel(CStr::from_ptr(uname.release.as_ptr()).to_bytes()) }
}

#[cfg(test)]
mod tests;
