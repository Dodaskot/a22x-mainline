//! Messages are built and consumed in memory. No bus or service is opened.
use super::*;
use a22x_audio_core::HFP_HF;
use dbus::arg::{PropMap, Variant};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};

const OWNER: &str = ":1.37";
type Graph = HashMap<dbus::Path<'static>, HashMap<&'static str, PropMap>>;

#[derive(Default)]
struct Bus {
    sent: Cell<u32>,
    queue: RefCell<VecDeque<Message>>,
}

impl Sender for Bus {
    fn send(&self, mut msg: Message) -> Result<u32, ()> {
        assert!(!msg.get_auto_start());
        let next = self.sent.get() + 1;
        self.sent.set(next);
        msg.set_serial(next);
        self.queue.borrow_mut().push_back(msg);
        Ok(next)
    }
}

impl Bus {
    fn response(&self, dest: &str, sender: &str) -> Message {
        let msg = self.queue.borrow_mut().pop_front().unwrap();
        assert_eq!(msg.destination().as_deref(), Some(dest));
        if dest == BUS {
            assert_eq!(msg.path().as_deref(), Some("/org/freedesktop/DBus"));
            assert_eq!(msg.interface().as_deref(), Some(BUS));
            assert_eq!(msg.member().as_deref(), Some("GetNameOwner"));
            assert_eq!(msg.read1::<&str>().unwrap(), BLUEZ);
        } else {
            assert_eq!(msg.path().as_deref(), Some("/"));
            assert_eq!(msg.interface().as_deref(), Some(MANAGER));
            assert_eq!(msg.member().as_deref(), Some("GetManagedObjects"));
            assert_eq!(msg.iter_init().arg_type(), ArgType::Invalid);
        }
        let mut reply = msg.method_return();
        reply.set_sender(Some(BusName::new(sender).unwrap()));
        reply
    }

    fn owner(&self, name: &str) -> Message {
        self.response(BUS, BUS).append1(name)
    }
}

fn object(connected: Option<bool>, roles: Option<Vec<&'static str>>) -> PropMap {
    let mut props = PropMap::new();
    if let Some(value) = connected {
        props.insert("Connected".into(), Variant(Box::new(value)));
    }
    if let Some(value) = roles {
        let value: Vec<String> = value.into_iter().map(str::to_owned).collect();
        props.insert("UUIDs".into(), Variant(Box::new(value)));
    }
    props.insert("Address".into(), Variant(Box::new(address(1).to_string())));
    props.insert("Ignored".into(), Variant(Box::new(1u32)));
    props
}

fn address(last: u8) -> Address {
    Address([0xaa, 0xbb, 0xcc, 0, 0, last])
}

/// A connected device with the Hands-Free role, always of the same name.
fn named(last: u8, class: Option<u32>, appearance: Option<u16>) -> PropMap {
    let mut props = object(Some(true), Some(vec![HFP_HF]));
    props.insert(
        "Address".into(),
        Variant(Box::new(address(last).to_string())),
    );
    props.insert("Alias".into(), Variant(Box::new("Buds\n".to_owned())));
    if let Some(value) = class {
        props.insert("Class".into(), Variant(Box::new(value)));
    }
    if let Some(value) = appearance {
        props.insert("Appearance".into(), Variant(Box::new(value)));
    }
    props
}

#[test]
fn a_watch_is_offered_but_never_takes_the_voice_alone() {
    let watches = [
        named(2, Some(0x24_0704), None),
        named(3, None, Some(0x00c1)),
    ];
    for watch in watches {
        let alone = sample(graph(vec![watch]));
        assert_eq!(hfp_headset_connected(&alone), Some(false));
        let list = connected_headsets(&alone).unwrap();
        assert!(list.len() == 1 && list[0].watch);
        assert_eq!(a22x_audio_core::target(&list, None), None);
    }
    let both = sample(graph(vec![
        named(2, Some(0x24_0704), None),
        named(1, Some(0x24_0404), None),
    ]));
    assert_eq!(hfp_headset_connected(&both), Some(true));
    let list = connected_headsets(&both).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].name, "Buds", "no control characters");
    assert_eq!(a22x_audio_core::target(&list, None), Some(address(1)));
}

#[test]
fn the_roster_lives_as_long_as_a_call_and_follows_bluez() {
    let bus = Bus::default();
    let mut r = Roster::default();
    r.poll(&bus, 0, false);
    assert_eq!(bus.sent.get(), 0);
    let read = |r: &mut Roster, now, devices| {
        r.poll(&bus, now, true);
        r.reply(&bus, &bus.owner(OWNER));
        let reply = bus.response(OWNER, OWNER).append1(graph(devices));
        r.reply(&bus, &reply);
        // The same reply twice changes nothing.
        r.reply(&bus, &reply);
    };
    read(&mut r, 1, vec![named(2, None, None), named(1, None, None)]);
    let seen: Vec<_> = r.list.iter().map(|h| h.address).collect();
    assert_eq!(seen, [address(1), address(2)], "a stable order");
    r.poll(&bus, 2, true);
    assert_eq!(bus.sent.get(), 2, "not before the next interval");
    read(&mut r, 1 + HFP_RESCAN_NS, vec![named(2, None, None)]);
    assert_eq!(r.list.len(), 1);
    // BlueZ has gone: no list from the past.
    r.poll(&bus, 1 + 2 * HFP_RESCAN_NS, true);
    let call = bus.queue.borrow_mut().pop_front().unwrap();
    let gone = call.error(
        &dbus::strings::ErrorName::new("org.freedesktop.DBus.Error.NameHasNoOwner").unwrap(),
        c"gone",
    );
    r.reply(&bus, &gone);
    assert!(r.list.is_empty());
    read(&mut r, 1 + 3 * HFP_RESCAN_NS, vec![named(2, None, None)]);
    assert_eq!(r.list.len(), 1);
    r.poll(&bus, 2 + 3 * HFP_RESCAN_NS, false);
    assert!(r.list.is_empty());
}

fn graph(devices: Vec<PropMap>) -> Graph {
    devices
        .into_iter()
        .enumerate()
        .map(|(i, props)| {
            (
                dbus::Path::new(format!("/fixture/{i}")).unwrap(),
                HashMap::from([("org.bluez.Device1", props)]),
            )
        })
        .collect()
}

fn connected() -> Graph {
    graph(vec![object(Some(true), Some(vec![HFP_HF]))])
}

fn sample(g: Graph) -> Message {
    let bus = Bus::default();
    owner_request(&bus).unwrap();
    bus.response(BUS, OWNER).append1(g)
}

#[test]
fn same_device_must_be_connected_and_advertise_hands_free() {
    const UPPER: &str = "0000111E-0000-1000-8000-00805F9B34FB";
    const GATEWAY: &str = "0000111f-0000-1000-8000-00805f9b34fb";
    for a in [None, Some(false), Some(true)] {
        for b in [None, Some(false), Some(true)] {
            for x in [None, Some(GATEWAY), Some(UPPER)] {
                for y in [None, Some("0000111e"), Some(HFP_HF)] {
                    let msg = sample(graph(vec![
                        object(a, x.map(|u| vec![GATEWAY, u])),
                        object(b, y.map(|u| vec![u])),
                    ]));
                    let expected = (a == Some(true) && x == Some(UPPER))
                        || (b == Some(true) && y == Some(HFP_HF));
                    assert_eq!(hfp_headset_connected(&msg), Some(expected));
                }
            }
        }
    }
    assert_eq!(hfp_headset_connected(&sample(Graph::new())), Some(false));
    let mut g = connected();
    let interfaces = g.values_mut().next().unwrap();
    let properties = interfaces.remove("org.bluez.Device1").unwrap();
    interfaces.insert("org.bluez.Adapter1", properties);
    assert_eq!(hfp_headset_connected(&sample(g)), Some(false));
}

#[test]
fn malformed_or_extended_reply_cannot_select_an_endpoint() {
    for name in ["UUIDs", "Connected"] {
        let mut props = object(Some(true), Some(vec![HFP_HF]));
        props.insert(name.into(), Variant(Box::new(HFP_HF.to_owned())));
        assert_eq!(hfp_headset_connected(&sample(graph(vec![props]))), None);
    }
    assert_eq!(
        hfp_headset_connected(&sample(connected()).append1(true)),
        None
    );
    let bus = Bus::default();
    owner_request(&bus).unwrap();
    assert_eq!(hfp_headset_connected(&bus.owner("wrong")), None);
}

fn pending() -> (Bus, Discovery<u8>) {
    let bus = Bus::default();
    let mut d = Discovery::new();
    d.poll(&bus, 0, None);
    assert_eq!(bus.sent.get(), 0);
    d.poll(&bus, 10, Some(1));
    d.poll(&bus, 11, Some(1));
    assert_eq!(bus.sent.get(), 1);
    (bus, d)
}

fn through_graph() -> (Bus, Discovery<u8>) {
    let (bus, mut d) = pending();
    d.reply(&bus, 12, &bus.owner(OWNER));
    d.reply(&bus, 13, &bus.response(OWNER, OWNER).append1(connected()));
    assert_eq!(bus.sent.get(), 3);
    (bus, d)
}

#[test]
fn one_owner_one_call_one_confirmation() {
    let (bus, mut d) = through_graph();
    let final_reply = bus.owner(OWNER);
    d.reply(&bus, 14, &final_reply);
    assert_eq!(d.confirmed(15, Some(1)), Some(1));
    d.reply(&bus, 16, &final_reply);
    assert_eq!(d.confirmed(17, Some(1)), None);
    let (bus, mut d) = through_graph();
    d.reply(&bus, 14, &bus.owner(OWNER));
    assert_eq!(d.confirmed(15, Some(2)), None);
    assert_eq!(d.confirmed(16, Some(1)), None);
}

#[test]
fn no_service_stale_serial_or_changed_owner_cannot_select() {
    let (bus, mut d) = pending();
    let msg = bus.queue.borrow_mut().pop_front().unwrap();
    let missing = dbus::MethodErr::failed("no service").to_message(&msg);
    d.reply(&bus, 12, &missing);
    assert_eq!(d.confirmed(13, Some(1)), None);
    d.poll(&bus, HFP_RESCAN_NS + 9, Some(1));
    assert_eq!(bus.sent.get(), 1);
    d.poll(&bus, HFP_RESCAN_NS + 10, Some(1));
    assert_eq!(bus.sent.get(), 2);
    d.reply(&bus, HFP_RESCAN_NS + 11, &missing);
    d.reply(&bus, HFP_RESCAN_NS + 12, &bus.owner(OWNER));
    assert_eq!(bus.sent.get(), 3);
    d.reply(
        &bus,
        HFP_RESCAN_NS + 13,
        &bus.response(OWNER, ":1.38").append1(connected()),
    );
    assert_eq!(bus.sent.get(), 3);
    assert_eq!(d.confirmed(HFP_RESCAN_NS + 14, Some(1)), None);
    let (bus, mut d) = through_graph();
    d.reply(&bus, 14, &bus.owner(":1.38"));
    assert_eq!(d.confirmed(15, Some(1)), None);
}

#[test]
fn shared_deadline_and_cancellation_apply_to_every_stage() {
    let expired = 10 + u64::from(HFP_PROBE_MS) * 1_000_000;
    for stage in 0..4 {
        let (bus, mut d) = pending();
        d.reply(
            &bus,
            if stage == 0 { expired } else { 12 },
            &bus.owner(OWNER),
        );
        if stage > 0 {
            d.reply(
                &bus,
                if stage == 1 { expired } else { 13 },
                &bus.response(OWNER, OWNER).append1(connected()),
            );
        }
        if stage > 1 {
            d.reply(
                &bus,
                if stage == 2 { expired } else { 14 },
                &bus.owner(OWNER),
            );
        }
        assert_eq!(d.confirmed(expired, Some(1)), None);
        assert_eq!(bus.sent.get(), (stage + 1).min(3));
    }
    let (bus, mut d) = through_graph();
    d.cancel();
    d.reply(&bus, 14, &bus.owner(OWNER));
    assert_eq!(d.confirmed(15, Some(1)), None);
}

#[test]
fn disconnected_graph_never_requests_a_route() {
    let (bus, mut d) = pending();
    d.reply(&bus, 12, &bus.owner(OWNER));
    let disconnected = graph(vec![object(Some(false), Some(vec![HFP_HF]))]);
    d.reply(&bus, 13, &bus.response(OWNER, OWNER).append1(disconnected));
    assert_eq!(bus.sent.get(), 2);
    assert_eq!(d.confirmed(14, Some(1)), None);
}

/// Two calls in a row, or a list of calls which changes while BlueZ answers:
/// the headset is asked for at once, not after the pause of the last question.
#[test]
fn a_new_list_of_calls_asks_again_without_a_pause() {
    let (bus, mut d) = pending();
    d.poll(&bus, 1, Some(8));
    assert!(d.pending.is_none(), "another call");
    d.poll(&bus, 2, Some(8));
    assert!(d.pending.is_none(), "the pause of the last question");
    d.restart();
    d.poll(&bus, 3, Some(8));
    assert!(d.pending.is_some());
}
