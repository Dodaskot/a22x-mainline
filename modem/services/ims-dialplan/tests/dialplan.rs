use std::borrow::Cow;

use ims_dialplan::{is_e164, normalize_national, DialPlan, SourceStatus};

const LIST: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<!-- Synthetic provider names only -->
<!DOCTYPE serviceproviders SYSTEM "serviceproviders.2.dtd">
<serviceproviders>
  <country code="us">
    <provider><gsm>
      <network-id mcc="001" mnc="01"/>
      <network-id mnc="01" mcc="001"/>
      <network-id mcc="001" mnc="021"/>
      <network-id mcc="001" mnc="03"/>
      <network-id mcc="001" mnc="031"/>
      <network-id mcc="001" mnc="04"/>
      <network-id mcc="001" mnc="05"/>
    </gsm></provider>
  </country>
  <country code="Ca">
    <network-id mcc="001" mnc="041"/>
    <network-id mcc="001" mnc="05"/>
  </country>
  <country code="BAD"><network-id mcc="001" mnc="06"/></country>
  <nested><country code="us"><network-id mcc="001" mnc="07"/></country></nested>
  <network-id mcc="001" mnc="08"/>
  <apn mcc="001" mnc="09"/>
</serviceproviders>"#;

const APNS: &[u8] = br#"<apns>
  <apn mcc="001" mnc="01"/>
  <apn mcc="001" mnc="09"/>
  <apn mcc="001" mnc="019"/>
  <network-id mcc="001" mnc="10"/>
</apns>"#;

#[test]
fn mnc_length_and_region_ambiguity_are_independent() {
    let plan = DialPlan::from_xml(Some(LIST), Some(APNS));
    assert_eq!(plan.providers_status, SourceStatus::Parsed);
    assert_eq!(plan.apns_status, SourceStatus::Parsed);
    for (input, home, region) in [
        ("001010", Some("00101"), Some("US")),
        ("001019", None, Some("US")),
        ("001021", Some("001021"), Some("US")),
        ("001022", None, None),
        ("001031", None, Some("US")),
        ("001041", None, None),
        ("001050", Some("00105"), None),
        ("001060", Some("00106"), None),
        ("001070", Some("00107"), None),
        ("001080", Some("00108"), None),
        ("001090", Some("00109"), None),
        ("001100", None, None),
    ] {
        assert_eq!(plan.home_plmn(input), home);
        assert_eq!(plan.home_region(input), region);
    }
    assert_eq!(
        plan.regions_by_plmn().collect::<Vec<_>>(),
        [
            ("00101", "US"),
            ("001021", "US"),
            ("00103", "US"),
            ("001031", "US"),
            ("00104", "US"),
            ("001041", "CA"),
            ("00105", "CA"),
            ("00105", "US"),
        ]
    );
}

#[test]
fn strict_identity_validation_and_independent_workers() {
    fn shared<T: Send + Sync>() {}
    shared::<DialPlan>();
    let plan = DialPlan::from_xml(Some(LIST), None);
    assert_eq!(plan.apns_status, SourceStatus::Missing);
    for invalid in [
        "",
        "00101",
        "0010100000000000",
        "00101 ",
        "00101\n",
        "00101٠",
        "𝟘01010",
        "001010\0",
    ] {
        assert_eq!(plan.home_plmn(invalid), None);
        assert_eq!(plan.home_region(invalid), None);
    }
    let short = "001010000000000";
    let long = "001021";
    assert_eq!(plan.home_plmn(short), Some("00101"));
    assert_eq!(plan.home_plmn(long), Some("001021"));
    assert_eq!(plan.home_plmn(short), Some("00101"));
}

#[test]
fn parse_failure_rejects_all_rows_of_that_source_only() {
    let bad = br#"<r><country code="US"><network-id mcc="001" mnc="09"/></country><oops></r>"#;
    let plan = DialPlan::from_xml(Some(bad), Some(APNS));
    assert_eq!(plan.providers_status, SourceStatus::Invalid);
    assert_eq!(plan.home_plmn("001090"), Some("00109"));
    assert_eq!(plan.home_region("001090"), None);
    assert_eq!(plan.regions_by_plmn().count(), 0);
    let bad = br#"<r><apn mcc="001" mnc="019"/><oops></r>"#;
    let plan = DialPlan::from_xml(Some(LIST), Some(bad));
    assert_eq!(plan.apns_status, SourceStatus::Invalid);
    assert_eq!(plan.home_plmn("001019"), Some("00101"));
    for xml in [
        b"".as_slice(),
        b"\xff",
        b"\xef\xbb\xbf\xef\xbb\xbf<r/>",
        br#"<!DOCTYPE serviceproviders SYSTEM "another.dtd"><serviceproviders/>"#,
        br#"<!DOCTYPE serviceproviders [<!ENTITY x "x">]><serviceproviders/>"#,
        br#"<r><network-id mcc="001" mcc="001" mnc="01"/></r>"#,
    ] {
        let plan = DialPlan::from_xml(Some(xml), None);
        assert_eq!(plan.providers_status, SourceStatus::Invalid);
        assert_eq!(plan.home_plmn("001010"), None);
    }
}

#[test]
fn only_unqualified_attributes_and_elements_count() {
    let xml = r#"<r xmlns:n="urn:synthetic">
      <!-- <network-id mcc="001" mnc="01"/> -->
      <![CDATA[<network-id mcc="001" mnc="01"/>]]>
      <country code="u&#115;">
        <n:network-id mcc="001" mnc="01"/>
        <network-id n:mcc="001" mnc="01"/>
        <network-id xmlns="urn:other" mcc="001" mnc="01"/>
        <network-id mcc="00&#49;" mnc="01&#x30;"/>
        <network-id mcc="001" mnc="0"/>
        <network-id mcc="001" mnc="0000"/>
        <network-id mcc="001" mnc="０４"/>
      </country>
      <n:country code="ca"><network-id mcc="001" mnc="02"/></n:country>
      <country code="ß"><network-id mcc="001" mnc="03"/></country>
    </r>"#;
    let plan = DialPlan::from_xml(Some(xml.as_bytes()), None);
    assert_eq!(plan.providers_status, SourceStatus::Parsed);
    assert_eq!(plan.home_plmn("001010"), Some("001010"));
    assert_eq!(plan.home_plmn("001011"), None);
    assert_eq!(plan.home_plmn("001020"), Some("00102"));
    assert_eq!(plan.home_region("001020"), None);
    assert_eq!(
        plan.regions_by_plmn().collect::<Vec<_>>(),
        [("001010", "US"), ("00103", "SS")]
    );
}

#[test]
fn direct_e164_borrows_and_does_not_consult_a_formatter_or_identity() {
    let plan = DialPlan::default();
    for number in ["+1000000", "+100000000000000"] {
        assert!(is_e164(number));
        let result = plan.full_number_with(number, "", |_, _| unreachable!());
        assert!(matches!(result, Some(Cow::Borrowed(s)) if s == number));
        assert_eq!(plan.full_number(number, "").as_deref(), Some(number));
    }
    for number in [
        "",
        "+",
        "+100000",
        "+0000000",
        "+1000000000000000",
        "+1000000\n",
        "+100000０",
        "+1 000000",
        "++1000000",
        "1000000",
        "10000000000000000000",
    ] {
        assert!(!is_e164(number));
        assert_eq!(
            plan.full_number_with(number, "", |_, _| unreachable!()),
            None
        );
    }
}

#[test]
fn domestic_conversion_is_guarded_and_output_is_validated() {
    let plan = DialPlan::from_xml(Some(LIST), None);
    for number in [
        "123",
        "*1234567#",
        "123456",
        "123456789012345678901",
        "123456７",
        "1234567\r",
    ] {
        assert_eq!(
            plan.full_number_with(number, "001010", |_, _| unreachable!()),
            None
        );
    }
    assert_eq!(
        plan.full_number_with("1234567", "001041", |_, _| unreachable!()),
        None
    );
    for number in ["1234567", "12345678901234567890"] {
        let out = plan.full_number_with(number, "001031", |national, region| {
            assert_eq!(national, number);
            assert_eq!(region, "US");
            Some("+12025550123".to_owned())
        });
        assert!(matches!(out, Some(Cow::Owned(s)) if s == "+12025550123"));
    }
    for invalid in [
        None,
        Some(""),
        Some("1234567"),
        Some("+0000000"),
        Some("+1000000\n"),
    ] {
        assert_eq!(
            plan.full_number_with("1234567", "001010", |_, _| invalid.map(str::to_owned)),
            None
        );
    }
    assert_eq!(normalize_national("1234567\0", "US"), None);
    assert_eq!(normalize_national("1234567", "U\0"), None);
}
