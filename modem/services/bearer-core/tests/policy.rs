use a22x_bearer_core::*;

#[test]
fn wire_limits_and_reserved_mms_requests_are_explicit() {
    assert_eq!(
        connection_options(&[("apn-type", Value::U32(8))]),
        Err(Error::Unsupported)
    );
    assert_eq!(
        connection_options(&[("other", Value::Other); 65]),
        Err(Error::TooMany)
    );
    assert_eq!(
        connection_options(&[("ip-type", Value::U32(3))]),
        Err(Error::InvalidArgs)
    );
    assert_eq!(SUPPORTED_IP_FAMILIES, 7);
    assert!(STATS.is_empty());
    assert_eq!(ALLOWED_AUTH, 0);
    assert_eq!(CONNECTION_ERROR, ("", ""));
}

#[test]
fn invalid_or_ambiguous_ip_evidence_is_never_published() {
    for alias in [
        "test bad",
        "test :: v4=bad",
        "test :: v4=192.0.2.1 v4=192.0.2.2",
        "test :: v4=192.0.2.1 dns4=not-an-ip",
        "test :: dns4= dns4=",
    ] {
        assert!(matches!(Session::parse(alias), Err(Error::InvalidArgs)));
    }
    let long = "test :: v4=192.0.2.1 dns4=192.0.2.2,192.0.2.3,192.0.2.4,192.0.2.5";
    assert!(matches!(Session::parse(long), Err(Error::TooMany)));
    let empty = Session::parse("test :: v4=0.0.0.0 dns4=192.0.2.53").unwrap();
    assert_eq!(empty.family(), None);
    assert!(matches!(
        bearer_config(empty, Dns64::default(), Family::Ipv4),
        Err(Error::WrongState)
    ));
    let full = Session::parse("test :: v4=192.0.2.1 dns4=,0.0.0.0,192.0.2.53,192.0.2.54").unwrap();
    let visible = bearer_config(full, Dns64::default(), Family::Ipv4)
        .unwrap()
        .ipv4
        .unwrap();
    assert_eq!(
        visible.dns,
        [
            Some([192, 0, 2, 53].into()),
            Some([192, 0, 2, 54].into()),
            None
        ]
    );
}

#[test]
fn registration_requires_complete_unambiguous_current_evidence() {
    let owner = Binding {
        slot: Slot::One,
        generation: 1,
    };
    let row = "registered=3 state=0x2 finished=0 stop=0 blocked=0 error=0";
    let good = Registration::primary(owner, 9, row);
    assert_eq!(
        data_grant(owner, Roaming::Home, Roaming::Any, good),
        Ok(Roaming::Home)
    );
    let replacement = Binding {
        generation: 2,
        ..owner
    };
    assert_eq!(
        data_grant(replacement, Roaming::Home, Roaming::Any, good),
        Err(Error::WrongState)
    );
    for bad in [
        row.replace("registered=3", "registered=0"),
        row.replace("finished=0", "finished=1"),
        row.replace("stop=0", ""),
        row.replace("blocked=0", "blocked=1"),
        row.replace("error=0", "error=1"),
        format!("{row} state=2"),
        format!("{row} stop"),
        row.replace("state=0x2", "state=broken"),
        row.replace("state=0x2", "state=02"),
        row.replace("state=0x2", "state=0x+2"),
    ] {
        assert!(Registration::primary(owner, 1, &bad).is_none());
    }
}

#[test]
fn sim2_projection_does_not_promote_a_locked_or_searching_card() {
    assert_eq!(secondary_state(0, 1, false), 6);
    assert_eq!(secondary_state(0, 0, false), 0);
    assert_eq!(secondary_state(2, 2, true), 2);
    assert_eq!(secondary_state(7, 1, false), 7);
    assert_eq!(secondary_state(8, 1, true), 11);
    let status = simple_status(StatusInput {
        state: 11,
        signal_quality: (73, true),
        access_technologies: 16384,
        current_bands: &[31],
        registration: Some(5),
        operator_name: "Test",
        operator_code: "00101",
    });
    assert_eq!(status.signal_quality, Some((73, true)));
    assert_eq!(status.current_bands, Some([31].as_slice()));
    assert_eq!(status.registration, Some(5));
    assert_eq!(status.operator_name, Some("Test"));
}
