// SPDX-License-Identifier: GPL-2.0-or-later
//! Verify the exact canonical portable manifest. File names never come from
//! the JSON document. The independently pinned component uses its own schema.
use crate::{Dir, Result, digest, is_digest, is_hex, require};
use std::fmt::Write;

const INVENTORY: &str = include_str!("inventory.txt");
const REQUIRES: &str = include_str!("requires.json");
const INVENTORY_V2: &str = include_str!("inventory-v2.txt");
const REQUIRES_V2: &str = include_str!("requires-v2.json");
const ELF_V2: &str = include_str!("elf-v2.txt");
const BRIDGE: &str = "libexec/a22x-hfp/a22x-hfp-bridge";
const MANAGER: &str = "lib/a22x-d17-auto-v1/a22x-modemd.py";
const ENTRY: &str = "lib/a22x-modem/a22x-modemd.py";
const NATIVE: &str = "libexec/a22x-ofono/a22x-ofono-owner";
const EXTRA: &str = "libexec/a22x-ofono/component.json";
const MM_ELF: &str = "libexec/a22x-mm/a22x-modemd";
const MM_DESCRIPTOR: &str = "libexec/a22x-mm/component.json";
const REVOKED_MM: &str = "7241556856cfbcd0fd58fa265a318c9e53022a84c67ce6344d290acf0c175cd5";
const REVOKED_DATA_SOURCE: &str = "adf1e96a36cbd00e5ca31d8ed5cb1a139ef7ecec";
const REVOKED_DTMF_SOURCE: &str = "5971aa1a74b166c0f7caa3ee2eef68db988d91d7";
const REVOKED_DTMF_ELF: &str = "66065a9592e8a503ee577dc8012c6896af46c3a4a99fe9bfca62d704003b802f";
const REVOKED_DATA_BINARIES: &[&str] = &[
    "945704f017a609c278e63e6eaf1deeecac8a92ee32a830dd66f64520e6fb53f3",
    "8180d2827f9d57b49e976a7ccb2b54957a616cd809129be34e9ac18197d38272",
    "4cfccebc61c99cf74a15357204241b480e0871bd6bfa2516b4214970349778b5",
];
const MAX_FILE: usize = 4 << 20;
const MAX_SET: usize = 16 << 20;
pub(crate) const MANIFEST: &str = "runtime.json";
pub(crate) const MEDIA: [&str; 2] = [
    "lib/a22x-volte/media-stock.json",
    "lib/a22x-volte2/media-stock.json",
];

pub(crate) struct Blob {
    pub name: &'static str,
    pub data: Vec<u8>,
    pub mode: u32,
}

pub(crate) struct Image<T = Blob> {
    pub v2: bool,
    pub version: String,
    pub pin: String,
    pub files: Vec<T>,
}

fn field<'a>(raw: &'a str, tag: &str) -> Result<&'a str> {
    let (_, after) = raw.rsplit_once(tag).ok_or("invalid-json")?;
    after
        .split_once('"')
        .map(|(value, _)| value)
        .ok_or("invalid-json")
}

fn version(raw: &str) -> Result<&str> {
    let text = field(raw, r#""version":""#)?;
    let mut bytes = text.bytes();
    require(
        text.len() <= 63
            && bytes.next().is_some_and(|c| c.is_ascii_alphanumeric())
            && bytes.all(|c| c.is_ascii_alphanumeric() || b".+~-".contains(&c)),
        "invalid-version",
    )?;
    Ok(text)
}

fn elf(data: &[u8]) -> bool {
    data.len() >= 64
        && &data[..7] == b"\x7fELF\x02\x01\x01"
        // EXEC or DYN: a statically linked musl program is EXEC (W10).
        && matches!(data[16..18], [2, 0] | [3, 0])
        && data[18..24] == [183, 0, 1, 0, 0, 0]
        && data[24..32] != [0; 8]
}

fn record(data: &[u8]) -> Result<String> {
    Ok(file_record(&digest(data)?, data.len()))
}

fn file_record(pin: &str, size: usize) -> String {
    format!(r#"{{"sha256":"{pin}","size":{size}}}"#)
}

pub(crate) fn image(dir: &Dir, expected: &str, selected: bool) -> Result<Image> {
    scan(dir, expected, selected, std::convert::identity)
}

/// Retain only the names once each file has been checked and hashed.
/// The returned inventory cannot be used to publish unverified bytes.
pub(crate) fn audit(dir: &Dir, expected: &str, selected: bool) -> Result<Image<&'static str>> {
    scan(dir, expected, selected, |blob| blob.name)
}

fn scan<T>(
    dir: &Dir,
    expected: &str,
    selected: bool,
    retain: impl Fn(Blob) -> T,
) -> Result<Image<T>> {
    require(is_digest(expected), "unqualified-digest")?;
    let raw = dir.read(MANIFEST, 32768, selected.then_some(0o644))?;
    require(digest(&raw)? == expected, "manifest-digest")?;
    let text = std::str::from_utf8(&raw).map_err(|_| "invalid-json")?;
    let schema = field(text, r#""schema":""#)?;
    let (inventory, requires, v2) = match schema {
        "a22x-userspace-v1" => (INVENTORY, REQUIRES.trim_end(), false),
        "a22x-userspace-v2" => (INVENTORY_V2, REQUIRES_V2.trim_end(), true),
        _ => return Err("wrong-schema"),
    };
    let spec = text
        .rsplit_once(r#","requires":"#)
        .and_then(|(_, tail)| tail.split_once(r#","schema":"#).map(|(value, _)| value));
    require(spec == Some(requires), "incompatible-runtime")?;
    let version = version(text)?.to_owned();
    let mut files = Vec::with_capacity(36);
    let mut remaining = MAX_SET;
    let mut canonical = String::from(r#"{"files":{"#);
    for (i, path) in inventory.lines().enumerate() {
        let target = if path == MANAGER { ENTRY } else { path };
        let mode = if path.ends_with(".py") { 0o644 } else { 0o755 };
        let source = if selected { target } else { path };
        let data = dir.read(source, remaining.min(MAX_FILE), selected.then_some(mode))?;
        remaining -= data.len();
        if path == BRIDGE {
            require(elf(&data), "wrong-bridge-elf")?;
        } else if v2 && ELF_V2.lines().any(|key| key == path) {
            require(elf(&data), "wrong-userspace-elf")?;
        }
        if i > 0 {
            canonical.push(',');
        }
        write!(canonical, r#""{path}":{}"#, record(&data)?).map_err(|_| "manifest-write")?;
        files.push(retain(Blob {
            name: target,
            data,
            mode,
        }));
    }
    write!(
        canonical,
        r#"}},"requires":{requires},"schema":"{schema}","version":"{version}"}}"#
    )
    .map_err(|_| "manifest-write")?;
    canonical.push('\n');
    require(raw == canonical.as_bytes(), "payload-mismatch")?;
    files.push(retain(Blob {
        name: MANIFEST,
        data: raw,
        mode: 0o644,
    }));
    Ok(Image {
        v2,
        version,
        pin: expected.to_owned(),
        files,
    })
}

pub(crate) fn adapter(dir: &Dir, expected: &str) -> Result<[Blob; 2]> {
    require(is_digest(expected), "unqualified-ofono-digest")?;
    let raw = dir.read(EXTRA, 4096, Some(0o644))?;
    require(digest(&raw)? == expected, "ofono-component-digest")?;
    let text = std::str::from_utf8(&raw).map_err(|_| "invalid-json")?;
    let source = field(text, r#""source_commit":""#)?;
    let lock = field(text, r#""cargo_lock_sha256":""#)?;
    let version = version(text)?;
    require(
        is_hex(source, 40) && is_digest(lock),
        "ofono-component-provenance",
    )?;
    let binary = dir.read(NATIVE, MAX_FILE, Some(0o755))?;
    require(elf(&binary), "wrong-ofono-elf")?;
    let data = record(&binary)?;
    let canonical = format!(
        concat!(
            r#"{{"architecture":"arm64","automatic_activation":false,"cargo_lock_sha256":"{}","#,
            r#""component":"a22x-ofono-native","entry":"a22x-ofono-owner","files":{{"a22x-ofono-owner":{}}},"#,
            r#""requires":{{"authority":"org.a22x.ModemAuthority1","authority_version":1,"explicit_selection":true,"#,
            r#""manager":"org.freedesktop.ModemManager1","only_provider":"org.ofono"}},"#,
            r#""schema":"a22x-ofono-component-v1","selectable_by_userspace_v1":false,"#,
            r#""source_commit":"{}","version":"{}"}}"#,
            "\n"
        ),
        lock, data, source, version
    );
    require(raw == canonical.as_bytes(), "ofono-component-mismatch")?;
    Ok([
        Blob {
            name: EXTRA,
            data: raw,
            mode: 0o644,
        },
        Blob {
            name: NATIVE,
            data: binary,
            mode: 0o755,
        },
    ])
}

pub(crate) fn manager(dir: &Dir, expected: &str, inbox: bool, data: bool) -> Result<[Blob; 2]> {
    require(is_digest(expected), "unqualified-mm-digest")?;
    let raw = dir.read(MM_DESCRIPTOR, 4096, Some(0o644))?;
    require(digest(&raw)? == expected, "mm-component-digest")?;
    let text = std::str::from_utf8(&raw).map_err(|_| "invalid-json")?;
    let version = version(text)?;
    let (expects_inbox, expects_data) = match version {
        "0.1.0" | "0.1.1" => (false, false),
        "0.1.2" => (true, false),
        "0.1.3" | "0.1.4" | "0.1.5" | "0.1.8" => (true, true),
        "0.1.9" if crate::pair::manager(expected) => (true, true),
        _ => return Err("mm-inbox-version"),
    };
    require(inbox == expects_inbox, "mm-inbox-version")?;
    require(data == expects_data, "mm-data-version")?;
    let source = field(text, r#""source_commit":""#)?;
    let lock = field(text, r#""cargo_lock_sha256":""#)?;
    require(
        is_hex(source, 40) && is_digest(lock),
        "mm-component-provenance",
    )?;
    let binary = dir.read(MM_ELF, MAX_FILE, Some(0o755))?;
    require(elf(&binary), "wrong-mm-elf")?;
    let binary_pin = digest(&binary)?;
    require(
        binary_pin != REVOKED_MM
            && binary_pin != REVOKED_DTMF_ELF
            && !REVOKED_DATA_BINARIES.contains(&binary_pin.as_str())
            && source != REVOKED_DATA_SOURCE
            && source != REVOKED_DTMF_SOURCE,
        "revoked-mm-binary",
    )?;
    dir.child("libexec")?
        .child("a22x-mm")?
        .exact(&["component.json", "a22x-modemd"])?;
    let canonical = format!(
        concat!(
            r#"{{"architecture":"arm64","automatic_activation":false,"cargo_lock_sha256":"{}","#,
            r#""component":"a22x-modemd-native","entry":"a22x-modemd","files":{{"a22x-modemd":{}}},"#,
            r#""requires":{{"explicit_selection":true,"only_provider":"org.freedesktop.ModemManager1","#,
            r#""run_ns":"u64-decimal","selection":"a22x-selection-v2","userspace":"a22x-userspace-v2"}},"#,
            r#""schema":"a22x-mm-component-v1","source_commit":"{}","version":"{}"}}"#,
            "\n"
        ),
        lock,
        file_record(&binary_pin, binary.len()),
        source,
        version
    );
    require(raw == canonical.as_bytes(), "mm-component-mismatch")?;
    Ok([
        Blob {
            name: MM_DESCRIPTOR,
            data: raw,
            mode: 0o644,
        },
        Blob {
            name: MM_ELF,
            data: binary,
            mode: 0o755,
        },
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_names() {
        let names: Vec<_> = INVENTORY.lines().collect();
        assert_eq!(names.len(), 35);
        assert!(names.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(names.contains(&MANAGER) && names.contains(&BRIDGE));
        assert!(!names.contains(&ENTRY) && !names.contains(&NATIVE));
    }
    #[test]
    fn exact_v2_names() {
        let names: Vec<_> = INVENTORY_V2.lines().collect();
        assert_eq!(names.len(), 34);
        assert!(names.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(ELF_V2.lines().count(), 7);
        assert!(
            ELF_V2
                .lines()
                .all(|path| names.contains(&path) && !path.ends_with(".py"))
        );
        assert!(names.contains(&MANAGER) && names.contains(&BRIDGE));
        assert!(!names.contains(&ENTRY) && !names.contains(&NATIVE));
    }
    #[test]
    fn versions() {
        for x in ["", " ", ".2", "a/b", "0:1", "β", &"1".repeat(64)] {
            assert!(version(&format!(r#""version":"{x}""#)).is_err());
        }
        for x in ["0.2.1+rust.4", "v2~rc-1", &"a".repeat(63)] {
            assert_eq!(version(&format!(r#""version":"{x}""#)), Ok(x));
        }
    }
}
