//! R1 rejects a mismatched release even if the derived selector lock is
//! internally consistent. All mutations are confined to the synthetic tree.
use super::*;

fn package(raw: &str) -> String {
    raw.replace(r#""source":"boot""#, r#""source":"package""#)
        .replace("/run/a22x/native-r", "/usr/lib/a22x/native-r")
        .replace("boot-selected", "package-selected")
}

fn wrong_digest(pin: &str) -> String {
    let first = if pin.starts_with('1') { '2' } else { '1' };
    format!("{first}{}", &pin[1..])
}

fn replace_file(path: &Path) {
    let new = path.with_extension("fresh");
    fs::copy(path, &new).unwrap();
    fs::rename(new, path).unwrap();
}

#[test]
#[ignore = "isolated bwrap per module documentation"]
fn standin_native_release_bindings() {
    verify_namespace();
    let mut f = fixture(140, true, None);
    let selected_dir = f.root.join(SELECTED);
    let pins = f.root.join(PINS);
    let catalog = fs::read_to_string(&pins).unwrap();
    let original = fs::read_to_string(selected_dir.join("selection.json")).unwrap();
    let boot = catalog.lines().next().unwrap();
    let fields = boot.split(' ').collect::<Vec<_>>();
    assert_eq!(fields.len(), 10);
    // Independent selector-native R1 public fixture. Substitute only its
    // synthetic H/M/O values, then compare the entire serialized receipt.
    let public = original
        .replace(
            fields[3],
            "ad2c98bbc5b53c0b969cb8fce1710227c50e04950edaae07ab4539ea8b834c72",
        )
        .replace(fields[4], &"1".repeat(64))
        .replace(fields[5], &"2".repeat(64));
    assert_eq!(
        sha::digest(public.as_bytes()),
        "524d1a81dd013d11a4a12eea35495437b42ccf552af83d1230a517eb0fdefa5c"
    );
    assert_eq!(
        sha::digest(package(&public).as_bytes()),
        "e96d5b7c52e7645fd936a79d75e22230aaa892d3fe10ef99d86f9ce0e84666ea"
    );
    // The chosen release must support R1 even if all of its digests agree.
    for (offset, document, from, to) in [
        (3, "runtime.json", "native-r", "native-v2"),
        (
            4,
            "libexec/a22x-mm/component.json",
            "a22x-mm-component-r1",
            "a22x-mm-component-v1",
        ),
        (5, "libexec/a22x-ofono/component.json", "0.1.7", "0.1.6"),
    ] {
        let path = selected_dir.join(document);
        let data = fs::read_to_string(&path).unwrap();
        let changed = data.replace(from, to);
        assert_ne!(data, changed);
        let expected = fields[offset];
        assert_eq!(sha::digest(data.as_bytes()), expected);
        let revised = sha::digest(changed.as_bytes());
        fs::write(&path, changed).unwrap();
        fs::write(&pins, catalog.replace(expected, &revised)).unwrap();
        f.write_receipt(&original.replace(expected, &revised));
        f.rejected(&format!("coherent but unsupported {document}"));
        fs::write(&path, data).unwrap();
    }
    for (offset, role) in ["H", "M", "O", "MM_ELF", "OFONO_ELF", "MM_LAUNCH", "READY"]
        .into_iter()
        .enumerate()
    {
        let expected = fields[3 + offset];
        let wrong = wrong_digest(expected);
        fs::write(&pins, catalog.replace(expected, &wrong)).unwrap();
        // Keep selection.json and the selector lock consistent with the bad
        // pin for H, M and O. A shape-only receipt check must not suffice.
        f.write_receipt(&original.replace(expected, &wrong));
        f.rejected(&format!("wrong release digest {role}"));
    }
    fs::write(&pins, &catalog).unwrap();
    f.write_receipt(&original);
    for (from, to) in [
        ("native-r\"", "native-v2\""),
        ("a22x-selection-r1", "a22x-selection-v2"),
        ("a22x-userspace-r1", "a22x-userspace-v2"),
        ("a22x-mm-component-r1", "a22x-mm-component-v1"),
        ("\"fallback\":\"refuse\",", ""),
        ("\"fallback\":\"refuse\"", "\"fallback\":\"boot\""),
        (
            "\"mode\":\"native-r\"",
            "\"mode\":\"native-r\",\"mode\":\"native-r\"",
        ),
        ("\"source\":\"boot\"", "\"source\":\"package\""),
        (
            "\"reason\":\"boot-selected\"",
            "\"reason\":\"package-selected\"",
        ),
        ("/run/a22x/native-r", "/usr/lib/a22x/native-r"),
    ] {
        let bad = original.replace(from, to);
        assert_ne!(bad, original);
        f.write_receipt(&bad);
        f.rejected(&format!("mixed receipt {from}"));
    }
    f.write_receipt(&package(&original));
    fs::write(&pins, format!("{boot}\n")).unwrap();
    f.rejected("package not in catalogue despite same bytes in BOOT");
    let pair = catalog.lines().nth(1).unwrap();
    fs::write(&pins, format!("{pair}\n")).unwrap();
    f.rejected("missing mandatory BOOT row");
    fs::write(&pins, &catalog).unwrap();
    f.write_receipt(&original);
    let alias = f.root.join("run/pin-copy");
    fs::hard_link(&pins, &alias).unwrap();
    f.rejected("hard link to release catalogue");
    fs::remove_file(&alias).unwrap();
    fs::rename(&pins, &alias).unwrap();
    symlink(&alias, &pins).unwrap();
    f.rejected("symlink to release catalogue");
    fs::remove_file(&pins).unwrap();
    fs::rename(&alias, &pins).unwrap();
    for (target, invalid_mode) in [
        (pins.clone(), 0o600),
        (selected_dir.clone(), 0o700),
        (selected_dir.join("lib/a22x-modem"), 0o750),
        (selected_dir.join("lib/a22x-modem/a22x-voice"), 0o700),
        (selected_dir.join("libexec/a22x-mm/component.json"), 0o600),
    ] {
        let initial = target.metadata().unwrap().permissions();
        fs::set_permissions(&target, fs::Permissions::from_mode(invalid_mode)).unwrap();
        f.rejected("noncanonical mode");
        fs::set_permissions(&target, initial).unwrap();
    }
    for file in [
        "extra",
        "mm.mode.read",
        "mm.cs.multi",
        "lib/a22x-modem/obsolete",
    ] {
        let extra = selected_dir.join(file);
        files::put(&extra, b"1\n", 0o644);
        f.rejected("extra selected file");
        fs::remove_file(extra).unwrap();
    }
    let old_helper = selected_dir.join("bin/a22x-sim");
    let correct = fs::read(&old_helper).unwrap();
    fs::write(&old_helper, fs::read("/usr/bin/true").unwrap()).unwrap();
    f.rejected("helper does not match manifest");
    fs::write(&old_helper, correct).unwrap();
    let extra = selected_dir.join("lib/extra");
    fs::create_dir(&extra).unwrap();
    f.rejected("extra selected directory");
    fs::remove_dir(extra).unwrap();
    let _mm = Worker::run(&mut selected(&f.image, &f.root), &f.root, "READY");
    assert!(snapshot(&f.bus).1.is_empty());
    unauthorized(&f.bus, 1);
    quiet(&mut f.reader);
}

#[test]
#[ignore = "isolated bwrap per module documentation"]
fn standin_native_boot_package_and_live_replacement() {
    verify_namespace();
    for (serial, source, changed) in [
        (141, "boot", PINS),
        (142, "package", &LAUNCH[1..]),
        (143, "package", &READY[1..]),
        (
            144,
            "boot",
            "run/a22x-selected/libexec/a22x-mm/component.json",
        ),
        (145, "boot", "run/a22x/libexec"),
        (146, "package", "run/a22x"),
    ] {
        let mut f = fixture(serial, true, None);
        let receipt = fs::read_to_string(f.root.join(SELECTED).join("selection.json")).unwrap();
        if source == "package" {
            f.write_receipt(&package(&receipt));
        } else {
            let catalog = fs::read_to_string(f.root.join(PINS)).unwrap();
            fs::write(
                f.root.join(PINS),
                format!("{}\n", catalog.lines().next().unwrap()),
            )
            .unwrap();
        }
        let mut mm = Worker::run(&mut selected(&f.image, &f.root), &f.root, "READY");
        assert!(snapshot(&f.bus).1.is_empty());
        unauthorized(&f.bus, 1);
        let path = f.root.join(changed);
        if path.is_dir() {
            // Legitimate siblings must not be mistaken for an epoch change.
            files::put(&path.join("sibling"), b"1\n", 0o644);
            assert!(snapshot(&f.bus).1.is_empty());
            let launcher = f.root.join(&LAUNCH[1..]);
            let before = launcher.metadata().unwrap();
            let previous = path.with_extension("previous");
            fs::rename(&path, &previous).unwrap();
            symlink(previous, path).unwrap();
            let after = launcher.metadata().unwrap();
            assert_eq!((before.dev(), before.ino()), (after.dev(), after.ino()));
        } else {
            replace_file(&path);
        }
        mm.closed();
        quiet(&mut f.reader);
        assert!(pending(&f.root).is_empty());
        println!("native-r {source} replacement {changed} terminal 73");
    }
}
