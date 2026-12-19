use a22x_profile_primary::*;

pub const SEC: u64 = 1_000_000_000;
pub const OWNER: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
pub const POLICY: Inputs<'static> = Inputs {
    data: File::Bytes(br#"{"data_profiles_v1":{"00101":["ipv4v6","Data.test"]}}"#),
    initial: File::Missing,
    mbpi: b"<r/>",
    android: b"<apns/>",
    override_exists: false,
};
pub const STATE:&str="t_first=1000 state=2 act=3 registered=12 pdn=5 blocked=0 stop=0 finished=0 error=0 sms_bad=0 sms_seen=1 sms_acked=1";
#[allow(dead_code)]
pub const OLD: &str =
    "type=0x02 apn=old.test user_len=0 pass_len=0 pending=0 auth=0x00 reopen=0 set=8";
#[allow(dead_code)]
pub const NEW: &str =
    "type=0x06 apn=data.test user_len=0 pass_len=0 pending=0 auth=0x00 reopen=0 set=9";
pub fn now(t: u64) -> Clocks {
    Clocks {
        boottime_ns: t,
        monotonic_ns: t,
    }
}
pub fn active() -> Snapshot {
    Snapshot {
        run_ns: SEC,
        card_event: 3,
        ready: true,
        received: true,
        home: Some(Home::new("00101").unwrap()),
        session: false,
        legacy: Some(Legacy::parse(STATE.as_bytes()).unwrap()),
        idle: Idle {
            owns_bus_name: true,
            radio_on: true,
            data_enabled: true,
            no_call: true,
            ims_voice_free: true,
            ims_unregistered: true,
            ims_not_stopping: true,
            voice_idle: true,
            outbox_empty: true,
            mms_idle: true,
            no_ussd: true,
            no_ussi: true,
            ussd_state: 1,
            allowed_modes: 8,
        },
    }
}
pub fn start() -> Service {
    let mut svc = Service::default();
    let _ = svc.bind(OWNER, SEC, 3).unwrap();
    svc
}
pub fn build(
    svc: &mut Service,
    s: Snapshot,
    c: Clocks,
    input: Inputs<'_>,
    ctl: &str,
) -> Option<Ticket> {
    let t = svc.observe(OWNER, c, s).unwrap().ticket?;
    assert_eq!(t.effect(), Effect::Build);
    svc.complete(
        t,
        c,
        Completion::Build {
            inputs: input,
            control: Control::parse(ctl.as_bytes()).ok(),
        },
        s,
    )
    .unwrap()
    .ticket
}
pub fn recheck<'a>(inputs: Inputs<'a>, ctl: &str) -> Recheck<'a> {
    Recheck {
        inputs,
        control: Control::parse(ctl.as_bytes()).unwrap(),
    }
}
