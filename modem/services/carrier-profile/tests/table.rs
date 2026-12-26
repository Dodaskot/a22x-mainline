// SPDX-License-Identifier: GPL-2.0-or-later
use a22x_carrier_profile::*;

#[path = "../../native/mm-daemon/src/sha.rs"]
#[allow(dead_code)]
mod sha;
use sha::digest;

fn seal(lines: &str) -> Vec<u8> {
    let body = format!("a22x-carrier-profiles 1\nbase {}\n{lines}", base(digest));
    format!("{body}end {}\n", digest(body.as_bytes())).into_bytes()
}

fn parse(lines: &str) -> Result<Table, Fault> {
    Table::parse(&seal(lines), digest)
}

// Made-up operators of the test network 001.
const VALUES: &str = "v precondition=off\nv ringing=60\nv ringing=70\nv t1=500\n";
const PROFILES: &str = "p Alpha 0,1\np Beta 2\np Gamma -\n";
const ROWS: &str = "r 001001 1 - - - -\nr 00101 0 - - - -\nr 00101 1 - - - Beta Mobile\n\
                    r 00101 2 - - x5 -\nr 00101 - 21ff - - -\n";

fn table() -> Table {
    parse(&format!("{VALUES}{PROFILES}{ROWS}")).ok().unwrap()
}

fn card<'a>() -> Card<'a> {
    Card {
        home: "00101",
        ..Card::default()
    }
}

#[test]
fn a_profile_is_the_default_with_its_differences() {
    let table = table();
    assert_eq!(
        table.names().collect::<Vec<_>>(),
        ["Alpha", "Beta", "Gamma"]
    );
    let alpha = table.named("Alpha").unwrap();
    assert!(!alpha.precondition && alpha.ringing.get() == 60);
    assert_eq!(
        Profile::default().differences(&alpha),
        [
            ("precondition", "on".into(), "off".into()),
            ("ringing", "90".into(), "60".into())
        ]
    );
    assert_eq!(table.named("Gamma").unwrap(), Profile::default());
    assert!(table.named("Delta").is_none());
}

#[test]
fn the_most_telling_condition_wins_and_nothing_else_is_guessed() {
    let table = table();
    let name = |card: Card| {
        let found = table.select(&card);
        (found.kind, found.name.to_string())
    };
    assert_eq!(name(card()), (Match::Row, "Alpha".into()));
    let spn = Card {
        spn: "beta mobile ",
        ..card()
    };
    assert_eq!(name(spn), (Match::Row, "Beta".into()));
    // IMSI is more telling than GID1, and GID1 more than the name.
    let gid1 = Card {
        gid1: &[0x21],
        ..spn
    };
    assert_eq!(name(gid1), (Match::WithoutIms, "".into()));
    assert_eq!(
        name(Card {
            imsi: "95123",
            ..gid1
        }),
        (Match::Row, "Gamma".into())
    );
    // Five and six digits are different networks, unknown ones the default.
    assert_eq!(
        name(Card {
            home: "001001",
            ..spn
        }),
        (Match::Row, "Beta".into())
    );
    for home in ["00102", "", "0010"] {
        assert_eq!(name(Card { home, ..card() }), (Match::Unknown, "".into()));
    }
    assert!(table.knows("00101") && !table.knows("00102"));
    // An operator without IMS settings has the default, not a neighbour's.
    assert_eq!(table.select(&gid1).profile, Profile::default());
}

#[test]
fn two_equal_matches_are_no_match_unless_they_agree() {
    let select = |rows: &str, card: &Card| {
        let table = parse(&format!("{VALUES}{PROFILES}{rows}")).ok().unwrap();
        table.select(card)
    };
    let two = |second: &str| {
        let rows = format!("r 00101 1 - - 1x -\nr 00101 {second} - - x2 -\n");
        select(
            &rows,
            &Card {
                imsi: "12345",
                ..card()
            },
        )
    };
    let found = two("0");
    assert_eq!(
        (found.kind, found.profile),
        (Match::Ambiguous, Profile::default())
    );
    assert_eq!(
        (two("1").kind, two("1").name.as_ref()),
        (Match::Row, "Beta")
    );
    // The longer prefix of the same file is no contradiction to the other.
    let found = select(
        "r 00101 1 53 - - -\nr 00101 0 537 - - -\n",
        &Card {
            gid1: &[0x53, 0x7a],
            ..card()
        },
    );
    assert_eq!((found.kind, found.name.as_ref()), (Match::Row, "Alpha"));
}

#[test]
fn a_file_with_any_fault_is_refused_as_a_whole() {
    let good = seal(&format!("{VALUES}{PROFILES}{ROWS}"));
    assert!(Table::parse(&good, digest).is_ok());
    // Every damaged byte and every cut.
    for i in 0..good.len() {
        let mut bad = good.clone();
        bad[i] ^= 1;
        assert!(Table::parse(&bad, digest).is_err(), "byte {i}");
        assert!(Table::parse(&good[..i], digest).is_err(), "cut {i}");
    }
    let fault = |raw: &[u8]| Table::parse(raw, digest).err();
    assert_eq!(fault(&[]), Some(Fault::Size));
    assert_eq!(fault(&vec![b'a'; MAX_BYTES + 1]), Some(Fault::Size));
    assert_eq!(fault(b"a22x-carrier-profiles 2\n"), Some(Fault::Version));
    assert_eq!(fault(&[&good[..], b"\n"].concat()), Some(Fault::Digest));
    let body = format!("a22x-carrier-profiles 1\nbase {}\n", "0".repeat(64));
    let other = format!("{body}end {}\n", digest(body.as_bytes()));
    assert_eq!(fault(other.as_bytes()), Some(Fault::Base));
}

#[test]
fn every_line_has_one_spelling_and_known_bounds() {
    for (line, bad) in [
        (3, "v nothing=1\n"),
        (3, "v precondition=yes\n"),
        (3, "v ringing=3601\n"),
        (3, "v ringing=060\n"),
        (3, "v ringing=+60\n"),
        (3, "v codecs=amr,amr\n"),
        (3, "v codecs=\n"),
        (3, "v amrwb_modes=2,1\n"),
        (3, "v amrwb_modes=9\n"),
        (3, "v circuit_voice=503-502\n"),
        (3, "v circuit_voice=500-500\n"),
        (3, "v circuit_voice=500,501\n"),
        (3, "v circuit_voice=299\n"),
        (3, "v domain=localhost\n"),
        (3, "v domain=ims.example..org\n"),
        (3, "v conference=http://a.example\n"),
        (3, "v conference=sip:a@b.example;x=1\n"),
        (3, "v conference=sip:a@{home}.example\n"),
        (3, "v conference=sip:mmtel@conf-factory.{home}\n"),
        (3, "x\n"),
        (3, "\n"),
        (3, "# comment\n"),
        (4, "v t1=500\nv t1=500\n"),
        (4, "v t1=600\nv t1=500\n"),
        (4, "p A -\nv t1=500\n"),
        (3, "p A 0\n"),
        (3, "p A \n"),
        (3, "p A\n"),
        (4, "p B -\np A -\n"),
        (4, "p A -\np A -\n"),
        (5, "v t1=500\nv t2=500\np A 1,0\n"),
        (5, "v t1=500\nv t1=600\np A 0,1\n"),
        (4, "v t1=500\np A 0,\n"),
        (4, "v t1=500\np A 00\n"),
        (3, "r 00101 0 - - - -\n"),
        (3, "r 0010 - - - - -\n"),
        (3, "r 0010100 - - - - -\n"),
        (3, "r 00101f - - - - -\n"),
        (3, "r 00101 - 2G - - -\n"),
        (3, "r 00101 - AB - - -\n"),
        (3, "r 00101 - - - 1234567 -\n"),
        (3, "r 00101 - - - 1a -\n"),
        (3, "r 00101 - - - -\n"),
        (3, "r 00101 - - - - \n"),
        (4, "r 00101 - - - - -\nr 00101 - - - - -\n"),
        (4, "r 00102 - - - - -\nr 00101 - - - - -\n"),
        (4, "r 00101 - - - - -\np A -\n"),
    ] {
        assert_eq!(parse(bad).err(), Some(Fault::Line(line)), "{bad:?}");
    }
}

#[test]
fn every_default_can_be_written_and_read_back() {
    let all = Profile::default().values();
    let all: Vec<(&str, &str)> = all.iter().map(|(n, v)| (*n, v.as_str())).collect();
    assert_eq!(all.len(), Profile::NAMES.len());
    assert_eq!(Profile::with(&all), Some(Profile::default()));
    assert_eq!(Profile::with(&[("ringing", "3601")]), None);
    let text = [
        ("circuit_voice", "403,500-599"),
        ("amrwb_modes", "0,1,2"),
        ("conference", "tel:1234"),
        ("domain", "ims.example.org"),
        ("codecs", "evs,amrwb,amrwb-oa,dtmf"),
        ("cipher", "3des"),
    ];
    let profile = Profile::with(&text).unwrap();
    for (name, value) in text {
        assert!(profile.values().contains(&(name, value.into())), "{name}");
    }
    let mixed = Profile::default().taking(&["cipher", "nothing"], &profile);
    let differences = Profile::default().differences(&mixed);
    assert_eq!(differences, [("cipher", "null,aes".into(), "3des".into())]);
    let codes = &profile.circuit_voice;
    assert!(codes.contains(403) && codes.contains(500) && codes.contains(599));
    assert!(!codes.contains(404) && !codes.contains(600) && !codes.contains(486));
}

#[test]
fn addresses_come_from_the_network_code_of_the_card() {
    let profile = Profile::default();
    assert_eq!(
        profile.domain.of("00101").as_deref(),
        Some("ims.mnc001.mcc001.3gppnetwork.org")
    );
    assert_eq!(
        profile.conference.of("001012").as_deref(),
        Some("sip:mmtel@conf-factory.ims.mnc012.mcc001.3gppnetwork.org")
    );
    let of = |uri, home| {
        Profile::with(&[("conference", uri)])
            .unwrap()
            .conference
            .of(home)
    };
    for (uri, address) in [
        (
            "sip:f@c.{home}",
            "sip:f@c.ims.mnc001.mcc001.3gppnetwork.org",
        ),
        (
            "sip:f@c.{short}",
            "sip:f@c.ims.mnc01.mcc001.3gppnetwork.org",
        ),
        ("sip:f@c.example", "sip:f@c.example"),
    ] {
        assert_eq!(of(uri, "00101").as_deref(), Some(address));
    }
    assert!(profile.domain.of("0010").is_none() && profile.conference.of("0010a").is_none());
}

#[test]
fn what_the_service_cannot_do_has_a_reason() {
    let limits = |fields: &[(&str, &str)]| Profile::with(fields).unwrap().limits();
    assert!(limits(&[]).is_empty());
    assert!(limits(&[("ip", "46")]).is_empty());
    assert_eq!(limits(&[("ip", "4")]), [Limit::OnlyV4]);
    assert!(limits(&[("aka", "akav2")]).is_empty());
    assert_eq!(limits(&[("aka", "md5")]), [Limit::Password]);
    assert_eq!(limits(&[("aka", "none")]), [Limit::NoChallenge]);
    // Without IPsec its algorithms do not matter.
    assert!(limits(&[("ipsec", "off"), ("cipher", "aes")]).is_empty());
    assert!(limits(&[("integrity", "md5")]).is_empty());
    assert!(limits(&[("cipher", "3des,aes")]).is_empty());
    let des = limits(&[("cipher", "3des")]);
    assert_eq!(des, [Limit::OnlyDes]);
    assert!(des[0].worth_trying() && !Limit::Password.worth_trying());
}

#[test]
fn the_way_over_wifi_is_the_standard_one_without_a_wish() {
    let standard = Profile::default();
    for (home, name) in [
        ("26201", "epdg.epc.mnc001.mcc262.pub.3gppnetwork.org"),
        ("310410", "epdg.epc.mnc410.mcc310.pub.3gppnetwork.org"),
    ] {
        assert_eq!(standard.wifi_gateway.of(home).as_deref(), Some(name));
    }
    assert_eq!(standard.wifi_gateway.of("2620"), None);
    let own = Profile::with(&[("wifi_gateway", "epdg.three.ie"), ("wifi_apn", "pcs")]).unwrap();
    assert_eq!(
        own.wifi_gateway.of("27205").as_deref(),
        Some("epdg.three.ie")
    );
    assert_eq!(
        (own.wifi_gateway.of("0"), own.wifi_apn.name()),
        (None, "pcs")
    );
    for (field, bad) in [
        ("wifi_gateway", "69.79.196.12"),
        ("wifi_gateway", "EPDG.example"),
        ("wifi_apn", ""),
        ("wifi_apn", "a b"),
        ("wifi_apn_type", "ims"),
        ("wifi_groups", "1"),
        ("wifi_proof", "none"),
        ("wifi_groups", "14,14"),
        ("wifi_groups", ""),
        ("wifi_pcscf", "21/20"),
        ("wifi_pcscf", "20"),
        ("wifi_pcscf", "020/21"),
        ("wifi_pcscf", "20/32768"),
    ] {
        assert!(Profile::with(&[(field, bad)]).is_none(), "{bad}");
    }
}

/// Without a certificate the server sees the number of the card before it has
/// proved anything. No released row may choose that for a person.
#[test]
fn the_released_rows_ask_every_epdg_for_a_certificate() {
    assert_eq!(Profile::default().wifi_proof, Proof::Certificate);
    let rows = include_str!("../tools/own.txt");
    let rows = rows.lines().filter_map(|l| l.split('#').next());
    let all: Vec<_> = rows.flat_map(str::split_whitespace).collect();
    assert!(all.contains(&"Telekom_DE"));
    assert!(!all.iter().any(|w| w.starts_with("wifi_proof")));
}
