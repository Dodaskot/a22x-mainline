use a22x_data_service::*;

pub const S: u64 = 1_000_000_000;
pub const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 7,
};
pub const TWO: Binding = Binding {
    slot: Slot::Two,
    generation: 9,
};

pub fn service() -> Service {
    let mut service = Service::default();
    for b in [ONE, TWO] {
        let _ = service.bind(b).unwrap();
    }
    service
}

pub fn cut(now: u64, selected: Binding, physical: Binding) -> Snapshot {
    let lane = net::Lane {
        slot: physical.slot,
        phase: 5,
        want: 0,
        step: 0,
        fail: 0,
        switches: 1,
    };
    let files = Files {
        lane: Some(lane),
        selected: Some(selected.slot),
        explicit: Some(selected.slot),
        stand_in: false,
        owner: net::data_owner(Some(lane), Some(selected.slot)),
        mobile_enabled: true,
        radio_on: true,
        now_ns: now,
        monotonic_ms: now / 1_000_000,
        session: Some(bearer::Session::parse("test 2001:db8::1 v4=192.0.2.3").unwrap()),
        dns64: Default::default(),
        status: net::Status {
            pdn: Some(5),
            registered: Some(1),
            state: Some(2),
            faults: [Some(0); 4],
            ..Default::default()
        },
    };
    let lines = [ONE, TWO].map(|binding| {
        Some(Line {
            ready: true,
            rat: net::PacketRat::Other(2),
            present: true,
            visible: true,
            state: 8,
            unlock_required: 1,
            profile: net::ProfileWork::Resolved(binding),
            registration: Some(bearer::Registration {
                binding,
                packet: 2,
                advertised: 1,
            }),
            modem: Modem {
                device_id: DEVICE_IDS[binding.slot as usize].into(),
                ..Default::default()
            },
            ..Line::new(binding)
        })
    });
    Snapshot { files, lines }
}
