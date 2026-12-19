use a22x_profile_policy::{
    Connection, DevicePolicy, Effect, Gsm, Ip, ReadSettings, Reply, Source, DBUS, VALUE,
};
use a22x_profile_settings::*;
use std::process::Command;

const OWNER: &str = ":1.19";
const PATHS: [&str; 3] = [
    "/org/freedesktop/NetworkManager/Settings/1",
    "/org/freedesktop/NetworkManager/Settings/2",
    "/org/freedesktop/NetworkManager/Settings/3",
];

fn status(result: Preference<'_>) -> &'static str {
    match result {
        Ok(choice) => {
            assert_eq!(choice.path, PATHS[0]);
            match choice.kind {
                Kind::Active => "active",
                Kind::Auto => "auto",
                Kind::Operator => "operator",
                Kind::Sim => panic!("a card identifier is never available"),
            }
        }
        Err(Reject::Malformed) => "malformed",
        Err(Reject::Duplicate) => "duplicate",
        Err(Reject::Ambiguous) => "ambiguous",
        Err(Reject::HomeOnly) => "home-only",
        Err(Reject::None) => "none",
        Err(Reject::UnmatchedActive) => "unmatched-active",
        Err(_) => panic!("unexpected failure on typed input"),
    }
}

fn read(rows: &[Row<'_>], binding: Binding, context: DevicePolicy<'_>, drift: bool) -> (u64, u8) {
    let op = Operation { binding, serial: 1 };
    let mut read = ReadSettings::<bool>::start_pinned(op, 0, context).unwrap();
    let mut pass = 0;
    for calls in 1..=11 {
        let call = read.effect().unwrap();
        let (sender, reply) = match call.effect {
            Effect::GetNameOwner => (DBUS, Reply::Owner(OWNER)),
            Effect::ListConnections { owner } => {
                assert_eq!(owner, OWNER);
                pass += 1;
                (OWNER, Reply::Paths(&PATHS[..rows.len()]))
            }
            Effect::GetSettings { owner, path } => {
                assert_eq!(owner, OWNER);
                let row = rows.iter().find(|row| row.path == path).unwrap();
                // Only an unprojected field of the peer changes.
                (
                    OWNER,
                    Reply::Settings {
                        profile: &row.profile,
                        stamp: drift && pass == 2 && path == PATHS[1],
                    },
                )
            }
        };
        if let Some(done) = read
            .advance(call.ticket, calls, Source::SameBus(sender), reply)
            .unwrap()
        {
            assert_eq!(done.op, op);
            if let Ok(accepted) = &done.result {
                assert_eq!(&*accepted.owner, OWNER);
                assert_eq!(&*accepted.choice.path, PATHS[0]);
            }
            return (calls, u8::from(done.allowed()));
        }
    }
    panic!("reader did not terminate");
}

fn native(slot: Slot, flags: u32) -> String {
    let bit = |i: u32| flags & (1u32 << i) != 0;
    let i = slot as usize;
    let binding = Binding {
        slot,
        generation: 1,
    };
    let modem = Modem {
        device_id: DEVICE_IDS[i],
        sim_id: "",
        sim_operator: "00101",
        network: "",
    };
    let managed = bit(0);
    let roaming = bit(1);
    let own = Profile {
        connection: Connection {
            kind: Some("gsm"),
            interface_name: PORTS[i],
            autoconnect: Some(bit(3)),
            ..Default::default()
        },
        gsm: Gsm {
            device_id: DEVICE_IDS[i],
            home_only: bit(2),
            auto_config: !bit(4),
            initial_eps_bearer_configure: bit(7),
            sim_operator_id: if bit(8) {
                "00102"
            } else if managed {
                ""
            } else {
                "00101"
            },
            ..Default::default()
        },
        ipv4: Ip {
            method: "auto",
            never_default: bit(5),
        },
        ipv6: Ip {
            method: if bit(6) { "manual" } else { "auto" },
            never_default: false,
        },
        marker: managed.then_some(VALUE),
        role: None,
    };
    let mut peer = own;
    peer.gsm.device_id = DEVICE_IDS[1 - i];
    peer.connection.interface_name = PORTS[1 - i];
    let entries = [
        Row {
            path: PATHS[0],
            profile: own,
        },
        Row {
            path: PATHS[1],
            profile: peer,
        },
        Row {
            path: PATHS[2],
            profile: own,
        },
    ];
    let rows = &entries[..2 + usize::from(bit(10))];
    let choice = prefer(
        rows,
        binding,
        modem,
        Some(roaming),
        bit(9).then_some(PATHS[0]),
    );
    let allowed = accepted(rows, binding, modem, roaming);
    let context = DevicePolicy {
        device: modem.device_id,
        home: modem.sim_operator,
        roaming,
    };
    let (calls, accepted_twice) = read(rows, binding, context, bit(11));
    format!(
        "{} {} {} {} {calls} {accepted_twice}",
        u8::from(marked(&own)),
        u8::from(auto(&own, binding)),
        status(choice),
        u8::from(allowed.is_some())
    )
}

#[test]
fn python_equivalence_with_explicit_port_for_8192_synthetic_observations() {
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/reference.py");
    let output = Command::new("/usr/bin/python3")
        .env_clear()
        .args(["-I", "-B", fixture])
        .output()
        .unwrap();
    assert!(output.status.success(), "Python fixture failed");
    let text = std::str::from_utf8(&output.stdout).unwrap();
    let mut rows = text.lines();
    for slot in Slot::ALL {
        for flags in 0..4096 {
            assert_eq!(
                native(slot, flags),
                rows.next().unwrap(),
                "slot {slot:?} case {flags}"
            );
        }
    }
    assert!(rows.next().is_none());
}
