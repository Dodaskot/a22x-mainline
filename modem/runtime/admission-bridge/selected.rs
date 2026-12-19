// SPDX-License-Identifier: GPL-2.0-or-later
//! Bind the synthetic active claim to the independently verified selector tree.
//! No calls to IPC, no service execution and no command dispatch.
use super::{
    Bridge, Lab, Offline, PREF, Profile, SAFE, cold, digest, digest_receipt, facts, fs, pair, put,
    sample, setup, stopped, support, to_pair,
};

fn as_digest(bytes: &str) -> facts::Digest {
    assert_eq!(bytes.len(), 64);
    std::array::from_fn(|i| u8::from_str_radix(&bytes[2 * i..2 * i + 2], 16).unwrap())
}

struct Selected<'a> {
    root: &'a Lab,
    runtime: &'a Offline<'a>,
    reviewed: facts::Digest,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Prepare,
    Start,
    Claim,
    Live,
}

impl Selected<'_> {
    fn capture(&self, ordinal: u64) -> facts::Result<facts::Cold<'static>> {
        let running = self.runtime.inspect()?;
        if running.running != Profile::Pair {
            return Err("not-paired");
        }
        let dir = self.root.0.join("run/a22x-selected");
        for (file, pin) in [
            ("runtime.json", support::MANIFEST),
            ("libexec/a22x-mm/component.json", support::MANAGER),
            ("libexec/a22x-ofono/component.json", support::ADAPTER),
        ] {
            let bytes = fs::read(dir.join(file)).map_err(|_| "missing-manifest")?;
            if digest(&bytes)? != pin {
                return Err("wrong-file");
            }
        }
        let mut observed = support::cold(ordinal);
        support::debian(&mut observed.host);
        observed.selected = facts::Seal {
            expected: self.reviewed,
            measured: as_digest(&running.receipt_sha256),
        };
        Ok(observed)
    }

    fn observe(&self, step: Step, ordinal: u64) -> facts::Result<facts::Observation<'static>> {
        let mut boot = self.capture(ordinal)?;
        let host = &mut boot.host;
        host.manager.unit.active = "active";
        host.mm_owner = facts::Name::Taken(support::MM);
        let adapter = (step != Step::Prepare).then_some(support::OFONO);
        let daemon = host.bus;
        let record = adapter.map(|credentials| {
            host.adapter.unit.main_pid = credentials.pid;
            host.adapter.unit.active = if step == Step::Live {
                "active"
            } else {
                "activating"
            };
            if step == Step::Live {
                host.ofono_owner = facts::Name::Taken(credentials);
            }
            if step == Step::Start {
                host.guards.prepared = facts::Mark::Present;
            } else {
                host.guards.active = facts::Mark::Present;
            }
            facts::Record {
                bus_id: daemon.id,
                manager: support::MM,
                client: 23456,
                generations: [107, 509],
                daemon: Some(facts::ActivationSeal {
                    pid: daemon.daemon_pid,
                    process: daemon.daemon[0].process,
                    binary: daemon.trusted_exe,
                    size: daemon.exe_size,
                    stamp: daemon.exe_stamp,
                }),
            }
        });
        let lines =
            [(1, 12, 73, 107), (2, 9, 71, 509)].map(|(slot, modem, sim, generation)| facts::Line {
                slot,
                modem,
                sim,
                generation,
                flags: 71,
                active: true,
                ussd_state: 1,
            });
        Ok(facts::Observation {
            boot,
            client: 23456,
            local_policy: support::seal(13),
            sender: support::MM.name,
            mm_after: boot.host.mm_owner,
            ofono_after: boot.host.ofono_owner,
            stable_names: true,
            snapshot_version: 1,
            lines,
            children: &[],
            work: Some(facts::Work::QUIET),
            record,
            adapter,
        })
    }

    fn samples(&self, step: Step, n: u64) -> facts::Result<[facts::Observation<'static>; 2]> {
        Ok([self.observe(step, n)?, self.observe(step, n + 1)?])
    }

    fn start(&self) -> facts::Result<facts::Published> {
        let first = self.capture(1)?;
        let second = self.capture(2)?;
        facts::check_start([&first, &second])?
            .prepare(self.samples(Step::Prepare, 3)?.each_ref())?
            .starting(self.samples(Step::Start, 5)?.each_ref())?
            .before_claim(self.samples(Step::Claim, 7)?.each_ref())?
            .published(self.samples(Step::Live, 9)?.each_ref())
    }

    fn recheck(&self, state: &mut facts::Published, n: u64) -> facts::Result<()> {
        match self.samples(Step::Live, n) {
            Ok(input) => state.revalidate(input.each_ref()),
            Err(reason) => {
                state.revoke();
                Err(reason)
            }
        }
    }
}

#[test]
fn loss_of_a_selected_marker_or_component_revokes_the_published_owner() {
    let lab = setup();
    let before = digest_receipt(&lab);
    let initial = stopped(to_pair(&before));
    let bridge = Bridge(|i: &facts::Intent<'_>| Ok(sample(initial, i.phase)));
    let runtime = Offline::open(&lab.0, SAFE, &bridge).unwrap();
    let preference = runtime.preference(pair()).unwrap();
    let plan = runtime.dry_run("absent", &preference).unwrap();
    runtime.apply(&plan.bytes, &plan.sha256).unwrap();
    facts::handover(&initial.observed, initial).unwrap();
    cold(&lab, 1);
    let receipt = digest_receipt(&lab);
    let selected = Selected {
        root: &lab,
        runtime: &runtime,
        reviewed: as_digest(&receipt),
    };
    let stale = Selected {
        reviewed: as_digest(&before),
        ..selected
    };
    assert!(stale.start().is_err());
    let wrong_domain = Selected {
        reviewed: as_digest(&plan.sha256),
        ..selected
    };
    assert!(wrong_domain.start().is_err());
    for name in [
        "mm.native",
        "mm.inbox.native",
        "mm.data.native",
        "ofono.enabled",
        "ofono.native",
        "libexec/a22x-mm/component.json",
        "libexec/a22x-ofono/component.json",
    ] {
        let mut state = selected.start().unwrap();
        selected.recheck(&mut state, 11).unwrap();
        let file = lab.0.join("run/a22x-selected").join(name);
        let original = fs::read(&file).unwrap();
        put(&file, b"invalid\n", 0o644);
        assert!(selected.recheck(&mut state, 13).is_err());
        put(&file, original, 0o644);
        assert_eq!(selected.recheck(&mut state, 15), Err("revoked"));
        assert_eq!(digest_receipt(&lab), receipt);
        assert_eq!(fs::read(lab.0.join(PREF)).unwrap(), preference);
    }
    let mut state = selected.start().unwrap();
    let mut changed = selected.samples(Step::Live, 11).unwrap();
    for row in &mut changed {
        row.lines[1].generation += 1;
        row.record.as_mut().unwrap().generations[1] += 1;
    }
    assert_eq!(
        state.revalidate(changed.each_ref()),
        Err("changed-authority")
    );
    assert_eq!(selected.recheck(&mut state, 13), Err("revoked"));
}
