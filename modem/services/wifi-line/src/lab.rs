// SPDX-License-Identifier: GPL-2.0-or-later
//! NetworkManager's reply for one Wi-Fi link. Only for tests of this crate
//! and of the service which embeds it.
use crate::uplink::{Objects, DEVICE, IP4, IP6, NM, POINT, WIRELESS};
use dbus::{
    arg::{PropMap, RefArg, Variant},
    Message, Path,
};
use std::net::Ipv6Addr;

#[derive(Clone)]
pub struct Fake {
    pub state: u32,
    pub connectivity: [u32; 2],
    pub check: bool,
    pub active: &'static str,
    pub address: &'static str,
    pub gateway: [&'static str; 2],
    pub node: &'static str,
    pub devices: u32,
    pub strength: u8,
}

pub const GOOD: Fake = Fake {
    state: 100,
    connectivity: [4, 0],
    check: true,
    active: "/org/freedesktop/NetworkManager/ActiveConnection/3",
    address: "192.0.2.7",
    gateway: ["192.0.2.1", ""],
    node: "02:00:00:00:00:01",
    devices: 1,
    strength: 80,
};

fn var<T: RefArg + 'static>(value: T) -> Variant<Box<dyn RefArg>> {
    Variant(Box::new(value))
}

fn map(rows: Vec<(&str, Variant<Box<dyn RefArg>>)>) -> PropMap {
    rows.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

impl Fake {
    /// The reply as it comes from the bus, not as it was built.
    pub fn reply(&self, serial: u32) -> Message {
        let mut objects = Objects::new();
        let mut put = |path: &str, kind: &str, rows: PropMap| {
            objects
                .entry(Path::new(path).unwrap().into_static())
                .or_default()
                .insert(kind.to_owned(), rows);
        };
        let root = "/org/freedesktop/NetworkManager";
        let at = |rest: &str| format!("{root}/{rest}");
        let link = |rest: &str| var(Path::new(at(rest)).unwrap());
        put(
            root,
            NM,
            map(vec![("ConnectivityCheckAvailable", var(self.check))]),
        );
        // A modem with the same state is never a candidate.
        for (n, kind) in [(1, 8u32), (2, 2), (3, 2)] {
            if n > 1 + self.devices {
                continue;
            }
            let path = at(&format!("Devices/{n}"));
            put(
                &path,
                DEVICE,
                map(vec![
                    ("DeviceType", var(kind)),
                    ("State", var(self.state)),
                    ("Interface", var(format!("wlan{n}"))),
                    ("Ip4Connectivity", var(self.connectivity[0])),
                    ("Ip6Connectivity", var(self.connectivity[1])),
                    ("ActiveConnection", var(Path::new(self.active).unwrap())),
                    ("Ip4Config", link("IP4Config/5")),
                    ("Ip6Config", link("IP6Config/6")),
                ]),
            );
            put(
                &path,
                WIRELESS,
                map(vec![("ActiveAccessPoint", link("AccessPoint/9"))]),
            );
        }
        put(
            &at("AccessPoint/9"),
            POINT,
            map(vec![
                ("HwAddress", var(self.node.to_owned())),
                ("Strength", var(self.strength)),
            ]),
        );
        let row = |text: &str| -> PropMap { map(vec![("address", var(text.to_owned()))]) };
        put(
            &at("IP4Config/5"),
            IP4,
            map(vec![
                ("Gateway", var(self.gateway[0].to_owned())),
                ("AddressData", var(vec![row(self.address)])),
                (
                    "NameserverData",
                    var(vec![row("192.0.2.1"), row("192.0.2.2")]),
                ),
            ]),
        );
        let server = "2001:db8::53".parse::<Ipv6Addr>().unwrap();
        put(
            &at("IP6Config/6"),
            IP6,
            map(vec![
                ("Gateway", var(self.gateway[1].to_owned())),
                ("Nameservers", var(vec![server.octets().to_vec()])),
            ]),
        );
        let mut call =
            Message::new_method_call(NM, "/org/freedesktop", "a.b", "GetManagedObjects").unwrap();
        call.set_serial(serial);
        call.method_return().append1(objects)
    }
}
