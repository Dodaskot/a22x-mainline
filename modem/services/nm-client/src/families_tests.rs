// SPDX-License-Identifier: MIT
//! Feed generated GetSettings dictionaries into the real choice path.
//! There is no live D-Bus connection or profile storage here.
use crate::{
    codec::Profile,
    policy::{nm::Connection, nm_choice, Setting, Settings, DEVICE_IDS, PORTS},
    Binding, Error, Slot,
};
use dbus::arg::{PropMap, RefArg, Variant};
use dbus::Message;
use std::collections::HashMap;

const FIRST: &str = "/org/freedesktop/NetworkManager/Settings/1";
const SECOND: &str = "/org/freedesktop/NetworkManager/Settings/2";
const OWNER: &str = ":1.19";
const HIGH: i64 = 1040;
const LOW: i64 = 1050;

#[derive(Clone, Copy, Debug)]
struct Family(&'static str, Option<i64>, bool);
const NONE: Family = Family("absent", None, false);
const AUTO: Family = Family("auto", Some(HIGH), false);
const SPARE: Family = Family("auto", Some(LOW), false);

const CASES: [Family; 16] = [
    NONE,
    AUTO,
    SPARE,
    Family("auto", None, false),
    Family("auto", Some(-1), false),
    Family("auto", Some(1039), false),
    Family("auto", Some(HIGH), true),
    Family("auto", Some(LOW), true),
    Family("disabled", None, false),
    Family("disabled", Some(HIGH), false),
    Family("disabled", Some(LOW), false),
    Family("ignore", Some(HIGH), false),
    Family("link-local", Some(HIGH), false),
    Family("shared", Some(HIGH), false),
    Family("manual", Some(HIGH), false),
    Family("missing", Some(HIGH), false),
];

fn arg<T: RefArg + 'static>(x: T) -> Variant<Box<dyn RefArg>> {
    Variant(Box::new(x))
}

impl Family {
    fn props(self) -> Option<PropMap> {
        if self.0 == "absent" {
            return None;
        }
        let mut p = PropMap::new();
        if self.0 != "missing" {
            p.insert("method".to_owned(), arg(self.0.to_owned()));
        }
        if let Some(metric) = self.1 {
            p.insert("route-metric".to_owned(), arg(metric));
        }
        if self.2 {
            p.insert("never-default".to_owned(), arg(true));
        }
        Some(p)
    }
}

fn message(path: &str, sections: HashMap<&str, PropMap>) -> Result<Profile, Error> {
    let m = Message::new_signal("/test", "org.example.Test", "Sample")
        .unwrap()
        .append1(sections);
    let mut profile = Profile::decode(&m, path.into(), 3, true)?;
    profile.rechecked = Some(3);
    Ok(profile)
}

fn profile(path: &str, slot: Slot, auto: bool, v4: Family, v6: Family) -> Profile {
    let i = slot as usize;
    let mut groups = HashMap::from([
        (
            "connection",
            PropMap::from([
                ("type".into(), arg("gsm".to_owned())),
                ("interface-name".into(), arg(PORTS[i].to_owned())),
                ("autoconnect".into(), arg(auto)),
            ]),
        ),
        (
            "gsm",
            PropMap::from([("device-id".into(), arg(DEVICE_IDS[i].to_owned()))]),
        ),
    ]);
    for (name, family) in [("ipv4", v4), ("ipv6", v6)] {
        if let Some(props) = family.props() {
            groups.insert(name, props);
        }
    }
    message(path, groups).unwrap()
}

fn rows<T>(profiles: &[&Profile], f: impl FnOnce(&[Connection<'_>]) -> T) -> T {
    let fields: Vec<_> = profiles.iter().map(|p| p.fields()).collect();
    let sections: Vec<Vec<_>> = fields
        .iter()
        .map(|s| s.iter().map(|(k, f)| (*k, f.as_slice())).collect())
        .collect();
    let entries: Vec<_> = profiles
        .iter()
        .zip(&sections)
        .map(|(p, s)| p.view(s))
        .collect();
    f(&entries)
}

fn intent(entries: &[Connection<'_>], last: &str) -> Result<Option<Slot>, Error> {
    let mut settings = Settings::new(Setting::Missing);
    let binding = Binding {
        slot: Slot::One,
        generation: 2,
    };
    let op = settings.poll(binding, 1, 0, true)?.unwrap();
    Ok(settings
        .complete_profiles(op, 0, Setting::Missing, OWNER, entries, last)?
        .map(|s| s.selected))
}

// Independent expectations by named fixture index. Only the absent,
// disabled and disabled-low states are neutral in this grid.
fn reference(i: usize, j: usize) -> Option<i64> {
    let neutral = [0, 8, 10];
    let prefer = [1, 14];
    let standby = [2];
    for (group, metric) in [(&prefer[..], HIGH), (&standby[..], LOW)] {
        let eligible = |k| neutral.contains(&k) || group.contains(&k);
        if eligible(i) && eligible(j) && (group.contains(&i) || group.contains(&j)) {
            return Some(metric);
        }
    }
    None
}

#[test]
fn preference_and_store_agree_for_both_families_slots_and_autoconnect() {
    let mut bins = [0; 3];
    for (i, &v4) in CASES.iter().enumerate() {
        for (j, &v6) in CASES.iter().enumerate() {
            let expected = reference(i, j);
            bins[match expected {
                Some(HIGH) => 0,
                Some(LOW) => 1,
                None => 2,
                _ => unreachable!(),
            }] += 1;
            for slot in Slot::ALL {
                for auto in [true, false] {
                    let p = profile(FIRST, slot, auto, v4, v6);
                    rows(&[&p], |entries| {
                        let choice = nm_choice(OWNER, entries, OWNER);
                        let stored = intent(entries, OWNER);
                        if let Some(metric) = expected {
                            let selected = (metric == HIGH).then_some(slot);
                            let c = choice.unwrap();
                            assert_eq!(c.selected(), selected);
                            assert_eq!(c.unique_high().is_some(), selected.is_some() && auto);
                            assert_eq!(c.enabled()[slot as usize], Some(auto));
                            assert_eq!(stored, Ok(selected));
                        } else {
                            assert!(choice.is_err(), "{v4:?} {v6:?}");
                            assert!(stored.is_err(), "{v4:?} {v6:?}");
                        }
                    });
                }
            }
        }
    }
    assert_eq!(bins, [16, 7, 233]);
}

#[test]
fn ambiguous_profile_blocks_a_valid_peer_in_both_list_orders() {
    for slot in Slot::ALL {
        let other = if slot == Slot::One {
            Slot::Two
        } else {
            Slot::One
        };
        let primary = profile(FIRST, slot, true, NONE, AUTO);
        for (i, &v4) in CASES.iter().enumerate() {
            for (j, &v6) in CASES.iter().enumerate() {
                if reference(i, j).is_some() {
                    continue;
                }
                let bad = profile(SECOND, other, true, v4, v6);
                for order in [[&primary, &bad], [&bad, &primary]] {
                    rows(&order, |entries| {
                        assert!(nm_choice(OWNER, entries, OWNER).is_err());
                        assert!(intent(entries, OWNER).is_err());
                    });
                }
            }
        }
    }
}

#[test]
fn version_and_owner_are_still_required_for_an_ipv6_preference() {
    let mut v6 = profile(FIRST, Slot::Two, true, NONE, AUTO);
    let mut v4 = profile(SECOND, Slot::One, true, SPARE, NONE);
    rows(&[&v4, &v6], |z| {
        assert_eq!(intent(z, OWNER), Ok(Some(Slot::Two)));
        assert!(intent(z, ":1.20").is_err());
    });
    v6.rechecked = Some(4);
    rows(&[&v4, &v6], |z| assert!(intent(z, OWNER).is_err()));
    v6.rechecked = Some(3);
    v4.rechecked = None;
    rows(&[&v6, &v4], |z| assert!(intent(z, OWNER).is_err()));
}

#[test]
fn wrong_variant_types_are_rejected_for_either_family() {
    for name in ["ipv4", "ipv6"] {
        for key in ["method", "never-default", "route-metric"] {
            let fields = PropMap::from([(key.to_owned(), arg(1u32))]);
            assert!(matches!(
                message(FIRST, HashMap::from([(name, fields)])),
                Err(Error::Protocol)
            ));
        }
    }
}

#[test]
fn inactive_unpreferred_family_allows_manual_standby_on_the_other() {
    let off = Family("ignore", None, false);
    let manual = Family("manual", Some(LOW), false);
    for (v4, v6) in [(off, manual), (manual, off)] {
        let p = profile(FIRST, Slot::One, true, v4, v6);
        rows(&[&p], |z| assert_eq!(intent(z, OWNER), Ok(None)));
    }
}
