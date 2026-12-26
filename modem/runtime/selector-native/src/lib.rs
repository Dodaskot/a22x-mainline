// SPDX-License-Identifier: GPL-2.0-or-later
//! Offline userspace selector, separate from system, bus and platform checks.
//! The selector has no default root, service activation, queue access or install.
//! The optional legacy writer entrypoint has its own fixed service context.
#![cfg(target_os = "linux")]

mod choice;
mod files;
mod manifest;
#[cfg(feature = "native-r")]
pub mod native_r;
#[cfg(all(
    feature = "next-boot-fixture",
    not(any(feature = "standalone", feature = "legacy-writer"))
))]
pub mod next_boot;
mod pair;
#[cfg(feature = "standalone")]
pub mod standalone;
#[cfg(feature = "legacy-writer")]
pub mod store;

use choice::{Choice, Fields};
pub use files::Dir;
use manifest::{Blob, Image, MANIFEST, MEDIA, adapter, audit, image, manager};
use std::io::Write;

pub type Result<T> = std::result::Result<T, &'static str>;

pub const LOCK: &str = "a22x-selector.lock";
pub const SELECTED: &str = "a22x-selected";
const BOOT: &str = "run/a22x";
const PACKAGE: &str = "usr/lib/a22x";
const RECEIPT: &str = "selection.json";
const ENABLED: &str = "ofono.enabled";
const NATIVE: &str = "ofono.native";
const MM_NATIVE: &str = "mm.native";
const INBOX_NATIVE: &str = "mm.inbox.native";
const DATA_NATIVE: &str = "mm.data.native";

mod sha;

fn digest(data: &[u8]) -> Result<String> {
    hex(&digest_bytes(data)?)
}

fn digest_bytes(data: &[u8]) -> Result<[u8; 32]> {
    Ok(sha::sha256(data))
}

fn hex(bytes: &[u8; 32]) -> Result<String> {
    use std::fmt::Write;
    let mut result = String::with_capacity(64);
    for value in bytes {
        write!(result, "{value:02x}").map_err(|_| "digest-failed")?;
    }
    Ok(result)
}

fn require(condition: bool, error: &'static str) -> Result<()> {
    if condition { Ok(()) } else { Err(error) }
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn is_digest(s: &str) -> bool {
    is_hex(s, 64)
}

/// Inputs are supplied by the wrapper only after it has verified the platform,
/// its selected units and the two media records. The library never derives
/// authorization from hardware, running processes, or package metadata.
pub struct Selector<'a> {
    pub root: &'a Dir,
    pub boot_pin: &'a str,
    pub media: [&'a [u8]; 2],
    pub native_units_verified: bool,
    pub v2_dispatch_verified: bool,
    /// Includes both the single non-restarting MM unit and its pinned helpers.
    pub mm_dispatch_verified: bool,
    /// True only for the paired inbox profile with an inactive legacy writer.
    pub inbox_dispatch_verified: bool,
    /// Ask the wrapper for a new journal check before reading the candidates
    /// and immediately before publishing the verified selection.
    pub mm_idle: &'a dyn Fn() -> Result<()>,
}

struct Selection<T = Blob> {
    package: bool,
    reason: String,
    image: Image<T>,
}

fn receipt<T>(
    selection: &Selection<T>,
    ofono: bool,
    capable: bool,
    adapter: Option<&str>,
    manager: Option<&str>,
    inbox: bool,
    data: bool,
) -> Vec<u8> {
    let source = if selection.package { "package" } else { "boot" };
    let origin = if selection.package { PACKAGE } else { BOOT };
    if let Some(component) = manager {
        let pair_fields = adapter.map(
            |pin| format!(
                concat!(
                    r#""mm_ofono_pair":true,"ofono":true,"ofono_component":"a22x-ofono-component-v1","#,
                    r#""ofono_native_sha256":"{}""#
                ),
                pin
            ),
        );
        let pair_fields = pair_fields.as_deref().unwrap_or(r#""ofono":false"#);
        let flags = if data {
            r#""mm_data_native":true,"mm_inbox_native":true,"#
        } else if inbox {
            r#""mm_inbox_native":true,"#
        } else {
            ""
        };
        return format!(concat!(
            r#"{{"entry":"/run/a22x-selected/libexec/a22x-mm/a22x-modemd","manifest_sha256":"{}","#,
            r#""mm_component":"a22x-mm-component-v1",{}"mm_native_sha256":"{}",{},"#,
            r#""origin":"/{}","reason":"{}-selected","root":"/run/a22x-selected","#,
            r#""schema":"a22x-selection-v2","source":"{}","state":"selected","#,
            r#""state_schema":"a22x-state-v1","uapi":"a22x-16609-n084-inbox2-v1","#,
            r#""userspace_schema":"a22x-userspace-v2","version":"{}"}}"#, "\n"
        ), selection.image.pin, flags, component, pair_fields, origin, source, source, selection.image.version).into_bytes();
    }
    let support = if capable {
        r#","ofono_component":"a22x-ofono-component-v1""#
    } else {
        ""
    };
    let optional = adapter.map_or_else(String::new, |pin| {
        format!(r#","ofono_native_sha256":"{pin}""#)
    });
    let schema = if selection.image.v2 {
        r#","userspace_schema":"a22x-userspace-v2""#
    } else {
        ""
    };
    format!(concat!(
        r#"{{"entry":"/run/a22x-selected/lib/a22x-modem/a22x-modemd.py","manifest_sha256":"{}","#,
        r#""ofono":{}{}{},"origin":"/{}","reason":"{}","root":"/run/a22x-selected","#,
        r#""schema":"a22x-selection-v1","source":"{}","state":"selected","#,
        r#""state_schema":"a22x-state-v1","uapi":"a22x-16609-n084-inbox2-v1"{},"version":"{}"}}"#, "\n"
    ), selection.image.pin, ofono, support, optional, origin, selection.reason, source, schema, selection.image.version)
        .into_bytes()
}

impl Selector<'_> {
    fn provider(&self, path: &str) -> Result<Dir> {
        self.root.provider_dir(path).map_err(|e| {
            if e == "untrusted-directory" {
                e
            } else {
                "missing-provider"
            }
        })
    }

    fn choose(&self, options: &Choice) -> Result<Selection> {
        let boot = self.provider(BOOT)?;
        let Some(pin) = &options.package else {
            return Ok(Selection {
                package: false,
                image: image(&boot, self.boot_pin, false)?,
                reason: "boot-selected".into(),
            });
        };
        // Check the whole baseline in both cases. When it cannot be selected,
        // discard each file after hashing instead of holding a second image.
        let retained = if options.fallback {
            Some(image(&boot, self.boot_pin, false)?)
        } else {
            audit(&boot, self.boot_pin, false)?;
            None
        };
        let package = self
            .provider(PACKAGE)
            .and_then(|dir| image(&dir, pin, false));
        match (package, retained) {
            (Ok(image), _) => Ok(Selection {
                package: true,
                image,
                reason: "package-selected".into(),
            }),
            (Err(e), Some(image)) => Ok(Selection {
                package: false,
                image,
                reason: format!("package-refused-{e}"),
            }),
            (Err(e), None) => Err(e),
        }
    }

    fn media_valid(&self) -> Result<()> {
        require(
            self.media
                .iter()
                .all(|b| !b.is_empty() && b.len() <= 4 << 20),
            "incomplete-media",
        )
    }

    /// Publish once. The result is the exact canonical receipt, including LF.
    pub fn select(&self) -> Result<Vec<u8>> {
        self.select_bound(None)
    }

    fn select_bound(&self, choice_pin: Option<&[u8; 32]>) -> Result<Vec<u8>> {
        self.media_valid()?;
        (self.mm_idle)()?;
        let options = Choice::load(self.root, choice_pin)?;
        let run = self.root.child("run")?;
        let mut lock = run.lock(LOCK)?;
        run.absent(SELECTED)?;
        let mut selection = self.choose(&options)?;
        require(
            !selection.image.v2 || self.v2_dispatch_verified,
            "wrong-sim2-unit",
        )?;
        let native = options.native.as_deref();
        let mm = options.manager.as_deref();
        if let Some(component) = mm {
            require(
                pair::allowed(
                    &selection.image.version,
                    &selection.image.pin,
                    component,
                    native,
                ),
                "unreviewed-native-pair",
            )?;
        }
        if let Some(expected) = native {
            require(
                self.native_units_verified && !options.fallback,
                "native-ofono-unavailable",
            )?;
            let origin = if selection.package { PACKAGE } else { BOOT };
            selection
                .image
                .files
                .extend(adapter(&self.provider(origin)?, expected)?);
        }
        if let Some(expected) = mm {
            require(
                self.mm_dispatch_verified
                    && options.inbox == self.inbox_dispatch_verified
                    && selection.image.v2
                    && !options.fallback
                    && options.ofono == native.is_some(),
                "native-mm-unavailable",
            )?;
            let origin = if selection.package { PACKAGE } else { BOOT };
            selection.image.files.extend(manager(
                &self.provider(origin)?,
                expected,
                options.inbox,
                options.data,
            )?);
        }
        let status = receipt(
            &selection,
            options.ofono,
            self.native_units_verified,
            native,
            mm,
            options.inbox,
            options.data,
        );
        let pin = digest(&status)?;
        let run_copy = &run;
        run.stage(SELECTED, |stage| {
            for Blob { name, data, mode } in selection.image.files {
                stage.write(name, &data, mode)?;
            }
            for (name, data) in MEDIA.into_iter().zip(self.media) {
                stage.write(name, data, 0o600)?;
            }
            if options.ofono {
                stage.write(ENABLED, b"1\n", 0o644)?;
            }
            if native.is_some() {
                stage.write(NATIVE, b"1\n", 0o644)?;
            }
            if mm.is_some() {
                stage.write(MM_NATIVE, b"1\n", 0o644)?;
            }
            if options.inbox {
                stage.write(INBOX_NATIVE, b"1\n", 0o644)?;
            }
            if options.data {
                stage.write(DATA_NATIVE, b"1\n", 0o644)?;
            }
            stage.write(RECEIPT, &status, 0o644)?;
            lock.set_len(0).map_err(|_| "receipt-lock")?;
            lock.write_all(pin.as_bytes()).map_err(|_| "receipt-lock")?;
            require(self.check(run_copy, stage)? == status, "snapshot-integrity")?;
            if choice_pin.is_some() {
                Choice::load(self.root, choice_pin)?;
            }
            (self.mm_idle)()
        })?;
        Ok(status)
    }

    /// Verify the selected bytes independently of later preference changes or
    /// package updates. No package or policy is read in this operation.
    pub fn verify(&self) -> Result<Vec<u8>> {
        self.media_valid()?;
        let run = self.root.child("run")?;
        self.check(&run, &run.child(SELECTED)?)
    }

    fn check(&self, run: &Dir, stage: &Dir) -> Result<Vec<u8>> {
        let status = stage.read(RECEIPT, 2048, Some(0o644))?;
        let pin = run.read(LOCK, 64, Some(0o600))?;
        require(pin == digest(&status)?.as_bytes(), "selection-receipt")?;
        let fields = Fields::read(&status)?;
        let expected = fields.text("manifest_sha256")?;
        let package = match fields.text("source")? {
            "package" => true,
            "boot" => false,
            _ => return Err("wrong-selection"),
        };
        require(package || expected == self.boot_pin, "snapshot-boot-pin")?;
        let reason = fields.text("reason")?;
        let allowed = if package {
            reason == "package-selected"
        } else {
            reason == "boot-selected"
                || reason.strip_prefix("package-refused-").is_some_and(|s| {
                    !s.is_empty() && s.bytes().all(|c| c.is_ascii_lowercase() || c == b'-')
                })
        };
        require(allowed, "wrong-selection")?;
        let ofono = fields.flag("ofono")?;
        let paired = fields.paired()?;
        let native = fields.native()?;
        let mm = fields.manager()?;
        let inbox = fields.inbox()?;
        let data = fields.data()?;
        let capable = fields.has("ofono_component");
        if native.is_some() {
            require(
                capable && self.native_units_verified && !reason.starts_with("package-refused-"),
                "native-ofono-unavailable",
            )?;
        }
        let mut selection = Selection {
            package,
            image: audit(stage, expected, true)?,
            reason: reason.into(),
        };
        require(
            !selection.image.v2 || self.v2_dispatch_verified,
            "wrong-sim2-unit",
        )?;
        if let Some(component) = mm {
            require(
                self.mm_dispatch_verified
                    && inbox == self.inbox_dispatch_verified
                    && selection.image.v2
                    && paired == capable
                    && paired == native.is_some()
                    && pair::allowed(&selection.image.version, expected, component, native)
                    && !reason.starts_with("package-refused-"),
                "native-mm-unavailable",
            )?;
        }
        require(
            receipt(&selection, ofono, capable, native, mm, inbox, data) == status,
            "wrong-selection",
        )?;
        let mut inventory = vec![RECEIPT];
        if ofono {
            require(
                stage.read(ENABLED, 2, Some(0o644))? == b"1\n",
                "ofono-marker",
            )?;
            inventory.push(ENABLED);
        }
        if let Some(expected) = native {
            require(
                stage.read(NATIVE, 2, Some(0o644))? == b"1\n",
                "ofono-native-marker",
            )?;
            inventory.push(NATIVE);
            selection
                .image
                .files
                .extend(adapter(stage, expected)?.map(|f| f.name));
        }
        if let Some(expected) = mm {
            require(
                stage.read(MM_NATIVE, 2, Some(0o644))? == b"1\n",
                "mm-native-marker",
            )?;
            inventory.push(MM_NATIVE);
            selection
                .image
                .files
                .extend(manager(stage, expected, inbox, data)?.map(|f| f.name));
        }
        if inbox {
            require(
                stage.read(INBOX_NATIVE, 2, Some(0o644))? == b"1\n",
                "mm-inbox-marker",
            )?;
            inventory.push(INBOX_NATIVE);
        }
        if data {
            require(
                stage.read(DATA_NATIVE, 2, Some(0o644))? == b"1\n",
                "mm-data-marker",
            )?;
            inventory.push(DATA_NATIVE);
        }
        for (name, data) in MEDIA.into_iter().zip(self.media) {
            require(
                stage.read(name, 4 << 20, Some(0o600))? == data,
                "snapshot-profile",
            )?;
            inventory.push(name);
        }
        inventory.extend(selection.image.files);
        require(inventory.contains(&MANIFEST), "snapshot-inventory")?;
        stage.exact(&inventory)?;
        Ok(status)
    }
}

/// A fixture caller must provide an explicit, private working directory and
/// a synthetic marker. This entrypoint is excluded from standalone builds.
#[cfg(feature = "fixtures")]
pub fn fixture(path: &std::path::Path, boot_pin: &str, verify: bool) -> Result<Vec<u8>> {
    require(
        path.is_absolute() && path.parent().is_some(),
        "fixture-required",
    )?;
    // SAFETY: geteuid takes no arguments and returns a value.
    let root = Dir::open(path, unsafe { libc::geteuid() })?;
    let marker = root.read(".a22x-selector-fixture", 96, Some(0o600))?;
    let late_inbox = marker == b"synthetic-selector-inbox-pending-late\n";
    let late = marker == b"synthetic-selector-mm-pending-late\n" || late_inbox;
    let (native_units_verified, v2_dispatch_verified, mm_dispatch_verified, mm_idle) =
        match marker.as_slice() {
            b"synthetic-selector-v1\n" => (false, false, false, true),
            b"synthetic-selector-v1-reviewed-units\n" => (true, false, false, true),
            b"synthetic-selector-v2\n" => (false, true, false, true),
            b"synthetic-selector-v2-reviewed-units\n" => (true, true, false, true),
            b"synthetic-selector-mm-v2\n"
            | b"synthetic-selector-mm-pending-late\n"
            | b"synthetic-selector-inbox-pending-late\n"
            | b"synthetic-selector-inbox-v2\n" => (true, true, true, true),
            b"synthetic-selector-mm-pending\n" => (true, true, true, false),
            _ => return Err("fixture-required"),
        };
    let checked = std::cell::Cell::new(false);
    let selector = Selector {
        root: &root,
        boot_pin,
        media: [b"synthetic first\n", b"synthetic second\n"],
        native_units_verified,
        v2_dispatch_verified,
        mm_dispatch_verified,
        inbox_dispatch_verified: marker == b"synthetic-selector-inbox-v2\n" || late_inbox,
        mm_idle: &|| {
            require(
                mm_idle && !(late && checked.replace(true)),
                "mm-transition-pending",
            )
        },
    };
    if verify {
        selector.verify()
    } else {
        selector.select()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn known_digest() {
        assert_eq!(
            digest(b"abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(!is_digest(&"A".repeat(64)));
        assert!(is_digest(&"f".repeat(64)));
    }
}
