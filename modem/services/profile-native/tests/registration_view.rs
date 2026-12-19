// SPDX-License-Identifier: MIT
use a22x_profile_native::{CardKey, Error, Input, Profile, Readiness, Registration, Services};

const RECORD: &[u8] = b"version=2 run_ns=58 channel=195 boundary=9 card_event=9 cs_event=16 ps_event=19 epoch=5 events=19 status=READY cs=6 ps=6 cs_act=33 ps_act=33\n";

fn online() -> Input<&'static [u8]> {
    Input {
        monotonic_ns: 1,
        record: RECORD,
        expected_run_ns: 58,
        confirmed: Some(CardKey {
            run_ns: 58,
            epoch: 5,
            card_event: 9,
        }),
        services: Services {
            owns_line: true,
            radio_on: true,
            circuit_free: true,
            ims_voice: false,
            sms_free: true,
            ussd_free: true,
            data_selected: true,
            data_connected: true,
            data_allowed: true,
        },
    }
}

#[test]
fn shared_snapshot_has_identical_freshness_and_withdrawal() {
    use a22x_profile_native::Snapshot;
    let (mut text, mut decoded) = (Profile::default(), Profile::default());
    let mut previous = None;
    let cs = b"version=2 run_ns=58 channel=195 boundary=9 card_event=9 cs_event=16 ps_event=19 epoch=5 events=19 status=READY cs=6 ps=1 cs_act=1 ps_act=0\n";
    for (time, run, known, active) in [
        (1, 58, true, true),
        (20_000_000_001, 58, true, true),
        (20_000_000_002, 59, true, true),
        (20_000_000_003, 58, true, true),
        (20_000_000_004, 58, false, true),
        (20_000_000_005, 58, true, true),
        (20_000_000_006, 58, true, false),
        (20_000_000_007, 58, true, true),
        (20_000_000_006, 58, true, true),
    ] {
        let mut raw = online();
        raw.monotonic_ns = time;
        raw.record = cs;
        raw.expected_run_ns = run;
        raw.confirmed = raw.confirmed.filter(|_| known);
        raw.services.radio_on = active;
        let parsed = Input {
            record: Snapshot::parse(raw.record).unwrap(),
            monotonic_ns: raw.monotonic_ns,
            confirmed: raw.confirmed,
            expected_run_ns: raw.expected_run_ns,
            services: raw.services,
        };
        let view = decoded.observe_snapshot(parsed);
        assert_eq!(view, text.observe(raw));
        if time == 20_000_000_001 {
            assert_eq!(view.unwrap().prerequisite, Registration::Circuit);
        }
        if let Some(token) = previous {
            assert_eq!(decoded.current(token), text.current(token));
            if view.is_err() || !active {
                assert!(!decoded.current(token));
            }
        }
        previous = view.ok().and_then(|v| v.generation);
    }
}

#[test]
fn no_data_on_another_line() {
    let mut profile = Profile::default();
    let mut input = online();
    input.services.data_selected = false;
    let v = profile.observe(input).unwrap();
    assert_eq!(
        (
            v.roaming,
            v.registration,
            v.modem_state,
            v.access_technologies
        ),
        (Some(true), 5, 8, 1 << 14)
    );
    assert!(!v.ready.data);
    assert!(v.ready.voice && v.ready.sms && v.ready.ussd);
    let v = profile.observe(online()).unwrap();
    assert!(v.ready.data);
    assert_eq!(v.modem_state, 11);
    assert!(!v.legacy_attach);
}

#[test]
fn withdrawn_line_cannot_reuse_old_token() {
    let mut profile = Profile::default();
    let token = profile.observe(online()).unwrap().generation.unwrap();
    let mut lost = online();
    lost.confirmed = None;
    assert_eq!(profile.observe(lost), Err(Error::StaleCard));
    assert!(!profile.current(token));
    assert_ne!(profile.observe(online()).unwrap().generation, Some(token));
    profile.interrupt();
    assert!(!profile.current(token));
}

#[test]
fn inactive_and_busy_sources_do_not_imply_actions() {
    let mut profile = Profile::default();
    let mut input = online();
    input.services = Services::default();
    let v = profile.observe(input).unwrap();
    assert_eq!(v.ready, Readiness::default());
    assert_eq!(v.generation, None);
    assert!(!v.available);
    assert_eq!(v.prerequisite, Registration::Wait);
}

#[test]
fn conflicting_domains_cannot_authorize_attach() {
    let bytes = String::from_utf8(RECORD.to_vec())
        .unwrap()
        .replace("cs=6", "cs=2");
    let mut profile = Profile::default();
    let v = profile
        .observe(Input {
            record: bytes.as_bytes(),
            ..online()
        })
        .unwrap();
    assert_eq!(v.registration, 4);
    assert_eq!(v.roaming, None);
    assert_eq!(v.prerequisite, Registration::Wait);
    assert!(!v.ready.data);
}
