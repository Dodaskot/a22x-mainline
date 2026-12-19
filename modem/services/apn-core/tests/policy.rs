use apn_core::{
    apn_auto, initial_from_catalogue, initial_name, initial_profile, local_apn, valid_apn, Apn,
    Indexed, Initial, IP, IPV4V6, IPV6, MAX_CATALOGUE_BYTES,
};

const HOME: &str = "00101";
const DATA: Indexed<'static> = Indexed::Profile {
    kind: IPV4V6,
    name: "DaTa.Test",
};
const WANTED: (u8, &str, &str, &str) = (IPV4V6, "data.test", "", "");
const PAIR: Initial<'static> = Initial::Pair {
    source: "DATA.test",
    target: "Attach.test",
};
const XML: &[u8] =
    br#"<apns><apn mcc="001" mnc="01" apn="ATTACH.TEST" type=" Supl, DEFAULT "/></apns>"#;

fn catalogue(attributes: &str) -> String {
    format!("<apns><apn mcc='001' mnc='01' apn='data.test' {attributes}/></apns>")
}

#[test]
fn label_boundaries_and_home_validation() {
    for name in [
        "a",
        "1.2",
        "1-A.test",
        &"a".repeat(63),
        &format!("{}.{}", "a".repeat(63), "b".repeat(35)),
    ] {
        assert!(valid_apn(name));
    }
    for name in [
        "",
        "-a",
        "a-",
        "a.",
        ".a",
        "a..b",
        "a_b",
        "é",
        "a\0",
        &"a".repeat(64),
        &format!("{}.{}", "a".repeat(63), "b".repeat(36)),
    ] {
        assert!(!valid_apn(name));
    }
    for home in ["", "0010", "0010100", "0010\n", "0010０"] {
        assert!(apn_auto(home, DATA, Some(XML)).is_none());
        assert!(initial_profile(home, DATA, Some(WANTED), false, Initial::Absent, None).is_none());
    }
}

#[test]
fn supplied_apn_has_priority_and_keeps_case() {
    for (text, kind) in [
        ("ip Mixed.test", IP),
        ("\nipv6\tMixed.test - -\r\n", IPV6),
        ("ipv4v6\u{1c}Mixed.test\u{a0}- -", IPV4V6),
    ] {
        let selected = apn_core::apn_wanted(Some(text), || panic!("unexpected lookup")).unwrap();
        assert!(selected.fields() == (kind, "Mixed.test", "", ""));
    }
    for text in ["", "ip", "IP x", "ipv4 x", "ip x -", "ip x - - extra"] {
        assert!(apn_core::apn_wanted(Some(text), || panic!("unexpected lookup")).is_none());
    }
    let auto = apn_core::apn_wanted(None, || apn_auto(HOME, DATA, None)).unwrap();
    assert!(auto.fields() == WANTED);
    assert!(apn_core::apn_wanted(None, || None).is_none());
}

#[test]
fn only_missing_index_uses_local_catalogue() {
    let auto = apn_auto(HOME, Indexed::Absent, Some(XML)).unwrap();
    assert!(auto.fields() == (IPV4V6, "attach.test", "", ""));
    assert!(apn_auto(HOME, Indexed::Absent, None).is_none());
    for lookup in [
        Indexed::Blocked,
        Indexed::Invalid,
        Indexed::Profile {
            kind: 3,
            name: "data.test",
        },
        Indexed::Profile {
            kind: IP,
            name: "-bad",
        },
    ] {
        assert!(apn_auto(HOME, lookup, Some(XML)).is_none());
    }
    for kind in [IP, IPV6, IPV4V6] {
        let row = Indexed::Profile {
            kind,
            name: "DATA.TEST",
        };
        let auto = apn_auto(HOME, row, Some(b"broken")).unwrap();
        assert!(auto.fields() == (kind, "data.test", "", ""));
    }
    assert!(apn_auto("001010", Indexed::Absent, Some(XML)).is_none());
}

#[test]
fn no_first_row_or_last_row_wins() {
    let data = "<apn mcc='001' mnc='01' apn='Data.test'/>";
    let ignore = "<apn mcc='001' mnc='01' type='mms'/><apn mcc='001' mnc='01' carrier_enabled='False'/><apn mcc='001' mnc='010' apn='different.test'/>";
    let equal = "<apn mcc='001' mnc='01' apn='data.test' type='DEFAULT' protocol='IPv4v6'/>";
    let xml = format!("<apns>{ignore}{data}{equal}{ignore}</apns>");
    let found = local_apn(HOME, xml.as_bytes());
    assert!(found.as_ref().map(Apn::fields) == Some(WANTED));
    for attrs in [
        "apn='other.test'",
        "apn='data.test' protocol='ip'",
        "apn='data.test' user='!'",
        "apn='bad.test' proxy='!'",
        "apn='-bad'",
        "carrier_enabled='unknown'",
    ] {
        let other = format!("<apn mcc='001' mnc='01' {attrs}/>");
        for body in [format!("{data}{other}"), format!("{other}{data}")] {
            assert!(local_apn(HOME, format!("<apns>{body}</apns>").as_bytes()).is_none());
        }
    }
}

#[test]
fn catalogue_filters_and_protocol_aliases() {
    for (attrs, kind) in [("", IPV4V6), ("protocol='IPv4' roaming_protocol='IP'", IP), ("protocol='IPV6' type='*,ims'", IPV6),
        ("protocol='' type='' carrier_enabled='1' network_type_bitmask='0' profile_id='0' apn_set_id='-1' authtype='0'", IPV4V6)] {
        let found = local_apn(HOME, catalogue(attrs).as_bytes()).unwrap();
        assert_eq!(found.fields().0, kind);
    }
    for attrs in [
        "roaming_protocol='ipv6'",
        "protocol='invalid'",
        "type='mms'",
        "type=' '",
        "carrier_enabled=''",
        "bearer='1'",
        "carrier_id='0'",
        "port='0'",
        "mvno_type='x'",
        "auth='0'",
        "authtype='1'",
        "authtype='0' user='!'",
        "user='-'",
        "password='reopen'",
        "user=' '",
        "password='é'",
        &format!("user='{}'", "!".repeat(100)),
    ] {
        assert!(local_apn(HOME, catalogue(attrs).as_bytes()).is_none());
    }
    let field = "!".repeat(99);
    let xml = catalogue(&format!("authtype='-1' user='{field}'"));
    let found = local_apn(HOME, xml.as_bytes()).unwrap();
    assert!(found.fields().2 == field);
}

#[test]
fn malformed_document_and_size_limits_fail_closed() {
    for xml in ["<apns><apn mcc='001' mnc='01' apn='data.test'/></bad>",
        "<apns><apn mcc='001' mnc='01' apn='data.test'/><extra/></apns>",
        "<apns><apn mcc='001' mnc='01' apn='data.test'/><apn xmlns='urn:x'/></apns>",
        "<apns xmlns='urn:x'><apn mcc='001' mnc='01' apn='data.test'/></apns>",
        "<!-- <!DoCtYpE --><apns><apn mcc='001' mnc='01' apn='data.test'/></apns>",
        "<!-- <!entity --><apns><apn mcc='001' mnc='01' apn='data.test'/></apns>",
        "<?xml version='1.0' encoding='no-such-codec'?><apns><apn mcc='001' mnc='01' apn='data.test'/></apns>"] {
        assert!(local_apn(HOME, xml.as_bytes()).is_none());
    }
    let mut xml = XML.to_vec();
    xml.resize(MAX_CATALOGUE_BYTES, b' ');
    assert!(local_apn(HOME, &xml).is_some());
    xml.push(b' ');
    assert!(local_apn(HOME, &xml).is_none());
    assert!(initial_from_catalogue(HOME, "attach.test", &xml).is_none());
}

#[test]
fn exact_initial_whitelist_and_all_matching_rows() {
    let select = |xml: &str| initial_from_catalogue(HOME, "data.test", xml.as_bytes()).is_some();
    for attrs in ["type='supl, default'", "type='Default,Supl' protocol='IPV4V6' carrier='test' carrier_enabled='TRUE' xmlns:x='urn:test'"] {
        assert!(select(&catalogue(attrs)));
    }
    for attrs in [
        "",
        "type='default'",
        "type='default,supl,supl'",
        "type='default,*'",
        "type='default,supl' carrier_enabled='0'",
        "type='default,supl' protocol='ip'",
        "type='default,supl' extra=''",
        "type='default,supl' user=''",
        "type='default,supl' xmlns:x='urn:test' x:carrier='test'",
    ] {
        let xml = catalogue(attrs);
        assert!(!select(&xml));
        let xml = xml.replace(
            "</apns>",
            "<apn mcc='001' mnc='01' apn='data.test' type='default,supl'/></apns>",
        );
        assert!(!select(&xml));
    }
}

#[test]
fn initial_selection_requires_matching_source_and_verified_target() {
    assert_eq!(
        initial_name(HOME, "data.test", Initial::Absent, None).as_deref(),
        Some("data.test")
    );
    assert_eq!(
        initial_name(HOME, "data.test", PAIR, Some(XML)).as_deref(),
        Some("attach.test")
    );
    assert!(initial_name(HOME, "data.test", PAIR, None).is_none());
    for policy in [
        Initial::Invalid,
        Initial::Pair {
            source: "other.test",
            target: "attach.test",
        },
        Initial::Pair {
            source: "data.test",
            target: "DATA.test",
        },
        Initial::Pair {
            source: "data.test",
            target: "bad.",
        },
    ] {
        assert!(initial_name(HOME, "data.test", policy, Some(XML)).is_none());
    }
}

#[test]
fn initial_bytes_require_exact_anonymous_dual_stack_and_no_override() {
    let form = |row, wanted, override_exists, policy| {
        initial_profile(HOME, row, wanted, override_exists, policy, Some(XML))
    };
    for wanted in [
        None,
        Some((IP, "data.test", "", "")),
        Some((IPV4V6, "DATA.test", "", "")),
        Some((IPV4V6, "data.test", "!", "")),
        Some((IPV4V6, "data.test", "", "?")),
    ] {
        assert!(form(DATA, wanted, false, PAIR).is_none());
    }
    for row in [
        Indexed::Invalid,
        Indexed::Blocked,
        Indexed::Absent,
        Indexed::Profile {
            kind: IPV6,
            name: "data.test",
        },
    ] {
        assert!(form(row, Some(WANTED), false, PAIR).is_none());
    }
    assert!(form(DATA, Some(WANTED), true, PAIR).is_none());
    for (policy, name) in [(PAIR, "attach.test"), (Initial::Absent, "data.test")] {
        let mut expected = [0; 320];
        expected[0] = 1;
        expected[1] = 1;
        expected[4..4 + name.len()].copy_from_slice(name.as_bytes());
        expected[105] = 21;
        expected[109] = 6;
        expected[110] = 2;
        assert!(form(DATA, Some(WANTED), false, policy) == Some(expected));
    }
}
