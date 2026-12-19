// SPDX-License-Identifier: GPL-2.0-or-later
//! Passive validation of the approved ARM64 helper and owner ELF profiles.
//! No loading, disassembly, execution, or resolution against the host rootfs.
use crate::{Result, require};
use std::collections::BTreeSet;

const BAD: &str = "native-elf";
const LOADER: &[u8] = b"/lib/ld-linux-aarch64.so.1\0";
const CORE: &[&str] = &["libc.so.6", "libgcc_s.so.1"];
const WRAPPER: &[&str] = &[
    "libc.so.6",
    "libdbus-1.so.3",
    "libgcc_s.so.1",
    "libcrypto.so.3",
    "libm.so.6",
];
const BUS: &[&str] = &["libc.so.6", "libdbus-1.so.3", "libgcc_s.so.1"];
const VOICE: &[&str] = &["libc.so.6", "libdbus-1.so.3", "libgcc_s.so.1", "libm.so.6"];
const HFP: &[&str] = &[
    "ld-linux-aarch64.so.1",
    "libasound.so.2",
    "libc.so.6",
    "libm.so.6",
    "libpipewire-0.3.so.0",
    "libsamplerate.so.0",
];

pub(super) fn required(path: &str) -> Result<&'static [&'static str]> {
    match path {
        a22x_release_pins::MANAGER_LAUNCH => Ok(WRAPPER),
        a22x_release_pins::ADAPTER_READY => Ok(BUS),
        "bin/a22x-sim" | "libexec/a22x-hfp/hfp-select" => Ok(CORE),
        "lib/a22x-modem/a22x-voice" => Ok(VOICE),
        "libexec/a22x-hfp/a22x-hfp-bridge" => Ok(HFP),
        "lib/a22x-modem/a22x-callaudio"
        | "lib/a22x-modem/a22x-notify"
        | "lib/a22x-modem/a22x-sim2-kick"
        | "libexec/a22x-mm/a22x-modemd"
        | "libexec/a22x-ofono/a22x-ofono-owner" => Ok(BUS),
        _ => Err("native-executable-path"),
    }
}

fn section(raw: &[u8], at: u64, size: u64) -> Result<&[u8]> {
    let a: usize = at.try_into().map_err(|_| BAD)?;
    let len: usize = size.try_into().map_err(|_| BAD)?;
    raw.get(a..a.checked_add(len).ok_or(BAD)?).ok_or(BAD)
}

fn word(raw: &[u8], at: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(
        raw.get(at..at + 8)
            .ok_or(BAD)?
            .try_into()
            .map_err(|_| BAD)?,
    ))
}

struct Segment<'a> {
    addr: u64,
    data: &'a [u8],
    executable: bool,
}

impl<'a> Segment<'a> {
    fn map(&self, address: u64, size: u64) -> Option<&'a [u8]> {
        section(self.data, address.checked_sub(self.addr)?, size).ok()
    }
}

pub(super) fn check(name: &str, data: &[u8]) -> Result<()> {
    let expected = required(name)?;
    require(
        data.len() >= 64
            && &data[..7] == b"\x7fELF\x02\x01\x01"
            && matches!(data[16..18], [2, 0] | [3, 0])
            && data[18..24] == [183, 0, 1, 0, 0, 0]
            && data[52..56] == [64, 0, 56, 0],
        BAD,
    )?;
    let entry = word(data, 24)?;
    let count = u16::from_le_bytes([data[56], data[57]]);
    require((3..=64).contains(&count) && entry != 0, BAD)?;
    let ph = section(data, word(data, 32)?, u64::from(count) * 56)?;
    let mut interpreter = None;
    let mut dynamic = None;
    let mut loads = Vec::new();
    for row in ph.as_chunks::<56>().0 {
        let kind = word(row, 0)? as u32;
        let flags = word(row, 0)? >> 32;
        let base = word(row, 16)?;
        let size = word(row, 32)?;
        let bytes = section(data, word(row, 8)?, size)?;
        match kind {
            1 => {
                require(
                    flags & 4 != 0 && flags & 3 != 3 && size <= word(row, 40)?,
                    BAD,
                )?;
                loads.push(Segment {
                    addr: base,
                    data: bytes,
                    executable: flags & 1 != 0,
                });
            }
            2 => require(dynamic.replace((base, bytes)).is_none(), BAD)?,
            3 => require(interpreter.replace(bytes).is_none(), BAD)?,
            _ => (),
        }
    }
    require(
        loads
            .iter()
            .any(|s| s.executable && s.map(entry, 4).is_some()),
        "native-entry",
    )?;
    if interpreter.is_none() {
        // W10: a statically linked program (musl): no loader and no library
        // at all. The C HFP bridge stays a PipeWire client with its loader.
        require(expected != HFP, "native-interpreter")?;
        if let Some((_, tags)) = dynamic {
            require(tags.len().is_multiple_of(16) && tags.len() <= 16384, BAD)?;
            for tag in tags.as_chunks::<16>().0 {
                match word(tag, 0)? {
                    0 => break,
                    1 => return Err("native-dependency"),
                    15 | 29 | 0x6fff_fefb | 0x6fff_fefc | 0x7fff_fffd | 0x7fff_ffff => {
                        return Err("native-loader-path");
                    }
                    _ => (),
                }
            }
        }
        return no_interpreter_reference(data);
    }
    require(interpreter == Some(LOADER), "native-interpreter")?;
    require(data[16] == 3, BAD)?;
    let (base, tags) = dynamic.ok_or(BAD)?;
    require(
        tags.len().is_multiple_of(16)
            && tags.len() <= 16384
            && loads.iter().any(|s| {
                s.map(base, tags.len() as u64)
                    .is_some_and(|p| std::ptr::eq(p, tags))
            }),
        BAD,
    )?;
    let mut address = None;
    let mut size = None;
    let mut offsets = Vec::new();
    let mut end = false;
    for tag in tags.as_chunks::<16>().0 {
        let value = word(tag, 8)?;
        match word(tag, 0)? {
            0 => {
                end = true;
                break;
            }
            1 => offsets.push(value),
            5 => require(address.replace(value).is_none(), BAD)?,
            10 => require(size.replace(value).is_none(), BAD)?,
            // No loader search paths, alternate libraries or audit modules.
            15 | 29 | 0x6fff_fefb | 0x6fff_fefc | 0x7fff_fffd | 0x7fff_ffff => {
                return Err("native-loader-path");
            }
            _ => (),
        }
    }
    let wrapper = name == a22x_release_pins::MANAGER_LAUNCH;
    require(
        end && (wrapper || offsets.len() == expected.len()),
        "native-dependency-count",
    )?;
    let (a, n) = (address.ok_or(BAD)?, size.ok_or(BAD)?);
    let mut tables = loads.iter().filter_map(|s| s.map(a, n));
    let strings = tables.next().ok_or(BAD)?;
    require(tables.next().is_none() && strings.first() == Some(&0), BAD)?;
    let mut seen = BTreeSet::new();
    for index in offsets {
        let start = usize::try_from(index).map_err(|_| BAD)?;
        let tail = strings.get(start..).ok_or(BAD)?;
        let end = tail.iter().position(|&b| b == 0).ok_or(BAD)?;
        let lib = std::str::from_utf8(&tail[..end]).map_err(|_| BAD)?;
        require(
            expected.contains(&lib) && seen.insert(lib),
            "native-dependency",
        )?;
    }
    require(
        CORE.iter().all(|lib| seen.contains(lib)) || expected == HFP,
        "native-core-libraries",
    )?;
    no_interpreter_reference(data)
}

// A pin protects every byte. Also block direct interpreter references,
// including the case where the interpreter is not a DT_NEEDED library.
fn no_interpreter_reference(data: &[u8]) -> Result<()> {
    for pattern in [
        b"/bin/python".as_slice(),
        b"libpython",
        b"gi.repository",
        b"python3",
    ] {
        require(
            !data.windows(pattern.len()).any(|b| b == pattern),
            "native-interpreter-reference",
        )?;
    }
    Ok(())
}
