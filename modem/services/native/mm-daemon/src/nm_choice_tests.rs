// SPDX-License-Identifier: GPL-2.0-or-later
//! A stand-in for NetworkManager on a private bus. No real profile is read.
use super::*;
use crate::startup_tests::Fixture;
use dbus::{channel::Sender, Message};
use std::collections::BTreeMap;

type Text = BTreeMap<String, BTreeMap<String, String>>;

/// One row per profile: SIM, preferred, in use.
type Row = (u8, bool, bool);

struct Nm {
    profiles: Vec<Profile>,
    /// This profile cannot be written.
    stuck: Option<usize>,
    /// The error for a question about secrets, if any.
    secrets: Option<&'static str>,
    writes: Vec<usize>,
}

type Make<'a> = &'a dyn Fn() -> Box<dyn RefArg>;

fn props(rows: &[(&str, Make<'_>)]) -> PropMap {
    rows.iter()
        .map(|(key, value)| ((*key).to_owned(), Variant(value())))
        .collect()
}

fn word(value: &str) -> Box<dyn RefArg> {
    Box::new(value.to_owned())
}

fn profile((sim, high, on): Row) -> Profile {
    let metric = if high { PREFERRED } else { STANDBY };
    let device = a22x_network_core::DEVICE_IDS[usize::from(sim) - 1];
    let dns = || Box::new(vec![0x0101_0101u32]) as Box<dyn RefArg>;
    // Lists and dictionaries have to come back as they were.
    let routes = || {
        let route = PropMap::from([("dest".to_owned(), Variant(word("192.0.2.0")))]);
        Box::new(vec![route]) as Box<dyn RefArg>
    };
    let none = || Box::new(Vec::<Vec<u32>>::new()) as Box<dyn RefArg>;
    let family = |method: &'static str| {
        props(&[
            ("method", &|| word(method)),
            ("route-metric", &|| Box::new(metric)),
            ("dns-priority", &|| Box::new(dns_priority(metric))),
            ("dns", &dns),
            ("route-data", &routes),
            ("addresses", &none),
        ])
    };
    Profile::from([
        (
            "connection".to_owned(),
            props(&[
                ("type", &|| word("gsm")),
                ("uuid", &|| word("synthetic")),
                ("autoconnect", &|| Box::new(on)),
            ]),
        ),
        (
            "gsm".to_owned(),
            props(&[
                ("device-id", &|| word(device)),
                ("apn", &|| word("internet.test")),
                ("username", &|| word("user")),
            ]),
        ),
        ("ipv4".to_owned(), family("auto")),
        ("ipv6".to_owned(), family("auto")),
    ])
}

fn shown(profile: &Profile) -> Text {
    let row = |(k, v): (&String, &Variant<Box<dyn RefArg>>)| {
        (k.clone(), format!("{} {:?}", v.0.signature(), v.0))
    };
    profile
        .iter()
        .map(|(name, section)| (name.clone(), section.iter().map(row).collect()))
        .collect()
}

/// As a program gets it from the bus.
fn read_back(profile: Profile) -> Profile {
    let m = Message::new_signal("/test", "org.test.Test", "Test").unwrap();
    m.append1(profile).read1().unwrap()
}

impl Nm {
    fn new(rows: &[Row]) -> Self {
        Self {
            profiles: rows.iter().copied().map(profile).map(read_back).collect(),
            stuck: None,
            secrets: None,
            writes: Vec::new(),
        }
    }

    fn rows(&self) -> Vec<Row> {
        let row = |p: &Profile| {
            let slot = slot(p).unwrap();
            (slot.number(), preferred(p), in_use(p))
        };
        self.profiles.iter().map(row).collect()
    }

    fn answer(&mut self, m: &Message) -> Message {
        let i = m
            .path()
            .and_then(|p| p.rsplit('/').next()?.parse::<usize>().ok());
        match (&*m.member().unwrap(), i) {
            ("ListConnections", None) => {
                let paths: Vec<_> = (0..self.profiles.len())
                    .map(|i| dbus::Path::from(format!("{PATH}/{i}")))
                    .collect();
                m.method_return().append1(paths)
            }
            ("GetSettings", Some(i)) => {
                let mut open = Profile::new();
                for (name, section) in &self.profiles[i] {
                    let section = section
                        .iter()
                        .filter(|(key, _)| *key != "password")
                        .map(|(key, v)| (key.clone(), Variant(v.0.box_clone())))
                        .collect();
                    open.insert(name.clone(), section);
                }
                m.method_return().append1(open)
            }
            ("GetSecrets", Some(_)) if self.secrets.is_some() => {
                m.error(&self.secrets.unwrap().into(), c"none")
            }
            ("GetSecrets", Some(_)) => {
                assert_eq!(m.read1::<&str>().unwrap(), "gsm");
                let secret = props(&[("password", &|| word("secret"))]);
                m.method_return()
                    .append1(Profile::from([("gsm".to_owned(), secret)]))
            }
            ("Update2", Some(i)) if self.stuck == Some(i) => {
                m.error(&"org.test.Failed".into(), c"stuck")
            }
            ("Update2", Some(i)) => {
                let (next, flags, rest) = m.read3::<Profile, u32, PropMap>().unwrap();
                assert!(flags == TO_DISK && rest.is_empty());
                // NetworkManager would delete what is missing here.
                let secret = if self.secrets.is_some() { "" } else { "secret" };
                assert_eq!(text(next.get("gsm"), "password"), secret);
                self.profiles[i] = next;
                self.writes.push(i);
                m.method_return().append1(PropMap::new())
            }
            other => panic!("{other:?}"),
        }
    }
}

fn run(nm: &mut Nm, to: Slot) -> Checked<bool> {
    let bus = Fixture::new().unwrap();
    bus.owner.request_name(NM, false, false, false).unwrap();
    let (owner, observer) = (bus.owner, bus.observer);
    std::thread::scope(|scope| {
        let client = scope.spawn(move || prefer(&observer, to));
        while !client.is_finished() {
            let next = owner
                .channel()
                .blocking_pop_message(Duration::from_millis(20))
                .unwrap();
            if let Some(m) = next.filter(|m| m.path().is_some_and(|p| p.starts_with(PATH))) {
                owner.send(nm.answer(&m)).unwrap();
            }
        }
        client.join().unwrap()
    })
}

#[test]
fn the_preference_and_the_switch_move_to_the_other_slot_and_nothing_else_changes() {
    for (from, to) in [(Slot::One, Slot::Two), (Slot::Two, Slot::One)] {
        for on in [true, false] {
            let row = |s: Slot, high, on| (s.number(), high, on);
            let mut nm = Nm::new(&[row(from, true, on), row(to, false, true)]);
            let before: Vec<_> = nm.profiles.iter().map(shown).collect();
            assert_eq!(run(&mut nm, to), Ok(true));
            assert_eq!(nm.rows(), [row(from, false, on), row(to, true, on)]);
            assert_eq!(nm.writes, [1, 0]);
            for (profile, before) in nm.profiles.iter().zip(before) {
                let mut now = shown(profile);
                assert!(now.get_mut("gsm").unwrap().remove("password").is_some());
                for (name, section) in &before {
                    for (key, value) in section {
                        let ours = ["route-metric", "dns-priority", "autoconnect"];
                        if !ours.contains(&key.as_str()) {
                            assert_eq!(now[name][key], *value, "{name}.{key}");
                        }
                    }
                    assert_eq!(now[name].len(), section.len());
                }
            }
            // Once is enough.
            assert_eq!(run(&mut nm, to), Ok(false));
            assert_eq!(nm.writes.len(), 2);
        }
    }
}

#[test]
fn of_several_profiles_of_a_slot_the_one_in_use_is_taken() {
    let mut nm = Nm::new(&[(1, true, true), (2, false, false), (2, false, true)]);
    assert_eq!(run(&mut nm, Slot::Two), Ok(true));
    assert_eq!(
        nm.rows(),
        [(1, false, true), (2, false, false), (2, true, true)]
    );
}

#[test]
fn a_failure_leaves_one_preferred_profile_or_the_old_one() {
    // No profile for that slot: nothing is written.
    let mut nm = Nm::new(&[(1, true, true)]);
    assert!(run(&mut nm, Slot::Two).is_err());
    assert_eq!((nm.rows(), nm.writes.len()), (vec![(1, true, true)], 0));
    // The new one cannot be written, or the old one.
    for stuck in [0, 1] {
        let mut nm = Nm::new(&[(1, true, true), (2, false, true)]);
        nm.stuck = Some(stuck);
        assert!(run(&mut nm, Slot::Two).is_err());
        assert_eq!(nm.rows(), [(1, true, true), (2, false, true)]);
    }
}

/// Most profiles have no secret at all, and NetworkManager calls that an
/// error. On 24 December the data stayed at the wrong SIM for that reason.
#[test]
fn a_profile_without_a_secret_moves_too_and_an_unreadable_one_stays() {
    for (error, moves) in [(NO_SECRETS, true), ("org.test.PermissionDenied", false)] {
        let mut nm = Nm::new(&[(1, false, true), (2, true, true)]);
        nm.secrets = Some(error);
        assert_eq!(run(&mut nm, Slot::One).is_ok(), moves);
        assert_eq!(nm.rows(), [(1, moves, true), (2, !moves, true)]);
        assert_eq!(nm.writes.len(), if moves { 2 } else { 0 });
        let dns = prop_cast::<i32>(&nm.profiles[0]["ipv4"], "dns-priority");
        assert_eq!(dns, Some(&if moves { 115 } else { 120 }));
    }
}

/// The SIM for the data as the data service reads it, over the same reader.
fn read_choice(bus: &Connection, serial: u64) -> Option<Slot> {
    use a22x_data_service::nm::{Client, Completion, Notice, Query, MATCH_RULES};
    use a22x_network_core::{Binding, Operation};
    let mut client = Client::new();
    for rule in MATCH_RULES {
        bus.add_match_no_cb(rule).unwrap();
    }
    let binding = Binding {
        slot: Slot::One,
        generation: 1,
    };
    let start = std::time::Instant::now();
    let now = || 1 + start.elapsed().as_nanos() as u64;
    let limit = LIMIT.as_nanos() as u64;
    let op = Operation { binding, serial };
    let mm = bus.unique_name().to_string();
    client
        .snapshot(bus, &mm, op, now(), limit, Query::Choice)
        .unwrap();
    loop {
        assert!(now() < limit, "no answer");
        let m = bus
            .channel()
            .blocking_pop_message(Duration::from_millis(20))
            .unwrap();
        let notice = m.and_then(|m| client.dispatch(bus, now(), &m));
        match notice.or_else(|| client.poll(now())) {
            Some(Notice::Complete(Completion::Read(s))) => {
                return s.with_choice(|c| Ok(c.selected())).unwrap();
            }
            Some(Notice::Complete(Completion::Failed { error, .. })) => panic!("{error:?}"),
            _ => (),
        }
    }
}

/// The whole way over the real NetworkManager: the card has moved, the
/// profiles change, and the reader of the data service names the other SIM.
/// The profiles are those of the bench, with and without secrets.
#[test]
#[ignore = "requires the bench with a real NetworkManager on its own bus"]
fn the_data_service_sees_the_move_in_a_real_networkmanager() {
    let bus = Connection::new_system().unwrap();
    bus.request_name("org.freedesktop.ModemManager1", false, false, true)
        .unwrap();
    let all = || -> Vec<(String, Profile)> {
        let (paths,): (Vec<dbus::Path<'static>>,) = bus
            .with_proxy(NM, PATH, LIMIT)
            .method_call(SETTINGS, "ListConnections", ())
            .unwrap();
        let read = |p: dbus::Path<'static>| Some((p.to_string(), whole(&bus, &p).ok()?));
        let mut all: Vec<_> = paths.into_iter().filter_map(read).collect();
        all.sort_by(|a, b| a.0.cmp(&b.0));
        all
    };
    let first = all();
    assert_eq!(first.len(), 2);
    let mut chosen = read_choice(&bus, 1).unwrap();
    for turn in 0..4 {
        let to = Slot::ALL[1 - chosen as usize];
        let moving = Move::begin(to).unwrap();
        let end = loop {
            match moving.poll() {
                Some(end) => break end,
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        };
        assert_eq!(end, Ok(true));
        assert_eq!(read_choice(&bus, 2 + turn), Some(to));
        chosen = to;
    }
    // Back where it was: nothing is lost, not even a secret.
    let changing = |key: &str| matches!(key, "timestamp" | "dns-priority");
    let sorted = |profile: &Profile| {
        let mut all = shown(profile);
        for section in all.values_mut() {
            section.retain(|key, _| !changing(key));
            // The fields of a route come in any order.
            for value in section.values_mut() {
                let mut letters: Vec<char> = value.chars().collect();
                letters.sort_unstable();
                *value = letters.into_iter().collect();
            }
        }
        all
    };
    for ((path, before), (_, after)) in first.iter().zip(&all()) {
        let (before, after) = (sorted(before), sorted(after));
        assert_eq!(before, after, "{path}");
    }
}
