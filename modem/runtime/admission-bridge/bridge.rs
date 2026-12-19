// SPDX-License-Identifier: GPL-2.0-or-later
//! Independently built adapter between two Rust crates for synthetic tests.
use a22x_admission_native as facts;
use a22x_selector::next_boot as next;

pub struct Bridge<F>(pub F);

fn phase(value: next::Phase) -> facts::Phase {
    match value {
        next::Phase::Review => facts::Phase::Review,
        next::Phase::Commit => facts::Phase::Commit,
        next::Phase::Publish => facts::Phase::Publish,
    }
}
fn profile(value: next::Profile) -> facts::Profile {
    match value {
        next::Profile::PythonMm => facts::Profile::PythonMm,
        next::Profile::PythonBoth => facts::Profile::PythonBoth,
        next::Profile::Adapter => facts::Profile::Adapter,
        next::Profile::Manager => facts::Profile::Manager,
        next::Profile::Pair => facts::Profile::Pair,
    }
}

impl<'a, F> next::Admission for Bridge<F>
where
    F: Fn(&facts::Intent<'_>) -> facts::Result<facts::Snapshot<'a>>,
{
    fn check(&self, intent: &next::Intent<'_>) -> facts::Result<facts::Digest> {
        let asked = facts::Intent {
            phase: phase(intent.phase),
            running: profile(intent.running),
            target: profile(intent.target),
            boot_pin: intent.boot_pin,
            running_receipt: intent.running_receipt,
            target_manifest: intent.target_manifest,
            mm: intent.mm,
            ofono: intent.ofono,
        };
        let observed = (self.0)(&asked)?;
        facts::evaluate(&asked, observed)
    }
}

#[path = "../selector-native/src/inert.rs"]
mod inert;
mod selected;
#[allow(dead_code)]
#[path = "../admission-native/tests/support/mod.rs"]
mod support;
use inert::{Lab, provider, put};
use next::fingerprint as digest;
use next::{Fallback, Offline, Profile, Request, Source};
use std::cell::{Cell, RefCell};
use std::fs;
const LIVE: &str = "run/a22x-selected/selection.json";
const PREF: &str = "etc/a22x/runtime.json";
const ATTEMPTS: &str = "var/lib/a22x-modem/attempts";
const SAFE: &str = "5bbeb626f14a4f02e1b6e1ff787c0884776c01f0ea0fa2451b34716b6f8db115";

fn setup() -> Lab {
    let lab = Lab::new();
    let boot = provider(&lab.0.join("run/a22x"), "0.2.1+rust.12", "0.1.8");
    let package = provider(&lab.0.join("usr/lib/a22x"), "0.2.1+rust.13", "0.1.9");
    assert_eq!(boot[0], SAFE);
    assert_eq!(
        package,
        [support::MANIFEST, support::MANAGER, support::ADAPTER]
    );
    put(
        lab.0.join(".a22x-next-boot-fixture"),
        b"synthetic preference handover v1\n",
        0o600,
    );
    put(
        lab.0.join(".a22x-selector-fixture"),
        b"synthetic-selector-inbox-v2\n",
        0o600,
    );
    put(
        lab.0.join("run/a22x/standalone.json"),
        b"{\"mode\":\"standalone\",\"source\":\"boot\",\"ofono\":true}\n",
        0o644,
    );
    put(lab.0.join(ATTEMPTS), b"1\n", 0o600);
    put(lab.0.join("var/lib/dpkg/status"),b"Package: a22x-modem-userspace\nArchitecture: arm64\nStatus: install ok installed\nVersion: 0.2.1+rust.13-4~debian13\n",0o644);
    for name in ["lock-frontend", "lock"] {
        put(lab.0.join("var/lib/dpkg").join(name), b"", 0o640);
    }
    fs::create_dir(lab.0.join("etc")).unwrap();
    a22x_selector::fixture(&lab.0, SAFE, false).unwrap();
    lab
}
fn cold(lab: &Lab, n: usize) {
    for name in ["run/a22x-selected", "run/a22x-selector.lock"] {
        let path = lab.0.join(name);
        fs::rename(&path, path.with_extension(format!("saved-{n}"))).unwrap();
    }
    a22x_selector::fixture(&lab.0, SAFE, false).unwrap();
}
fn pair() -> Request<'static> {
    Request {
        source: Source::Package {
            version: "0.2.1+rust.13",
            manifest: support::MANIFEST,
            fallback: Fallback::Refuse,
        },
        profile: Profile::Pair,
        mm: Some(support::MANAGER),
        ofono: Some(support::ADAPTER),
    }
}

fn digest_receipt(lab: &Lab) -> String {
    digest(&fs::read(lab.0.join(LIVE)).unwrap()).unwrap()
}

fn to_pair(receipt: &str) -> facts::Snapshot<'_> {
    let mut snap = support::snapshot(facts::Profile::PythonBoth, facts::Profile::Pair);
    snap.observed.boot_pin = SAFE;
    snap.observed.running_receipt = receipt;
    support::debian(&mut snap.host);
    snap.host.manager.unit.active = "active";
    snap.host.manager.unit.main_pid = support::MM.pid;
    snap.host.mm_owner = facts::Name::Taken(support::MM);
    snap
}

fn to_safe(receipt: &str) -> facts::Snapshot<'_> {
    let mut snap = support::snapshot(facts::Profile::Pair, facts::Profile::PythonBoth);
    snap.observed.boot_pin = SAFE;
    snap.observed.running_receipt = receipt;
    snap.observed.target_manifest = SAFE;
    snap.versions.userspace = "0.2.1+rust.12";
    snap.retired.adapter.as_mut().unwrap().receipt = receipt;
    snap.retired.manager.as_mut().unwrap().receipt = receipt;
    support::debian(&mut snap.host);
    snap
}

fn sample<'a>(mut row: facts::Snapshot<'a>, phase: facts::Phase) -> facts::Snapshot<'a> {
    row.observed.phase = phase;
    row
}

fn stopped(mut row: facts::Snapshot<'_>) -> facts::Snapshot<'_> {
    row.host.manager.unit.active = "inactive";
    row.host.manager.unit.main_pid = 0;
    row.host.mm_owner = facts::Name::Free;
    row
}

#[test]
fn live_python_plan_and_stopped_pair_handover_are_distinct() {
    let lab = setup();
    let first = digest_receipt(&lab);
    let from = to_pair(&first);
    let calls = RefCell::new(Vec::new());
    let admission = Bridge(|asked: &facts::Intent<'_>| {
        calls.borrow_mut().push(asked.phase);
        Ok(sample(from, asked.phase))
    });
    let runtime = Offline::open(&lab.0, SAFE, &admission).unwrap();
    let raw = runtime.preference(pair()).unwrap();
    let plan = runtime.dry_run("absent", &raw).unwrap();
    assert!(!lab.0.join(PREF).exists());
    runtime.apply(&plan.bytes, &plan.sha256).unwrap();
    assert_eq!(
        *calls.borrow(),
        [
            facts::Phase::Review,
            facts::Phase::Commit,
            facts::Phase::Publish
        ]
    );
    assert_eq!(digest_receipt(&lab), first);
    assert_eq!(fs::read(lab.0.join(PREF)).unwrap(), raw);
    assert!(facts::handover(&from.observed, from).is_err());
    let free = stopped(from);
    let approval = facts::evaluate(&free.observed, free).unwrap();
    let transfer = facts::handover(&free.observed, free).unwrap();
    assert_ne!(approval, transfer);
    cold(&lab, 1);
    let second = digest_receipt(&lab);
    assert_ne!(first, second);
    assert_eq!(runtime.inspect().unwrap().running, Profile::Pair);
    let back = to_safe(&second);
    let reverse = Bridge(|asked: &facts::Intent<'_>| Ok(sample(back, asked.phase)));
    let paired = Offline::open(&lab.0, SAFE, &reverse).unwrap();
    let restore = paired.restore(&plan.bytes, &plan.sha256).unwrap();
    assert_eq!(fs::read(lab.0.join(PREF)).unwrap(), raw);
    paired.apply(&restore.bytes, &restore.sha256).unwrap();
    assert!(!lab.0.join(PREF).exists());
    assert_eq!(digest_receipt(&lab), second);
    assert!(facts::handover(&back.observed, back).is_ok());
    cold(&lab, 2);
    assert_eq!(digest_receipt(&lab), first);
    assert_eq!(fs::read(lab.0.join(ATTEMPTS)).unwrap(), b"1\n");
}

#[test]
fn late_owner_guard_and_revalidation_fail_before_the_rename() {
    let lab = setup();
    let receipt = digest_receipt(&lab);
    let proposed = to_pair(&receipt);
    let measured = Cell::new(proposed);
    let active_phase = Cell::new(facts::Phase::Publish);
    let admission = Bridge(|asked: &facts::Intent<'_>| {
        let source = if asked.phase == active_phase.get() {
            measured.get()
        } else {
            proposed
        };
        Ok(sample(source, asked.phase))
    });
    let runtime = Offline::open(&lab.0, SAFE, &admission).unwrap();
    let raw = runtime.preference(pair()).unwrap();
    let plan = runtime.dry_run("absent", &raw).unwrap();
    for phase in [
        facts::Phase::Review,
        facts::Phase::Commit,
        facts::Phase::Publish,
    ] {
        active_phase.set(phase);
        for case in 0..15 {
            let mut row = proposed;
            let h = &mut row.host;
            match case {
                0 => h.mm_owner = facts::Name::Free,
                1 => h.manager.unit.main_pid += 1,
                2 => {
                    h.mm_owner = facts::Name::Taken(facts::Owner {
                        uid: 23456,
                        ..support::MM
                    })
                }
                3 => h.ofono_owner = facts::Name::Taken(support::OFONO),
                4 => h.guards.prepared = facts::Mark::Present,
                5 => h.guards.active = facts::Mark::Unknown,
                6 => h.guards.inbox_entry = facts::Mark::Present,
                7 => h.manager.unit.control_pid = 41,
                8 => row.observed.target_manifest = support::OTHER,
                9 => row.observed.mm = Some(support::PIN),
                10 => row.observed.ofono = None,
                11 => h.stock.manager_activatable = None,
                12 => h.inventory.policy.measured = [1; 32],
                13 => row.attempts = None,
                14 => h.store.writer_hash = support::OTHER,
                _ => unreachable!(),
            }
            measured.set(row);
            if phase == facts::Phase::Review {
                assert!(runtime.dry_run("absent", &raw).is_err(), "review {case}");
            } else {
                assert!(
                    runtime.apply(&plan.bytes, &plan.sha256).is_err(),
                    "{phase:?} {case}"
                );
            }
            assert_eq!(digest_receipt(&lab), receipt);
            assert!(!lab.0.join(PREF).exists());
        }
    }
    active_phase.set(facts::Phase::Publish);
    measured.set(stopped(proposed));
    assert_eq!(
        runtime.apply(&plan.bytes, &plan.sha256),
        Err("plan-changed")
    );
    assert!(!lab.0.join(PREF).exists());
}

#[test]
fn no_return_without_independent_retirement_and_clean_journals() {
    let lab = setup();
    let first = digest_receipt(&lab);
    let from = stopped(to_pair(&first));
    let ok = Bridge(|asked: &facts::Intent<'_>| Ok(sample(from, asked.phase)));
    let runtime = Offline::open(&lab.0, SAFE, &ok).unwrap();
    let raw = runtime.preference(pair()).unwrap();
    let plan = runtime.dry_run("absent", &raw).unwrap();
    runtime.apply(&plan.bytes, &plan.sha256).unwrap();
    assert!(facts::handover(&from.observed, from).is_ok());
    cold(&lab, 1);
    let second = digest_receipt(&lab);
    let reported = to_safe(&second);
    let measured = Cell::new(reported);
    let gate = Bridge(|asked: &facts::Intent<'_>| Ok(sample(measured.get(), asked.phase)));
    let paired = Offline::open(&lab.0, SAFE, &gate).unwrap();
    let restore = paired.restore(&plan.bytes, &plan.sha256).unwrap();
    for variant in 0..12 {
        let mut row = reported;
        match variant {
            0 => row.retired.adapter = None,
            1 => row.retired.manager = None,
            2 => row.retired.adapter.as_mut().unwrap().ordinal = 21,
            3 => row.retired.manager.as_mut().unwrap().uncertain = Some(1),
            4 => row.retired.adapter.as_mut().unwrap().pending = None,
            5 => row.retired.run_ns = Some([41, 42]),
            6 => row.retired.generations = Some([101, 0]),
            7 => row.retired.manager.as_mut().unwrap().receipt = &first,
            8 => row.host.guards.archive_pending = facts::Mark::Present,
            9 => row.host.mm_owner = facts::Name::Taken(support::MM),
            10 => row.host.ofono_owner = facts::Name::Taken(support::OFONO),
            11 => row.retired.adapter.as_mut().unwrap().restarts = 1,
            _ => unreachable!(),
        }
        measured.set(row);
        assert!(
            facts::handover(&row.observed, row).is_err(),
            "handover {variant}"
        );
        assert!(
            paired.apply(&restore.bytes, &restore.sha256).is_err(),
            "restore {variant}"
        );
        assert_eq!(fs::read(lab.0.join(PREF)).unwrap(), raw);
        assert_eq!(digest_receipt(&lab), second);
    }
    let mut changed = reported;
    changed.retired.generations = Some([101, 103]);
    measured.set(changed);
    assert_eq!(
        paired.apply(&restore.bytes, &restore.sha256),
        Err("plan-changed")
    );
    measured.set(reported);
    paired.apply(&restore.bytes, &restore.sha256).unwrap();
    assert!(!lab.0.join(PREF).exists());
}
