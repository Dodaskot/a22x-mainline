// SPDX-License-Identifier: GPL-2.0-or-later
//! Native-only userspace. This path never invokes a process, loads a script,
//! activates a service, guesses a provider or falls back to another profile.
//! The caller owns the system admission checks and approved release catalog.
use crate::{
    DATA_NATIVE, Dir, ENABLED, INBOX_NATIVE, LOCK, MM_NATIVE, NATIVE, RECEIPT, Result, SELECTED,
    digest, digest_bytes, is_hex,
    manifest::{MANIFEST, MEDIA},
    require,
};
use std::io::Write;

mod elf;
mod inventory;

use a22x_release_pins::{self as pins, digest as valid_pin, version as valid_version};
pub use a22x_release_pins::{Catalog, Record, Source};
use inventory::Area;
pub use inventory::{Role, manifest};

pub const REQUIRES: &str = r#"{"arch":"aarch64","board":"samsung,a22x","commands":["amixer","aplay","arecord","ip","pw-dump","pw-record","sha256sum","systemd-inhibit","xtables-nft-multi"],"dbus":"libdbus-1.so.3","glibc_min":"2.39","libraries":["ld-linux-aarch64.so.1","libasound.so.2","libc.so.6","libdbus-1.so.3","libgcc_s.so.1","libm.so.6","libpipewire-0.3.so.0","libsamplerate.so.0"],"mode":"native-r","optional_services":["NetworkManager.service","bluetooth.service"],"services":["dbus.service"],"state":"a22x-state-v1","uapi":"a22x-16609-n084-inbox2-v1","user_services":["pipewire.service","wireplumber.service"]}"#;
pub const HELPERS: &str = include_str!("elf-v2.txt");
pub const MM_VERSION: &str = "0.1.10";
pub const OFONO_VERSION: &str = "0.1.7";
pub const MARKERS: [&str; 5] = [MM_NATIVE, INBOX_NATIVE, DATA_NATIVE, ENABLED, NATIVE];
const CHOICE: &str = "etc/a22x/runtime.json";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Select,
    Status,
    Verify,
}

impl Action {
    /// Exactly one subcommand. No ambient root, path or override flags.
    pub fn parse(args: &[&str]) -> Result<Self> {
        match args {
            ["select"] => Ok(Self::Select),
            ["status"] => Ok(Self::Status),
            ["verify"] => Ok(Self::Verify),
            _ => Err("usage"),
        }
    }
}

/// Public digests from an independent release review. Never copy these
/// directly from a candidate, command line or mutable preference.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Component<'a> {
    pub descriptor: &'a str,
    pub elf: &'a str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Release<'a> {
    pub version: &'a str,
    pub manifest: &'a str,
    pub mm: Component<'a>,
    pub ofono: Component<'a>,
}

impl<'a> From<Record<'a>> for Release<'a> {
    fn from(row: Record<'a>) -> Self {
        Self {
            version: row.version,
            manifest: row.manifest,
            mm: Component {
                descriptor: row.mm,
                elf: row.mm_elf,
            },
            ofono: Component {
                descriptor: row.ofono,
                elf: row.ofono_elf,
            },
        }
    }
}

impl Release<'_> {
    pub fn validate(self) -> Result<()> {
        require(valid_version(self.version), "native-version")?;
        let pins = [
            self.manifest,
            self.mm.descriptor,
            self.mm.elf,
            self.ofono.descriptor,
            self.ofono.elf,
        ];
        for (i, pin) in pins.iter().enumerate() {
            require(valid_pin(pin) && !pins[..i].contains(pin), "native-release")?;
        }
        Ok(())
    }

    /// The caller can present these bytes for review or an explicit
    /// next-boot write. This module never writes the preference. The choice
    /// names the kind of runtime only: no digest, so the same choice holds
    /// for every BOOT and for every system beside this one (W07).
    pub fn preference(self, source: Source) -> Result<Vec<u8>> {
        self.validate()?;
        Ok(choice(CHOICE_SCHEMA, source))
    }

    pub fn receipt(self, source: Source) -> Result<Vec<u8>> {
        self.validate()?;
        Ok(format!(concat!(
            r#"{{"entry":"/run/a22x-selected/libexec/a22x-mm/a22x-modemd","fallback":"refuse","manifest_sha256":"{}","#,
            r#""mm_component":"a22x-mm-component-r1","mm_data_native":true,"mm_inbox_native":true,"mm_native_sha256":"{}","#,
            r#""mm_ofono_pair":true,"mode":"native-r","ofono":true,"ofono_component":"a22x-ofono-component-v1","#,
            r#""ofono_native_sha256":"{}","origin":"/{}","reason":"{}-selected","root":"/run/a22x-selected","#,
            r#""schema":"a22x-selection-r1","source":"{}","state":"selected","state_schema":"a22x-state-v1","#,
            r#""uapi":"a22x-16609-n084-inbox2-v1","userspace_schema":"a22x-userspace-r1","version":"{}"}}"#, "\n"
        ), self.manifest, self.mm.descriptor, self.ofono.descriptor, source.path(), source.as_str(), source.as_str(), self.version).into_bytes())
    }
}

/// Each check must be a new system observation. Do not start a provider or
/// wait for a job which itself depends on successful selection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Review,
    Publish,
}

/// The integration supplies the service, bus, permission, and state checks.
/// There is deliberately no built-in or environment-controlled approval.
pub trait Admission {
    fn check(&self, phase: Phase, record: &Record<'_>) -> Result<[u8; 32]>;
}

/// Verify the canonical selection against both its source and approved pins.
/// No input field can add a path, remove a marker, or change the launch mode.
pub fn validate_receipt<'a>(raw: &[u8], pins: Catalog<'a>) -> Result<Record<'a>> {
    match_record(raw, pins, false)
}

/// Passive build-time and runtime check for the two fixed launch tools.
/// The caller supplies the approved digest, not a path chosen by the ELF.
pub fn verify_tool(name: &str, data: &[u8], expected: &str) -> Result<()> {
    require(
        matches!(name, pins::MANAGER_LAUNCH | pins::ADAPTER_READY),
        "native-wrapper-path",
    )?;
    require(
        data.len() <= 4 << 20 && valid_pin(expected) && digest(data)? == expected,
        "native-wrapper-digest",
    )?;
    elf::check(name, data)
}

const CHOICE_SCHEMA: &str = "a22x-choice-r2";
const LEGACY_CHOICE: &str = "a22x-choice-r1";
const LEGACY_DIGESTS: [&str; 3] = [
    r#""manifest_sha256":""#,
    r#""mm_native_sha256":""#,
    r#""ofono_native_sha256":""#,
];

fn choice(schema: &str, source: Source) -> Vec<u8> {
    format!(
        concat!(
            r#"{{"fallback":"refuse","mm_data_native":true,"mm_inbox_native":true,"#,
            r#""mm_ofono_pair":true,"mode":"native-r","ofono":true,"#,
            r#""schema":"{}","source":"{}"}}"#,
            "\n"
        ),
        schema,
        source.as_str()
    )
    .into_bytes()
}

/// A choice written for an earlier BOOT carried three digests. Read it as
/// the same choice without them, so a system installed or switched before
/// this change keeps its choice; any other byte still differs.
fn legacy_choice(raw: &[u8]) -> Option<Vec<u8>> {
    let mut text = std::str::from_utf8(raw).ok()?.to_owned();
    for key in LEGACY_DIGESTS {
        let start = text.find(key)?;
        let value = start + key.len();
        let digest = text.get(value..value + 64)?;
        if !valid_pin(digest) || text.get(value + 64..value + 66)? != "\"," {
            return None;
        }
        text.replace_range(start..value + 66, "");
    }
    Some(text.into_bytes())
}

fn match_record<'a>(raw: &[u8], pins: Catalog<'a>, choice_file: bool) -> Result<Record<'a>> {
    let legacy = if choice_file { legacy_choice(raw) } else { None };
    for record in [Some(pins.boot()), pins.package()].into_iter().flatten() {
        let rel = Release::from(record);
        if choice_file {
            if raw == rel.preference(record.source)?
                || legacy.as_deref() == Some(choice(LEGACY_CHOICE, record.source).as_slice())
            {
                return Ok(record);
            }
        } else if raw == rel.receipt(record.source)? {
            return Ok(record);
        }
    }
    let choice = choice_file;
    Err(if choice {
        "native-choice"
    } else {
        "native-receipt"
    })
}

pub struct Runtime<'a> {
    /// An already authenticated BOOT root. The release build requires UID 0.
    pub root: &'a Dir,
    /// External SHA-256 of the entire immutable native-r.pins file.
    pub pins: [u8; 32],
    /// Verified opaque input hashes in physical line order. Never emitted.
    pub media: [[u8; 32]; 2],
    pub admission: &'a dyn Admission,
}

impl Runtime<'_> {
    // Hashes authenticate contents. Stamps establish that the same set of
    // files survived the review and the integration's final synchronous probe.
    // Avoid re-hashing megabytes after sampling ownership at the handover.
    fn stamps(
        &self,
        run: &Dir,
        selected: &Dir,
        source: Option<Source>,
    ) -> Result<Vec<crate::files::Stamp>> {
        let mut out = Vec::with_capacity(80);
        for key in [pins::PATH, pins::MANAGER_LAUNCH, pins::ADAPTER_READY] {
            out.push(self.root.native_file_stamp(&key[1..])?);
        }
        out.push(run.native_file_stamp(LOCK)?);
        if let Some(chosen) = source {
            // No choice file is the BOOT choice (W08); its absence is the stamp.
            match self.root.native_file_stamp(CHOICE) {
                Err("missing-file") => {}
                other => out.push(other?),
            }
            let boot = self.root.provider_dir("run/a22x")?;
            for name in MEDIA {
                out.push(boot.native_file_stamp(name)?);
            }
            inventory::stamp(
                &self.root.provider_dir(Source::Boot.path())?,
                Area::Provider,
                &mut out,
            )?;
            if chosen == Source::Package {
                inventory::stamp(
                    &self.root.provider_dir(chosen.path())?,
                    Area::Provider,
                    &mut out,
                )?;
            }
            inventory::stamp(selected, Area::Stage, &mut out)?;
        } else {
            inventory::stamp(selected, Area::Selected, &mut out)?;
        }
        Ok(out)
    }

    fn trusted(&self) -> Result<Vec<u8>> {
        self.root.native_root()?;
        require(
            self.pins != [0; 32] && self.media.iter().all(|v| *v != [0; 32]),
            "native-authority",
        )?;
        let raw = self
            .root
            .native_read(&pins::PATH[1..], pins::MAX_BYTES, Some(0o644))?;
        require(digest_bytes(&raw)? == self.pins, "native-pins-changed")?;
        let boot = pins::parse(&raw)?.boot();
        for (name, expected) in [
            (pins::MANAGER_LAUNCH, boot.mm_launch),
            (pins::ADAPTER_READY, boot.ready),
        ] {
            let data = self.root.native_read(&name[1..], 4 << 20, Some(0o755))?;
            verify_tool(name, &data, expected)?;
        }
        Ok(raw)
    }

    fn media(&self, dir: &Dir, output: Option<&Dir>) -> Result<()> {
        for (name, pin) in MEDIA.into_iter().zip(self.media) {
            let data = dir.native_read(name, 4 << 20, Some(0o600))?;
            require(digest_bytes(&data)? == pin, "native-media-changed")?;
            if let Some(target) = output {
                target.write(name, &data, 0o600)?;
            }
        }
        Ok(())
    }

    fn preflight(&self) -> Result<()> {
        self.root.mm_idle()?;
        self.root.ofono_idle()
    }

    fn selected(&self, dir: &Dir, record: Record<'_>, area: Area, receipt: &[u8]) -> Result<()> {
        let rel = Release::from(record);
        inventory::scan(dir, rel, area, None)?;
        self.media(dir, None)?;
        for name in MARKERS {
            require(
                dir.native_read(name, 2, Some(0o644))? == b"1\n",
                "native-marker",
            )?;
        }
        require(
            dir.native_read(RECEIPT, 2048, Some(0o644))? == receipt,
            "native-receipt-changed",
        )
    }

    fn lock_valid(run: &Dir, receipt: &[u8]) -> Result<()> {
        require(
            run.native_read(LOCK, 64, Some(0o600))? == digest(receipt)?.as_bytes(),
            "native-lock",
        )
    }

    /// Validate the current snapshot without reading the next-boot preference
    /// or package. Status makes no assertion about service or radio health.
    pub fn inspect_selected(&self) -> Result<Vec<u8>> {
        self.root.native_root()?;
        let run = self.root.child("run")?;
        let dir = run.child(SELECTED)?;
        let initial = self.stamps(&run, &dir, None)?;
        let authority = self.trusted()?;
        let receipt = dir.native_read(RECEIPT, 2048, Some(0o644))?;
        let record = validate_receipt(&receipt, pins::parse(&authority)?)?;
        Self::lock_valid(&run, &receipt)?;
        self.selected(&dir, record, Area::Selected, &receipt)?;
        let observed = self.root.child("run")?;
        run.native_same(&observed)?;
        dir.native_same(&observed.child(SELECTED)?)?;
        require(
            initial == self.stamps(&observed, &dir, None)?,
            "native-snapshot-changed",
        )?;
        Self::lock_valid(&observed, &receipt)?;
        Ok(receipt)
    }

    fn providers(
        &self,
        catalog: Catalog<'_>,
        chosen: Record<'_>,
        copy: Option<&Dir>,
    ) -> Result<()> {
        let root = self.root;
        if chosen.source == Source::Package {
            inventory::scan(
                &root.provider_dir(Source::Boot.path())?,
                catalog.boot().into(),
                Area::Provider,
                None,
            )?;
        }
        inventory::scan(
            &root.provider_dir(chosen.source.path())?,
            chosen.into(),
            Area::Provider,
            copy,
        )?;
        self.media(&root.provider_dir("run/a22x")?, copy)
    }

    /// The written choice, else the BOOT runtime, as the installer would
    /// write it: a system installed beside another needs no file (W08).
    fn requested(&self) -> Result<Vec<u8>> {
        match self.root.native_read(CHOICE, 2048, None) {
            Err("missing-file") => Ok(choice(CHOICE_SCHEMA, Source::Boot)),
            other => other,
        }
    }

    fn publish(&self) -> Result<Vec<u8>> {
        let authority = self.trusted()?;
        let catalog = pins::parse(&authority)?;
        let request = self.requested()?;
        let chosen = match_record(&request, catalog, true)?;
        let run = self.root.child("run")?;
        let mut lock = run.lock(LOCK)?;
        run.absent(SELECTED)?;
        let metadata = lock.metadata().map_err(|_| "native-lock")?;
        require(metadata.len() == 0, "native-unresolved-lock")?;
        run.native_check_lock(LOCK, &lock, 0)?;
        self.preflight()?;
        let proof = self.admission.check(Phase::Review, &chosen)?;
        require(proof != [0; 32], "native-empty-proof")?;
        let receipt = Release::from(chosen).receipt(chosen.source)?;
        run.stage(SELECTED, |stage| {
            self.providers(catalog, chosen, Some(stage))?;
            for marker in MARKERS {
                stage.write(marker, b"1\n", 0o644)?;
            }
            stage.write(RECEIPT, &receipt, 0o644)?;
            let initial = self.stamps(&run, stage, Some(chosen.source))?;
            // First verify all bytes. Validate the latest service ownership
            // only after the expensive hashing has finished.
            self.providers(catalog, chosen, None)?;
            self.selected(stage, chosen, Area::Stage, &receipt)?;
            require(self.trusted()? == authority, "native-pins-changed")?;
            require(
                self.requested()? == request,
                "native-choice-changed",
            )?;
            self.preflight()?;
            require(
                self.admission.check(Phase::Publish, &chosen)? == proof,
                "native-proof-changed",
            )?;
            require(
                initial == self.stamps(&run, stage, Some(chosen.source))?,
                "native-input-changed",
            )?;
            self.preflight()?;
            run.native_same(&self.root.child("run")?)?;
            run.absent(SELECTED)?;
            run.native_check_lock(LOCK, &lock, 0)?;
            lock.write_all(digest(&receipt)?.as_bytes())
                .map_err(|_| "native-lock")?;
            run.native_check_lock(LOCK, &lock, 64)?;
            Self::lock_valid(&run, &receipt)
        })?;
        // Never undo, re-run, or switch providers after a public rename.
        require(
            self.inspect_selected()? == receipt,
            "native-published-mismatch",
        )?;
        Ok(receipt)
    }

    /// Returns exact selection.json bytes, including one LF. Errors after
    /// publication must be investigated using status, never an automatic retry.
    pub fn execute(&self, action: Action) -> Result<Vec<u8>> {
        match action {
            Action::Select => self.publish(),
            Action::Verify | Action::Status => self.inspect_selected(),
        }
    }
}

#[cfg(test)]
mod tests;
