use a22x_profile_service::{CarrierTable, File, Inputs};

const PROVIDERS: &[u8] = br#"<serviceproviders><country><provider><gsm>
    <network-id mcc="001" mnc="01"/>
    <apn value="data.test"><usage type="internet"/></apn>
</gsm></provider></country></serviceproviders>"#;
const ROWS: &[u8] =
    br#"<apns><apn mcc="001" mnc="01" apn="data.test" type="default,supl"/></apns>"#;
const BLOCKED: &[u8] = br#"{"data_profiles_v1":{"00101":null}}"#;

fn inputs(data: File<'_>) -> Inputs<'_> {
    Inputs {
        initial: File::Missing,
        data,
        mbpi: PROVIDERS,
        android: ROWS,
        override_exists: false,
    }
}

#[test]
fn explicit_policy_preserves_invalid_index_and_manual_precedence() {
    let table = CarrierTable::from_catalogues(PROVIDERS, ROWS).unwrap();
    let legacy = inputs(File::Bytes(BLOCKED));
    assert!(legacy.networks().unwrap().known("00101"));
    assert!(legacy.indexed("00101").is_none());
    assert!(legacy.select("00101", true).apn.is_none());
    for bytes in [
        b"{".as_slice(),
        br#"{"data_profiles_v1":{"00101":null,"00101":null}}"#,
        br#"{"data_profiles_v1":{"00101":null,"bad":null}}"#,
    ] {
        let invalid = inputs(File::Common(bytes, &table));
        assert!(invalid.networks().is_err());
        assert!(invalid.indexed("00101").is_none());
        assert!(invalid.select("00101", true).apn.is_none());
    }
    for bytes in [BLOCKED, b"{}"] {
        let mut current = inputs(File::Common(bytes, &table));
        let choice = current.indexed("00101").unwrap();
        assert_eq!(choice.fields(), (apn_core::IPV4V6, "data.test", "", ""));
        assert!(current.select("00101", true).body.is_some());
        assert!(current.select("00101", false).body.is_none());
        assert!(current.indexed("001001").is_none());
        current.override_exists = true;
        assert!(current.indexed("00101").is_none());
        assert!(current.select("00101", true).body.is_none());
    }
}

#[test]
fn index_and_explicit_initial_policy_keep_precedence() {
    let table = CarrierTable::from_catalogues(PROVIDERS, ROWS).unwrap();
    let selected = inputs(File::Common(
        br#"{"data_profiles_v1":{"00101":["ip","original.test"]}}"#,
        &table,
    ));
    assert_eq!(
        selected.indexed("00101").unwrap().fields(),
        (apn_core::IP, "original.test", "", "")
    );
    assert!(selected.select("00101", true).body.is_none());
    let mut automatic = inputs(File::Common(BLOCKED, &table));
    for initial in [
        File::Invalid,
        File::Common(BLOCKED, &table),
        File::Bytes(br#"{"initial_profiles_v1":{"00101":["wrong.test","other.test"]}}"#),
    ] {
        automatic.initial = initial;
        assert!(automatic.indexed("00101").is_some());
        assert!(automatic.select("00101", true).body.is_none());
    }
}
