use a22x_profile_policy as policy;
use a22x_profile_service::*;

pub const SEC: u64 = 1_000_000_000;
pub const NOW: u64 = 3 * SEC;
pub const OWNER: Binding = Binding {
    slot: Slot::Two,
    generation: 1,
};

pub fn clock(t: u64) -> Clocks {
    Clocks {
        monotonic_ns: t,
        boottime_ns: t,
    }
}

pub fn snapshot() -> Snapshot {
    let current = Observation::parse(b"version=2 run_ns=1000000000 channel=195 boundary=1 card_event=3 cs_event=4 ps_event=5 epoch=1 events=5 status=READY cs=2 ps=2 cs_act=3 ps_act=3\n").unwrap();
    Snapshot {
        current,
        evidence: Evidence {
            current_line: true,
            no_flight: true,
            same_bus_owned: true,
            awake: true,
            query_idle: true,
            objects: true,
            idle: true,
            primary_query_done: true,
            wake_offset_ns: Some(0),
            quiet_since_monotonic_ns: Some(SEC),
            port_ready: true,
            observed_generation: Some(1),
            line_generation: Some(1),
            registration_count: Some(1),
            lost: Some(0),
            crosscheck: Some(current),
            mms_idle: true,
            legacy: Legacy {
                flags: Some(0),
                d_run: Some(SEC),
                e_run: Some(SEC),
                no_apn_override: true,
                data_enabled: true,
                ims_unregistered: true,
                no_initial_pending: true,
                allowed_modes: 8,
                attach_exists: Some(false),
                device_present: true,
            },
        },
    }
}

pub fn reply() -> Cut {
    let card = Card {
        epoch: 1,
        boundary: 1,
        card_event: 3,
        card_ns: SEC,
        status: 2,
    };
    Cut {
        run: SEC,
        source: SEC,
        control: 1,
        head: 9,
        cards: [card; 2],
        receipts: [
            Receipt {
                serial: 0,
                phase: 0,
                event: 0,
            },
            Receipt {
                serial: 1,
                phase: 3,
                event: 9,
            },
        ],
        ps: 2,
        ps_event: 5,
    }
}

pub fn restore(service: &mut Service, inputs: Inputs<'_>) {
    let now = clock(NOW);
    let s = snapshot();
    let _ = service.bind(OWNER).unwrap();
    let inspect = service.observe(OWNER, now, s).unwrap().ticket.unwrap();
    let pair = Pair {
        serial: 1,
        event: 9,
        source: SEC,
        control: 1,
    };
    let cut = reply();
    let request = service
        .complete(
            inspect,
            now,
            Completion::Inspected {
                cut,
                lookup: Lookup::Existing(pair),
            },
            s,
        )
        .unwrap()
        .ticket
        .unwrap();
    assert!(matches!(request.effect(), Effect::Restore(p) if p == pair));
    let home = Home::new("00101").unwrap();
    let _ = service
        .complete(request, now, Completion::Resolved { cut, home, inputs }, s)
        .unwrap();
}

/// Drive both passes with typed synthetic replies. No D-Bus connection.
pub fn decision(ticket: Ticket, granted: bool) -> Decision {
    let policy = policy::DevicePolicy {
        device: "fixture",
        home: "00101",
        roaming: false,
    };
    let mut reader =
        policy::ReadSettings::<u8>::start(operation(ticket), ticket.issued_ns(), policy).unwrap();
    let ip = policy::Ip {
        method: "auto",
        never_default: false,
    };
    let row = policy::Profile {
        connection: policy::Connection {
            kind: Some("gsm"),
            ..Default::default()
        },
        gsm: policy::Gsm {
            auto_config: true,
            sim_operator_id: policy.home,
            ..Default::default()
        },
        ipv4: ip,
        ipv6: ip,
        ..Default::default()
    };
    let mut stamp = 1;
    let owner = ":1.43";
    let paths = ["/org/freedesktop/NetworkManager/Settings/3"];
    for _ in 0..7 {
        let call = reader.effect().unwrap();
        let (source, reply) = match call.effect {
            policy::Effect::GetNameOwner => (policy::DBUS, policy::Reply::Owner(owner)),
            policy::Effect::ListConnections { .. } => (owner, policy::Reply::Paths(&paths)),
            policy::Effect::GetSettings { .. } => {
                let reply = policy::Reply::Settings {
                    profile: &row,
                    stamp,
                };
                if !granted {
                    stamp += 1;
                }
                (owner, reply)
            }
        };
        if let Some(result) = reader
            .advance(
                call.ticket,
                ticket.issued_ns(),
                policy::Source::SameBus(source),
                reply,
            )
            .unwrap()
        {
            assert_eq!(result.allowed(), granted);
            return result;
        }
    }
    panic!("settings transaction did not finish")
}
