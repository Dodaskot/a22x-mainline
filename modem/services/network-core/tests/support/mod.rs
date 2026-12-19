//! Synthetic projections. This module is never linked into the library.
use a22x_network_core::{
    nm::{Value::*, *},
    *,
};

pub const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 5,
};
pub const TWO: Binding = Binding {
    slot: Slot::Two,
    generation: 4,
};
pub const OWNER: &str = ":1.19";
pub const DEVICE: &str = "/org/freedesktop/NetworkManager/Devices/3";
pub const OTHER: &str = "/org/freedesktop/NetworkManager/Devices/5";
pub const ACTIVE: &str = "/org/freedesktop/NetworkManager/ActiveConnection/4";
pub const PROFILE: &str = "/org/freedesktop/NetworkManager/Settings/7";
pub const UUID: &str = "00000000-0000-0000-0000-000000000033";

#[derive(Clone, Copy)]
pub struct Fixture {
    pub slot: Slot,
    pub port: &'static str,
    pub udi: &'static str,
    pub id: &'static str,
    pub sim: &'static str,
    pub profile_device: &'static str,
    pub profile_port: &'static str,
    pub uuid: &'static str,
    pub version: u64,
    pub rechecked: u64,
    pub state: u32,
    pub reason: u32,
    pub stage: u32,
    pub owner: &'static str,
    pub online: bool,
    pub managed: bool,
    pub auto: bool,
    pub home_only: bool,
    pub second: bool,
    pub ip: &'static str,
}

impl Fixture {
    pub fn new(slot: Slot) -> Self {
        let k = slot as usize;
        Self {
            slot,
            port: PORTS[k],
            udi: MODEMS[k],
            id: DEVICE_IDS[k],
            sim: "",
            profile_device: DEVICE_IDS[k],
            profile_port: PORTS[k],
            uuid: UUID,
            version: 2,
            rechecked: 2,
            state: if slot == Slot::One { 100 } else { 40 },
            reason: 0,
            stage: if slot == Slot::One { 2 } else { 1 },
            owner: OWNER,
            online: true,
            managed: true,
            auto: true,
            home_only: false,
            second: false,
            ip: IFACE,
        }
    }

    pub fn modem(self) -> Modem<'static> {
        Modem {
            device_id: DEVICE_IDS[self.slot as usize],
            sim_id: "",
            sim_operator: "test-home",
            network: "test-network",
        }
    }

    pub fn read<T>(self, visit: impl FnOnce(Read<'_>) -> T) -> T {
        let up = self.state != 30;
        let root = [
            ("NetworkingEnabled", Bool(true)),
            ("WwanEnabled", Bool(self.online)),
            ("WwanHardwareEnabled", Bool(true)),
            (
                "Devices",
                Paths(if self.second {
                    &[OTHER, DEVICE]
                } else {
                    &[DEVICE]
                }),
            ),
            ("ActiveConnections", Paths(if up { &[ACTIVE] } else { &[] })),
        ];
        let props = [
            ("Interface", Text(self.port)),
            ("Udi", Text(self.udi)),
            ("DeviceType", U32(8)),
            ("State", U32(self.state)),
            ("StateReason", Pair(self.state, self.reason)),
            ("Managed", Bool(self.managed)),
            ("Autoconnect", Bool(true)),
            ("ActiveConnection", Object(if up { ACTIVE } else { "/" })),
            ("AvailableConnections", Paths(&[PROFILE])),
            ("IpInterface", Text(self.ip)),
        ];
        let radios = [("DeviceId", Text(self.id))];
        let devices = [
            Device {
                path: DEVICE,
                props: &props,
                modem: &radios,
            },
            Device {
                path: OTHER,
                props: &[
                    ("Interface", Text("other")),
                    ("Udi", Text("other-udi")),
                    ("DeviceType", U32(8)),
                ],
                modem: &[("DeviceId", Text("other-device"))],
            },
        ];
        let item = [
            ("Devices", Paths(&[DEVICE])),
            ("Type", Text("gsm")),
            ("Connection", Object(PROFILE)),
            ("State", U32(self.stage)),
            ("Uuid", Text(UUID)),
        ];
        let active = [Active {
            path: ACTIVE,
            props: &item,
        }];
        let con = [
            ("type", Text("gsm")),
            ("interface-name", Text(self.profile_port)),
            ("autoconnect", Bool(self.auto)),
            ("uuid", Text(self.uuid)),
        ];
        let gsm = [
            ("sim-id", Text(self.sim)),
            ("device-id", Text(self.profile_device)),
            ("home-only", Bool(self.home_only)),
        ];
        let sections: Sections<'_> = &[("connection", &con), ("gsm", &gsm)];
        visit(Read {
            owner: self.owner,
            root: &root,
            devices: &devices[..if self.second { 2 } else { 1 }],
            active: if up { &active } else { &[] },
            connection: Connection {
                path: PROFILE,
                version: self.version,
                rechecked: Some(self.rechecked),
                sections,
            },
        })
    }

    pub fn checked(self, p: &mut Preparation, op: Operation, now: u64) -> Result<u64, Error> {
        self.read(|read| {
            p.checked(
                op,
                now,
                PrepareRead {
                    owner: self.owner,
                    last_owner: self.owner,
                    modem: self.modem(),
                    read,
                },
            )
        })
    }

    pub fn finish(self, p: &mut Preparation, op: Operation, now: u64) -> Result<u64, Error> {
        self.read(|read| {
            p.finish(
                op,
                now,
                StillPreparing {
                    owner: self.owner,
                    root: read.root,
                    path: PROFILE,
                    version: self.version,
                    active: ACTIVE,
                    active_props: read.active.first().map_or(&[][..], |a| a.props),
                    device: DEVICE,
                    device_props: read.devices[0].props,
                },
            )
        })
    }

    pub fn evidence(self, mode: Mode, revision: u64) -> Evidence<'static> {
        let up = mode != Mode::Down;
        let lane = Lane {
            slot: Slot::One,
            phase: 5,
            want: 0,
            step: 0,
            fail: 0,
            switches: 0,
        };
        Evidence {
            revision,
            owns_name: true,
            present: true,
            internet_held: false,
            ready: true,
            data_off: false,
            radio_off: false,
            session: up,
            connected: mode == Mode::Watch,
            other: None,
            plane: Some(Plane {
                lane,
                selected: Some(Slot::One),
                connected: false,
            }),
            modem: self.modem(),
            sim: "/org/freedesktop/ModemManager1/SIM/0",
            sim_slots: &["/org/freedesktop/ModemManager1/SIM/0"],
            primary_slot: 1,
            primary_port: PORTS[0],
            unlocked: true,
            active_sim: true,
            bearer_interface: IFACE,
            bearers: &["/org/freedesktop/ModemManager1/Bearer/0"],
            mms_busy: false,
            cards: "SIM1 READY events=3 latest=READY query=READY\nSIM2 READY\n",
            status: Status {
                stamps_ms: [Some(10), None, None, None, None],
                faults: [Some(0); 4],
                pdn: Some(if up { 5 } else { 0 }),
                registered: Some(1),
                state: Some(2),
            },
            alias_exists: true,
            addresses: b"test-alias",
        }
    }

    pub fn survey<'a>(self, first: Read<'a>, second: Read<'a>, fresh: Evidence<'a>) -> Survey<'a> {
        Survey {
            owner: self.owner,
            first,
            second,
            end: FinalRead {
                owner: self.owner,
                path: PROFILE,
                version: self.version,
                device: DEVICE,
                props: second.devices[0].props,
            },
            fresh,
        }
    }

    pub fn recover(
        self,
        state: &mut Recovery,
        serial: u64,
        now: u64,
        mode: Mode,
        revision: u64,
    ) -> Result<&'static str, Error> {
        let evidence = self.evidence(mode, revision);
        let op = state.prepare(ONE, serial, now, mode, evidence)?;
        self.read(|read| {
            let directed = state.checked(op, now, self.survey(read, read, evidence))?;
            assert_eq!(directed.op, op);
            Ok(match directed.action {
                Action::Remembered => "watch",
                Action::Deactivate { owner, active } => {
                    assert_eq!((owner, active), (self.owner, ACTIVE));
                    "down"
                }
                Action::Activate {
                    owner,
                    path,
                    device,
                } => {
                    assert_eq!((owner, path, device), (self.owner, PROFILE, DEVICE));
                    "up"
                }
            })
        })
    }
}
