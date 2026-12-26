// SPDX-License-Identifier: GPL-2.0-or-later
//! Fake ELF records contain metadata and zeroes only. No entry is executed.
use super::*;
use std::cell::Cell;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

fn put(bytes: &mut [u8], at: usize, word: u64) {
    bytes[at..at + 8].copy_from_slice(&word.to_le_bytes());
}

fn fake(name: &str, identity: u8) -> Vec<u8> {
    let mut raw = vec![0u8; 1024];
    raw[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    raw[16..24].copy_from_slice(&[3, 0, 183, 0, 1, 0, 0, 0]);
    put(&mut raw, 24, 960);
    put(&mut raw, 32, 64);
    raw[52..58].copy_from_slice(&[64, 0, 56, 0, 3, 0]);
    let loader = b"/lib/ld-linux-aarch64.so.1\0";
    raw[240..240 + loader.len()].copy_from_slice(loader);
    for (i, (kind, offset, size)) in [(1, 0, 1024), (3, 240, loader.len() as u64), (2, 320, 256)]
        .into_iter()
        .enumerate()
    {
        let start = 64 + i * 56;
        put(&mut raw, start, kind | (5 << 32));
        put(&mut raw, start + 8, offset);
        put(&mut raw, start + 16, offset);
        put(&mut raw, start + 32, size);
        put(&mut raw, start + 40, size);
    }
    let mut strings = vec![0];
    let needed = elf::required(name).unwrap();
    for (i, lib) in needed.iter().enumerate() {
        put(&mut raw, 320 + i * 16, 1);
        put(&mut raw, 328 + i * 16, strings.len() as u64);
        strings.extend_from_slice(lib.as_bytes());
        strings.push(0);
    }
    let end = 320 + needed.len() * 16;
    put(&mut raw, end, 5);
    put(&mut raw, end + 8, 672);
    put(&mut raw, end + 16, 10);
    put(&mut raw, end + 24, strings.len() as u64);
    raw[672..672 + strings.len()].copy_from_slice(&strings);
    raw[1023] = identity;
    raw
}

fn write(path: &Path, bytes: &[u8], mode: u32) {
    let mut create = vec![];
    let mut at = path.parent().unwrap();
    while !at.exists() {
        create.push(at);
        at = at.parent().unwrap();
    }
    for dir in create.into_iter().rev() {
        fs::create_dir(dir).unwrap();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

struct Lab {
    path: PathBuf,
    root: Dir,
    pinfile: Vec<u8>,
    media: [[u8; 32]; 2],
    request: Vec<u8>,
    receipt: Vec<u8>,
}

impl Drop for Lab {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.path).unwrap();
    }
}

fn provider(path: &Path, source: Source, tools: &str, tag: u8) -> String {
    let base = path.join(source.path());
    let version = format!("0.3.0+r.{tag}");
    let manifest = manifest(&version, |name| {
        let data = fake(name, tag);
        write(&base.join(name), &data, 0o755);
        Ok(data)
    })
    .unwrap();
    write(&base.join(MANIFEST), &manifest, 0o644);
    let mut fields = Vec::new();
    for (i, role) in [Role::Manager, Role::Adapter].into_iter().enumerate() {
        let data = fake(role.entry(), tag + 10 + i as u8);
        let desc = role
            .encode(&data, &"1".repeat(64), &"2".repeat(40))
            .unwrap();
        write(&base.join(role.entry()), &data, 0o755);
        write(&base.join(role.descriptor()), &desc, 0o644);
        fields.push((digest(&desc).unwrap(), digest(&data).unwrap()));
    }
    format!(
        "R1 {} {version} {} {} {} {} {} {tools}\n",
        source.as_str(),
        digest(&manifest).unwrap(),
        fields[0].0,
        fields[1].0,
        fields[0].1,
        fields[1].1
    )
}

impl Lab {
    fn new(source: Source) -> Self {
        static ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let id = ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("a22x-native-r-{}-{id}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        write(
            &path.join(".a22x-native-r-fixture"),
            b"synthetic-r1\n",
            0o600,
        );
        let root = Dir::open(&path, fs::symlink_metadata(&path).unwrap().uid()).unwrap();
        let tools = [pins::MANAGER_LAUNCH, pins::ADAPTER_READY]
            .map(|name| {
                let data = fake(name, 77);
                write(&path.join(&name[1..]), &data, 0o755);
                digest(&data).unwrap()
            })
            .join(" ");
        let mut media = [[0; 32]; 2];
        for (i, name) in MEDIA.iter().enumerate() {
            let bytes = [42 + i as u8, 4, 0, 10];
            write(&path.join("run/a22x").join(name), &bytes, 0o600);
            media[i] = digest_bytes(&bytes).unwrap();
        }
        let boot = provider(&path, Source::Boot, &tools, 1);
        let package = provider(&path, Source::Package, &tools, 2);
        let pinfile = (boot + &package).into_bytes();
        write(&path.join(&pins::PATH[1..]), &pinfile, 0o644);
        let catalog = pins::parse(&pinfile).unwrap();
        let row = if source == Source::Boot {
            catalog.boot()
        } else {
            catalog.package().unwrap()
        };
        let request = Release::from(row).preference(source).unwrap();
        let receipt = Release::from(row).receipt(source).unwrap();
        write(&path.join(CHOICE), &request, 0o600);
        Self {
            path,
            root,
            pinfile,
            media,
            request,
            receipt,
        }
    }

    fn runtime<'a>(&'a self, admission: &'a dyn Admission) -> Runtime<'a> {
        Runtime {
            root: &self.root,
            pins: digest_bytes(&self.pinfile).unwrap(),
            media: self.media,
            admission,
        }
    }
    fn selected(&self, name: &str) -> PathBuf {
        self.path.join("run").join(SELECTED).join(name)
    }
    fn assert_unselected(&self) {
        assert!(!self.selected("").exists());
        assert!(!fs::read_dir(self.path.join("run")).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .as_encoded_bytes()
                .starts_with(b".a22x-stage-")
        }));
    }
}

impl<F: Fn(Phase) -> Result<[u8; 32]>> Admission for F {
    fn check(&self, phase: Phase, row: &Record<'_>) -> Result<[u8; 32]> {
        assert!(valid_pin(row.mm_launch) && valid_pin(row.ready));
        self(phase)
    }
}

fn yes(_: Phase) -> Result<[u8; 32]> {
    Ok([4; 32])
}

#[test]
fn exact_inventory_and_explicit_choice() {
    assert_eq!(HELPERS.lines().count(), 7);
    for path in HELPERS.lines() {
        assert!(!path.ends_with(".py") && !path.ends_with(".sh"));
        assert!(elf::required(path).is_ok());
    }
    assert!(Action::parse(&["select", "--fallback"]).is_err());
    assert!(Action::parse(&["prepare"]).is_err());
    assert!(Action::parse(&[]).is_err());
    for name in ["select", "status", "verify"] {
        assert!(Action::parse(&[name]).is_ok())
    }
    assert!(!REQUIRES.contains("python") && !REQUIRES.contains("Gio"));
    assert!(manifest("0.3.0+r.1", |_| Ok(b"#!/bin/sh\n".to_vec())).is_err());
}

#[test]
fn tools_require_both_a_fixed_role_and_independent_digest() {
    for path in [pins::MANAGER_LAUNCH, pins::ADAPTER_READY] {
        let data = fake(path, 8);
        let expected = digest(&data).unwrap();
        assert!(verify_tool(path, &data, &expected).is_ok());
        assert!(verify_tool("a22x-mm-launch", &data, &expected).is_err());
        assert!(verify_tool("bin/a22x-sim", &data, &expected).is_err());
        assert!(verify_tool(path, &data, &"a".repeat(64)).is_err());
        let script = b"#!/usr/bin/python3\n";
        assert!(verify_tool(path, script, &digest(script).unwrap()).is_err());
    }
}

#[test]
fn boot_and_package_round_trip_keep_a_single_snapshot() {
    for source in [Source::Boot, Source::Package] {
        let lab = Lab::new(source);
        let calls = Cell::new(0);
        let probe = |phase| {
            assert_eq!(
                phase,
                if calls.get() == 0 {
                    Phase::Review
                } else {
                    Phase::Publish
                }
            );
            calls.set(calls.get() + 1);
            yes(phase)
        };
        let runtime = lab.runtime(&probe);
        assert!(runtime.execute(Action::Status).is_err());
        assert_eq!(runtime.execute(Action::Select).unwrap(), lab.receipt);
        assert_eq!(calls.get(), 2);
        let lock = fs::read(lab.path.join("run").join(LOCK)).unwrap();
        assert_eq!(lock, digest(&lab.receipt).unwrap().as_bytes());
        assert_eq!(
            validate_receipt(&lab.receipt, pins::parse(&lab.pinfile).unwrap())
                .unwrap()
                .source,
            source
        );
        assert!(runtime.execute(Action::Select).is_err());
        assert_eq!(fs::read(lab.path.join(CHOICE)).unwrap(), lab.request);
        // Package updates, removal and next-boot edits must not rewrite this boot.
        write(&lab.path.join(CHOICE), b"invalid-next-boot\n", 0o644);
        fs::remove_dir_all(lab.path.join(Source::Package.path())).unwrap();
        assert_eq!(runtime.execute(Action::Status).unwrap(), lab.receipt);
        assert_eq!(runtime.execute(Action::Verify).unwrap(), lab.receipt);
        assert_eq!(calls.get(), 2);
    }
}

#[test]
fn a_choice_made_for_an_earlier_boot_with_digests_is_the_same_choice() {
    let lab = Lab::new(Source::Package);
    let rt = lab.runtime(&yes);
    let good = String::from_utf8(lab.request.clone()).unwrap();
    let digests = format!(
        concat!(
            r#""manifest_sha256":"{0}","#,
            r#""mm_native_sha256":"{1}","#,
            r#""ofono_native_sha256":"{2}","#
        ),
        "1".repeat(64),
        "2".repeat(64),
        "3".repeat(64)
    );
    let legacy = good
        .replace("a22x-choice-r2", "a22x-choice-r1")
        .replacen(r#""mm_data_native""#, &format!(r#"{digests}"mm_data_native""#), 1);
    write(&lab.path.join(CHOICE), legacy.as_bytes(), 0o600);
    assert!(rt.execute(Action::Select).is_ok());
    let lab = Lab::new(Source::Package);
    let rt = lab.runtime(&yes);
    let short = legacy.replace(&"3".repeat(64), &"3".repeat(63));
    write(&lab.path.join(CHOICE), short.as_bytes(), 0o600);
    assert!(rt.execute(Action::Select).is_err());
}

#[test]
fn no_choice_file_selects_the_boot_runtime() {
    let lab = Lab::new(Source::Package);
    let rt = lab.runtime(&yes);
    fs::remove_file(lab.path.join(CHOICE)).unwrap();
    let receipt = rt.execute(Action::Select).unwrap();
    let text = String::from_utf8(receipt).unwrap();
    assert!(text.contains(r#""source":"boot""#) && !text.contains(r#""source":"package""#));
}

#[test]
fn refusal_never_enters_boot_or_a_legacy_service() {
    let lab = Lab::new(Source::Package);
    let rt = lab.runtime(&yes);
    let good = String::from_utf8(lab.request.clone()).unwrap();
    for request in [
        "{}\n".to_string(),
        good.replace("refuse", "boot"),
        good.replace("native-r", "python"),
        good.replace("true", "false"),
        good.replace("a22x-choice-r2", "a22x-choice-v1"),
        good.replace("a22x-choice-r2", "a22x-choice-r1"),
        good.replace('{', r#"{"mm_cs_multi":true,"#),
        good.replace('{', r#"{"mm_mode_read":true,"#),
        good.replace('{', r#"{"mode":"native-r","#),
        good.replace("mm_data_native", "other"),
        good.trim_end().to_owned(),
    ] {
        write(&lab.path.join(CHOICE), request.as_bytes(), 0o600);
        assert!(rt.execute(Action::Select).is_err());
        lab.assert_unselected();
    }
    write(&lab.path.join(CHOICE), &lab.request, 0o600);
    let missing = lab
        .path
        .join(Source::Package.path())
        .join(Role::Adapter.entry());
    fs::remove_file(missing).unwrap();
    assert!(rt.execute(Action::Select).is_err());
    lab.assert_unselected();
}

#[test]
fn reject_tampered_snapshot_bytes_and_modes() {
    let lab = Lab::new(Source::Package);
    let rt = lab.runtime(&yes);
    rt.execute(Action::Select).unwrap();
    let mut names: Vec<_> = HELPERS.lines().collect();
    names.extend(MARKERS);
    names.extend(MEDIA);
    names.extend([
        RECEIPT,
        MANIFEST,
        Role::Manager.entry(),
        Role::Adapter.entry(),
        Role::Manager.descriptor(),
        Role::Adapter.descriptor(),
    ]);
    assert_eq!(names.len(), 20);
    for name in names {
        let path = lab.selected(name);
        let data = fs::read(&path).unwrap();
        let mut bad = data.clone();
        bad[0] ^= 1;
        fs::write(&path, &bad).unwrap();
        assert!(rt.inspect_selected().is_err(), "{name}");
        fs::write(&path, data).unwrap();
        let good = fs::metadata(&path).unwrap().permissions();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(rt.inspect_selected().is_err(), "{name}");
        fs::set_permissions(&path, good).unwrap();
    }
    for name in [
        "mm.cs.multi",
        "mm.mode.read",
        "lib/a22x-modem/a22x-modemd.py",
        "extra.sh",
    ] {
        write(&lab.selected(name), b"1\n", 0o644);
        assert!(rt.inspect_selected().is_err());
        fs::remove_file(lab.selected(name)).unwrap();
    }
    assert_eq!(rt.inspect_selected().unwrap(), lab.receipt);
    let lock = lab.path.join("run").join(LOCK);
    fs::write(&lock, b"0000").unwrap();
    assert!(rt.inspect_selected().is_err());
}

#[test]
fn no_publish_with_untrusted_paths_or_service_state() {
    for case in 0..15 {
        let lab = Lab::new(Source::Package);
        let boot = lab.path.join(Source::Boot.path());
        let target = lab.path.join(Source::Package.path());
        let mm = target.join(Role::Manager.entry());
        let run = lab.path.join("run");
        let probe = |phase| match case {
            0 => Err("refuse"),
            1 => Ok([0; 32]),
            2 if phase == Phase::Publish => Ok([7; 32]),
            _ => yes(phase),
        };
        let mut rt = lab.runtime(&probe);
        match case {
            0..=2 => (),
            3 => {
                rt.pins[0] ^= 1;
            }
            4 => {
                rt.media[0][31] ^= 1;
            }
            5 => fs::remove_file(boot.join("bin/a22x-sim")).unwrap(),
            6 => write(&boot.join("extra.py"), b"x", 0o644),
            7 => fs::hard_link(&mm, lab.path.join("alias")).unwrap(),
            8 => {
                let old = lab.path.join("alias");
                fs::rename(&mm, &old).unwrap();
                symlink(&old, &mm).unwrap();
            }
            9 => fs::set_permissions(
                target.join("libexec/a22x-mm"),
                fs::Permissions::from_mode(0o700),
            )
            .unwrap(),
            10 => fs::write(
                lab.path.join(&pins::ADAPTER_READY[1..]),
                b"#!/usr/bin/python3\n",
            )
            .unwrap(),
            11 => write(&run.join(LOCK), b"uncertain", 0o600),
            12 => write(&run.join("a22x-ofono-native/prepared.v1"), b"", 0o600),
            13 => write(
                &lab.path.join("var/lib/a22x-ofono-native/active.v1"),
                b"",
                0o600,
            ),
            14 => fs::set_permissions(lab.path.join(CHOICE), fs::Permissions::from_mode(0o664))
                .unwrap(),
            _ => unreachable!(),
        };
        assert!(rt.execute(Action::Select).is_err(), "case {case}");
        lab.assert_unselected();
    }
}

#[test]
fn no_stale_permit_at_publication_boundary() {
    let changes = [
        "etc/a22x/runtime.json",
        "run/a22x/native-r.pins",
        "run/a22x/lib/a22x-volte/media-stock.json",
        "run/a22x/libexec/a22x-mm-launch",
        "run/a22x/libexec/a22x-ofono-ready",
        "run/a22x/native-r/bin/a22x-sim",
        "usr/lib/a22x/native-r/libexec/a22x-mm/a22x-modemd",
        "run/a22x-ofono-native/prepared.v1",
        "var/lib/a22x-sms/archive-pending.v1",
        "var/lib/a22x-sms/confirming.v1",
        "var/lib/a22x-mm-native/pending.operation",
        "var/lib/a22x-mm-native/inbox.v1/pending.inbox",
        "stage-mm-marker",
        "stage-other",
        "occupied-destination",
        "external-lock",
        "replace-preference",
        "replace-provider",
        "replace-selected-elf",
        "replace-staging-directory",
    ];
    for change in changes {
        let lab = Lab::new(Source::Package);
        let observed = Cell::new(false);
        let rt_action = |phase| {
            if phase == Phase::Publish {
                assert!(!observed.replace(true));
                let run = lab.path.join("run");
                assert!(!run.join(SELECTED).exists());
                let stage = fs::read_dir(&run)
                    .unwrap()
                    .filter_map(|out| out.ok())
                    .find(|f| {
                        f.file_name()
                            .as_encoded_bytes()
                            .starts_with(b".a22x-stage-")
                    })
                    .unwrap()
                    .path();
                match change {
                    "stage-mm-marker" => fs::write(stage.join(MM_NATIVE), b"0\n").unwrap(),
                    "stage-other" => write(&stage.join("x.py"), b"extra\n", 0o644),
                    "external-lock" => {
                        fs::rename(run.join(LOCK), run.join("held-lock")).unwrap();
                        write(&run.join(LOCK), b"", 0o600);
                    }
                    "replace-preference" => {
                        let input = lab.path.join(CHOICE);
                        fs::rename(&input, lab.path.join("old-choice")).unwrap();
                        write(&input, &lab.request, 0o600);
                    }
                    "replace-provider" => {
                        let input = lab.path.join(Source::Package.path()).join(MANIFEST);
                        let bytes = fs::read(&input).unwrap();
                        fs::rename(&input, lab.path.join("old-manifest")).unwrap();
                        write(&input, &bytes, 0o644);
                    }
                    "replace-selected-elf" => {
                        let input = stage.join(Role::Manager.entry());
                        let bytes = fs::read(&input).unwrap();
                        fs::rename(&input, lab.path.join("old-owner")).unwrap();
                        write(&input, &bytes, 0o755);
                    }
                    "replace-staging-directory" => {
                        fs::rename(&stage, run.join("original")).unwrap();
                        write(&stage.join("foreign"), b"unrelated\n", 0o644);
                    }
                    "occupied-destination" => {
                        write(&run.join(SELECTED).join("other"), b"owned\n", 0o644)
                    }
                    path => {
                        let key = lab.path.join(path);
                        write(&key, b"late-change\n", 0o600);
                        if path.contains("mm-native") {
                            fs::set_permissions(
                                lab.path.join("var/lib/a22x-mm-native"),
                                fs::Permissions::from_mode(0o700),
                            )
                            .unwrap();
                            fs::set_permissions(
                                key.parent().unwrap(),
                                fs::Permissions::from_mode(0o700),
                            )
                            .unwrap();
                        }
                    }
                }
            }
            yes(phase)
        };
        assert!(
            lab.runtime(&rt_action).execute(Action::Select).is_err(),
            "{change}"
        );
        assert!(observed.get());
        if change == "occupied-destination" {
            assert_eq!(fs::read(lab.selected("other")).unwrap(), b"owned\n");
        } else if change == "replace-staging-directory" {
            assert!(!lab.selected("").exists());
            assert!(
                fs::read_dir(lab.path.join("run"))
                    .unwrap()
                    .filter_map(|out| out.ok())
                    .any(|entry| fs::read(entry.path().join("foreign"))
                        .is_ok_and(|b| b == b"unrelated\n"))
            );
        } else {
            lab.assert_unselected()
        }
        if change == "external-lock" {
            assert!(
                fs::read(lab.path.join("run").join(LOCK))
                    .unwrap()
                    .is_empty()
            );
        }
    }
}

#[test]
fn incompatible_loader_library_or_embedded_interpreter() {
    let name = "lib/a22x-modem/a22x-callaudio";
    let good = fake(name, 5);
    assert!(elf::check(name, &good).is_ok());
    for bytes in [
        b"libpython".as_slice(),
        b"gi.repository",
        b"/usr/bin/python",
        b"python3",
    ] {
        let mut data = good.clone();
        data[880..880 + bytes.len()].copy_from_slice(bytes);
        assert!(elf::check(name, &data).is_err());
    }
    for (offset, mutate) in [
        (16, 0),
        (18, 1),
        (24, 0),
        (32, u64::MAX),
        (56, u64::MAX),
        (240, 1),
        (64 + 32, u64::MAX),
        (64 + 40, 0),
        (64 + 16, 7000),
        (320, 0),
        (320, 15),
        (320, 29),
        (320, 0x6fff_fefc),
        (328, u64::MAX),
        (344, 1),
        (328 + 16 * 3, u64::MAX),
        (328 + 16 * 4, u64::MAX),
        (673, 0),
    ] {
        let mut data = good.clone();
        put(&mut data, offset, mutate);
        assert!(elf::check(name, &data).is_err(), "bad offset {offset}");
    }
    for len in 0..good.len() {
        assert!(elf::check(name, &good[..len]).is_err());
    }
    let mut wrong = good.clone();
    wrong[673..687].copy_from_slice(b"libgio-2.0.so.");
    assert!(elf::check(name, &wrong).is_err());
    assert!(elf::check("unknown", &good).is_err());
}

#[test]
fn receipt_rejects_case_aliases_and_cross_source_fields() {
    let lab = Lab::new(Source::Boot);
    let list = pins::parse(&lab.pinfile).unwrap();
    let raw = String::from_utf8(lab.receipt.clone()).unwrap();
    for change in [
        raw.replace("native-r", "Native-R"),
        raw.replace("boot", "package"),
        raw.replace("a22x-selection-r1", "a22x-selection-v2"),
        raw.replace("true", "false"),
        raw.replace('{', r#"{"state":"selected","#),
        raw.replace("native-r", "legacy"),
        raw.replace("refuse", "boot"),
        raw.replace("mm_data_native", "mm_cs_multi"),
        raw.replace(list.boot().mm, list.package().unwrap().mm),
    ] {
        assert!(validate_receipt(change.as_bytes(), list).is_err());
    }
    for role in [Role::Manager, Role::Adapter] {
        let good = fake(role.entry(), 1);
        assert!(
            role.encode(&good, &"a".repeat(64), &"0".repeat(40))
                .is_err()
        );
        assert!(
            role.encode(&good, &"A".repeat(64), &"c".repeat(40))
                .is_err()
        );
        assert!(
            role.encode(b"#!", &"a".repeat(64), &"c".repeat(40))
                .is_err()
        );
        // The launcher and the packer of BOOT refuse the same sizes.
        let mut long = good;
        long.resize(6 << 20, 0);
        assert!(
            role.encode(&long, &"a".repeat(64), &"c".repeat(40))
                .is_ok()
        );
        long.push(0);
        assert!(
            role.encode(&long, &"a".repeat(64), &"c".repeat(40))
                .is_err()
        );
    }
}
