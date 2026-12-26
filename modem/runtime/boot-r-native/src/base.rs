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
pub(super) const WIFI: [&str; 2] = [
    "run/a22x/conn/wlan_6833_axi.ko",
    "run/a22x/conn/kernels/7.2.0-a22x-camid-r1-e4bt/wlan_6833_axi.ko",
];
pub(super) const CONSYS: [&str; 2] = [
    "run/a22x/conn/wmt_drv.ko",
    "run/a22x/conn/kernels/7.2.0-a22x-camid-r1-e4bt/wmt_drv.ko",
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

/// The contents of the module's sections of this name, after the same ELF
/// checks as `note`.
fn sections_named<'a>(data: &'a [u8], wanted: &[u8]) -> Result<Vec<&'a [u8]>> {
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
    let mut found = Vec::new();
    for entry in table.as_chunks::<64>().0 {
        let at = u32::from_le_bytes(bytes(entry, 0)?) as usize;
        let name = names
            .get(at..)
            .and_then(|n| n.split(|b| *b == 0).next())
            .ok_or("section-name")?;
        if name == wanted {
            found.push(section(data, entry)?);
        }
    }
    Ok(found)
}

/// n103 (W06 step 1): a module that carries the owner of the first start
/// (a22x_ccci_memory_prep and a22x_ccci_first_hs1 linked in) says so in its
/// own .modinfo with exactly one "a22x_stages=prep,hs1,runtime". Then the
/// BOOT carries three modules; without the mark, the five as before.
/// n104 (W06 step 2): with cold-initializer.ko inside too, the mark is
/// "a22x_stages=prep,cold,cold-exit,hs1,runtime" and the BOOT carries two.
/// n105 (W06 step 3): with power-restore.ko inside too (its init is the
/// module's), the mark is "a22x_stages=power,prep,cold,cold-exit,hs1,runtime"
/// and the BOOT carries runtime.ko alone.
/// n106 (W06 step 4): the module is named a22x_modem (the platform driver of
/// mediatek,mddriver) with the same stages and mark: the same set, one module.
pub(super) fn module_set(data: &[u8]) -> Result<group::Set> {
    const MARK: &[u8] = b"a22x_stages=";
    let info = sections_named(data, b".modinfo")?;
    need(info.len() == 1, "module-modinfo")?;
    let marks: Vec<&[u8]> = info[0]
        .split(|b| *b == 0)
        .filter(|e| e.starts_with(MARK))
        .collect();
    match marks.as_slice() {
        [] => Ok(group::Set::Five),
        [b"a22x_stages=prep,hs1,runtime"] => Ok(group::Set::Three),
        [b"a22x_stages=prep,cold,cold-exit,hs1,runtime"] => Ok(group::Set::Two),
        [b"a22x_stages=power,prep,cold,cold-exit,hs1,runtime"] => Ok(group::Set::One),
        _ => Err("module-stages".into()),
    }
}

/// Every member of the kernel set is present as a regular file.
pub(super) fn group_present(tree: &Entries, set: group::Set) -> Result<()> {
    for path in group::paths(set) {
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

    /// An ELF relocatable for AArch64 with the given sections, the section
    /// name table last.
    fn elf(sections: &[(&str, &[u8])]) -> Vec<u8> {
        let mut names = vec![0u8];
        let mut body = Vec::new();
        let mut headers = vec![[0u8; 64]];
        let mut all: Vec<(&str, &[u8])> = sections.to_vec();
        let shstrtab = b"".as_slice();
        all.push((".shstrtab", shstrtab));
        let mut offsets = Vec::new();
        for (name, _) in &all {
            offsets.push(names.len() as u32);
            names.extend_from_slice(name.as_bytes());
            names.push(0);
        }
        let data_start = 64usize;
        for (i, (name, data)) in all.iter().enumerate() {
            let data: &[u8] = if *name == ".shstrtab" { &names } else { data };
            let mut h = [0u8; 64];
            h[..4].copy_from_slice(&offsets[i].to_le_bytes());
            h[4] = 1;
            h[24..32].copy_from_slice(&((data_start + body.len()) as u64).to_le_bytes());
            h[32..40].copy_from_slice(&(data.len() as u64).to_le_bytes());
            body.extend_from_slice(data);
            headers.push(h);
        }
        let mut out = vec![0u8; 64];
        out[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        out[16] = 1;
        out[18] = 183;
        out[58] = 64;
        out[60] = headers.len() as u8;
        out[62] = (headers.len() - 1) as u8;
        out.extend_from_slice(&body);
        let table = out.len() as u64;
        out[40..48].copy_from_slice(&table.to_le_bytes());
        for h in headers {
            out.extend_from_slice(&h);
        }
        out
    }

    #[test]
    fn the_set_from_the_module_s_own_mark() {
        let five = elf(&[(".modinfo", b"license=GPL\0name=a22x_ccci_runtime_probe\0")]);
        assert_eq!(module_set(&five).unwrap(), group::Set::Five);
        let three = elf(&[
            (".text", b"a22x_stages=prep,hs1,runtime\0"),
            (
                ".modinfo",
                b"license=GPL\0a22x_stages=prep,hs1,runtime\0name=a22x_ccci_modem\0",
            ),
        ]);
        assert_eq!(module_set(&three).unwrap(), group::Set::Three);
        let two = elf(&[(
            ".modinfo",
            b"license=GPL\0a22x_stages=prep,cold,cold-exit,hs1,runtime\0name=a22x_ccci_modem\0",
        )]);
        assert_eq!(module_set(&two).unwrap(), group::Set::Two);
        let one = elf(&[(
            ".modinfo",
            b"license=GPL\0a22x_stages=power,prep,cold,cold-exit,hs1,runtime\0name=a22x_ccci_modem\0",
        )]);
        assert_eq!(module_set(&one).unwrap(), group::Set::One);
        // n106: the same stages under the module's new name (the platform
        // driver a22x_modem): the same set
        let platform = elf(&[(
            ".modinfo",
            b"license=GPL\0a22x_stages=power,prep,cold,cold-exit,hs1,runtime\0name=a22x_modem\0",
        )]);
        assert_eq!(module_set(&platform).unwrap(), group::Set::One);
        // only the .modinfo counts, the mark exactly once and exactly this
        let elsewhere = elf(&[
            (".rodata", b"a22x_stages=prep,hs1,runtime\0"),
            (".modinfo", b"license=GPL\0"),
        ]);
        assert_eq!(module_set(&elsewhere).unwrap(), group::Set::Five);
        for bad in [
            b"a22x_stages=prep,hs1\0".as_slice(),
            b"a22x_stages=prep,hs1,runtime\0a22x_stages=prep,hs1,runtime\0",
            b"a22x_stages=\0",
            b"a22x_stages=prep,hs1,runtime,x\0",
            b"a22x_stages=prep,cold,hs1,runtime\0",
            b"a22x_stages=prep,cold-exit,cold,hs1,runtime\0",
            b"a22x_stages=prep,cold,cold-exit,hs1,runtime\0a22x_stages=prep,hs1,runtime\0",
            b"a22x_stages=power,cold,cold-exit,hs1,runtime\0",
            b"a22x_stages=prep,power,cold,cold-exit,hs1,runtime\0",
            b"a22x_stages=power,prep,cold,cold-exit,hs1,runtime,power\0",
            b"a22x_stages=power,prep,cold,cold-exit,hs1,runtime\0a22x_stages=power,prep,cold,cold-exit,hs1,runtime\0",
        ] {
            assert!(module_set(&elf(&[(".modinfo", bad)])).is_err());
        }
        assert!(module_set(&elf(&[(".text", b"x")])).is_err());
        assert!(module_set(&elf(&[(".modinfo", b"a"), (".modinfo", b"b")])).is_err());
        assert!(module_set(&[]).is_err());
    }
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
