// SPDX-License-Identifier: GPL-2.0-or-later
//! Synthetic Debian tree. No instructions, credentials or production bytes.
use super::{
    ABSENT, Admission, BUNDLES, COUNT, DEFAULT, Intent, LAB, LABEL, Offline, Phase, Profile, Review,
};
use crate::{BOOT, PACKAGE, digest};
use crate::{Result, fixture};
use std::cell::{Cell, RefCell};
use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
#[path = "inert.rs"]
mod inert;
use inert::{Lab, provider, put};

const PREF: &str = "etc/a22x/runtime.json";
const STATUS: &str = "var/lib/dpkg/status";
const ACTIVE: &str = "run/a22x-selected";
const LOCK: &str = "run/a22x-selector.lock";
const PYTHON: &[u8] = b"{\"mode\":\"standalone\",\"source\":\"boot\",\"ofono\":true}\n";
const PRIOR: &[u8] = br#" {"source" : "boot", "ofono":false, "mode":"standalone"}
"#;

fn history(idx: usize) -> String {
    format!(
        "Package: hello\nStatus: install ok installed\n\nPackage: a22x-modem-userspace\nStatus: install ok installed\nVersion: {}-4~debian13\nArchitecture: arm64\n",
        BUNDLES[idx].version
    )
}

fn request(package: bool, profile: Profile, idx: usize) -> Vec<u8> {
    let item = &BUNDLES[idx];
    let mut text = String::from(r#"{"mode":"standalone""#);
    if package {
        write!(
            text,
            r#","source":"package","fallback":"refuse","manifest_sha256":"{}""#,
            item.manifest
        )
        .unwrap();
    } else {
        text.push_str(r#","source":"boot""#);
    }
    write!(
        text,
        r#","ofono":{}"#,
        matches!(
            profile,
            Profile::PythonBoth | Profile::Adapter | Profile::Pair
        )
    )
    .unwrap();
    if matches!(profile, Profile::Pair | Profile::Manager) {
        write!(
            text,
            r#","mm_native_sha256":"{}","mm_data_native":true,"mm_inbox_native":true"#,
            item.mm
        )
        .unwrap();
    }
    if matches!(profile, Profile::Pair | Profile::Adapter) {
        write!(text, r#","ofono_native_sha256":"{}""#, item.ofono).unwrap();
    }
    if profile == Profile::Pair {
        text.push_str(r#","mm_ofono_pair":true"#);
    }
    text.push_str("}\n");
    text.into_bytes()
}

#[derive(Default)]
struct Gate {
    phases: RefCell<Vec<(Phase, Profile, Profile)>>,
    reject: Cell<Option<Phase>>,
    changed: Cell<Option<Phase>>,
    stopped: Cell<bool>,
}
impl Admission for Gate {
    fn check(&self, intent: &Intent<'_>) -> Result<[u8; 32]> {
        self.phases
            .borrow_mut()
            .push((intent.phase, intent.running, intent.target));
        if self.reject.get() == Some(intent.phase) {
            return Err("synthetic-conflict");
        }
        if matches!(
            intent.running,
            Profile::Adapter | Profile::Pair | Profile::Manager
        ) && !self.stopped.get()
        {
            return Err("unretired-owner");
        }
        if intent.target == Profile::Pair {
            assert_eq!(intent.target_manifest, BUNDLES[1].manifest);
            assert_eq!(intent.mm, Some(BUNDLES[1].mm));
            assert_eq!(intent.ofono, Some(BUNDLES[1].ofono));
        }
        Ok(if self.changed.get() == Some(intent.phase) {
            [2; 32]
        } else {
            [1; 32]
        })
    }
}

impl Lab {
    fn install(boot: usize, prior: Option<(&[u8], u32)>) -> Self {
        let lab = Self::new();
        let base = &BUNDLES[boot];
        provider(
            &lab.0.join(BOOT),
            base.version,
            if boot == 0 { "0.1.8" } else { "0.1.9" },
        );
        provider(&lab.0.join(PACKAGE), BUNDLES[1].version, "0.1.9");
        put(lab.0.join(LAB), LABEL, 0o600);
        put(
            lab.0.join(".a22x-selector-fixture"),
            b"synthetic-selector-inbox-v2\n",
            0o600,
        );
        put(lab.0.join(DEFAULT), PYTHON, 0o644);
        put(lab.0.join(COUNT), b"1\n", 0o600);
        put(lab.0.join(STATUS), history(1), 0o644);
        for file in ["lock-frontend", "lock"] {
            put(lab.0.join("var/lib/dpkg").join(file), b"", 0o640);
        }
        fs::create_dir(lab.0.join("etc")).unwrap();
        if let Some((bytes, mode)) = prior {
            put(lab.0.join(PREF), bytes, mode);
        }
        fixture(&lab.0, base.manifest, false).unwrap();
        lab
    }
    fn cold(&self, serial: u8, boot: usize) -> Result<Vec<u8>> {
        for name in [ACTIVE, LOCK] {
            let path = self.0.join(name);
            fs::rename(&path, path.with_extension(format!("prior-{serial}"))).unwrap();
        }
        fixture(&self.0, BUNDLES[boot].manifest, false)
    }
    fn offline<'a>(&self, boot: usize, gate: &'a dyn Admission) -> Offline<'a> {
        Offline::open(&self.0, BUNDLES[boot].manifest, gate).unwrap()
    }
    fn stable(&self) -> Vec<(u64, i64, i64, Vec<u8>)> {
        [LOCK, "run/a22x-selected/selection.json", COUNT]
            .map(|name| {
                let path = self.0.join(name);
                let meta = path.metadata().unwrap();
                (
                    meta.ino(),
                    meta.ctime(),
                    meta.ctime_nsec(),
                    fs::read(path).unwrap(),
                )
            })
            .to_vec()
    }
}
fn apply(runtime: &Offline<'_>, review: &Review) {
    runtime.apply(&review.bytes, &review.sha256).unwrap();
}

#[test]
fn inert_manifests() {
    let lab = Lab::new();
    let old = provider(&lab.0.join(BOOT), "0.2.1+rust.12", "0.1.8");
    let new = provider(&lab.0.join(PACKAGE), "0.2.1+rust.13", "0.1.9");
    for (pins, item) in [old, new.clone()].iter().zip(&BUNDLES) {
        assert_eq!(
            pins.each_ref().map(String::as_str),
            [item.manifest, item.mm, item.ofono]
        );
    }
    assert!(crate::pair::allowed(
        "0.2.1+rust.13",
        &new[0],
        &new[1],
        Some(&new[2])
    ));
}

#[test]
fn typed_request_cannot_promote_an_unpaired_choice() {
    use super::{Fallback, Request, Source};
    use crate::Choice;
    let lab = Lab::install(1, None);
    let gate = Gate::default();
    let runtime = lab.offline(1, &gate);
    let row = &BUNDLES[1];
    let package = Source::Package {
        version: row.version,
        manifest: row.manifest,
        fallback: Fallback::Refuse,
    };
    for (source, is_package) in [(Source::Boot, false), (package, true)] {
        for profile in [
            Profile::PythonMm,
            Profile::PythonBoth,
            Profile::Adapter,
            Profile::Manager,
            Profile::Pair,
        ] {
            for mm in [None, Some(row.mm)] {
                for ofono in [None, Some(row.ofono)] {
                    let request_body = Request {
                        source,
                        profile,
                        mm,
                        ofono,
                    };
                    let encoded = runtime.preference(request_body);
                    let enabled = matches!(
                        profile,
                        Profile::Pair | Profile::PythonBoth | Profile::Adapter
                    );
                    let valid = Profile::new(mm.is_some(), ofono.is_some(), enabled) == profile;
                    if !valid {
                        assert_eq!(encoded, Err("wrong-components"));
                        continue;
                    }
                    let bytes = encoded.unwrap();
                    let canonical = std::str::from_utf8(&bytes).unwrap();
                    let record = canonical
                        .strip_prefix('{')
                        .unwrap()
                        .strip_suffix("}\n")
                        .unwrap();
                    assert!(record.split(',').is_sorted());
                    assert_eq!(
                        Choice::parse(&bytes),
                        Choice::parse(&request(is_package, profile, 1))
                    );
                    assert!(runtime.dry_run(ABSENT, &bytes).is_ok());
                }
            }
        }
    }
    let combined = Request {
        source: package,
        profile: Profile::Pair,
        mm: Some(row.mm),
        ofono: Some(row.ofono),
    };
    for descriptor in [
        Request {
            mm: Some(BUNDLES[0].mm),
            ..combined
        },
        Request {
            ofono: Some(BUNDLES[0].ofono),
            ..combined
        },
        Request {
            source: Source::Package {
                version: row.version,
                manifest: row.manifest,
                fallback: Fallback::Boot,
            },
            ..combined
        },
        Request {
            source: Source::Package {
                version: BUNDLES[0].version,
                manifest: row.manifest,
                fallback: Fallback::Refuse,
            },
            ..combined
        },
    ] {
        assert!(runtime.preference(descriptor).is_err());
    }
    assert!(!lab.0.join("etc/a22x").exists());
}

#[test]
fn explicit_transition_and_reviewed_restore() {
    for (boot, package) in [(0, true), (1, false), (1, true)] {
        for previous in [None, Some((PRIOR, 0o600)), Some((PRIOR, 0o644))] {
            let lab = Lab::install(boot, previous);
            let gate = Gate::default();
            let runtime = lab.offline(boot, &gate);
            let before = runtime.inspect().unwrap();
            let old = lab.stable();
            let desired = request(package, Profile::Pair, 1);
            let review = runtime
                .dry_run(&before.preference_sha256, &desired)
                .unwrap();
            assert_eq!(before, runtime.inspect().unwrap());
            assert_eq!(lab.0.join("etc/a22x").exists(), previous.is_some());
            apply(&runtime, &review);
            let events = gate.phases.borrow().clone();
            assert_eq!(
                events,
                [Phase::Review, Phase::Commit, Phase::Publish].map(|phase| (
                    phase,
                    before.running,
                    Profile::Pair
                ))
            );
            assert_eq!(lab.stable(), old);
            assert_eq!(runtime.inspect().unwrap().running, before.running);
            assert_eq!(fs::read(lab.0.join(PREF)).unwrap(), desired);
            assert_eq!(lab.0.join(PREF).metadata().unwrap().mode() & 0o7777, 0o600);
            assert!(runtime.apply(&review.bytes, &review.sha256).is_err());
            lab.cold(1, boot).unwrap();
            assert_eq!(runtime.inspect().unwrap().running, Profile::Pair);
            assert_eq!(
                runtime.restore(&review.bytes, &review.sha256),
                Err("unretired-owner")
            );
            gate.stopped.set(true);
            let paired = lab.stable();
            let restore = runtime.restore(&review.bytes, &review.sha256).unwrap();
            assert_eq!(fs::read(lab.0.join(PREF)).unwrap(), desired);
            apply(&runtime, &restore);
            assert_eq!(lab.stable(), paired);
            let path = lab.0.join(PREF);
            if let Some((bytes, mode)) = previous {
                assert_eq!(fs::read(&path).unwrap(), bytes);
                assert_eq!(path.metadata().unwrap().mode() & 0o7777, mode);
            } else {
                assert!(!path.exists());
            }
            lab.cold(2, boot).unwrap();
            assert_eq!(runtime.inspect().unwrap(), before);
            assert_eq!(fs::read(lab.0.join(COUNT)).unwrap(), b"1\n");
        }
    }
}

#[test]
fn changed_admission_never_publishes() {
    for prior in [None, Some((PRIOR, 0o644))] {
        let lab = Lab::install(0, prior);
        let gate = Gate::default();
        let runtime = lab.offline(0, &gate);
        let live = runtime.inspect().unwrap();
        let before = lab.stable();
        let review = runtime
            .dry_run(&live.preference_sha256, &request(true, Profile::Pair, 1))
            .unwrap();
        for phase in [Phase::Commit, Phase::Publish] {
            gate.reject.set(Some(phase));
            assert_eq!(
                runtime.apply(&review.bytes, &review.sha256),
                Err("synthetic-conflict")
            );
            gate.reject.set(None);
            gate.changed.set(Some(phase));
            assert_eq!(
                runtime.apply(&review.bytes, &review.sha256),
                Err("plan-changed")
            );
            gate.changed.set(None);
            assert_eq!(lab.stable(), before);
            assert_eq!(runtime.inspect().unwrap(), live);
            let etc = lab.0.join("etc");
            assert_eq!(
                etc.read_dir().unwrap().count(),
                usize::from(prior.is_some())
            );
            if prior.is_some() {
                assert_eq!(etc.join("a22x").read_dir().unwrap().count(), 1);
            }
        }
    }
}
#[test]
fn rejects_stale_packages_requests_and_plans() {
    let lab = Lab::install(0, None);
    let gate = Gate::default();
    let runtime = lab.offline(0, &gate);
    let desired = request(true, Profile::Pair, 1);
    let live = lab.stable();
    let review = runtime.dry_run(ABSENT, &desired).unwrap();
    let apply = || runtime.apply(&review.bytes, &review.sha256);
    let valid = history(1);
    for status in [
        history(0),
        String::from("Package: hello\n"),
        valid.replace("arm64", "all"),
        valid.replace("ok installed", "ok unpacked"),
        format!("{valid}\n{valid}"),
        format!("{valid}\nPackage: a22x-modemd-native\nStatus: deinstall ok config-files\n"),
        format!("{valid}Version: 0.2.1+rust.13-4~debian13\n"),
        format!("{valid}architecture: arm64\n"),
    ] {
        put(lab.0.join(STATUS), status, 0o644);
        assert!(apply().is_err());
    }
    put(lab.0.join(STATUS), valid, 0o644);
    for path in [
        "libexec/a22x-ofono/component.json",
        "libexec/a22x-mm/component.json",
        "libexec/a22x-ofono/a22x-ofono-owner",
        "libexec/a22x-mm/a22x-modemd",
        "bin/a22x-sim",
        "runtime.json",
    ] {
        let full = lab.0.join(PACKAGE).join(path);
        let saved = fs::read(&full).unwrap();
        fs::write(&full, b"changed").unwrap();
        assert!(apply().is_err());
        fs::write(full, saved).unwrap();
    }
    for count in ["", "3", "?", "11", "1\n\n", "2\n"] {
        put(lab.0.join(COUNT), count, 0o600);
        assert!(apply().is_err());
    }
    put(lab.0.join(COUNT), b"1\n", 0o600);
    let data = String::from_utf8(desired.clone()).unwrap();
    for invalid in [
        data.replace("refuse", "boot"),
        data.replace("true", "false"),
        data.replace(r#""mm_ofono_pair":true"#, r#""mm_ofono_pair":1"#),
        data.replace(r#","mm_ofono_pair":true"#, ""),
        data.replace('{', r#"{"mm_ofono_pai\u0072":true,"#),
        data.replace('{', r#"{"mm_mode_read":true,"#),
        data.replace('{', r#"{"mm_cs_multi":true,"#),
        data.replace(BUNDLES[1].mm, BUNDLES[0].mm),
        data.replace(BUNDLES[1].ofono, BUNDLES[0].ofono),
    ] {
        assert!(runtime.dry_run(ABSENT, invalid.as_bytes()).is_err());
    }
    assert!(
        runtime
            .dry_run(ABSENT, &request(false, Profile::Manager, 0))
            .is_err()
    );
    let json = std::str::from_utf8(&review.bytes).unwrap();
    for altered in [
        json.replace('{', r#"{"extra":true,"#),
        json.replace("rust.13", "rust.12"),
        json.replace("600-", "444-"),
        json.trim().to_owned(),
        json.replace("0-\"", "0-01\""),
    ] {
        let pin = digest(altered.as_bytes()).unwrap();
        assert!(runtime.apply(altered.as_bytes(), &pin).is_err());
        assert!(runtime.restore(altered.as_bytes(), &pin).is_err());
    }
    assert!(runtime.apply(&review.bytes, &"0".repeat(64)).is_err());
    assert_eq!(
        lab.stable().iter().take(2).collect::<Vec<_>>(),
        live.iter().take(2).collect::<Vec<_>>()
    );
    assert!(!lab.0.join("etc/a22x").exists());
    put(lab.0.join(PREF), PRIOR, 0o644);
    assert_eq!(apply(), Err("stale-choice"));
    assert_eq!(fs::read(lab.0.join(PREF)).unwrap(), PRIOR);
}

#[test]
fn journals_and_leftover_markers_block_changes() {
    let lab = Lab::install(0, None);
    let gate = Gate::default();
    let runtime = lab.offline(0, &gate);
    let review = runtime
        .dry_run(ABSENT, &request(true, Profile::Pair, 1))
        .unwrap();
    for dir in ["var/lib/a22x-mm-native", "var/lib/a22x-mm-native/inbox.v1"] {
        let path = lab.0.join(dir);
        fs::create_dir(&path).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    for path in [
        "var/lib/a22x-mm-native/pending.empty",
        "var/lib/a22x-mm-native/inbox.v1/unexpected",
        "var/lib/a22x-sms/confirming.v1",
        "var/lib/a22x-sms/archive-pending.v1",
        "run/a22x-ofono-native/prepared.v1",
        "var/lib/a22x-ofono-native/active.v1",
        "usr/lib/a22x/mm.ofono.pair",
        "usr/lib/a22x/mm.native",
        "usr/lib/a22x/ofono.enabled",
        "usr/lib/a22x/mm.mode.read",
        "usr/lib/a22x/mm.cs.multi",
    ] {
        let path = lab.0.join(path);
        put(&path, b"", 0o600);
        assert!(runtime.apply(&review.bytes, &review.sha256).is_err());
        assert!(!lab.0.join(PREF).exists());
        assert_eq!(fs::read(&path).unwrap(), b"");
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink("not-present", &path).unwrap();
        assert!(runtime.apply(&review.bytes, &review.sha256).is_err());
        assert!(path.is_symlink());
        fs::remove_file(path).unwrap();
    }
    apply(&runtime, &review);
    lab.cold(1, 0).unwrap();
    gate.stopped.set(true);
    let restore = runtime.restore(&review.bytes, &review.sha256).unwrap();
    for name in [
        "mm.native",
        "mm.inbox.native",
        "mm.data.native",
        "ofono.enabled",
        "ofono.native",
    ] {
        let marker = lab.0.join(ACTIVE).join(name);
        for (contents, mode) in [("0\n", 0o644), ("1", 0o644), ("1\n", 0o600)] {
            put(&marker, contents, mode);
            assert!(runtime.apply(&restore.bytes, &restore.sha256).is_err());
            assert!(lab.0.join(PREF).exists());
        }
        fs::remove_file(&marker).unwrap();
        assert!(runtime.inspect().is_err());
        put(&marker, b"1\n", 0o644);
    }
    apply(&runtime, &restore);
}

#[test]
fn retained_snapshot_survives_safe_package_rollback() {
    let lab = Lab::install(0, None);
    let gate = Gate::default();
    let runtime = lab.offline(0, &gate);
    let initial = lab.stable();
    let target = request(true, Profile::Pair, 1);
    let plan = runtime.dry_run(ABSENT, &target).unwrap();
    apply(&runtime, &plan);
    assert_eq!(initial, lab.stable());
    lab.cold(1, 0).unwrap();
    let live = lab.stable();
    let active = runtime.inspect().unwrap();
    assert_eq!(active.running, Profile::Pair);
    gate.stopped.set(true);
    let safe = runtime.dry_run(&active.preference_sha256, PYTHON).unwrap();
    apply(&runtime, &safe);
    assert_eq!(live, lab.stable());
    lab.cold(2, 0).unwrap();
    let safe_state = runtime.inspect().unwrap();
    assert_eq!(safe_state.running, Profile::PythonBoth);
    let live = lab.stable();
    provider(&lab.0.join(PACKAGE), BUNDLES[0].version, "0.1.8");
    put(lab.0.join(STATUS), history(0), 0o644);
    assert_eq!(
        runtime.restore(&safe.bytes, &safe.sha256),
        Err("manifest-digest")
    );
    assert!(
        runtime
            .dry_run(
                &safe_state.preference_sha256,
                &request(true, Profile::Manager, 0)
            )
            .is_err()
    );
    let previous = runtime
        .dry_run(
            &safe_state.preference_sha256,
            &request(true, Profile::Adapter, 0),
        )
        .unwrap();
    apply(&runtime, &previous);
    assert_eq!(live, lab.stable());
    lab.cold(3, 0).unwrap();
    assert_eq!(runtime.inspect().unwrap().running, Profile::Adapter);
    assert_eq!(fs::read(lab.0.join(COUNT)).unwrap(), b"1\n");
}

#[test]
fn rejects_aliases_and_external_locks() {
    use std::os::fd::AsRawFd;
    let lab = Lab::install(0, Some((PRIOR, 0o644)));
    let gate = Gate::default();
    let runtime = lab.offline(0, &gate);
    let initial = runtime.inspect().unwrap();
    let review = runtime
        .dry_run(&initial.preference_sha256, &request(true, Profile::Pair, 1))
        .unwrap();
    let apply = || runtime.apply(&review.bytes, &review.sha256);
    let path = lab.0.join(PREF);
    let sibling = lab.0.join("mirror");
    fs::hard_link(&path, &sibling).unwrap();
    assert_eq!(apply(), Err("aliased-file"));
    fs::remove_file(&sibling).unwrap();
    fs::rename(&path, &sibling).unwrap();
    std::os::unix::fs::symlink(&sibling, &path).unwrap();
    assert!(apply().is_err());
    assert_eq!(fs::read(&sibling).unwrap(), PRIOR);
    fs::remove_file(&path).unwrap();
    fs::rename(&sibling, &path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    assert_eq!(apply(), Err("bad-preference-mode"));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    for dir in ["etc", "etc/a22x", "var", "var/lib", "var/lib/dpkg"] {
        let path = lab.0.join(dir);
        fs::rename(&path, &sibling).unwrap();
        std::os::unix::fs::symlink(&sibling, &path).unwrap();
        assert!(apply().is_err());
        fs::remove_file(&path).unwrap();
        fs::rename(&sibling, path).unwrap();
    }
    let guard = fs::File::open(lab.0.join("etc")).unwrap();
    guard.try_lock().unwrap();
    assert_eq!(apply(), Err("selection-busy"));
    drop(guard);
    for name in ["lock-frontend", "lock"] {
        let file = fs::OpenOptions::new()
            .write(true)
            .open(lab.0.join("var/lib/dpkg").join(name))
            .unwrap();
        // SAFETY: this POSIX write lock is scoped to an empty synthetic file.
        let rc = unsafe { libc::lockf(file.as_raw_fd(), libc::F_TLOCK, 0) };
        assert_eq!(rc, 0);
        assert_eq!(apply(), Err("package-manager-busy"));
        drop(file);
    }
    assert_eq!(runtime.inspect().unwrap(), initial);
    fs::remove_file(lab.0.join(LAB)).unwrap();
    assert!(apply().is_err());
    assert!(Offline::open(&lab.0, BUNDLES[0].manifest, &gate).is_err());
    assert_eq!(fs::read(path).unwrap(), PRIOR);
}

#[test]
fn publish_rechecks_data_after_fresh_approval() {
    struct Change(PathBuf);
    impl Admission for Change {
        fn check(&self, intent: &Intent<'_>) -> Result<[u8; 32]> {
            if intent.phase == Phase::Publish {
                put(&self.0, b"changed\n", 0o644);
            }
            Ok([1; 32])
        }
    }
    for path in [
        "run/a22x-selected/ofono.enabled",
        "run/a22x/standalone.json",
        "usr/lib/a22x/libexec/a22x-mm/component.json",
        "usr/lib/a22x/libexec/a22x-ofono/component.json",
        "var/lib/a22x-sms/confirming.v1",
        STATUS,
        COUNT,
    ] {
        let lab = Lab::install(0, None);
        let guard = Change(lab.0.join(path));
        let runtime = lab.offline(0, &guard);
        let plan = runtime
            .dry_run(ABSENT, &request(true, Profile::Pair, 1))
            .unwrap();
        assert!(runtime.apply(&plan.bytes, &plan.sha256).is_err(), "{path}");
        assert_eq!(lab.0.join("etc").read_dir().unwrap().count(), 0);
    }
}

#[test]
fn removed_or_moved_pins_are_not_verified() {
    let lab = Lab::install(1, None);
    let gate = Gate::default();
    let runtime = lab.offline(1, &gate);
    for profile in [
        Profile::PythonMm,
        Profile::PythonBoth,
        Profile::Manager,
        Profile::Adapter,
        Profile::Pair,
    ] {
        let bytes = request(false, profile, 1);
        let review = runtime.dry_run(ABSENT, &bytes).unwrap();
        apply(&runtime, &review);
        assert_eq!(runtime.inspect().unwrap().running, Profile::PythonBoth);
        let reverse = runtime.restore(&review.bytes, &review.sha256).unwrap();
        apply(&runtime, &reverse);
        assert!(!lab.0.join(PREF).exists());
    }
    let review = runtime
        .dry_run(ABSENT, &request(false, Profile::Pair, 1))
        .unwrap();
    put(lab.0.join(DEFAULT), PRIOR, 0o644);
    assert_eq!(
        runtime.apply(&review.bytes, &review.sha256),
        Err("plan-changed")
    );
    put(lab.0.join(DEFAULT), PYTHON, 0o644);
    put(lab.0.join(LOCK), b"1", 0o600);
    assert_eq!(
        runtime.apply(&review.bytes, &review.sha256),
        Err("selection-receipt")
    );
    assert!(!lab.0.join(PREF).exists());
}
