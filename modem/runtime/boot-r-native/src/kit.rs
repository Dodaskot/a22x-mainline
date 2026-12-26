// SPDX-License-Identifier: GPL-2.0-or-later
//! Construct only an explicitly selected, target-private R1 candidate.
//! Public distribution and device installation are separate operations.
use super::{
    ARCHIVE, Boot, Encoding, Entries, LAUNCHER, LIMIT, Result, base, classify, encoded_layers,
    inputs::{Inputs, ROLES, leaf},
    inventory, layers, need, read_base, sha256,
};
use a22x_boot_units_native as units;
use a22x_bootformat_native::{Entry, pack_newc, xz_compress};
use a22x_kernel_set_native as group;
use a22x_platform_native as platform;
use a22x_release_pins as pins;
use a22x_selector::native_r::{self as provider, Release, Source};
use std::path::Path;

const RUNTIME: &str = "run/a22x/";
const LAYOUT: &str = "run/a22x/libexec/a22x-layout";
const READER: &str = "run/a22x/native-r.reader";
const MANIFEST: &str = "run/a22x/MANIFEST.json";
const VERSION: &str = "0.3.0+r.1";
const SMS_WRITER: &str = "run/a22x/libexec/a22x-sms-writer";
const PROGRAMS: [&str; 10] = [
    platform::SELECTOR,
    platform::MANAGER,
    platform::READY,
    platform::IMS,
    platform::IMS_NET,
    platform::SYSTEM,
    LAYOUT,
    base::CONN,
    LAUNCHER,
    SMS_WRITER,
];

/// Shell scripts whose jobs are now in a22x-system, a22x-conn-select, the SMS
/// writer and MM, and the BusyBox that only they used.
const SCRIPTS: [&str; 9] = [
    "conn/a22x-sram",
    "conn/a22x-usbnet.sh",
    "conn/busybox",
    "conn/conn-start.sh",
    "lib/a22x-modem/a22x-deep-sleep",
    "lib/a22x-modem/charger-mode.sh",
    "lib/a22x-modem/firewall.sh",
    "lib/a22x-modem/sms_store.sh",
    "libexec/a22x-device-check.sh",
];
/// First in the session bus's search order through the generator below it.
const SERVICES: &str = "run/a22x/share/dbus-1/services";
const CALL_AUDIO: &str = "org.mobian_project.CallAudio.service";
const TABLES: &str = "run/a22x/share/a22x";
const POWER: &str = "run/a22x/bin/t2-powerd";
const GENERATORS: &str = "run/systemd/user-environment-generators";
const GENERATOR: &str = "70-a22x-data-dirs";

/// The programs which refuse to start beside any other text of the MM unit.
const UNIT_READERS: [&str; 3] = ["a22x-mm-launch", "a22x-runtime", "a22x-ofono-owner"];

fn holds(program: &[u8], pin: &[u8]) -> bool {
    program.windows(pin.len()).any(|bytes| bytes == pin)
}

/// Some programs have the hash of another file compiled in. An image where
/// they do not belong together would only fail on the telephone: the modem
/// service would not start, or Wi-Fi or Bluetooth would be missing.
fn belong(
    unit: &[u8],
    readers: [&[u8]; 3],
    connectivity: [&[u8]; 3],
    selector: &[u8],
) -> Result<()> {
    let text = base::digest(unit);
    need(
        readers.iter().all(|p| holds(p, text.as_bytes())),
        "unit-and-programs",
    )?;
    let names = [
        "bluetooth-and-selector",
        "wifi-and-selector",
        "consys-and-selector",
    ];
    for (module, name) in connectivity.into_iter().zip(names) {
        need(holds(selector, &sha256(module.to_vec())), name)?;
    }
    Ok(())
}

fn put(tree: &mut Entries, name: &str, permissions: u32, data: Vec<u8>) -> Result<()> {
    need(
        !data.is_empty() && !tree.contains_key(name),
        "file-collision",
    )?;
    let (parent, _) = name.rsplit_once('/').ok_or("file-parent")?;
    need(
        tree.get(parent).is_some_and(|e| e.is_dir()),
        "file-directory",
    )?;
    tree.insert(name.to_owned(), Entry::new(0o100000 | permissions, data));
    Ok(())
}

fn take(tree: &mut Entries, name: &str, mode: u32) -> Result<()> {
    need(
        tree.remove(name).is_some_and(|e| e.mode == mode),
        "obsolete-path",
    )?;
    Ok(())
}

fn legacy(tree: &mut Entries) -> Result<()> {
    let py: Vec<_> = tree
        .iter()
        .filter(|(k, e)| classify(k, &e.data) == "python")
        .map(|(k, _)| k.clone())
        .collect();
    need(
        py.len() == 29
            && py.iter().all(|k| {
                k.starts_with(RUNTIME) && (k.ends_with(".py") || k == LAUNCHER || k == base::TRIAL)
            }),
        "legacy-python",
    )?;
    for name in &py {
        take(
            tree,
            name,
            if name == LAUNCHER || name == base::TRIAL {
                0o100600
            } else {
                0o100644
            },
        )?;
    }
    for area in ["a22x-volte", "a22x-volte2"] {
        for script in ["a22x-ims-net.sh", "ims-up.sh"] {
            take(tree, &format!("{RUNTIME}lib/{area}/{script}"), 0o100755)?;
        }
    }
    for name in SCRIPTS {
        take(tree, &format!("{RUNTIME}{name}"), 0o100755)?;
    }
    for name in provider::HELPERS.lines() {
        take(tree, &format!("{RUNTIME}{name}"), 0o100755)?;
    }
    for (role, _) in ROLES {
        take(tree, &format!("{RUNTIME}{}", role.entry()), 0o100755)?;
        take(tree, &format!("{RUNTIME}{}", role.descriptor()), 0o100644)?;
    }
    for name in [
        "lib/a22x-d17-auto-v1/lib",
        "lib/a22x-d17-auto-v1",
        "libexec/a22x-ofono",
        "libexec/a22x-mm",
        "libexec/a22x-hfp",
    ] {
        let path = format!("{RUNTIME}{name}");
        let prefix = format!("{path}/");
        need(
            !tree.keys().any(|k| k.starts_with(&prefix)),
            "legacy-not-empty",
        )?;
        take(tree, &path, 0o040755)?;
    }
    take(tree, LAYOUT, 0o100644)?;
    take(tree, "run/a22x/platform.json", 0o100600)?;
    // The fingerprint of one unit (eMMC CID, md1img hash). The modem's files
    // come from the phone's own partitions; any SM-A226B may start it.
    take(tree, "run/a22x/lib/a22x-modem/device-binding", 0o100600)?;
    take(tree, "run/a22x/runtime.json", 0o100644)?;
    take(tree, "run/a22x/standalone.json", 0o100644)?;
    take(tree, MANIFEST, 0o100600)?;
    Ok(())
}

/// The user's session starts BOOT's call audio service instead of a program
/// of the installed system. Nothing on the root file system changes.
fn session(tree: &mut Entries) -> Result<()> {
    for dir in [SERVICES, GENERATORS] {
        let (parent, _) = dir.rsplit_once('/').ok_or("session-parent")?;
        need(
            tree.get(parent).is_some_and(|e| e.is_dir()) && !tree.contains_key(dir),
            "session-directory",
        )?;
        tree.insert(dir.to_owned(), Entry::empty(0o040755));
    }
    put(
        tree,
        &format!("{SERVICES}/{CALL_AUDIO}"),
        0o644,
        include_bytes!("../files/org.mobian_project.CallAudio.service").to_vec(),
    )?;
    tree.insert(
        format!("{GENERATORS}/{GENERATOR}"),
        Entry::new(0o120777, format!("/{}", platform::SYSTEM).into_bytes()),
    );
    Ok(())
}

/// Data for the service which belong to the release, not to this phone.
fn tables(tree: &mut Entries, input: &Inputs) -> Result<()> {
    for (name, data) in input.tables() {
        tree.entry(TABLES.to_owned())
            .or_insert_with(|| Entry::empty(0o040755));
        put(tree, &format!("{TABLES}/{name}"), 0o644, data.to_vec())?;
    }
    Ok(())
}

fn add_provider(tree: &mut Entries, key: &str, data: Vec<u8>, mode: u32) -> Result<()> {
    let path = format!("{}/{key}", Source::Boot.path());
    for (n, _) in path.match_indices('/').skip(2) {
        let dir = &path[..n];
        let op = tree
            .entry(dir.to_owned())
            .or_insert_with(|| Entry::empty(0o040755));
        need(
            op.mode == 0o040755 && op.data.is_empty(),
            "provider-directory",
        )?;
    }
    put(tree, &path, mode, data)
}

fn provider(tree: &mut Entries, input: &Inputs) -> Result<Vec<u8>> {
    need(
        !tree.contains_key(Source::Boot.path()),
        "duplicate-provider",
    )?;
    for name in provider::HELPERS.lines() {
        add_provider(tree, name, input.get(leaf(name))?.to_vec(), 0o755)?;
    }
    let raw = provider::manifest(VERSION, |key| {
        let path = format!("{}/{key}", Source::Boot.path());
        Ok(tree.get(&path).ok_or("missing-helper")?.data.clone())
    })?;
    let mut pins = format!("R1 boot {VERSION} {}", base::digest(&raw));
    add_provider(tree, "runtime.json", raw, 0o644)?;
    for (role, key) in ROLES {
        let descriptor = input.component(role, key)?;
        pins.push(' ');
        pins.push_str(&base::digest(&descriptor));
        add_provider(
            tree,
            role.entry(),
            input.get(leaf(role.entry()))?.to_vec(),
            0o755,
        )?;
        add_provider(tree, role.descriptor(), descriptor, 0o644)?;
    }
    for (role, _) in ROLES {
        pins.push(' ');
        pins.push_str(&input.sha(leaf(role.entry()))?);
    }
    for tool in [pins::MANAGER_LAUNCH, pins::ADAPTER_READY] {
        let sha = input.sha(leaf(tool))?;
        provider::verify_tool(tool, input.get(leaf(tool))?, &sha)?;
        pins.push(' ');
        pins.push_str(&sha);
    }
    pins.push('\n');
    let catalog = pins::parse(pins.as_bytes())?;
    let release = Release::from(catalog.boot());
    let pref = release.preference(Source::Boot)?;
    let receipt = release.receipt(Source::Boot)?;
    need(
        provider::validate_receipt(&receipt, catalog)? == catalog.boot(),
        "selection-roundtrip",
    )?;
    put(tree, &pins::PATH[1..], 0o644, pins.into_bytes())?;
    let prefix = format!("{}/", Source::Boot.path());
    need(
        tree.iter()
            .filter(|(k, e)| k.starts_with(&prefix) && !e.is_dir())
            .count()
            == 12,
        "provider-size",
    )?;
    Ok(pref)
}

fn complete(tree: &mut Entries, input: &Inputs, modules: Vec<Vec<u8>>) -> Result<Vec<u8>> {
    // The old reserve module lacks what the native owners need.
    take(tree, base::RESERVE, 0o100600)?;
    // The power pair runs inside the starter (W10) and the module's
    // parameters are its defaults (W05): neither file is read any more.
    for dir in [platform::KERNEL_DIR, "run/a22x/lib/a22x-modem"] {
        for name in ["runtime.params", "c19_pair.so"] {
            take(tree, &format!("{dir}/{name}"), 0o100600)?;
        }
    }
    // The modem module, then those of Bluetooth, Wi-Fi and the chip under
    // both, which have a copy for each kernel. The connectivity service
    // checks these against its own pins.
    let places: [&[&str]; 4] = [
        &[base::RUNTIME],
        &base::BLUETOOTH,
        &base::WIFI,
        &base::CONSYS,
    ];
    for (data, paths) in modules.into_iter().zip(places) {
        for path in paths {
            tree.get_mut(*path).ok_or("module-place")?.data = data.clone().into();
        }
    }
    // n103 on (W06 step 1): the owner of the first start is inside this
    // runtime.ko, its two former modules from the base image go. n104 on
    // (step 2): the cold initializer is inside too, its module goes as well.
    // n105 on (step 3): the power restore is inside too, its module goes.
    let set = base::module_set(base::file(tree, base::RUNTIME, 0o600)?)?;
    if set != group::Set::Five {
        for name in group::OWNER {
            take(tree, &format!("{}/{name}", platform::KERNEL_DIR), 0o100600)?;
        }
    }
    if matches!(set, group::Set::Two | group::Set::One) {
        take(
            tree,
            &format!("{}/{}", platform::KERNEL_DIR, group::COLD),
            0o100600,
        )?;
    }
    if set == group::Set::One {
        take(
            tree,
            &format!("{}/{}", platform::KERNEL_DIR, group::POWER),
            0o100600,
        )?;
    }
    let unit = input.get("a22x-modemd-r1.service.in")?;
    let mut readers: [&[u8]; 3] = [&[]; 3];
    for (place, name) in readers.iter_mut().zip(UNIT_READERS) {
        *place = input.get(name)?;
    }
    let connectivity = [
        base::file(tree, base::BLUETOOTH[0], 0o644)?,
        base::file(tree, base::WIFI[0], 0o644)?,
        base::file(tree, base::CONSYS[0], 0o644)?,
    ];
    belong(unit, readers, connectivity, input.get(leaf(base::CONN))?)?;
    units::replace(tree, unit)?;
    legacy(tree)?;
    let choice = provider(tree, input)?;
    // The base image's own SMS writer gives way to the one built with this
    // release (W10: statically linked like the rest).
    take(tree, SMS_WRITER, 0o100755)?;
    for path in PROGRAMS {
        put(tree, path, 0o755, input.get(leaf(path))?.to_vec())?;
    }
    put(tree, base::TRIAL, 0o755, input.get("a22x-modem")?.to_vec())?;
    if let Some(data) = input.power() {
        let old = tree.get_mut(POWER).ok_or("power-place")?;
        need(old.mode == 0o100755, "power-mode")?;
        old.data = data.to_vec();
    }
    session(tree)?;
    tables(tree, input)?;
    let ims = platform::ims_pair(
        sha256(input.get("a22x-ims")?.to_vec()),
        sha256(input.get("a22x-ims-net")?.to_vec()),
    )?;
    put(tree, platform::IMS_PAIR, 0o644, ims)?;
    let reader = base::digest(include_bytes!("../../mm-launch-native/src/generation.rs"));
    need(
        reader == "d806e42696a4600fd9de7b3c5a435d65204303a2ef9928819c479482d5ea2f78",
        "reader-source",
    )?;
    let stamp = format!(
        "R1 {reader} {} {}\n",
        a22x_admission_native::GENERATION,
        input.sha("a22x-mm-launch")?
    );
    put(tree, READER, 0o644, stamp.into_bytes())?;
    // No list of file hashes in the BOOT (W07): the init checks the archive
    // itself. The kernel set's own hash list from the base goes too.
    need(
        tree.remove(&format!("{}/kernel-set.json", platform::KERNEL_DIR))
            .is_some(),
        "kernel-set-json",
    )?;
    base::group_present(tree, set)?;
    let note = base::note(base::file(tree, base::RUNTIME, 0o600)?)?;
    put(tree, platform::MODULE_NOTE, 0o600, note)?;
    platform::check_inputs(|path| {
        let v = tree.get(path).ok_or("platform-member")?;
        platform::need(v.mode & 0o170000 == 0o100000, "platform-member-type")?;
        Ok((v.mode & 0o7777, v.data.clone()))
    })?;
    put(tree, platform::INDEX, 0o600, platform::COMPLETE.to_vec())?;
    let manifest = base::manifest(tree)?;
    put(tree, MANIFEST, 0o600, manifest)?;
    verify(tree)?;
    Ok(choice)
}

fn clean(entries: &Entries) -> Result<()> {
    for (name, entry) in entries {
        let data = &entry.data;
        let kind = classify(name, data);
        need(
            !matches!(kind, "python" | "reference")
                && !name.to_ascii_lowercase().ends_with(".py")
                && !name.ends_with(".pyc")
                && !name.contains("__pycache__"),
            "residual-interpreter",
        )?;
        if kind == "script" || entry.mode & 0o170000 == 0o120000 {
            let script = std::str::from_utf8(data)?;
            let text = script.to_ascii_lowercase();
            if let Some(key) = [
                ".py",
                "python",
                "gi.repository",
                "girepository",
                "pygobject",
            ]
            .into_iter()
            .find(|key| text.contains(key))
            {
                let at = text.find(key).ok_or("script-marker")?;
                let line = text[..at].lines().count().max(1);
                let code = if name.starts_with(RUNTIME)
                    && name
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"/._-".contains(&c))
                {
                    name
                } else {
                    "external-entry"
                };
                return Err(
                    format!("residual-script-binding {code} line {line} token {key}").into(),
                );
            }
        }
    }
    Ok(())
}

/// The runtime has compiled programs only.
fn compiled(tree: &Entries) -> Result<()> {
    need(
        !tree.iter().any(|(k, e)| {
            e.mode & 0o170000 == 0o100000 && (k.ends_with(".sh") || e.data.starts_with(b"#!"))
        }),
        "residual-script",
    )
}

fn verify(tree: &Entries) -> Result<()> {
    units::validate(tree)?;
    clean(tree)?;
    compiled(tree)?;
    need(
        base::manifest(tree)? == base::file(tree, MANIFEST, 0o600)?,
        "target-manifest",
    )?;
    need(
        !tree.contains_key("run/a22x/native-r.kernel")
            && base::file(tree, platform::INDEX, 0o600)? == platform::COMPLETE,
        "target-kernel",
    )?;
    need(
        base::file(tree, LAUNCHER, 0o755)? == base::file(tree, base::TRIAL, 0o755)?,
        "target-alias",
    )?;
    Ok(())
}

fn bind(init: &[u8], old: &str, new: &str) -> Result<Vec<u8>> {
    const BEFORE: &str = "test -s run/a22x/platform.json";
    const AFTER: &str = "test -s run/a22x/native-r.platform";
    let s = std::str::from_utf8(init)?;
    need(
        old != new
            && s.matches(old).count() == 1
            && !s.contains(new)
            && s.matches(BEFORE).count() == 1
            && !s.contains(AFTER),
        "outer-binding",
    )?;
    Ok(s.replacen(old, new, 1)
        .replacen(BEFORE, AFTER, 1)
        .into_bytes())
}

fn image(
    boot: &Boot<'_>,
    mut outer: Entries,
    tree: &Entries,
    encoding: Encoding,
) -> Result<Vec<u8>> {
    let old = base::digest(base::file(&outer, ARCHIVE, 0o600)?);
    let compressed = xz_compress(&pack_newc(tree)?, LIMIT)?;
    let sha = base::digest(&compressed);
    let init = bind(base::file(&outer, "init", 0o755)?, &old, &sha)?;
    let init = super::init::faster(std::str::from_utf8(&init)?, &sha)?.into_bytes();
    outer.get_mut("init").ok_or("missing-init")?.data = init;
    outer.get_mut(ARCHIVE).ok_or("missing-runtime")?.data = compressed;
    clean(&outer)?;
    println!(
        "runtime_xz_bytes={} archive_sha256={sha}",
        outer[ARCHIVE].data.len()
    );
    let bytes = match encoding {
        Encoding::Gzip => boot.replace_ramdisk(&outer, LIMIT)?,
        Encoding::Recovery => boot.replace_ramdisk_xz(&outer, LIMIT)?,
    };
    let parsed = Boot::parse(&bytes)?;
    need(
        parsed.kernel == boot.kernel && parsed.dtb == boot.dtb,
        "kernel-or-dtb",
    )?;
    let (a, t) = encoded_layers(&parsed, encoding)?;
    need(a == outer && t == *tree, "target-layers")?;
    verify(&t)?;
    Ok(bytes)
}

pub(super) fn build(
    base_path: &Path,
    pin: &str,
    input_dir: &Path,
    input_pin: &str,
    dest: &Path,
    encoding: Option<Encoding>,
    modules: &[(&Path, &str)],
) -> Result<()> {
    let modules = modules
        .iter()
        .map(|(path, pin)| base::module(path, pin))
        .collect::<Result<Vec<_>>>()?;
    let inputs = Inputs::load(input_dir, input_pin)?;
    let raw = read_base(base_path, pin)?;
    let boot = Boot::parse(&raw)?;
    let (outer, mut tree) = layers(&boot)?;
    base::source(&outer, &tree)?;
    base::rename_kernel(&mut tree)?;
    let choice = complete(&mut tree, &inputs, modules)?;
    let mut list = Vec::new();
    inventory(&tree, &mut list)?;
    let pins = base::file(&tree, &pins::PATH[1..], 0o644)?;
    let table = pins::parse(pins)?;
    let rec = table.boot();
    let receipt = Release::from(rec).receipt(Source::Boot)?;
    println!(
        "qualified=private-r1 entries={} helpers=7 components=2 python=0 selection=explicit manifest={} mm={} adapter={}",
        tree.len(),
        rec.manifest,
        rec.mm,
        rec.ofono
    );
    let built = if let Some(encoding) = encoding {
        Some(image(&boot, outer, &tree, encoding)?)
    } else {
        None
    };
    base::fresh(dest)?;
    base::private(dest, "layout.tsv", &list)?;
    base::private(dest, "runtime.json", &choice)?;
    base::private(dest, "expected-selection.json", &receipt)?;
    base::private(dest, "native-r.pins", pins)?;
    if let Some(data) = built {
        base::private(dest, "boot.img", &data)?;
        println!(
            "private_image_bytes={} remaining={} sha256={} roundtrip=yes installed=no",
            data.len(),
            LIMIT - data.len(),
            base::digest(&data)
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_binding_only() {
        let old = "a".repeat(64);
        let new = "b".repeat(64);
        let s = format!("example {old} test -s run/a22x/platform.json\n");
        assert_eq!(
            bind(s.as_bytes(), &old, &new).unwrap(),
            format!("example {new} test -s run/a22x/native-r.platform\n").as_bytes()
        );
        assert!(bind(s.repeat(2).as_bytes(), &old, &new).is_err());
        assert!(bind(s.as_bytes(), &old, &old).is_err());
        assert!(bind(format!("{s}{new}").as_bytes(), &old, &new).is_err());
    }
    #[test]
    fn scripts_and_aliases() {
        for (k, mode, data) in [
            ("test", 0o100755, "#!/bin/sh\nexec /bin/Python3"),
            ("test", 0o120777, "../source.py"),
            ("cache.pyc", 0o100600, "data"),
        ] {
            assert!(clean(&Entries::from([(k.to_string(), Entry::new(mode, data))])).is_err());
        }
    }
    #[test]
    fn the_runtime_has_no_scripts() {
        let tree = |name: &str, mode, data: &str| {
            Entries::from([(name.to_owned(), Entry::new(mode, data.as_bytes().to_vec()))])
        };
        compiled(&tree("a/program", 0o100755, "\x7fELF")).unwrap();
        compiled(&tree("a/list", 0o100644, "# text\n")).unwrap();
        assert!(compiled(&tree("a/program", 0o100755, "#!/bin/sh\n")).is_err());
        assert!(compiled(&tree("a/empty.sh", 0o100644, "")).is_err());
    }
    #[test]
    fn session_files_need_their_parents_and_are_added_once() {
        let mut tree = Entries::new();
        assert!(session(&mut tree).is_err());
        let mut tree = Entries::new();
        for dir in ["run/a22x/share/dbus-1", "run/systemd"] {
            tree.insert(dir.into(), Entry::empty(0o040755));
        }
        session(&mut tree).unwrap();
        let link = &tree["run/systemd/user-environment-generators/70-a22x-data-dirs"];
        assert_eq!(link.mode, 0o120777);
        assert_eq!(link.data, b"/run/a22x/libexec/a22x-system");
        let service = &tree["run/a22x/share/dbus-1/services/org.mobian_project.CallAudio.service"];
        let text = std::str::from_utf8(&service.data).unwrap();
        assert!(text.contains("\nName=org.mobian_project.CallAudio\n"));
        assert!(text.ends_with("/a22x-callaudio --session\n"));
        assert!(session(&mut tree).is_err());
    }
    #[test]
    fn no_overwrite_or_implicit_parent() {
        let mut tree = Entries::new();
        assert!(put(&mut tree, "dir/test", 0o755, vec![42]).is_err());
        tree.insert("dir".into(), Entry::empty(0o040755));
        put(&mut tree, "dir/test", 0o755, vec![42]).unwrap();
        assert!(put(&mut tree, "dir/test", 0o755, vec![1]).is_err());
        assert_eq!(tree["dir/test"].data, vec![42]);
    }
}

#[cfg(test)]
mod pins_tests {
    use super::*;

    #[test]
    fn an_image_whose_programs_do_not_know_its_files_is_refused() {
        let unit = b"[Unit]\n".as_slice();
        let modules = [b"bt".as_slice(), b"wifi", b"consys"];
        let reader = format!("..{}..", base::digest(unit)).into_bytes();
        let mut selector = b"..".to_vec();
        for module in modules {
            selector.extend(sha256(module.to_vec()));
        }
        let good = [reader.as_slice(); 3];
        assert!(belong(unit, good, modules, &selector).is_ok());
        for i in 0..3 {
            let mut one = good;
            one[i] = b"another program";
            assert!(belong(unit, one, modules, &selector).is_err());
            let mut other = modules;
            other[i] = b"another module";
            assert!(belong(unit, good, other, &selector).is_err());
        }
        assert!(belong(b"[Unit]\n\n", good, modules, &selector).is_err());
        assert!(belong(unit, good, modules, b"").is_err());
    }
}
