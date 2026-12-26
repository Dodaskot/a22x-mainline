// SPDX-License-Identifier: GPL-2.0-or-later
//! The words of SetWifiCalling.
use a22x_wifi_line::cards::Choice;
use dbus::arg::{PropMap, RefArg};

pub(super) const GET: &str = "GetWifiCalling";
pub(super) const SET: &str = "SetWifiCalling";
pub(super) const ALLOWED: &str = "Allowed";
pub(super) const EARLY: &str = "EarlyIdentity";
pub(super) const ROAMING: &str = "AllowedRoaming";
pub(super) const FIRST: &str = "PreferWifi";

/// The permission, also while roaming, and Wi-Fi before VoLTE.
pub(super) type Wish = (Choice, bool, bool);

fn flag(value: &dyn RefArg) -> Option<bool> {
    (*value.signature() == *"b")
        .then(|| value.as_i64())?
        .map(|n| n != 0)
}

/// None: an unknown word, or another type than b.
pub(super) fn wish(old: Wish, wishes: &PropMap) -> Option<Wish> {
    let (old, mut roaming, mut first) = old;
    let mut allowed = old != Choice::Off;
    let mut early = old == Choice::Early;
    for (word, value) in wishes {
        let value = flag(&value.0)?;
        match word.as_str() {
            ALLOWED => allowed = value,
            EARLY => early = value,
            ROAMING => roaming = value,
            FIRST => first = value,
            _ => return None,
        }
    }
    let choice = match (allowed, early) {
        (false, _) => Choice::Off,
        (true, false) => Choice::Allowed,
        (true, true) => Choice::Early,
    };
    Some((choice, allowed && roaming, allowed && first))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbus::arg::Variant;

    #[test]
    fn a_wish_changes_only_what_it_names() {
        let map = |words: &[(&str, bool)]| -> PropMap {
            let words = words.iter();
            words
                .map(|(w, v)| ((*w).into(), Variant(Box::new(*v) as Box<dyn RefArg>)))
                .collect()
        };
        for (old, words, new) in [
            (Choice::Off, &[(ALLOWED, true)][..], Some(Choice::Allowed)),
            (Choice::Off, &[(EARLY, true)], Some(Choice::Off)),
            (Choice::Allowed, &[(EARLY, true)], Some(Choice::Early)),
            (Choice::Early, &[(EARLY, false)], Some(Choice::Allowed)),
            (Choice::Early, &[(ALLOWED, false)], Some(Choice::Off)),
            (Choice::Early, &[], Some(Choice::Early)),
            (Choice::Off, &[("Roaming", true)], None),
        ] {
            let done = wish((old, false, false), &map(words));
            assert_eq!(done, new.map(|c| (c, false, false)), "{words:?}");
        }
        for (old, words, new) in [
            (Choice::Allowed, &[(ROAMING, true)][..], true),
            (Choice::Off, &[(ROAMING, true)], false),
            (Choice::Off, &[(ROAMING, true), (ALLOWED, true)], true),
        ] {
            assert_eq!(wish((old, false, false), &map(words)).unwrap().1, new);
        }
        for (old, words, new) in [
            (Choice::Allowed, &[(FIRST, true)][..], true),
            (Choice::Off, &[(FIRST, true)], false),
            (Choice::Off, &[(FIRST, true), (ALLOWED, true)], true),
        ] {
            let done = wish((old, false, false), &map(words)).unwrap();
            assert_eq!((done.1, done.2), (false, new));
        }
        let kept = wish((Choice::Allowed, true, true), &map(&[(EARLY, true)]));
        assert_eq!(kept, Some((Choice::Early, true, true)));
        let off = wish((Choice::Early, true, true), &map(&[(ALLOWED, false)]));
        assert_eq!(off, Some((Choice::Off, false, false)));
        let mut wrong = map(&[]);
        wrong.insert(ALLOWED.into(), Variant(Box::new(1u32)));
        assert_eq!(wish((Choice::Off, false, false), &wrong), None);
    }

    #[cfg(feature = "swu")]
    #[test]
    fn the_interface_is_the_described_one() {
        use crate::bus::{methods, signals, EXT};
        let find = |name| methods(EXT).iter().find(|m| m.0 == name).copied();
        assert_eq!(find(GET), Some((GET, "", "u a{oa{sv}}")));
        assert_eq!(find(SET), Some((SET, "o t a{sv}", "")));
        assert!(signals(EXT).contains(&("WifiCallingChanged", "")));
    }
}
