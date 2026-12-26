// SPDX-License-Identifier: GPL-2.0-or-later
//! What the start does with the kernel, in order (W06 step 1).
//!
//! Up to module n102 the BOOT carries five modules. From n103 on the owner of
//! the first start (a22x_ccci_memory_prep, a22x_ccci_first_hs1) is a part of
//! runtime.ko and the BOOT carries three. The work is the same, at the same
//! places: runtime.ko is inserted where a22x_ccci_memory_prep.ko was (its init
//! is that module's init), and the two later insertions, a22x_ccci_first_hs1.ko
//! and runtime.ko, become two writes to the merged module, which run their
//! inits unchanged. Everything between them stays as it was.
//!
//! From n104 on (W06 step 2) cold-initializer.ko is a part of runtime.ko too
//! and the BOOT carries two modules. Its insertion becomes the write "cold"
//! (its init, unchanged) and its removal the write "cold-exit" (its exit);
//! its options go to the insertion of runtime.ko. Every other step stays.
//!
//! From n105 on (W06 step 3) power-restore.ko is a part of runtime.ko too and
//! the BOOT carries one module. It was inserted first; runtime.ko is inserted
//! there now (its init is the init of power-restore.ko, the stage "power"),
//! with the options of both. The insertion of runtime.ko that followed (the
//! init of a22x_ccci_memory_prep) becomes the write "prep". The power pair
//! uses the same debugfs files (a22x_mt6315_restore) as before.
//!
//! From n106 on (W06 step 4) the one module is named a22x_modem and is the
//! platform driver of the node "mediatek,mddriver". Its probe, inside the
//! insertion of runtime.ko, only reads the node and makes the same stage
//! control; the stages, their order and every step between them are n105's,
//! so the set One serves both (the module's mark is the same).
use a22x_kernel_set_native::Set;

pub(super) const SHARED: &str = "/sys/kernel/debug/a22x_ccci_memory_prep/status";
pub(super) const FIRST: &str = "/sys/kernel/debug/a22x_ccci_first_hs1/status";
/// The stage control of the merged module (n103 stages.inc).
pub(super) const STAGE: &str = "/sys/kernel/debug/a22x_ccci_modem/stage";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    /// finit_module of a member of the set, with these options.
    Insert(&'static str, &'static [u8]),
    /// One write of this command to [`STAGE`]: a later stage of the merged
    /// module. The write returns what the stage's init returned.
    Stage(&'static [u8]),
    /// This status file has to name exactly this phase.
    Phase(&'static str, &'static [u8]),
    /// Remove the transient cold initializer (five and three modules).
    FinishCold,
    /// The power pair: restore, edge record, unpark (power.rs).
    Restore,
    /// The SIPC RX reader thread (reader.rs).
    Reader,
}
use Step::*;

const POWER: Step = Insert("power-restore.ko", b"run_test=1 allow_restore=1 c18_edge=1");
const PREPARED: Step = Phase(SHARED, b"stage=prepared error=0");
const COLD: Step = Insert(
    "cold-initializer.ko",
    b"run_test=1 allow_write=1 cold_first_boot=1",
);
const HS1: Step = Phase(FIRST, b"stage=hs1 result=0");

/// From the parked rails to HS1, before the module files are released.
pub(super) fn prepare(set: Set) -> [Step; 9] {
    match set {
        Set::Five => [
            POWER,
            Insert("a22x_ccci_memory_prep.ko", b"run_test=1"),
            PREPARED,
            COLD,
            FinishCold,
            Restore,
            Reader,
            Insert("a22x_ccci_first_hs1.ko", b"run_test=1 allow_restart=1"),
            HS1,
        ],
        // The options of the merged module are those of the three modules it
        // replaces: run_test of both owner modules, allow_restart of
        // first_hs1, cycle_managed of runtime.ko.
        Set::Three => [
            POWER,
            Insert("runtime.ko", b"run_test=1 allow_restart=1 cycle_managed=1"),
            PREPARED,
            COLD,
            FinishCold,
            Restore,
            Reader,
            Stage(b"hs1"),
            HS1,
        ],
        // n104: the options of the merged module are also those of
        // cold-initializer.ko (run_test is one parameter for all stages).
        Set::Two => [
            POWER,
            Insert(
                "runtime.ko",
                b"run_test=1 allow_restart=1 cycle_managed=1 allow_write=1 cold_first_boot=1",
            ),
            PREPARED,
            Stage(b"cold"),
            Stage(b"cold-exit"),
            Restore,
            Reader,
            Stage(b"hs1"),
            HS1,
        ],
        // n105: power-restore.ko's place and options go to runtime.ko, whose
        // init is now power-restore.ko's; its former place is the write "prep".
        Set::One => [
            Insert(
                "runtime.ko",
                b"run_test=1 allow_restore=1 c18_edge=1 allow_restart=1 cycle_managed=1 allow_write=1 cold_first_boot=1",
            ),
            Stage(b"prep"),
            PREPARED,
            Stage(b"cold"),
            Stage(b"cold-exit"),
            Restore,
            Reader,
            Stage(b"hs1"),
            HS1,
        ],
    }
}

/// The runtime, after the files of the modem have been prepared.
pub(super) fn activate(set: Set) -> Step {
    match set {
        // The module's defaults are its configuration (W05).
        Set::Five => Insert("runtime.ko", b"cycle_managed=1"),
        Set::Three | Set::Two | Set::One => Stage(b"runtime"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::Parameters;

    fn all(set: Set) -> Vec<Step> {
        let mut list = prepare(set).to_vec();
        list.push(activate(set));
        list
    }

    fn words(options: &[u8]) -> Vec<&[u8]> {
        let mut w: Vec<_> = options.split(|&b| b == b' ').collect();
        w.sort();
        w
    }

    /// The five-module start is exactly what main.rs did up to n102
    /// (prepare: power-restore, memory_prep, its phase, cold, its removal,
    /// the pair, the reader, first_hs1, its phase; activate: runtime.ko).
    #[test]
    fn five_is_the_start_up_to_n102() {
        assert_eq!(
            all(Set::Five),
            [
                Insert("power-restore.ko", b"run_test=1 allow_restore=1 c18_edge=1"),
                Insert("a22x_ccci_memory_prep.ko", b"run_test=1"),
                Phase(
                    "/sys/kernel/debug/a22x_ccci_memory_prep/status",
                    b"stage=prepared error=0"
                ),
                Insert(
                    "cold-initializer.ko",
                    b"run_test=1 allow_write=1 cold_first_boot=1"
                ),
                FinishCold,
                Restore,
                Reader,
                Insert("a22x_ccci_first_hs1.ko", b"run_test=1 allow_restart=1"),
                Phase(
                    "/sys/kernel/debug/a22x_ccci_first_hs1/status",
                    b"stage=hs1 result=0"
                ),
                Insert("runtime.ko", b"cycle_managed=1"),
            ]
        );
    }

    /// Three is five with the three insertions of the merged modules in their
    /// places: the first becomes the insertion of runtime.ko with the options
    /// of all three, the two later ones become its stages in the same order.
    /// Every other step, its place and its data are the same.
    #[test]
    fn three_is_five_with_the_same_order() {
        let (five, three) = (all(Set::Five), all(Set::Three));
        assert_eq!(five.len(), three.len());
        let merged = [
            "a22x_ccci_memory_prep.ko",
            "a22x_ccci_first_hs1.ko",
            "runtime.ko",
        ];
        let mut union = Vec::new();
        let mut stages = Vec::new();
        for (old, new) in five.iter().zip(&three) {
            match (old, new) {
                (Insert(name, options), _) if merged.contains(name) => {
                    union.extend(words(options));
                    match new {
                        Insert("runtime.ko", _) => {
                            assert_eq!(*name, merged[0], "the merged module goes in first");
                            stages.push(&b"prep"[..]);
                        }
                        Stage(command) => {
                            stages.push(*command);
                        }
                        other => panic!("{name} became {other:?}"),
                    }
                }
                _ => assert_eq!(old, new),
            }
        }
        // The order of the stages is the order of the former insertions,
        // and the module (stage_order.h) knows exactly these two commands.
        assert_eq!(stages, [&b"prep"[..], b"hs1", b"runtime"]);
        let Insert(_, options) = three[1] else {
            unreachable!()
        };
        union.sort();
        union.dedup();
        assert_eq!(words(options), union);
        assert_eq!(STAGE, "/sys/kernel/debug/a22x_ccci_modem/stage");
    }

    /// Two is three with the cold initializer's insertion and removal in their
    /// places: they become the stages "cold" and "cold-exit", and its options
    /// join those of runtime.ko. Every other step, its place and its data are
    /// the same. With three before: the stages are the order of the five
    /// former insertions and the one removal: prep, cold, cold-exit, hs1,
    /// runtime.
    #[test]
    fn two_is_three_with_cold_as_two_stages() {
        let (three, two) = (all(Set::Three), all(Set::Two));
        assert_eq!(three.len(), two.len());
        let mut union = Vec::new();
        for (old, new) in three.iter().zip(&two) {
            match (old, new) {
                (Insert("cold-initializer.ko", options), Stage(b"cold")) => {
                    union.extend(words(options));
                }
                (FinishCold, Stage(b"cold-exit")) => {}
                (Insert("runtime.ko", options), Insert("runtime.ko", _)) => {
                    union.extend(words(options));
                }
                _ => assert_eq!(old, new),
            }
        }
        let Insert(_, options) = two[1] else {
            unreachable!()
        };
        union.sort();
        union.dedup();
        assert_eq!(words(options), union);
        // The stages of the merged module, in the order of the five-module start.
        let five = all(Set::Five);
        let mut old = Vec::new();
        for step in &five {
            match step {
                Insert("a22x_ccci_memory_prep.ko", _) => old.push(&b"prep"[..]),
                Insert("cold-initializer.ko", _) => old.push(b"cold"),
                FinishCold => old.push(b"cold-exit"),
                Insert("a22x_ccci_first_hs1.ko", _) => old.push(b"hs1"),
                Insert("runtime.ko", _) => old.push(b"runtime"),
                _ => {}
            }
        }
        let mut new = Vec::new();
        for step in &two {
            match step {
                Insert("runtime.ko", _) => new.push(&b"prep"[..]),
                Stage(command) => new.push(*command),
                Insert("power-restore.ko", _) | Phase(..) | Restore | Reader => {}
                Insert(..) | FinishCold => panic!("{step:?} in the two-module start"),
            }
        }
        assert_eq!(old, new);
        assert_eq!(
            new,
            [&b"prep"[..], b"cold", b"cold-exit", b"hs1", b"runtime"]
        );
        // Between them the same steps as in the five-module start.
        let between = |list: &[Step]| -> Vec<Step> {
            list.iter()
                .copied()
                .filter(|s| matches!(s, Phase(..) | Restore | Reader) || *s == POWER)
                .collect()
        };
        assert_eq!(between(&five), between(&two));
    }

    /// One is two with power-restore.ko's insertion in its place: it becomes
    /// the insertion of runtime.ko (whose init is power-restore.ko's) with the
    /// options of both, and two's insertion of runtime.ko becomes the write
    /// "prep". Every other step, its place and its data are the same. With
    /// five: the stages are the order of the six former insertions and the
    /// one removal: power, prep, cold, cold-exit, hs1, runtime, with the same
    /// steps between them.
    #[test]
    fn one_is_two_with_power_as_the_init() {
        let (two, one) = (all(Set::Two), all(Set::One));
        assert_eq!(two.len(), one.len());
        let mut union = Vec::new();
        let mut changed = 0;
        for (old, new) in two.iter().zip(&one) {
            match (old, new) {
                (Insert("power-restore.ko", options), Insert("runtime.ko", _))
                | (Insert("runtime.ko", options), Stage(b"prep")) => {
                    union.extend(words(options));
                    changed += 1;
                }
                _ => assert_eq!(old, new),
            }
        }
        assert_eq!(changed, 2);
        assert!(matches!(one[0], Insert("runtime.ko", _)));
        let Insert(_, options) = one[0] else {
            unreachable!()
        };
        union.sort();
        union.dedup();
        assert_eq!(words(options), union);
        // no option given twice with different values (run_test=1 in both)
        let names: Vec<_> = words(options)
            .iter()
            .map(|w| w.split(|&b| b == b'=').next().unwrap())
            .collect();
        let mut unique = names.clone();
        unique.dedup();
        assert_eq!(names, unique);
        // The stages of the merged module, in the order of the five-module start.
        let five = all(Set::Five);
        let mut old = Vec::new();
        for step in &five {
            match step {
                Insert("power-restore.ko", _) => old.push(&b"power"[..]),
                Insert("a22x_ccci_memory_prep.ko", _) => old.push(b"prep"),
                Insert("cold-initializer.ko", _) => old.push(b"cold"),
                FinishCold => old.push(b"cold-exit"),
                Insert("a22x_ccci_first_hs1.ko", _) => old.push(b"hs1"),
                Insert("runtime.ko", _) => old.push(b"runtime"),
                _ => {}
            }
        }
        let mut new = Vec::new();
        for step in &one {
            match step {
                Insert("runtime.ko", _) => new.push(&b"power"[..]),
                Stage(command) => new.push(*command),
                Phase(..) | Restore | Reader => {}
                Insert(..) | FinishCold => panic!("{step:?} in the one-module start"),
            }
        }
        assert_eq!(old, new);
        assert_eq!(
            new,
            [
                &b"power"[..],
                b"prep",
                b"cold",
                b"cold-exit",
                b"hs1",
                b"runtime"
            ]
        );
        // Between them the same steps as in the five-module start, at the same
        // places relative to the stages.
        let shape = |list: &[Step]| -> Vec<String> {
            list.iter()
                .map(|s| match s {
                    Insert(..) | Stage(..) | FinishCold => "stage".to_owned(),
                    other => format!("{other:?}"),
                })
                .collect()
        };
        assert_eq!(shape(&five), shape(&one));
    }

    /// Each set inserts only its own members, each once, and all of them.
    #[test]
    fn every_member_once() {
        for set in [Set::Five, Set::Three, Set::Two, Set::One] {
            let mut inserted: Vec<_> = all(set)
                .into_iter()
                .filter_map(|s| match s {
                    Insert(name, _) => Some(name),
                    _ => None,
                })
                .collect();
            inserted.sort();
            let mut members = set.members();
            members.sort();
            assert_eq!(inserted, members);
        }
    }

    /// The options pass through Parameters (zeroed after use) and come out
    /// byte for byte as written here: the same bytes the kernel got before.
    #[test]
    fn options_are_already_normal() {
        for set in [Set::Five, Set::Three, Set::Two, Set::One] {
            for step in all(set) {
                if let Insert(_, options) = step {
                    let p = Parameters::read(options).unwrap();
                    assert_eq!(p.as_cstr().unwrap().to_bytes(), options);
                }
            }
        }
    }
}
