use apn_core::CommonInternet;

const HOME: &str = r#"<network-id mcc="001" mnc="01"/>"#;
const APN: &str = r#"<apn value="Data.test"><usage type="internet"/></apn>"#;
const ROW: &str = r#"<apn carrier="any" mcc="001" mnc="01" apn="data.test" type="default,supl"/>"#;

fn group(home: &str, apns: &str) -> String {
    format!("<provider><gsm>{home}{apns}</gsm></provider>")
}

fn db(groups: &str, rows: &str) -> Option<CommonInternet> {
    let a = format!("<serviceproviders><country>{groups}</country></serviceproviders>");
    let b = format!("<apns>{rows}</apns>");
    CommonInternet::from_catalogues(a.as_bytes(), b.as_bytes())
}

#[test]
fn shared_across_providers_independent_of_order() {
    let prepaid = APN.replace("Data.test", "prepaid.test");
    let other = APN.replace("Data.test", "other.test");
    let a = group(HOME, &format!("{prepaid}{APN}"));
    let b = group(HOME, &format!("{APN}{other}"));
    let rows = format!(
        "{ROW}{}{ROW}{}",
        ROW.replace("data.", "prepaid."),
        ROW.replace("data.", "other.")
    );
    for groups in [format!("{a}{b}"), format!("{b}{a}")] {
        assert_eq!(db(&groups, &rows).unwrap().get("00101"), Some("data.test"));
    }
}

#[test]
fn no_provider_can_be_ignored_or_break_a_tie() {
    let both = format!("{APN}{}", APN.replace("Data.", "Extra."));
    let a = group(HOME, &both);
    let b = group(HOME, "");
    let c = group(HOME, &APN.replace("Data.", "Different."));
    for groups in [
        a.clone(),
        format!("{a}{b}"),
        format!("{a}{c}"),
        format!("{c}{a}"),
    ] {
        assert_eq!(db(&groups, ROW).unwrap().get("00101"), None);
    }
}

#[test]
fn exact_home_including_leading_zero_and_multi_network_provider() {
    let other = HOME.replace("mnc=\"01\"", "mnc=\"001\"");
    let second = ROW.replace("mnc=\"01\"", "mnc=\"001\"");
    let db = db(
        &group(&format!("{HOME}{other}"), APN),
        &format!("{ROW}{second}"),
    )
    .unwrap();
    for home in ["001001", "00101"] {
        assert_eq!(db.get(home), Some("data.test"));
    }
    for home in ["0011", "00110", "001010", "00201", " 00101"] {
        assert_eq!(db.get(home), None);
    }
}

#[test]
fn unsafe_duplicate_in_either_view_blocks_that_name() {
    let clean = group(HOME, APN);
    for extra in [
        "user=\"\"",
        "proxy=\"proxy.test\"",
        "protocol=\"IP\"",
        "carrier_enabled=\"0\"",
        "mvno_type=\"gid\"",
        "unknown=\"\"",
        "roaming_protocol=\"ipv4v6\"",
    ] {
        let row = ROW.replace("/>", &format!(" {extra}/>"));
        for rows in [format!("{ROW}{row}"), format!("{row}{ROW}")] {
            assert!(db(&clean, &rows).unwrap().get("00101").is_none());
        }
    }
    for inside in [
        "<username/>",
        "<password/>",
        "<authentication/>",
        "<mmsc/>",
        "<gateway/>",
        "<unknown/>",
        "<usage type=\"internet\"/>",
        "<usage type=\"mms\"/>",
    ] {
        let copy = APN.replace("</apn>", &format!("{inside}</apn>"));
        assert!(db(&group(HOME, &format!("{copy}{APN}")), ROW)
            .unwrap()
            .get("00101")
            .is_none());
    }
    for row in [
        "".into(),
        ROW.replace("default,supl", "ims"),
        ROW.replace("data.", "other."),
    ] {
        assert!(db(&clean, &row).unwrap().get("00101").is_none());
    }
}

#[test]
fn restricted_group_or_missing_service_is_not_an_internet_match() {
    for apn in [
        format!("<gid1/>{APN}"),
        APN.replace("internet", "mms"),
        APN.replace("<usage type=\"internet\"/>", ""),
        APN.replace("<apn ", "<apn auth=\"1\" "),
        APN.replace("Data.", "-Data."),
        APN.replace("internet", "ims"),
    ] {
        assert!(db(&group(HOME, &apn), ROW).unwrap().get("00101").is_none());
    }
    let blank = ROW.replace("001", "").replace("01", "");
    assert!(db(&group(HOME, APN), &blank)
        .unwrap()
        .get("00101")
        .is_none());
}

#[test]
fn reject_malformed_document_in_full() {
    let clean = group(HOME, APN);
    for suffix in [
        "<bad>",
        "<provider><network-id/></provider>",
        "<name><gsm/></name>",
        "<provider><gsm><network-id mcc=\"001\" mnc=\"01\"><extra/></network-id></gsm></provider>",
        "<provider><gsm><network-id mcc=\"001\" mnc=\"1\"/></gsm></provider>",
        "<x xmlns=\"urn:test\"/>",
    ] {
        assert!(db(&format!("{clean}{suffix}"), ROW).is_none());
    }
    for suffix in [
        "<wrong/>",
        "<apn>",
        "<apn mcc=\"001\" mnc=\"xy\"/>",
        "<!--<!DOCTYPE-->",
    ] {
        assert!(db(&clean, &format!("{ROW}{suffix}")).is_none());
    }
    assert!(
        CommonInternet::from_catalogues(b"<!DOCTYPE samples><serviceproviders/>", b"<apns/>")
            .is_none()
    );
}

#[test]
fn cap_cross_product_of_homes_and_names() {
    let homes = (0..257)
        .map(|id| format!(r#"<network-id mcc="001" mnc="{id:03}"/>"#))
        .collect::<String>();
    let apns = (0..257)
        .map(|id| APN.replace("Data.", &format!("d{id}.")))
        .collect::<String>();
    assert!(db(&group(&homes, &apns), ROW).is_none());
}
