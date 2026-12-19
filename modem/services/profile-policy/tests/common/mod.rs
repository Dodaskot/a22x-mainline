use a22x_profile_policy::*;

pub const POLICY: DevicePolicy<'static> = DevicePolicy {
    device: "fixture",
    home: "00101",
    roaming: false,
};

pub fn operator() -> Profile<'static> {
    let ip = Ip {
        method: "auto",
        never_default: false,
    };
    Profile {
        connection: Connection {
            kind: Some("gsm"),
            ..Default::default()
        },
        gsm: Gsm {
            sim_operator_id: POLICY.home,
            auto_config: true,
            ..Default::default()
        },
        ipv4: ip,
        ipv6: ip,
        ..Default::default()
    }
}

pub fn reserved() -> Profile<'static> {
    let mut profile = operator();
    profile.gsm.sim_operator_id = "";
    profile.gsm.device_id = POLICY.device;
    profile.connection.autoconnect = Some(false);
    profile.marker = Some(VALUE);
    profile
}
