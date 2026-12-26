// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;
use crate::lab::{Fake, GOOD};

const MS: u64 = SECOND / 1000;

#[derive(Default)]
struct Lab {
    serial: u32,
    calls: Vec<Message>,
    gone: bool,
}

impl Host for Lab {
    fn send(&mut self, message: Message) -> Option<u32> {
        self.serial += 1;
        self.calls.push(message);
        Some(self.serial)
    }
    fn index(&mut self, interface: &str) -> Option<NonZeroU32> {
        assert_eq!(interface, "wlan2");
        NonZeroU32::new(if self.gone { 0 } else { 4 })
    }
}

fn ask(o: &mut Observer, lab: &mut Lab, now: u64, fake: &Fake) -> Option<Uplink> {
    o.poll(now, lab);
    let serial = o.asked.expect("a question").0;
    assert!(!o.reply(&fake.reply(serial + 7), now, lab));
    assert!(o.reply(&fake.reply(serial), now, lab));
    o.uplink().cloned()
}

fn once(fake: &Fake) -> Option<Uplink> {
    ask(&mut Observer::with(None, 1), &mut Lab::default(), 1, fake)
}

#[test]
fn only_one_activated_and_validated_wifi_is_an_uplink() {
    let up = once(&GOOD).unwrap();
    assert_eq!((up.epoch.get(), up.index.get()), (1, 4));
    let servers = ["192.0.2.1", "192.0.2.2", "2001:db8::53"].map(|s| s.parse::<IpAddr>().unwrap());
    assert_eq!(up.link.servers, servers);
    assert_eq!(up.link.node, [2, 0, 0, 0, 0, 1]);
    let six = Fake {
        connectivity: [1, 4],
        address: "169.254.0.9",
        gateway: ["", "fe80::1"],
        ..GOOD
    };
    let up = once(&six).unwrap();
    assert_eq!(up.link.gateway, Some("fe80::1".parse().unwrap()));
    // Without a check of its own, unknown is all it can ever say.
    let quiet = Fake {
        connectivity: [0, 0],
        check: false,
        ..GOOD
    };
    assert!(once(&quiet).is_some());
    for bad in [
        Fake { state: 70, ..GOOD },
        Fake { state: 120, ..GOOD },
        // Nothing, a login page, a limited network, not checked yet.
        Fake {
            connectivity: [1, 1],
            ..GOOD
        },
        Fake {
            connectivity: [2, 2],
            ..GOOD
        },
        Fake {
            connectivity: [3, 3],
            ..GOOD
        },
        Fake {
            connectivity: [0, 0],
            ..GOOD
        },
        Fake {
            gateway: ["", ""],
            ..GOOD
        },
        Fake {
            active: "/",
            ..GOOD
        },
        Fake { devices: 0, ..GOOD },
        Fake { devices: 2, ..GOOD },
    ] {
        assert_eq!(once(&bad), None);
    }
}

#[test]
fn an_epoch_is_one_connection_and_not_one_sample() {
    let (mut o, mut lab) = (Observer::with(None, 1), Lab::default());
    let mut now = 1;
    let mut epoch = |fake: &Fake| {
        let up = ask(&mut o, &mut lab, now, fake);
        // Nothing to do until something changes, or a minute has passed.
        assert_eq!(o.deadline_ns(), now + AGAIN_NS);
        now += AGAIN_NS;
        up.map(|u| u.epoch.get())
    };
    assert_eq!(epoch(&GOOD), Some(1));
    // Another access point of the same network keeps the addresses.
    let roamed = Fake {
        node: "02:00:00:00:00:02",
        ..GOOD
    };
    assert_eq!(epoch(&roamed), Some(1));
    let address = Fake {
        address: "192.0.2.8",
        ..GOOD
    };
    assert_eq!(epoch(&address), Some(2));
    let again = Fake {
        active: "/org/freedesktop/NetworkManager/ActiveConnection/4",
        ..GOOD
    };
    assert_eq!(epoch(&again), Some(3));
    assert_eq!(epoch(&Fake { state: 30, ..GOOD }), None);
    assert_eq!(epoch(&again), Some(4));
}

#[test]
fn a_failed_check_leaves_a_connection_in_use_alone() {
    let (mut o, mut lab) = (Observer::with(None, 1), Lab::default());
    let mut now = 1;
    let mut see = |o: &mut Observer, fake: &Fake| {
        let up = ask(o, &mut lab, now, fake).map(|u| (u.epoch.get(), u.doubtful));
        now += AGAIN_NS;
        (up, o.wifi(), o.strength())
    };
    let login = Fake {
        connectivity: [2, 2],
        strength: 31,
        ..GOOD
    };
    // Connected, but not to the Internet: a reason to tell, and no uplink.
    assert_eq!(see(&mut o, &login), (None, Wifi::Closed, Some(31)));
    assert_eq!(see(&mut o, &GOOD), (Some((1, false)), Wifi::Open, Some(80)));
    assert_eq!(
        see(&mut o, &login),
        (Some((1, true)), Wifi::Closed, Some(31))
    );
    assert_eq!(see(&mut o, &GOOD), (Some((1, false)), Wifi::Open, Some(80)));
    // Another network has to prove itself first.
    let other = Fake {
        active: "/org/freedesktop/NetworkManager/ActiveConnection/4",
        ..login
    };
    assert_eq!(see(&mut o, &other), (None, Wifi::Closed, Some(31)));
    let off = Fake { state: 30, ..GOOD };
    assert_eq!(see(&mut o, &off), (None, Wifi::Absent, None));
}

fn announce(kind: u16, family: u8, index: u32, flags: u32) -> Vec<u8> {
    let mut body = vec![family, 0, 0, 0];
    body.extend(index.to_ne_bytes());
    body.extend(flags.to_ne_bytes());
    let mut out = (16 + body.len() as u32).to_ne_bytes().to_vec();
    out.extend(kind.to_ne_bytes());
    out.extend([0; 10]);
    out.extend(body);
    out
}

#[test]
fn a_lost_link_ends_the_uplink_before_anybody_is_asked() {
    let up = libc::IFF_RUNNING as u32;
    let four = libc::AF_INET as u8;
    for (messages, lost) in [
        (announce(libc::RTM_NEWLINK, 0, 4, 0), true),
        (announce(libc::RTM_DELLINK, 0, 4, up), true),
        (announce(libc::RTM_DELADDR, four, 4, 0), true),
        (
            [
                announce(libc::RTM_NEWROUTE, four, 0, 0),
                announce(libc::RTM_DELADDR, four, 4, 0),
            ]
            .concat(),
            true,
        ),
        (announce(libc::RTM_NEWLINK, 0, 4, up), false),
        // A temporary IPv6 address ends all the time.
        (announce(libc::RTM_DELADDR, 10, 4, 0), false),
        (announce(libc::RTM_NEWLINK, 0, 5, 0), false),
        (announce(libc::RTM_DELADDR, four, 5, 0), false),
    ] {
        let (mut o, mut lab) = (Observer::with(None, 1), Lab::default());
        assert!(ask(&mut o, &mut lab, 1, &GOOD).is_some());
        let change = read(&messages, 4);
        assert_eq!((change.any, change.lost), (true, lost));
        o.changed(change, 9 * SECOND);
        assert_eq!(o.uplink().is_none(), lost);
        // It asks once for all of them, and an equal answer is a new epoch
        // only if the link was gone.
        assert_eq!(o.deadline_ns(), 9 * SECOND + SETTLE_NS);
        let up = ask(&mut o, &mut lab, 9 * SECOND + SETTLE_NS, &GOOD);
        assert_eq!(up.unwrap().epoch.get(), 1 + u64::from(lost));
        assert_eq!(lab.calls.len(), 2);
    }
    // Damaged messages neither loop nor count as a loss.
    for bad in [&[][..], &[0; 16], &[16, 0, 0], &[255; 40]] {
        assert!(!read(bad, 4).lost);
    }
}

#[test]
fn a_change_after_the_question_asks_once_more() {
    let (mut o, mut lab) = (Observer::with(None, 1), Lab::default());
    o.poll(1, &mut lab);
    let change = read(&announce(libc::RTM_NEWROUTE, 2, 0, 0), 0);
    o.changed(change, 2);
    let serial = o.asked.unwrap().0;
    assert!(o.reply(&GOOD.reply(serial), 100 * MS, &mut lab));
    assert_eq!(o.deadline_ns(), 100 * MS + SETTLE_NS);
}

#[test]
fn without_an_answer_there_is_no_uplink() {
    let (mut o, mut lab) = (Observer::with(None, 1), Lab::default());
    assert!(ask(&mut o, &mut lab, 1, &GOOD).is_some());
    let mut now = 1 + AGAIN_NS;
    o.poll(now, &mut lab);
    now = o.deadline_ns();
    o.poll(now, &mut lab);
    assert!(o.uplink().is_none());
    assert_eq!(o.deadline_ns(), now + RETRY_NS);
    // An error reply, and an interface which is gone meanwhile.
    now += RETRY_NS;
    o.poll(now, &mut lab);
    let mut call = lab.calls.pop().unwrap();
    call.set_serial(o.asked.unwrap().0);
    let error = call.error(
        &"org.freedesktop.DBus.Error.ServiceUnknown".into(),
        &std::ffi::CString::new("none").unwrap(),
    );
    assert!(o.reply(&error, now, &mut lab) && o.uplink().is_none());
    lab.gone = true;
    assert!(ask(&mut o, &mut lab, now + AGAIN_NS, &GOOD).is_none());
}

#[test]
fn the_kernel_socket_opens_without_privileges() {
    let mut o = Observer::open(1).unwrap();
    assert!(o.fd().is_some());
    let mut lab = Lab::default();
    o.poll(1, &mut lab);
    assert!(o.uplink().is_none() && lab.calls.len() == 1);
    assert!(index("lo").is_some() && index("no such").is_none());
}
