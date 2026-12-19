// SPDX-License-Identifier: GPL-2.0-or-later
use super::{
    ARCHIVE, Boot, Entries, LAUNCHER, Result, classify, hex, layers, need, read_base, sha256,
};
use a22x_kernel_set_native as group;
use a22x_platform_native as platform;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;

/// The base image keeps the modules in a directory named after the kernel's
/// build number. The output names it as `uname -r` does (W07); `rename_kernel`
/// moves it right after the base has been checked under its own names.
const BASE_KERNEL: &str = "run/a22x/lib/a22x-modem/kernel-16609";
const BASE_KERNEL_SET: &str = "run/a22x/lib/a22x-modem/kernel-16609/kernel-set.json";
const BASE_RUNTIME: &str = "run/a22x/lib/a22x-modem/kernel-16609/runtime.ko";
const BASE_TRIAL: &str =
    "run/a22x/lib/a22x-modem/kernel-16609/7.2.0-a22x-camid-r1-e4bt/a22x-modem";
pub(super) const RUNTIME: &str = "run/a22x/lib/a22x-modem/7.2.0-a22x-camid-r1-e4bt/runtime.ko";
pub(super) const BLUETOOTH: [&str; 2] = [
    "run/a22x/conn/btmtk_stp.ko",
    "run/a22x/conn/kernels/7.2.0-a22x-camid-r1-e4bt/btmtk_stp.ko",
];
pub(super) const RESERVE: &str = "run/a22x/lib/a22x-modem/7.2.0-a22x-camid-r1-e4bt/runtime-good.ko";
const TIMING: &str = "run/a22x/lib/a22x-modem/kernel-16609/c19_pair.so";
pub(super) const CONN: &str = "run/a22x/conn/a22x-conn-select";
pub(super) const TRIAL: &str =
    "run/a22x/lib/a22x-modem/7.2.0-a22x-camid-r1-e4bt/7.2.0-a22x-camid-r1-e4bt/a22x-modem";

/// Move the base's module directory to its `uname -r` name, the directory
/// entry and every file under it. Nothing else may already use the new name.
pub(super) fn rename_kernel(tree: &mut Entries) -> Result<()> {
    let new = platform::KERNEL_DIR;
    need(
        !tree.keys().any(|k| k == new || k.starts_with(&format!("{new}/"))),
        "kernel-dir-taken",
    )?;
    let old: Vec<String> = tree
        .keys()
        .filter(|k| *k == BASE_KERNEL || k.starts_with(&format!("{BASE_KERNEL}/")))
        .cloned()
        .collect();
    need(!old.is_empty(), "kernel-dir-missing")?;
    for key in old {
        let entry = tree.remove(&key).ok_or("kernel-dir-entry")?;
        let moved = format!("{new}{}", &key[BASE_KERNEL.len()..]);
        need(tree.insert(moved, entry).is_none(), "kernel-dir-collision")?;
    }
    Ok(())
}
const NOTE_PREFIX: &[u8; 16] = b"\x04\0\0\0\x14\0\0\0\x03\0\0\0GNU\0";
const MANIFEST: &str = "run/a22x/MANIFEST.json";

pub(super) fn file<'t>(tree: &'t Entries, key: &str, mode: u32) -> Result<&'t [u8]> {
    let entry = tree.get(key).ok_or("missing-archive-input")?;
    need(entry.mode == mode | 0o100000, "archive-input-mode")?;
    Ok(&entry.data)
}

pub(super) fn fresh(dir: &Path) -> Result<()> {
    std::fs::DirBuilder::new().mode(0o700).create(dir)?;
    Ok(())
}

pub(super) fn private(dir: &Path, name: &str, data: &[u8]) -> Result<()> {
    need(
        !name.is_empty() && !name.starts_with('.') && !name.contains('/'),
        "output-name",
    )?;
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(dir.join(name))?;
    f.write_all(data)?;
    f.sync_all()?;
    Ok(())
}

pub(super) fn digest(data: &[u8]) -> String {
    hex(&sha256(data.to_vec()))
}

fn bytes<const N: usize>(data: &[u8], offset: usize) -> Result<[u8; N]> {
    Ok(data
        .get(offset..)
        .and_then(|b| b.get(..N))
        .ok_or("truncated-elf")?
        .try_into()?)
}
fn long(data: &[u8], offset: usize) -> Result<usize> {
    Ok(usize::try_from(u64::from_le_bytes(bytes(data, offset)?))?)
}
fn short(data: &[u8], offset: usize) -> Result<usize> {
    Ok(u16::from_le_bytes(bytes(data, offset)?) as usize)
}
fn section<'a>(input: &'a [u8], entry: &[u8]) -> Result<&'a [u8]> {
    let start = long(entry, 24)?;
    let len = long(entry, 32)?;
    input
        .get(start..)
        .and_then(|d| d.get(..len))
        .ok_or("elf-section".into())
}

/// Copy only the authenticated module's own GNU note. Other GNU notes in
/// modem resources and debug data are deliberately ignored.
pub(super) fn note(data: &[u8]) -> Result<Vec<u8>> {
    need(
        data.starts_with(b"\x7fELF\x02\x01\x01")
            && short(data, 16)? == 1
            && short(data, 18)? == 183
            && short(data, 58)? == 64,
        "module-elf",
    )?;
    let count = short(data, 60)?;
    let strings = short(data, 62)?;
    need(
        count > 1 && strings > 0 && strings < count,
        "module-sections",
    )?;
    let start = long(data, 40)?;
    let table = data
        .get(start..)
        .and_then(|d| d.get(..count * 64))
        .ok_or("elf-table")?;
    let names = section(data, &table[strings * 64..][..64])?;
    let mut found = None;
    for entry in table.as_chunks::<64>().0 {
        let at = u32::from_le_bytes(bytes(entry, 0)?) as usize;
        let name = names
            .get(at..)
            .and_then(|n| n.split(|b| *b == 0).next())
            .ok_or("section-name")?;
        if name != b".note.gnu.build-id" {
            continue;
        }
        need(
            found.is_none() && u32::from_le_bytes(bytes(entry, 4)?) == 7,
            "module-note-count",
        )?;
        let n = section(data, entry)?;
        need(
            n.len() == 36 && n.starts_with(NOTE_PREFIX) && n[16..].iter().any(|&b| b != 0),
            "module-note",
        )?;
        found = Some(n.to_vec());
    }
    found.ok_or("no-module-note".into())
}

/// Every member of the kernel set is present as a regular file.
pub(super) fn group_present(tree: &Entries) -> Result<()> {
    for path in group::paths() {
        let entry = tree.get(&path).ok_or("group-member-missing")?;
        need(entry.mode & 0o170000 == 0o100000, "group-type")?;
    }
    Ok(())
}

/// A kernel module with its own build ID, larger than an image.
pub(super) fn module(path: &Path, pin: &str) -> Result<Vec<u8>> {
    let mut data = std::fs::read(path)?;
    need(
        data.len() <= 128 << 20 && digest(&data) == pin,
        "module-pin",
    )?;
    note(&data)?;
    data.shrink_to_fit();
    Ok(data)
}

pub(super) fn manifest(tree: &Entries) -> Result<Vec<u8>> {
    let mut out = String::from("{");
    let mut first = true;
    for (name, entry) in tree {
        if entry.mode & 0o170000 != 0o100000 || name == MANIFEST {
            continue;
        }
        need(
            name.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"./_+-".contains(&b)),
            "invalid-manifest-key",
        )?;
        if !first {
            out.push(',')
        }
        first = false;
        use std::fmt::Write as _;
        write!(&mut out, "\"{name}\":\"{}\"", digest(&entry.data))?;
    }
    out.push_str("}\n");
    Ok(out.into_bytes())
}

pub(super) fn source(outer: &Entries, tree: &Entries) -> Result<()> {
    for helper in a22x_selector::native_r::HELPERS.lines() {
        need(
            file(tree, &format!("run/a22x/{helper}"), 0o755)?.starts_with(b"\x7fELF"),
            "legacy-helper",
        )?;
    }
    need(
        !tree.contains_key(&a22x_release_pins::PATH[1..]),
        "already-native",
    )?;
    need(
        file(tree, LAUNCHER, 0o600)? == file(tree, BASE_TRIAL, 0o600)?,
        "trial-alias",
    )?;
    let old = file(tree, MANIFEST, 0o600)?;
    let encoded = manifest(tree)?;
    need(old == encoded, "source-inventory")?;
    let init = file(outer, "init", 0o755)?;
    let pin = digest(file(outer, ARCHIVE, 0o600)?);
    let text = std::str::from_utf8(init)?;
    need(
        text.matches(&pin).count() == 1
            && text.matches("test -s run/a22x/platform.json").count() == 1,
        "init-binding",
    )?;
    need(
        file(tree, BASE_KERNEL_SET, 0o600)?.len() == 800,
        "manifest-shape",
    )?;
    note(file(tree, BASE_RUNTIME, 0o600)?)?;
    Ok(())
}

pub(super) fn check(base: &Path, pin: &str, dest: &Path) -> Result<()> {
    let raw = read_base(base, pin)?;
    let (outer, tree) = layers(&Boot::parse(&raw)?)?;
    source(&outer, &tree)?;
    let powerd = file(&tree, "run/systemd/system/t2-powerd.service", 0o644)?;
    let so = file(&tree, TIMING, 0o600)?;
    need(
        so.starts_with(b"\x7fELF") && so.len() <= 1 << 20,
        "timing-object",
    )?;
    fresh(dest)?;
    private(dest, "timing.bin", so)?;
    private(dest, "powerd.unit", powerd)?;
    let count = tree
        .iter()
        .filter(|(name, e)| classify(name, &e.data) == "python")
        .count();
    println!(
        "source_verified=yes kernel_index=verified module_note=verified files={} python={count} powerd_sha256={}",
        tree.len(),
        digest(powerd)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_note_bytes_outside_authoritative_section() {
        let mut data = vec![0; 64];
        data[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        data[16] = 1;
        data[18] = 183;
        data[58] = 64;
        data[60] = 3;
        data[62] = 1;
        data.extend_from_slice(NOTE_PREFIX);
        data.extend_from_slice(&[42; 20]);
        assert!(note(&data).is_err());
        data[40..48].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(note(&data).is_err());
        assert!(note(&[]).is_err());
    }
    #[test]
    fn precise_section_and_length() {
        let mut elf = vec![0; 64 * 4];
        elf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        elf[16] = 1;
        elf[18] = 183;
        elf[40] = 64;
        elf[58] = 64;
        elf[60] = 3;
        elf[62] = 1;
        let names = b"\0.note.gnu.build-id\0";
        elf[128 + 24..128 + 32].copy_from_slice(&256u64.to_le_bytes());
        elf[128 + 32] = names.len() as u8;
        elf.extend_from_slice(names);
        elf[192] = 1;
        elf[196] = 7;
        elf[224] = 36;
        let offset = elf.len() as u64;
        elf[216..224].copy_from_slice(&offset.to_le_bytes());
        elf.extend_from_slice(NOTE_PREFIX);
        elf.extend_from_slice(&[1; 20]);
        assert_eq!(note(&elf).unwrap(), elf[offset as usize..]);
        elf[224] = 35;
        assert!(note(&elf).is_err());
        elf[224] = 36;
        elf[196] = 1;
        assert!(note(&elf).is_err());
    }
}
