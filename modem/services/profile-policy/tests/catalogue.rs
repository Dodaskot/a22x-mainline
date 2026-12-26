use a22x_profile_policy::*;

const EMPTY: &[u8] = b"<empty/>";

#[test]
fn malformed_fields_cannot_borrow_digits_from_the_other_component() {
    // Either concatenation would otherwise produce a plausible home network.
    let mbpi = br#"<list>
        <network-id mcc="00" mnc="101"/>
        <network-id mcc="0010" mnc="02"/>
        <network-id mnc="00103"/>
        <network-id mcc="00104"/>
        <network-id mcc="001" mnc="05"/>
    </list>"#;
    let android = br#"<apns>
        <apn mcc="0" mnc="01001"/>
        <apn mcc="0010" mnc="3"/>
        <apn mcc="001" mnc="006"/>
    </apns>"#;
    let keys = networks(mbpi, android, Some(&["00107"])).unwrap();
    assert_eq!(
        keys.iter().map(AsRef::as_ref).collect::<Vec<_>>(),
        ["001006", "00105", "00107"]
    );
}

#[test]
fn combines_exact_tags_and_index_keys_preserving_leading_zeroes() {
    let mbpi = br#"<?xml version="1.0"?>
    <catalogue>
        <group><network-id mcc="001" mnc="01"/></group>
        <network-id mcc="001" mnc="01"/>
        <network-id mcc="001" mnc="00&#50;"/>
        <network-id mcc="001" mnc=" 3"/>
        <network-id mcc="00" mnc="1"/>
        <network-id mcc="001" mnc="0003"/>
        <apn mcc="001" mnc="07"/>
    </catalogue>"#;
    let android = br#"<apns><apn mnc="04" mcc="001"/><network-id mcc="001" mnc="05"/></apns>"#;
    let accepted = networks(mbpi, android, Some(&["00101", "00106"])).unwrap();
    let codes: Vec<_> = accepted.iter().map(AsRef::as_ref).collect();
    assert_eq!(codes, ["001002", "00101", "00104", "00106"]);
}

#[test]
fn elementtree_unqualified_names_only_including_root_matches() {
    let a = br#"<network-id mcc="001" mnc="01"/>"#;
    let b = br#"<apns xmlns:p="urn:fixture">
        <p:apn mcc="001" mnc="02"/>
        <apn xmlns="urn:fixture" mcc="001" mnc="03"/>
        <apn p:mcc="001" mnc="04"/>
        <apn mcc="001" mnc="05"/>
    </apns>"#;
    let codes = networks(a, b, Some(&[])).unwrap();
    assert_eq!(codes.len(), 2);
    assert!(codes.contains("00101") && codes.contains("00105"));
}

#[test]
fn bad_suffix_or_missing_input_discards_earlier_results() {
    assert_eq!(networks(EMPTY, EMPTY, None).err(), Some(Error::InvalidArgs));
    assert_eq!(
        networks(EMPTY, EMPTY, Some(&["bad"])).err(),
        Some(Error::InvalidArgs)
    );
    for raw in [
        b"".as_slice(),
        b"\xff",
        b"<a><b></a>",
        b"<a/><b/>",
        b"<a>&bad;</a>",
        b"<a><!-- <!eNtItY fake> --></a>",
        b"<!DOCTYPE a><a/>",
        br#"<list><apn mcc="001" mnc="01"/></wrong>"#,
    ] {
        for (a, b) in [(EMPTY, raw), (raw, EMPTY)] {
            assert_eq!(
                networks(a, b, Some(&["00101"])).err(),
                Some(Error::Protocol)
            );
        }
    }
}

#[test]
fn four_mib_limit_is_per_catalogue_and_inclusive() {
    let mut raw = Vec::from(EMPTY);
    raw.resize(MAX_CATALOGUE_BYTES, b' ');
    assert!(networks(&raw, &raw, Some(&[])).unwrap().is_empty());
    raw.push(b' ');
    assert_eq!(networks(&raw, EMPTY, Some(&[])).err(), Some(Error::TooMany));
    assert_eq!(networks(EMPTY, &raw, Some(&[])).err(), Some(Error::TooMany));
}
