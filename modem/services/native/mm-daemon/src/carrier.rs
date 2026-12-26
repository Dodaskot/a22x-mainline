// SPDX-License-Identifier: GPL-2.0-or-later
//! The settings of each card's operator, from two tables outside the
//! service. They are chosen anew for every card and go away with it.
//!
//! The service follows the settings in `READY`, one after the other as its
//! code learns them, and the journal lists the rest. A profile marked as held
//! belongs to a card which works today: it is compared, and a setting is
//! followed only when the administrator names it in `carrier-follow`. For all
//! others that file can switch a setting off, as `-name`.
//!
//! The access point is used where the data index has none for the network of
//! the card.
use a22x_carrier_profile::{
    ApnMatch, ApnTable, Card, Digest, Family, Found, Match, Profile, Table,
};
use a22x_profile_io::CardUse;
use a22x_profile_service::CardApn;

/// What the card said about its operator, once per reading.
pub(super) struct Identity<'a> {
    pub home: Option<String>,
    /// The few digits after `home`. They end here.
    pub imsi: String,
    pub groups: &'a [Vec<u8>; 2],
    pub name: &'a str,
}

/// The table of the administrator, or the reason to do without it. None:
/// there is no such file, which is a normal installation.
pub(super) type Read<T> = Option<Result<T, String>>;
pub(super) type Source = Read<Table>;
type Raw = Option<Result<Vec<u8>, ()>>;

fn read<T>(raw: Raw, parse: impl Fn(&[u8]) -> Result<T, a22x_carrier_profile::Fault>) -> Read<T> {
    Some(match raw? {
        Err(()) => Err("not a private file of the administrator".into()),
        Ok(raw) => parse(&raw).map_err(|fault| fault.to_string()),
    })
}

pub(super) fn source(raw: Raw, digest: Digest) -> Source {
    read(raw, |raw| Table::parse(raw, digest))
}

/// Both tables, read together for one card.
#[derive(Default)]
pub(super) struct Tables {
    pub profiles: Source,
    pub access: Read<ApnTable>,
}

impl Tables {
    pub fn new(profiles: Raw, access: Raw, digest: Digest) -> Self {
        Self {
            profiles: source(profiles, digest),
            access: read(access, |raw| ApnTable::parse(raw, digest)),
        }
    }

    /// Whether either table has this network code.
    pub fn knows(&self, home: &str) -> bool {
        matches!(&self.profiles, Some(Ok(t)) if t.knows(home))
            || matches!(&self.access, Some(Ok(t)) if t.knows(home))
    }
}

impl Identity<'_> {
    fn card(&self) -> Option<Card<'_>> {
        Some(Card {
            home: self.home.as_ref()?,
            imsi: &self.imsi,
            gid1: &self.groups[0],
            gid2: &self.groups[1],
            spn: self.name,
        })
    }
}

pub(super) fn choose(source: &Source, card: &Identity<'_>) -> Found {
    match (source, card.card()) {
        (Some(Ok(table)), Some(card)) => table.select(&card),
        _ => Found::without_table(),
    }
}

/// The access point of mobile data which the table has for a card.
pub(super) struct Access {
    pub apn: Option<CardApn>,
    /// The table names a login, which the service cannot send.
    login: bool,
    refused: Option<String>,
    /// There is a table and a network to look for.
    asked: bool,
}

pub(super) fn access(source: &Read<ApnTable>, card: &Identity<'_>) -> Access {
    let mut out = Access {
        apn: None,
        login: false,
        refused: None,
        asked: false,
    };
    let table = match source {
        None => return out,
        Some(Err(reason)) => {
            out.refused = Some(reason.clone());
            return out;
        }
        Some(Ok(table)) => table,
    };
    let Some(card) = card.card() else {
        return out;
    };
    out.asked = true;
    if let ApnMatch::Row {
        internet: Some(apn),
        ..
    } = table.select(&card)
    {
        let kind = match apn.family {
            Family::V4 => 2,
            Family::V6 => 5,
            Family::Both => 6,
        };
        out.apn = CardApn::new(card.home, kind, &apn.name);
        out.login = apn.login;
    }
    out
}

impl Access {
    /// One line for the journal. Names of access points are public, but the
    /// one which the user set by hand is not repeated here.
    pub fn report(&self, slot: u8, used: CardUse, name: Option<&str>) -> Option<String> {
        if let Some(reason) = &self.refused {
            return Some(format!("table of access points refused ({reason})"));
        }
        if !self.asked {
            return None;
        }
        let login = if self.login {
            "; the network may want a login, which is not sent"
        } else {
            ""
        };
        let table = self.apn.as_ref().map(CardApn::name);
        Some(match (used, name, table) {
            (CardUse::Manual, ..) => {
                format!("SIM{slot} access point set by hand, the table is not used")
            }
            (CardUse::Index, Some(name), Some(table)) if name == table => {
                format!("SIM{slot} access point {name}, the same in the table")
            }
            (CardUse::Index, Some(name), Some(table)) => {
                format!("SIM{slot} access point {name}, but the table has {table} for this card")
            }
            (CardUse::Card, Some(name), _) => {
                format!("SIM{slot} access point {name} from the table{login}")
            }
            (_, _, Some(_)) => {
                format!("SIM{slot} shares its network with the other card, no access point chosen")
            }
            _ => format!("SIM{slot} operator is not in the table of access points"),
        })
    }
}

/// What the service does today, whatever the card: the constants of its IMS
/// crates.
fn present() -> Profile {
    Profile::with(&[
        ("precondition", "off"),
        ("refresher", "none"),
        ("ringing", "120"),
        ("ringback", "120"),
        ("bandwidth_as", "49"),
        ("bandwidth_rs", "0"),
        ("bandwidth_rr", "0"),
        ("integrity", "sha1"),
        ("cipher", "null"),
        ("expires", "7200"),
        ("retry_max", "900"),
        ("t1", "500"),
        ("t2", "4000"),
        ("t4", "5000"),
        ("timer_b", "32000"),
        ("timer_f", "32000"),
    ])
    .unwrap_or_default()
}

/// The settings which the code can follow.
const READY: [&str; 14] = [
    "integrity",
    "ipsec",
    "cipher",
    "transport",
    "domain",
    "identity",
    "smsip",
    "wifi_gateway",
    "wifi_apn",
    "wifi_apn_type",
    "wifi_proof",
    "wifi_ip",
    "wifi_pcscf",
    "wifi_groups",
];

/// The settings of a registration, as the access owner takes them.
#[cfg(all(feature = "service", not(feature = "guest")))]
pub(super) fn wish(profile: &Profile) -> super::ims_live::Wish {
    use a22x_carrier_profile::{Naming, Transport};
    super::ims_live::Wish {
        security: security(profile),
        transport: match profile.transport {
            Transport::Auto => a22x_ims_access::Transport::BySize,
            Transport::Udp => a22x_ims_access::Transport::Udp,
            Transport::Tcp => a22x_ims_access::Transport::Tcp,
        },
        registrar: profile.domain.own().map(Into::into),
        naming: match profile.identity {
            Naming::First => a22x_ims_access::Naming::First,
            Naming::Tel => a22x_ims_access::Naming::Tel,
            Naming::Sip => a22x_ims_access::Naming::Sip,
        },
        smsip: profile.smsip,
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
fn security(profile: &Profile) -> a22x_ims_access::Security {
    use a22x_carrier_profile::{Cipher, Integrity};
    let aes = profile.cipher.contains(&Cipher::Aes);
    a22x_ims_access::Security {
        ipsec: profile.ipsec,
        md5: profile.integrity.contains(&Integrity::Md5),
        // Triple DES alone is not known here, see Limit::OnlyDes. Such a
        // network can still accept what every other one does.
        null: profile.cipher.contains(&Cipher::Null) || !aes,
        aes,
    }
}

/// Fields without a counterpart in the service, or of no meaning to a
/// network: a difference in them says nothing.
const SILENT: [&str; 5] = ["held", "client_port", "server_port", "ussi", "conference"];

/// The settings in force for a card: those of today, and from its profile
/// what may be followed. Without a usable table nobody has said which cards
/// are held, so nothing changes for any of them.
pub(super) fn effective(source: &Source, found: &Found, follow: &str) -> Profile {
    if !matches!(source, Some(Ok(_))) {
        return present();
    }
    let said = |word: &str| follow.split_ascii_whitespace().any(|w| w == word);
    let names: Vec<&str> = READY
        .into_iter()
        .filter(|name| {
            // Nothing works over Wi-Fi today which could be lost.
            if found.profile.held && !name.starts_with("wifi_") {
                said(name)
            } else {
                !said(&format!("-{name}"))
            }
        })
        .collect();
    present().taking(&names, &found.profile)
}

/// The conference server of an operator in the table. For any other operator
/// nobody has said that there is one, so joining calls is not offered. A held
/// profile and `-conference` work here as for every other setting.
pub(super) fn conference(found: &Found, follow: &str, home: &str) -> Option<String> {
    let said = |word: &str| follow.split_ascii_whitespace().any(|w| w == word);
    let allowed = if found.profile.held {
        said("conference")
    } else {
        !said("-conference")
    };
    let known = found.kind == Match::Row && allowed;
    known.then(|| found.profile.conference.of(home)).flatten()
}

/// The lines for the journal. The name of an operator and public settings
/// only; no digit or byte of the card.
pub(super) fn report(slot: u8, source: &Source, found: &Found, effective: &Profile) -> Vec<String> {
    let mut out = Vec::new();
    match source {
        None => return out,
        Some(Err(reason)) => {
            out.push(format!(
                "carrier table refused ({reason}), SIM{slot} has the default"
            ));
            return out;
        }
        Some(Ok(_)) => {}
    }
    let who = match found.kind {
        Match::Row => format!("carrier profile {}", found.name),
        Match::WithoutIms => "operator without IMS settings, default profile".into(),
        Match::Unknown => "unknown operator, default profile".into(),
        Match::Ambiguous => "two carrier profiles fit equally, default profile".into(),
    };
    let list = |from: &Profile, to: &Profile| -> String {
        let changes: Vec<String> = from
            .differences(to)
            .into_iter()
            .filter(|(name, ..)| !SILENT.contains(name))
            .map(|(name, old, new)| format!("{name} {old}->{new}"))
            .collect();
        if changes.is_empty() {
            "nothing".into()
        } else {
            changes.join(", ")
        }
    };
    let held = if found.profile.held { ", held" } else { "" };
    out.push(format!(
        "SIM{slot} {who}{held}; applied: {}; not applied: {}",
        list(&present(), effective),
        list(effective, &found.profile)
    ));
    for limit in found.profile.limits() {
        let effect = if limit.worth_trying() {
            "it may still work"
        } else {
            "IMS cannot work on this card"
        };
        out.push(format!("SIM{slot} {}: {effect}", limit.text()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sha::digest;
    use a22x_carrier_profile::Value;

    fn table(lines: &str) -> Source {
        let body = format!(
            "a22x-carrier-profiles 1\nbase {}\n{lines}",
            a22x_carrier_profile::base(digest)
        );
        let text = format!("{body}end {}\n", digest(body.as_bytes()));
        source(Some(Ok(text.into_bytes())), digest)
    }

    fn identity<'a>(home: Option<&str>, groups: &'a [Vec<u8>; 2]) -> Identity<'a> {
        Identity {
            home: home.map(str::to_owned),
            imsi: "123456".into(),
            groups,
            name: "Made Up Mobile",
        }
    }

    #[test]
    fn the_journal_names_the_operator_and_nothing_of_the_card() {
        let source = table("v ip=4\nv t1=500\np Test_One 0,1\nr 00101 0 4d - 12 Made Up Mobile\n");
        let groups = [vec![0x4d, 0x55], vec![]];
        let found = choose(&source, &identity(Some("00101"), &groups));
        assert_eq!((found.kind, found.name.as_ref()), (Match::Row, "Test_One"));
        let lines = report(1, &source, &found, &effective(&source, &found, ""));
        assert!(lines[0].starts_with("SIM1 carrier profile Test_One; applied: "));
        assert!(lines[0].contains("; not applied: precondition off->on, "));
        // Where the service already does what the profile asks for.
        assert!(!lines[0].contains("t1 "));
        assert_eq!(
            lines[1],
            "SIM1 the operator has IMS over IPv4 only, which is not proven on a phone: it may still work"
        );
        let text = lines.join("\n");
        for private in ["123456", "Made Up", "4d55", "4D"] {
            assert!(!text.contains(private), "{private}");
        }
    }

    fn points(lines: &str) -> Read<ApnTable> {
        let body = format!("a22x-access-points 1\n{lines}");
        let text = format!("{body}end {}\n", digest(body.as_bytes()));
        Tables::new(None, Some(Ok(text.into_bytes())), digest).access
    }

    #[test]
    fn the_journal_says_where_an_access_point_comes_from() {
        let table = points(
            "i 46 46 - no one.test\ni 4 4 - yes two.test\np 0 -\np 1 -\n\
             r 00101 0 - - - -\nr 00101 1 4d - - -\n",
        );
        let plain = Default::default();
        let brand = [vec![0x4d], vec![]];
        let one = access(&table, &identity(Some("00101"), &plain));
        let two = access(&table, &identity(Some("00101"), &brand));
        assert_eq!(one.apn.as_ref().map(CardApn::name), Some("one.test"));
        let line = |a: &Access, used, name| a.report(2, used, name).unwrap();
        assert_eq!(
            line(&one, CardUse::Index, Some("one.test")),
            "SIM2 access point one.test, the same in the table"
        );
        assert!(line(&one, CardUse::Index, Some("x.test")).contains("the table has one.test"));
        assert!(line(&two, CardUse::Card, Some("two.test")).ends_with("which is not sent"));
        assert!(!line(&one, CardUse::Card, Some("one.test")).contains("login"));
        assert!(line(&one, CardUse::Manual, None).contains("by hand"));
        assert!(line(&one, CardUse::Nothing, None).contains("shares its network"));
        let other = access(&table, &identity(Some("00102"), &plain));
        assert!(other.apn.is_none());
        assert!(line(&other, CardUse::Nothing, None).contains("not in the table"));
        // No table and no network: nothing to say.
        let none = access(&None, &identity(Some("00101"), &plain));
        assert!(none.apn.is_none() && none.report(1, CardUse::Nothing, None).is_none());
        let homeless = access(&table, &identity(None, &plain));
        assert!(homeless.report(1, CardUse::Nothing, None).is_none());
        let bad = Tables::new(None, Some(Ok(vec![1])), digest).access;
        let bad = access(&bad, &identity(Some("00101"), &plain));
        assert!(line(&bad, CardUse::Nothing, None).contains("refused"));
    }

    #[test]
    fn a_held_profile_waits_for_the_word_of_the_administrator() {
        let source = table(
            "v held=on\nv integrity=md5\np Free 1\np Held 0\n\
             r 00101 0 - - - -\nr 00102 1 - - - -\n",
        );
        let groups = Default::default();
        let on = |home: Option<&str>, follow: &str| {
            let found = choose(&source, &identity(home, &groups));
            let effective = effective(&source, &found, follow);
            let line = report(1, &source, &found, &effective).remove(0);
            // Nothing which the code cannot follow yet has changed.
            let rest = present().taking(&READY, &effective);
            assert_eq!(rest, effective);
            (effective.integrity.show(), line)
        };
        let (held, line) = on(Some("00102"), "");
        assert_eq!(held, "sha1");
        assert!(line.contains("Held, held; applied: nothing; not applied: "));
        assert_eq!(on(Some("00102"), "other integrity\n").0, "md5,sha1");
        let (free, line) = on(Some("00101"), "");
        assert_eq!(free, "md5");
        assert!(line.contains("Free; applied: integrity sha1->md5, "));
        assert_eq!(on(Some("00101"), "-integrity").0, "sha1");
        // An operator nobody described has the default, not today's values.
        assert_eq!(on(Some("00103"), "").0, "md5,sha1");
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    #[test]
    fn only_the_profile_of_the_card_takes_the_associations_away() {
        let source = table(
            "v held=on\nv ipsec=off\np Free 1\np Held 0,1\n\
             r 00101 0 - - - -\nr 00102 1 - - - -\n",
        );
        let groups = Default::default();
        let on = |home: &str, follow: &str| {
            let found = choose(&source, &identity(Some(home), &groups));
            security(&effective(&source, &found, follow)).ipsec
        };
        assert!(!on("00101", "") && on("00101", "-ipsec"));
        assert!(on("00102", "") && !on("00102", "ipsec"));
        // An operator nobody described, and a card which has not told yet.
        assert!(on("00103", "") && a22x_ims_access::Security::default().ipsec);
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    #[test]
    fn a_profile_which_asks_for_encryption_is_not_offered_less() {
        let offer = |cipher| {
            let s = security(&Profile::with(&[("cipher", cipher)]).unwrap());
            (s.null, s.aes)
        };
        assert_eq!(offer("null"), (true, false));
        assert_eq!(offer("null,3des,aes"), (true, true));
        assert_eq!(offer("3des,aes"), (false, true));
        assert_eq!(offer("3des"), (true, false));
        assert_eq!(wish(&present()), Default::default());
        let tcp = Profile::with(&[("transport", "tcp")]).unwrap();
        assert_eq!(wish(&tcp).transport, a22x_ims_access::Transport::Tcp);
        for (text, naming) in [
            ("first", a22x_ims_access::Naming::First),
            ("tel", a22x_ims_access::Naming::Tel),
            ("sip", a22x_ims_access::Naming::Sip),
        ] {
            let profile = Profile::with(&[("identity", text)]).unwrap();
            assert_eq!(wish(&profile).naming, naming);
        }
        let own = Profile::with(&[("domain", "ims.operator.example")]).unwrap();
        assert_eq!(
            wish(&own).registrar.as_deref(),
            Some("ims.operator.example")
        );
    }

    #[test]
    fn only_a_known_operator_has_a_conference_server() {
        let source = table(
            "v conference=sip:room@example.invalid\nv held=on\n\
             p Held_DE 1\np Own_UA 0\np Plain_PL -\n\
             r 00103 1 - - - -\nr 26002 2 - - - -\nr 26201 0 - - - -\n",
        );
        let none = [vec![], vec![]];
        let server = |home: &str, follow: &str| {
            let found = choose(&source, &identity(Some(home), &none));
            conference(&found, follow, home)
        };
        assert_eq!(
            server("00103", "").as_deref(),
            Some("sip:room@example.invalid")
        );
        assert_eq!(
            server("26002", "").as_deref(),
            Some("sip:mmtel@conf-factory.ims.mnc002.mcc260.3gppnetwork.org")
        );
        assert_eq!(server("26002", "-conference"), None);
        // This card works today; the setting is tried on it by name.
        assert_eq!(server("26201", ""), None);
        assert!(server("26201", "ipsec conference").is_some());
        assert_eq!(server("99999", "conference"), None);
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    #[test]
    fn messages_over_ims_need_the_word_of_the_profile() {
        let source = table(
            "v held=on\nv smsip=on\np Free 1\np Held 0,1\np Plain -\n\
             r 00101 0 - - - -\nr 00102 1 - - - -\nr 00104 2 - - - -\n",
        );
        let groups = Default::default();
        let on = |home: &str, follow: &str| {
            let found = choose(&source, &identity(Some(home), &groups));
            wish(&effective(&source, &found, follow)).smsip
        };
        assert!(on("00101", "") && !on("00101", "-smsip"));
        assert!(!on("00102", "") && on("00102", "smsip"));
        // Neither a known operator without the word nor an unknown one.
        assert!(!on("00103", "smsip") && !on("00104", "smsip"));
        assert!(!wish(&Profile::default()).smsip && !wish(&present()).smsip);
    }

    /// Abroad the card still belongs to its own operator. No code of the
    /// visited network reaches the choice, and none is a home by accident.
    #[test]
    fn a_card_abroad_has_the_profile_and_access_point_of_its_home() {
        let source = table(
            "v held=on\nv ringing=60\np Home_UA 1\np Visited_DE 0\n\
             r 00103 0 - - - -\nr 26201 1 - - - -\n",
        );
        let access_points = points(
            "i 46 4 - no home.test\ni 46 46 - no visited.test\np 0 -\np 1 -\n\
             r 00103 0 - - - -\nr 26201 1 - - - -\n",
        );
        let groups = Default::default();
        let card = identity(Some("00103"), &groups);
        let found = choose(&source, &card);
        assert_eq!(found.name.as_ref(), "Home_UA");
        // A profile which nobody holds is followed from the start.
        let effective = effective(&source, &found, "");
        assert_eq!(effective.integrity.show(), "md5,sha1");
        let apn = access(&access_points, &card).apn;
        assert_eq!(apn.as_ref().map(CardApn::name), Some("home.test"));
    }

    /// Such a card works over the mobile network, not yet over Wi-Fi.
    #[test]
    fn the_way_over_wifi_is_followed_for_a_held_card_too() {
        let source = table("v held=on\nv wifi_groups=2\np Held 0,1\nr 00102 0 - - - -\n");
        let groups = Default::default();
        let found = choose(&source, &identity(Some("00102"), &groups));
        let names = |follow: &str| effective(&source, &found, follow).wifi_groups.show();
        assert_eq!(names(""), "2");
        assert_eq!(names("-wifi_groups"), "14,15,16");
        assert_eq!(effective(&source, &found, "").integrity.show(), "sha1");
    }

    #[test]
    fn without_a_usable_table_every_card_has_the_default() {
        let groups = Default::default();
        let card = identity(Some("00101"), &groups);
        assert!(report(2, &None, &choose(&None, &card), &present()).is_empty());
        for raw in [
            Err(()),
            Ok(vec![]),
            Ok(b"a22x-carrier-profiles 1\n".to_vec()),
        ] {
            let source = source(Some(raw), digest);
            let found = choose(&source, &card);
            assert_eq!(found.profile, Profile::default());
            assert_eq!(effective(&source, &found, "integrity"), present());
            let lines = report(2, &source, &found, &present());
            assert!(lines.len() == 1 && lines[0].starts_with("carrier table refused ("));
        }
        // A card without a home network is not matched by its name alone.
        let source = table("p Test_One -\nr 00101 0 - - - -\n");
        let found = choose(&source, &identity(None, &groups));
        assert_eq!(found.kind, Match::Unknown);
    }
}
