// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;
use a22x_network_core::dds::evidence::{Access, Observer, Rat, Sample, Serving, Voice};
const MS: u64 = 1_000_000;

fn start(target: Slot) -> (Scope, Observer) {
    let mut m = Model::new(target);
    let done = execute(&mut m, target, LIMIT);
    assert_eq!(done.stop, Stop::Complete);
    assert_eq!(done.verified[target as usize], Some(NR));
    let scope = m.scope;
    (scope, Observer::begin(scope, LIMIT).unwrap())
}

#[test]
fn lost_authority_cannot_open_an_observer() {
    for slot in Slot::ALL {
        let (origin, _) = start(slot);
        let changes: &[fn(&mut Scope)] = &[
            |s| s.owner = 0,
            |s| s.boot = 0,
            |s| s.serial = 0,
            |s| s.now_ns = 0,
            |s| s.selected = None,
            |s| s.lane.fail = 1,
            |s| s.lane.want = 1,
            |s| s.lane.phase = 4,
            |s| s.previous_down = None,
            |s| s.foreign_pending = true,
            |s| s.preference = Preference::Unknown,
            |s| s.authorization = Authorization::Denied,
            |s| s.cards[0].generation = 0,
            |s| s.cards[1].generation = 0,
            |s| s.now_ns = LIMIT,
        ];
        for change in changes {
            let mut scope = origin;
            change(&mut scope);
            assert!(Observer::begin(scope, LIMIT).is_none());
        }
    }
}

#[test]
fn recovery_series() {
    let mut count = 0;
    for target in Slot::ALL {
        let i = target as usize;
        let old = 1 - i;
        for row in include_str!("service-series.tsv").lines().skip(1) {
            let f = row.split('\t').collect::<Vec<_>>();
            assert_eq!(f.len(), 6);
            let (scope, mut observer) = start(target);
            let owner = scope.cards[i];
            let mut path = 1;
            let mut voice = scope.cards.map(|owner| {
                Some(Voice {
                    owner,
                    worker: 1,
                    registration: 1,
                })
            });
            let mut time = scope.now_ns;
            let mut stable = vec![];
            let mut last = None;
            let mut retired = false;
            for (n, event) in f[1].split(',').enumerate() {
                let prev = time;
                time += MS
                    * match event {
                        "min_gap" => 300,
                        "max_gap" => 1500,
                        "fast" => 299,
                        "slow" => 1501,
                        "wide" => 1200,
                        _ => 500,
                    };
                let mut sample = Sample {
                    scope: Scope {
                        now_ns: time,
                        ..scope
                    },
                    started_ns: time - 10 * MS,
                    serving: Some(Serving {
                        owner,
                        packet: Rat::Lte,
                        primary: Rat::Lte,
                        secondary_nr: Some(false),
                    }),
                    path: Some((owner, path)),
                    voice,
                };
                let cell = sample.serving.as_mut().unwrap();
                match event {
                    "sa" | "sa_bad" | "sa_scg" | "other_cell" => {
                        cell.packet = Rat::Nr;
                        if event != "sa_bad" {
                            cell.primary = Rat::Nr;
                        }
                        cell.secondary_nr = if event == "sa_scg" { Some(true) } else { None };
                        if event == "other_cell" {
                            cell.owner = scope.cards[old];
                        }
                    }
                    "nsa" => cell.secondary_nr = Some(true),
                    "noscg" => cell.secondary_nr = None,
                    "lte_bad" => cell.primary = Rat::Nr,
                    "no_cell" => sample.serving = None,
                    "no_path" => sample.path = None,
                    "old_path" => sample.path = Some((scope.cards[old], path)),
                    "path_new" => {
                        path += 1;
                        sample.path = Some((owner, path));
                    }
                    "no_a" => sample.voice[old] = None,
                    "no_b" => sample.voice[i] = None,
                    "no_ims" => sample.voice = [None; 2],
                    "other_voice" => sample.voice[old].as_mut().unwrap().owner.generation += 1,
                    "zero_reg" => sample.voice[i].as_mut().unwrap().registration = 0,
                    "worker_new" => {
                        voice[old].as_mut().unwrap().worker += 1;
                        sample.voice = voice;
                    }
                    "reg_new" => {
                        voice[i].as_mut().unwrap().registration += 1;
                        sample.voice = voice;
                    }
                    "wide" => sample.started_ns = time - 1001 * MS,
                    "serial" => sample.scope.serial += 1,
                    "owner" => sample.scope.owner += 1,
                    "card" => sample.scope.cards[i].generation += 1,
                    "old_card" => sample.scope.cards[old].generation += 1,
                    "reboot" => sample.scope.boot += 1,
                    "aba" => sample.scope.lane.switches += 2,
                    "undo" => sample.scope.selected = Some(scope.cards[old].slot),
                    "stale_scope" => sample.scope.now_ns = prev,
                    "foreign" => sample.scope.foreign_pending = true,
                    "denied" => sample.scope.authorization = Authorization::Denied,
                    "overlap" => sample.started_ns = prev,
                    "at_deadline" => {
                        sample.scope.now_ns = LIMIT;
                        sample.started_ns = LIMIT - 1;
                    }
                    "slow" | "fast" | "min_gap" | "max_gap" | "lte" => {}
                    _ => panic!("unknown sample"),
                }
                last = observer.observe(sample);
                if retired {
                    assert!(last.is_none(), "{}", f[0]);
                }
                if last.is_none() {
                    retired = true;
                }
                if last.is_some_and(|v| v.stable) {
                    stable.push((n + 1).to_string());
                }
            }
            let stable = if stable.is_empty() {
                "-".to_string()
            } else {
                stable.join("+")
            };
            let got = if let Some(view) = last {
                let radio = match view.radio {
                    Some(Access::Lte) => "Lte",
                    Some(Access::Nsa) => "Nsa",
                    Some(Access::Sa) => "Sa",
                    None => "unknown",
                };
                let ims = match (view.voices[old], view.voices[i]) {
                    (true, true) => "both",
                    (false, true) => "b",
                    (true, false) => "a",
                    (false, false) => "none",
                };
                format!(
                    "{}\t{}\t{}\t{}",
                    radio,
                    if view.data { "yes" } else { "no" },
                    ims,
                    stable
                )
            } else {
                format!("retired\t-\t-\t{stable}")
            };
            assert_eq!(got, f[2..].join("\t"), "{}", f[0]);
            count += 1;
        }
    }
    assert_eq!(count, 96);
}
