// SPDX-License-Identifier: GPL-2.0-or-later
use a22x_carrier_profile::*;

#[path = "../../native/mm-daemon/src/sha.rs"]
#[allow(dead_code)]
mod sha;
use sha::digest;

fn parse(lines: &str) -> Result<ApnTable, Fault> {
    let body = format!("a22x-access-points 1\n{lines}");
    let text = format!("{body}end {}\n", digest(body.as_bytes()));
    ApnTable::parse(text.as_bytes(), digest)
}

// Made-up networks and names.
const GOOD: &str = "i 46 46 - no internet.test\ni 46 4 1410 yes brand.test\n\
                    m 46 http://mms.test/x 192.0.2.1:8080 mms.test\n\
                    p 0 0\np 1 -\np - 0\n\
                    r 00101 0 - - - -\nr 00101 1 - - - Brand\nr 00102 2 - - - -\n";

#[test]
fn a_brand_has_its_own_access_point_and_others_that_of_the_network() {
    let table = parse(GOOD).ok().unwrap();
    assert_eq!(table.len(), 3);
    let plain = Card {
        home: "00101",
        ..Card::default()
    };
    let ApnMatch::Row {
        internet: Some(internet),
        messages: Some(messages),
        special: false,
    } = table.select(&plain)
    else {
        panic!("no row for the network");
    };
    assert_eq!(
        (&*internet.name, internet.family),
        ("internet.test", Family::Both)
    );
    assert!(!internet.login && internet.mtu.is_none());
    assert_eq!(&*messages.server, "http://mms.test/x");
    assert_eq!(messages.proxy.as_deref(), Some("192.0.2.1:8080"));
    let brand = Card {
        spn: "BRAND",
        ..plain
    };
    let ApnMatch::Row {
        internet: Some(internet),
        messages: None,
        special: true,
    } = table.select(&brand)
    else {
        panic!("no row for the brand");
    };
    assert_eq!(
        (&*internet.name, internet.roaming),
        ("brand.test", Family::V4)
    );
    assert!(internet.login && internet.mtu == Some(1410));
    // Messages alone are no mobile data.
    let other = Card {
        home: "00102",
        ..plain
    };
    assert!(matches!(
        table.select(&other),
        ApnMatch::Row {
            internet: None,
            messages: Some(_),
            ..
        }
    ));
    let unknown = Card {
        home: "00103",
        ..brand
    };
    assert_eq!(table.select(&unknown), ApnMatch::Unknown);
    assert!(table.knows("00101") && !table.knows("00103"));
}

#[test]
fn every_wrong_line_refuses_the_table() {
    assert!(parse("").is_ok_and(|t| t.is_empty()));
    let entry = "i 46 46 - no a.test\n";
    for bad in [
        "i 46 46 - no A.test\n",
        "i 46 46 - no a_test\n",
        "i 46 46 - no -a\n",
        "i 46 46 - no a..b\n",
        "i 46 46 - no \n",
        "i 46 46 - maybe a.test\n",
        "i 46 46 900 no a.test\n",
        "i 46 46 01400 no a.test\n",
        "i 5 46 - no a.test\n",
        "i 46 - no a.test\n",
        "i 46 46 - no a.test more\n",
        "m 46 ftp://a.test - a.test\n",
        "m 46 http://a.test/\u{e9} - a.test\n",
        "m 46 http://user@a.test - a.test\n",
        "p 0 -\n",
        "p - -\n",
        "r 00101 0 - - - -\n",
        "x\n",
    ] {
        assert_eq!(parse(bad).err(), Some(Fault::Line(2)), "{bad:?}");
    }
    for bad in [entry, "p 1 -\n", "p 00 -\n"] {
        assert_eq!(parse(&format!("{entry}{bad}")).err(), Some(Fault::Line(3)));
    }
    let twice = format!("{entry}p 0 -\np 0 -\n");
    assert_eq!(parse(&twice).err(), Some(Fault::Line(4)));
    let late = format!("{entry}p 0 -\n{}", "i 46 46 - no b.test\n");
    assert_eq!(parse(&late).err(), Some(Fault::Line(4)));
    // One kind of table is not the other.
    let body = "a22x-carrier-profiles 1\n";
    let text = format!("{body}end {}\n", digest(body.as_bytes()));
    assert_eq!(
        ApnTable::parse(text.as_bytes(), digest).err(),
        Some(Fault::Version)
    );
}
