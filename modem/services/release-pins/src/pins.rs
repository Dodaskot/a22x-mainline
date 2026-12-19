// SPDX-License-Identifier: GPL-2.0-or-later
//! Independent, build-reviewed native R1 pins. No I/O, allocation, other
//! crates, or acceptance of mutable preferences as release authority.
//!
//! Callers must read the fixed path through a trusted BOOT root. Require
//! root:root, 0644, one regular link, no symlinks, no changes during read.
//! A successful parse validates format only. Match all fields to the actual
//! receipt, both descriptors, executable bytes and service wrappers.
#![forbid(unsafe_code)]

pub type Result<T> = core::result::Result<T, &'static str>;
pub const PATH: &str = "/run/a22x/native-r.pins";
pub const MAX_BYTES: usize = 1152;
pub const MANAGER_LAUNCH: &str = "/run/a22x/libexec/a22x-mm-launch";
pub const ADAPTER_READY: &str = "/run/a22x/libexec/a22x-ofono-ready";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Boot,
    Package,
}

impl Source {
    pub fn from_name(name: &str) -> Result<Self> {
        match name {
            "boot" => Ok(Self::Boot),
            "package" => Ok(Self::Package),
            _ => Err("native-pin-source"),
        }
    }
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Boot => "boot",
            Self::Package => "package",
        }
    }
    /// Absolute origin recorded in selection.json.
    pub const fn origin(self) -> &'static str {
        match self {
            Self::Boot => "/run/a22x/native-r",
            Self::Package => "/usr/lib/a22x/native-r",
        }
    }
    /// Relative to the trusted, already opened root.
    pub fn path(self) -> &'static str {
        &self.origin()[1..]
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Record<'a> {
    pub source: Source,
    pub version: &'a str,
    pub manifest: &'a str,
    pub mm: &'a str,
    pub ofono: &'a str,
    pub mm_elf: &'a str,
    pub ofono_elf: &'a str,
    pub mm_launch: &'a str,
    pub ready: &'a str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Catalog<'a> {
    boot: Record<'a>,
    package: Option<Record<'a>>,
}

impl<'a> Catalog<'a> {
    pub const fn boot(self) -> Record<'a> {
        self.boot
    }
    pub const fn package(self) -> Option<Record<'a>> {
        self.package
    }

    /// Never change source, substitute a missing package or search for a
    /// matching digest under another origin.
    pub fn select(self, source: Source, manifest: &str) -> Result<Record<'a>> {
        let row = match source {
            Source::Boot => self.boot,
            Source::Package => self.package.ok_or("native-pin-package")?,
        };
        if row.manifest != manifest {
            return Err("native-pin-manifest");
        }
        Ok(row)
    }
}

pub fn digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && text.bytes().any(|b| b != b'0')
}

pub fn version(text: &str) -> bool {
    text.len() <= 63
        && text.as_bytes().first().is_some_and(u8::is_ascii_digit)
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".+~-".contains(&b))
}

fn record(line: &str, expected: Source) -> Result<Record<'_>> {
    let mut parts = line.split(' ');
    if parts.next() != Some("R1") || parts.next() != Some(expected.as_str()) {
        return Err("native-pin-header");
    }
    let ver = parts
        .next()
        .filter(|v| version(v))
        .ok_or("native-pin-version")?;
    let mut fields = [""; 7];
    for i in 0..fields.len() {
        let pin = parts
            .next()
            .filter(|v| digest(v))
            .ok_or("native-pin-digest")?;
        if fields[..i].contains(&pin) {
            return Err("native-pin-repeat");
        }
        fields[i] = pin;
    }
    if parts.next().is_some() {
        return Err("native-pin-extra");
    }
    let [manifest, mm, ofono, mm_elf, ofono_elf, mm_launch, ready] = fields;
    Ok(Record {
        source: expected,
        version: ver,
        manifest,
        mm,
        ofono,
        mm_elf,
        ofono_elf,
        mm_launch,
        ready,
    })
}

/// Read exactly one mandatory BOOT row and at most one optional package row.
/// Each row is "R1 S V H M O MM_ELF OFONO_ELF MM_LAUNCH READY" plus one LF.
/// Both sources share BOOT's fixed MM launcher and oFono readiness executable.
pub fn parse(input: &[u8]) -> Result<Catalog<'_>> {
    if input.len() > MAX_BYTES || !input.is_ascii() {
        return Err("native-pin-format");
    }
    let mut lines = core::str::from_utf8(input)
        .map_err(|_| "native-pin-format")?
        .strip_suffix('\n')
        .ok_or("native-pin-lf")?
        .split('\n');
    let boot = record(lines.next().ok_or("native-pin-boot")?, Source::Boot)?;
    let package = lines
        .next()
        .map(|line| record(line, Source::Package))
        .transpose()?;
    if lines.next().is_some() {
        return Err("native-pin-lines");
    }
    if let Some(p) = package {
        if p.mm_launch != boot.mm_launch || p.ready != boot.ready {
            return Err("native-pin-tools");
        }
        if (p.manifest == boot.manifest) != (p.version == boot.version) {
            return Err("native-pin-version-conflict");
        }
        if p.manifest == boot.manifest
            && p != (Record {
                source: Source::Package,
                ..boot
            })
        {
            return Err("native-pin-pair-conflict");
        }
    }
    Ok(Catalog { boot, package })
}
