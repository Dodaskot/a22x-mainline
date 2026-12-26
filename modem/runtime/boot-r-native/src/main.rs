// SPDX-License-Identifier: GPL-2.0-or-later
//! Local offline single-BOOT builder. Only a pinned regular file can be a
//! base. The inspection path deliberately exposes no file contents.
#![forbid(unsafe_code)]
mod base;
mod init;
mod inputs;
mod kit;
use a22x_admission_native::sha256;
use a22x_bootformat_native::{
    Boot, Entries, LIMIT, MAX_RAMDISK_RAW, gzip_decompress, unpack_newc, xz_decompress,
};
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

const ARCHIVE: &str = "a22x-runtime.cpio.xz";
const LAUNCHER: &str = "run/a22x/lib/a22x-modem/a22x-modem";
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn need(ok: bool, message: &'static str) -> Result<()> {
    if ok { Ok(()) } else { Err(message.into()) }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(out, "{b:02x}").unwrap();
    }
    out
}

fn read_base(path: &Path, pin: &str) -> Result<Vec<u8>> {
    need(
        pin.len() == 64 && pin.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')),
        "invalid-pin",
    )?;
    let input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    let info = input.metadata()?;
    need(
        info.is_file() && info.mode() & 0o077 == 0 && info.len() <= LIMIT as u64,
        "unsafe-base",
    )?;
    let mut data = Vec::new();
    input.take((LIMIT + 1) as u64).read_to_end(&mut data)?;
    need(
        data.len() as u64 == info.len() && hex(&sha256(data.clone())) == pin,
        "mismatched-base",
    )?;
    Ok(data)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Encoding {
    Gzip,
    Recovery,
}

impl Encoding {
    fn detect(bytes: &[u8]) -> Result<Self> {
        match bytes {
            [0x1f, 0x8b, 8, ..] => Ok(Self::Gzip),
            // Only admit the XZ stream flags used by the Recovery builder.
            [0xfd, b'7', b'z', b'X', b'Z', 0, 0, 1, ..] => Ok(Self::Recovery),
            _ => Err("ramdisk-format".into()),
        }
    }

    fn decode(self, bytes: &[u8]) -> Result<Vec<u8>> {
        need(Self::detect(bytes)? == self, "ramdisk-encoding")?;
        Ok(match self {
            Self::Gzip => gzip_decompress(bytes, MAX_RAMDISK_RAW)?,
            Self::Recovery => xz_decompress(bytes, MAX_RAMDISK_RAW)?,
        })
    }
}

fn layers(boot: &Boot<'_>) -> Result<(Entries, Entries)> {
    encoded_layers(boot, Encoding::Gzip)
}

fn encoded_layers(boot: &Boot<'_>, encoding: Encoding) -> Result<(Entries, Entries)> {
    let outer = unpack_newc(&encoding.decode(boot.ramdisk)?)?;
    let inner = outer.get(ARCHIVE).ok_or("missing-runtime")?;
    need(
        inner.mode == 0o100600 && inner.data.len() <= LIMIT,
        "runtime-mode",
    )?;
    let files = unpack_newc(&xz_decompress(&inner.data, 256 << 20)?)?;
    Ok((outer, files))
}

fn classify(name: &str, data: &[u8]) -> &'static str {
    if data.starts_with(b"\x7fELF") {
        return "elf";
    }
    let interpreter = data.split(|c| *c == b'\n').next().unwrap_or_default();
    if name.ends_with(".py") || (interpreter.starts_with(b"#!") && contains(interpreter, b"python"))
    {
        "python"
    } else if contains(data, b"python3") || contains(data, b"gi.repository") {
        "reference"
    } else if data.starts_with(b"#!") {
        "script"
    } else {
        "file"
    }
}

fn contains(bytes: &[u8], part: &[u8]) -> bool {
    bytes.windows(part.len()).any(|s| s == part)
}

fn inventory(entries: &Entries, out: &mut impl Write) -> Result<()> {
    for (name, entry) in entries {
        if entry.is_dir() {
            continue;
        }
        need(
            name.bytes().all(|b| b.is_ascii_graphic()),
            "unsafe-filename",
        )?;
        let kind = classify(name, &entry.data);
        writeln!(
            out,
            "{}\t{:o}\t{}\t{}",
            kind,
            entry.mode,
            entry.data.len(),
            name
        )?;
    }
    Ok(())
}

fn inspect(base: &Path, digest: &str, private: &Path) -> Result<()> {
    let raw = read_base(base, digest)?;
    let boot = Boot::parse(&raw)?;
    let (outer, tree) = encoded_layers(&boot, Encoding::detect(boot.ramdisk)?)?;
    let launcher = tree.get(LAUNCHER).ok_or("no-launcher")?;
    need(
        launcher.data.len() <= 65536 && launcher.mode == 0o100600,
        "private-launcher-mode-or-size",
    )?;
    let mut index = Vec::new();
    inventory(&tree, &mut index)?;
    let init = outer.get("init").ok_or("missing-init")?;
    need(init.data.len() <= 524288, "unexpected-init")?;
    let repeated = tree.values().filter(|v| *v == launcher).count();
    let conn = tree
        .get("run/a22x/conn/a22x-conn-select.py")
        .ok_or("no-conn")?;
    need(
        conn.data.len() < 32768 && conn.mode == 0o100644,
        "conn-metadata",
    )?;
    let mut units = Vec::new();
    for (name, entry) in &tree {
        if name.starts_with("run/systemd/system/a22x-") && entry.mode == 0o100644 {
            need(entry.data.len() <= 32768, "oversize-unit")?;
            writeln!(units, "### {name}")?;
            units.extend_from_slice(&entry.data);
            writeln!(units)?;
        }
    }
    // Only fixed outputs in a fresh private directory. No paths in
    // either archive are ever passed to the filesystem.
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(private)?;
    for (name, data) in [
        ("layout.tsv", &index),
        ("conn.source", &conn.data),
        ("units.source", &units),
        ("launcher.source", &launcher.data),
        ("init.source", &init.data),
    ] {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(private.join(name))?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    println!(
        "boot_bytes={} outer={} inner={} launcher_aliases={} launcher_sha256={}",
        raw.len(),
        outer.len(),
        tree.len(),
        repeated,
        hex(&sha256(launcher.data.clone()))
    );
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [cmd,image,pin,dir,list,dest,module @ ..]
            if (cmd=="pack" || cmd=="pack-recovery-xz" || cmd=="plan") && matches!(module.len(), 0 | 2 | 4 | 8) =>
        {
            let encoding = if cmd=="pack-recovery-xz" {
                Some(Encoding::Recovery)
            } else if cmd=="pack" {
                Some(Encoding::Gzip)
            } else {
                None
            };
            kit::build(Path::new(image),pin.to_str().ok_or("pin")?,Path::new(dir),
                       list.to_str().ok_or("input-pin")?,Path::new(dest),encoding,
                       &module
                           .as_chunks::<2>()
                           .0
                           .iter()
                           .map(|[path, pin]| Ok((Path::new(path), pin.to_str().ok_or("module-pin")?)))
                           .collect::<Result<Vec<_>>>()?)
        }
        [cmd, image, pin, mm, mm_pin] if cmd == "unit-check" => {
            let raw = read_base(Path::new(image), pin.to_str().ok_or("pin")?)?;
            let (outer, mut tree) = layers(&Boot::parse(&raw)?)?;
            base::source(&outer, &tree)?;
            let unit = read_base(Path::new(mm), mm_pin.to_str().ok_or("unit-pin")?)?;
            a22x_boot_units_native::replace(&mut tree, &unit)?;
            a22x_boot_units_native::validate(&tree)?;
            println!("qualified=units-r1 source=checked target=checked installed=no");
            Ok(())
        }
        [cmd, image, pin, dir] if cmd == "source-check" => {
            base::check(Path::new(image), pin.to_str().ok_or("pin")?, Path::new(dir))
        }
        [cmd, image, pin, dir] if cmd == "inspect" => {
            inspect(Path::new(image), pin.to_str().ok_or("pin")?, Path::new(dir))
        }
        _ => Err("expected inspect|source-check IMAGE PIN OUT, unit-check IMAGE PIN MM PIN, or plan|pack|pack-recovery-xz IMAGE PIN INPUTS INDEX_PIN OUT [MODULE PIN [BLUETOOTH PIN [WIFI PIN CONSYS PIN]]]".into()),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn recovery_encoding_is_explicit_and_never_uses_a_fallback() {
        use super::Encoding;
        let payload = b"bounded recovery ramdisk";
        let gzip = a22x_bootformat_native::gzip_compress(payload, 4096).unwrap();
        let xz = a22x_bootformat_native::xz_recovery(payload, 4096).unwrap();
        for (enc, ok, wrong) in [
            (Encoding::Gzip, &gzip, &xz),
            (Encoding::Recovery, &xz, &gzip),
        ] {
            assert_eq!(enc.decode(ok).unwrap(), payload);
            assert!(enc.decode(wrong).is_err());
            assert!(enc.decode(&ok[..ok.len() - 3]).is_err());
        }
        let mut other_checksum = xz;
        other_checksum[7] = 4;
        assert!(Encoding::detect(&other_checksum).is_err());
        assert!(Encoding::detect(&[]).is_err());
    }
    use super::*;
    #[test]
    fn scripts_without_suffix_and_embedded_references_are_visible() {
        assert_eq!(classify("launcher", b"#!/usr/bin/python3 -I\n"), "python");
        assert_eq!(
            classify("script", b"#!/bin/sh\nexec python3 -I"),
            "reference"
        );
        assert_eq!(
            classify("a.service", b"ExecStart=/usr/bin/python3"),
            "reference"
        );
        assert_eq!(classify("init", b"#!/bin/sh\n"), "script");
        assert_eq!(classify("helper.py", b"import os\n"), "python");
    }
}
