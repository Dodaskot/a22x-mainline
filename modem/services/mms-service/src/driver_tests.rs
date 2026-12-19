//! Synthetic driver observations. No files, helper, subscriber or bus.
use super::*;

const SIM1: Binding = Binding {
    slot: Slot::One,
    generation: 3,
};
const SIM2: Binding = Binding {
    slot: Slot::Two,
    ..SIM1
};
const OTHER: Binding = Binding {
    generation: 4,
    ..SIM1
};
const APNS: &[u8] = br#"<apns><apn mcc="001" mnc="01" apn="mms.test"
    type="mms" mmsc="https://mmsc.test/submit"/></apns>"#;
const PROVIDERS: &[u8] = br#"<serviceproviders><gsm><apn value="multimedia.test">
    <usage type="mms"/><mmsc>https://carrier.example/submit</mmsc>
    </apn><network-id mcc="001" mnc="01"/></gsm></serviceproviders>"#;

fn request() -> DriverRequest<'static> {
    DriverRequest {
        owner: SIM1,
        registration: Registration {
            present: true,
            session: true,
            identity_received: true,
            ready: true,
            connected: true,
            modem_connected: true,
            unlock_required: 1,
            primary_slot: 1,
            single_slot: true,
            active: true,
            home: "00101",
            operator: "00101",
            packet_service_state: 2,
            registration_state: 1,
            primary_apn: Some("data.test"),
        },
        providers: Database::Missing,
        apns: Database::Bytes(APNS),
    }
}

#[test]
fn start_uses_provider_priority_and_preserves_a_pending_request() {
    let mut driver = request();
    driver.providers = Database::Bytes(PROVIDERS);
    driver.apns = Database::Unreadable;
    let mut service = Service::default();
    let mut calls = 0;
    let intent = service
        .begin(SIM1, 7, 10, driver, || {
            calls += 1;
            Some(vec![40, 2])
        })
        .unwrap();
    assert_eq!(calls, 1);
    assert_eq!(intent.binding(), SIM1);
    assert_eq!(intent.serial(), 7);
    assert_eq!(service.state().profile().unwrap().apn, "multimedia.test");
    assert!(service.state().published().is_none());
    assert_eq!(
        service
            .begin(SIM1, 8, 11, request(), || panic!("duplicate inventory"))
            .err(),
        Some(Unavailable::InProgress)
    );
    assert!(service.state().intent() == Some(intent));
}

#[test]
fn reject_unstable_inventory_foreign_line_and_ambiguous_apn_before_claim() {
    let mut service = Service::default();
    for (owner, error) in [
        (SIM2, Unavailable::SimUnavailable),
        (OTHER, Unavailable::StaleRequest),
    ] {
        assert_eq!(
            service
                .begin(owner, 1, 1, request(), || panic!("foreign inventory"))
                .err(),
            Some(error)
        );
    }
    for bad in [None, Some(vec![0]), Some(vec![1, 2, 1])] {
        assert_eq!(
            service.begin(SIM1, 1, 1, request(), || bad).err(),
            Some(Unavailable::NotReady)
        );
    }
    let mut source = request();
    source.providers = Database::Unreadable;
    assert_eq!(
        service.begin(SIM1, 1, 1, source, || Some(vec![])).err(),
        Some(Unavailable::UnreadableDatabase)
    );
    source.providers = Database::Missing;
    source.registration.primary_apn = Some("MMS.TEST");
    assert_eq!(
        service.begin(SIM1, 1, 1, source, || Some(vec![])).err(),
        Some(Unavailable::AmbiguousBearer)
    );
    assert!(service.state().intent().is_none());
    assert!(service
        .begin(SIM1, 1, 2, request(), || Some(vec![]))
        .is_ok());
}

fn export(service: &mut Service, intent: Intent, now: u64) {
    let registration = request().registration;
    let actions = service
        .observe(
            SIM1,
            now,
            Event::Confirm {
                registration,
                link: Box::new(Context {
                    request: intent,
                    slot: Slot::One,
                    cid: 4,
                    interface: "mms0".into(),
                    role: "mms".into(),
                    confirmed: true,
                    isolated_routes: true,
                    apn: "mms.test".into(),
                    expires_at_ns: now + 5,
                    v4: Some(Family {
                        address: "192.0.2.41".into(),
                        prefix: 24,
                        ..Default::default()
                    }),
                    v6: None,
                }),
                internet: "data0",
                ims: "ims0",
                path_in_use: false,
            },
        )
        .unwrap();
    let [Action::Export { token, .. }] = actions.as_slice() else {
        panic!("export")
    };
    let done = service
        .observe(
            SIM1,
            now,
            Event::Exported {
                token: *token,
                registration,
                success: true,
            },
        )
        .unwrap();
    assert!(matches!(done.as_slice(), [Action::Advertise { .. }]));
}

#[test]
fn exclude_history_and_keep_only_the_unchanged_push_after_withdrawal() {
    let mut service = Service::default();
    let driver = request();
    let intent = service
        .begin(SIM1, 1, 1, driver, || Some(vec![3, 1]))
        .unwrap();
    export(&mut service, intent, 2);
    let raw = [
        2, 1, 0, 0, 0, 29, 0, 64, 2, 129, 0x21, 0, 4, 0x62, 0x21, 0x51, 0x21, 0x43, 0x65, 0, 14, 6,
        5, 4, 11, 132, 18, 52, 1, 6, 1, 190, 140, 130, 0,
    ];
    let stamp = Stamp {
        dev: 1,
        ino: 2,
        mtime_ns: 3,
        size: 71,
    };
    for id in [1, 3] {
        assert!(matches!(
            service.state.collect(SIM1, id, stamp, &raw),
            Collection::Held
        ));
    }
    assert!(matches!(
        service.state.collect(SIM1, 4, stamp, &raw),
        Collection::Part(_)
    ));
    assert!(matches!(
        service.state.collect(SIM2, 4, stamp, &raw),
        Collection::Sms
    ));
    assert!(matches!(
        service.check(SIM1, 7, driver.registration).as_slice(),
        [Action::Withdraw { .. }]
    ));
    assert!(service.state().intent() == Some(intent));
    export(&mut service, intent, 8);
    let mut changed = driver.registration;
    changed.registration_state = 5;
    assert!(matches!(
        service.check(SIM1, 9, changed).as_slice(),
        [Action::Withdraw { .. }]
    ));
    assert!(service.state().intent().is_none());
    assert!(matches!(
        service.state.collect(SIM1, 4, stamp, &raw),
        Collection::Held
    ));
    let replacement = Stamp { ino: 9, ..stamp };
    assert!(matches!(
        service.state.collect(SIM1, 4, replacement, &raw),
        Collection::Sms
    ));
    service.forget(&[4]);
    assert!(matches!(
        service.state.collect(SIM1, 4, stamp, &raw),
        Collection::Sms
    ));
}
