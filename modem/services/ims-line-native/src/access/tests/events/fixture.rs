// SPDX-License-Identifier: GPL-2.0-or-later
//! Synthetic VICI stream. No transport, SIM, credentials or message logging.
use super::*;

pub const CONFIRM: &[u8] = &[0, 0, 0, 1, 5];
pub const SERVICE: u64 = 3;
pub const TYPES: [&str; 5] = [
    "ike-update",
    "ike-rekey",
    "child-rekey",
    "ike-updown",
    "child-updown",
];

pub fn segment(data: &[u8]) -> Vec<u8> {
    let mut bytes = (data.len() as u32).to_be_bytes().to_vec();
    bytes.extend(data);
    bytes
}
pub fn named(tag: u8, name: &str) -> Vec<u8> {
    let mut bytes = vec![tag, u8::try_from(name.len()).unwrap()];
    bytes.extend(name.as_bytes());
    bytes
}
pub fn value(key: &str, s: &[u8]) -> Vec<u8> {
    let mut bytes = named(3, key);
    bytes.extend(u16::try_from(s.len()).unwrap().to_be_bytes());
    bytes.extend(s);
    bytes
}
pub fn list(name: &str, items: &[&[u8]]) -> Vec<u8> {
    let mut bytes = named(4, name);
    for item in items {
        bytes.push(5);
        bytes.extend(u16::try_from(item.len()).unwrap().to_be_bytes());
        bytes.extend(*item);
    }
    bytes.push(6);
    bytes
}

pub struct Message<'a> {
    pub event: &'a str,
    pub root: &'a str,
    pub child: &'a str,
    pub up: Option<&'a [u8]>,
    pub ike_fields: Vec<(&'a str, &'a [u8])>,
    pub child_fields: Vec<(&'a str, &'a [u8])>,
    pub ips: Vec<&'a [u8]>,
    pub extra: Vec<u8>,
}

impl<'a> Message<'a> {
    pub fn new(names: (&'a str, &'a str), event: &'a str) -> Self {
        Self {
            event,
            root: names.0,
            child: names.1,
            up: Some(b"yes"),
            ike_fields: vec![
                ("version", b"2"),
                ("uniqueid", b"6"),
                ("state", b"ESTABLISHED"),
                ("initiator", b"yes"),
                ("reauth-time", b"5"),
            ],
            child_fields: vec![
                ("uniqueid", b"8"),
                ("state", b"INSTALLED"),
                ("protocol", b"ESP"),
                ("mode", b"TUNNEL"),
                ("life-time", b"3"),
                ("rekey-time", b"2"),
                ("if-id-in", b"0000000a"),
                ("if-id-out", b"0xa"),
            ],
            ips: vec![b"2001:db8::1"],
            extra: Vec::new(),
        }
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut b = named(7, self.event);
        if let Some(up) = self.up {
            b.extend(value("up", up));
        }
        b.extend(named(1, self.root));
        for (k, v) in &self.ike_fields {
            b.extend(value(k, v));
        }
        // Unknown attributes are length-delimited opaque blobs.
        b.extend(value("synthetic-unused", &[0, 2, 3, 7, 0xff]));
        if !self.ips.is_empty() {
            b.extend(list("local-vips", &self.ips));
        }
        if self.event == "child-updown" {
            b.extend(named(1, "child-sas"));
            b.extend(named(1, "ims-8"));
            b.extend(value("name", self.child.as_bytes()));
            for (k, v) in &self.child_fields {
                b.extend(value(k, v));
            }
            b.extend([2, 2]);
        }
        b.extend(&self.extra);
        b.push(2);
        segment(&b)
    }
}

pub fn assoc() -> Association {
    Association {
        daemon: nz(SERVICE),
        ike: nz(6),
        xfrm_id: NonZeroU32::new(10).unwrap(),
        ifindex: NonZeroU32::new(7).unwrap(),
    }
}

pub fn begin(t: &mut Turn<'_>, s: Slot) -> (Ticket, Monitor) {
    let k = connect(t, s);
    let watch = Monitor::begin(t, k, nz(SERVICE)).unwrap();
    (k, watch)
}

pub fn arm(turn: &mut Turn<'_>, m: &mut Monitor) {
    for (i, name) in TYPES.iter().enumerate() {
        assert!(!m.subscribed());
        assert_eq!(m.subscribe(), Ok(Some(segment(&named(3, name)))));
        assert_eq!(m.subscribe(), Err(Error::InProgress));
        let result = if i == 4 {
            Update::Subscribed
        } else {
            Update::Confirmed
        };
        assert_eq!(m.receive(turn, nz(SERVICE), CONFIRM), Ok(result));
    }
    assert!(m.subscribed());
    assert_eq!(m.subscribe(), Ok(None));
}

pub fn event(turn: &mut Turn<'_>, m: &mut Monitor, name: &str) -> Result<Update> {
    let b = Message::new(m.names(), name).bytes();
    m.receive(turn, nz(SERVICE), &b)
}
pub fn pair(turn: &mut Turn<'_>, m: &mut Monitor, reverse: bool) {
    let (a, b) = if reverse {
        ("child-updown", "ike-updown")
    } else {
        ("ike-updown", "child-updown")
    };
    assert_eq!(event(turn, m, a), Ok(Update::Partial));
    assert_eq!(event(turn, m, b), Ok(Update::Pair));
}

pub fn established(turn: &mut Turn<'_>, s: Slot) -> (Ticket, Monitor) {
    let (k, mut m) = begin(turn, s);
    arm(turn, &mut m);
    let offset = s as u64;
    let (tunnel, proof) = receipt(turn, k, &mut m, 6 + offset, 8 + offset);
    m.corroborate(turn, &tunnel, proof).unwrap();
    assert_eq!(turn.reserve(s, 50), Ok(Some(Work::Register(k))));
    turn.attach(k, scope(k), &tunnel).unwrap();
    turn.registered(k, scope(k), 90).unwrap();
    assert!(matches!(
        turn.choice(s, Destination::Ordinary, Some(media(k))),
        Choice::Wifi { .. }
    ));
    (k, m)
}

pub fn receipt(
    turn: &mut Turn<'_>,
    k: Ticket,
    m: &mut Monitor,
    ike: u64,
    child: u64,
) -> (Tunnel, Association) {
    let extra = k.binding().slot as u32;
    let ike_id = ike.to_string();
    let child_id = child.to_string();
    let xfrm_id = format!("{:08x}", 10 + extra);
    for name in ["ike-updown", "child-updown"] {
        let mut msg = Message::new(m.names(), name);
        msg.ike_fields[1].1 = ike_id.as_bytes();
        msg.child_fields[0].1 = child_id.as_bytes();
        msg.child_fields[6].1 = xfrm_id.as_bytes();
        msg.child_fields[7].1 = xfrm_id.as_bytes();
        let data = msg.bytes();
        let expected = if name == "ike-updown" {
            Update::Partial
        } else {
            Update::Pair
        };
        assert_eq!(m.receive(turn, nz(SERVICE), &data), Ok(expected));
    }
    let mut a = config(k, 120);
    a.child = nz(child);
    let mut b = link(k);
    b.child = nz(child);
    let index = NonZeroU32::new(7 + extra).unwrap();
    b.tunnel_ifindex = Some(index);
    let mut proof = assoc();
    proof.ifindex = index;
    proof.xfrm_id = NonZeroU32::new(10 + extra).unwrap();
    proof.ike = nz(ike);
    (turn.connected(a, b).unwrap(), proof)
}
