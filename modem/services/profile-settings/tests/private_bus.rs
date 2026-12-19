//! Test at the wire boundary. Only connect to the private daemon spawned here.
//! The daemon configuration contains no service directories.
use a22x_profile_policy::{CALL_NS, MARKER, NM, SETTINGS, VALUE};
use a22x_profile_settings::*;
use dbus::{
    arg::{PropMap, RefArg, Variant},
    blocking::Connection,
    channel::Sender,
    Message, MessageType, Path,
};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

const DIRECTORY: &str = "org.freedesktop.NetworkManager.Settings";
const PROFILE: &str = "org.freedesktop.NetworkManager.Settings.Connection";
const PATHS: [&str; 2] = [
    "/org/freedesktop/NetworkManager/Settings/1",
    "/org/freedesktop/NetworkManager/Settings/2",
];
static INDEX: AtomicU64 = AtomicU64::new(0);

fn op(slot: Slot) -> Operation {
    Operation {
        binding: Binding {
            slot,
            generation: 1,
        },
        serial: 1,
    }
}

fn modem(slot: Slot) -> Modem<'static> {
    Modem {
        device_id: DEVICE_IDS[slot as usize],
        sim_id: "",
        sim_operator: "00101",
        network: "",
    }
}

fn start(settings: &mut Settings<'_>, op: Operation) {
    settings.bind(op.binding).unwrap();
    settings
        .start(op, 0, modem(op.binding.slot), false)
        .unwrap();
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Bus {
    conn: Connection,
    nm: Connection,
    other: Connection,
    _daemon: Daemon,
}

impl Bus {
    fn private() -> Self {
        let socket = format!(
            "unix:abstract=/a22x-profile-test-{}-{}",
            std::process::id(),
            INDEX.fetch_add(1, Ordering::Relaxed)
        );
        let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/private-bus.conf");
        let mut daemon = Daemon(
            Command::new("/usr/bin/dbus-daemon")
                .env_clear()
                .args([
                    &format!("--config-file={config}"),
                    &format!("--address={socket}"),
                    "--nofork",
                    "--print-address=1",
                    "--nopidfile",
                ])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let addr = BufReader::new(daemon.0.stdout.take().unwrap())
            .lines()
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(addr.split(',').next(), Some(socket.as_str()));
        let nm = Connection::new_address(&addr).unwrap();
        nm.request_name(NM, false, false, true).unwrap();
        let conn = Connection::new_address(&addr).unwrap();
        for rule in MATCH_RULES {
            conn.add_match_no_cb(rule).unwrap();
        }
        let other = Connection::new_address(&addr).unwrap();
        Self {
            conn,
            nm,
            other,
            _daemon: daemon,
        }
    }

    fn drive<'bus>(
        &'bus self,
        settings: &mut Settings<'bus>,
        mode: Mode,
    ) -> (Vec<Decision>, [usize; 3]) {
        let stop = Instant::now() + Duration::from_secs(10);
        let mut calls = [0; 3];
        let mut done = Vec::new();
        let mut tick = 0;
        while settings.deadline_ns().is_some() {
            assert!(Instant::now() < stop, "private fixture stalled");
            tick += 1;
            done.extend(settings.step(&self.conn, tick));
            self.conn.channel().flush();
            self.nm.channel().read_write(Some(Duration::ZERO)).unwrap();
            while let Some(m) = self.nm.channel().pop_message() {
                if m.msg_type() != MessageType::MethodCall {
                    continue;
                }
                assert_eq!(m.destination().as_deref(), Some(&*self.nm.unique_name()));
                assert_eq!(m.sender().as_deref(), Some(&*self.conn.unique_name()));
                assert!(!m.get_auto_start());
                assert!(m.iter_init().arg_type() == dbus::arg::ArgType::Invalid);
                let reply = match m.member().as_deref() {
                    Some("ListConnections") => {
                        assert_eq!(m.interface().as_deref(), Some(DIRECTORY));
                        assert_eq!(m.path().as_deref(), Some(SETTINGS));
                        calls[0] += 1;
                        if mode == Mode::Withdraw {
                            self.nm.release_name(NM).unwrap();
                            continue;
                        }
                        if mode == Mode::Signal {
                            let signal = Message::new_signal(PATHS[0], PROFILE, "Updated").unwrap();
                            self.nm.send(signal).unwrap();
                            self.nm.channel().flush();
                            continue;
                        }
                        let mut paths = PATHS.map(|p| Path::new(p).unwrap()).to_vec();
                        if calls[0] % 2 == 1 {
                            paths.reverse();
                        }
                        m.method_return().append1(paths)
                    }
                    Some("GetSettings") => {
                        assert_eq!(m.interface().as_deref(), Some(PROFILE));
                        let i = PATHS
                            .iter()
                            .position(|p| Some(*p) == m.path().as_deref())
                            .unwrap();
                        calls[i + 1] += 1;
                        let row = profile(i, mode, calls[i + 1]);
                        m.method_return().append1(row)
                    }
                    _ => panic!("unexpected NM method"),
                };
                if mode == Mode::Unrelated {
                    // An unrelated synthetic event stays in memory. The bus
                    // itself delivers only the matching owner's real reply.
                    let mut unrelated = m.method_return();
                    unrelated.set_sender(Some(self.other.unique_name()));
                    assert!(settings.dispatch(&self.conn, tick, &unrelated).is_empty());
                }
                self.nm.send(reply).unwrap();
                self.nm.channel().flush();
            }
            if let Some(message) = self
                .conn
                .channel()
                .blocking_pop_message(Duration::from_millis(1))
                .unwrap()
            {
                done.extend(settings.dispatch(&self.conn, tick, &message));
                if mode == Mode::Unrelated {
                    assert!(settings.dispatch(&self.conn, tick, &message).is_empty());
                }
            }
        }
        assert!(settings.expire(CALL_NS * 10).is_empty());
        (done, calls)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Stable,
    Drift,
    Crossed,
    Card,
    BadType,
    Signal,
    Withdraw,
    Unrelated,
}

fn arg(v: impl RefArg + 'static) -> Variant<Box<dyn RefArg>> {
    Variant(Box::new(v))
}

fn profile(i: usize, mode: Mode, pass: usize) -> HashMap<String, PropMap> {
    let port = if mode == Mode::Crossed {
        PORTS[1 - i]
    } else {
        PORTS[i]
    };
    let mut connection = PropMap::from([
        ("type".into(), arg("gsm".to_owned())),
        ("interface-name".into(), arg(port.to_owned())),
        ("autoconnect".into(), arg(i == 0)),
    ]);
    if mode == Mode::Drift && i == 1 && pass == 2 {
        // Outside the projection. Every GSM row is compared including the peer.
        connection.insert("timestamp".into(), arg(1u64));
    }
    let mut gsm = PropMap::from([
        ("device-id".into(), arg(DEVICE_IDS[i].to_owned())),
        ("auto-config".into(), arg(true)),
    ]);
    if mode == Mode::Card {
        gsm.insert("sim-id".into(), arg("not-empty".to_owned()));
    }
    if mode == Mode::BadType {
        gsm.insert("auto-config".into(), arg(1u32));
    }
    let mut data = HashMap::new();
    if i == 0 {
        gsm.insert("sim-operator-id".into(), arg("00101".to_owned()));
    } else {
        data.insert(MARKER.to_owned(), VALUE.to_owned());
    }
    let ip = || PropMap::from([("method".into(), arg("auto".to_owned()))]);
    HashMap::from([
        ("connection".into(), connection),
        ("gsm".into(), gsm),
        ("ipv4".into(), ip()),
        ("ipv6".into(), ip()),
        ("user".into(), PropMap::from([("data".into(), arg(data))])),
    ])
}

#[test]
fn same_serial_on_both_slots_keeps_distinct_choices_and_tickets() {
    let bus = Bus::private();
    let mut settings = Settings::default();
    for slot in Slot::ALL {
        start(&mut settings, op(slot));
    }
    let (mut done, calls) = bus.drive(&mut settings, Mode::Stable);
    assert_eq!(calls, [4, 4, 4]);
    assert_eq!(done.len(), 2);
    done.sort_by_key(|decision| decision.op.binding.slot as usize);
    for (i, decision) in done.into_iter().enumerate() {
        assert_eq!(decision.op, op(Slot::ALL[i]));
        let result = decision.result.unwrap();
        assert_eq!(result.choice.kind, [Kind::Operator, Kind::Auto][i]);
        assert_eq!(&*result.choice.path, PATHS[i]);
        assert_eq!(&*result.owner, &*bus.nm.unique_name());
    }
}

#[test]
fn rejects_stale_owner_changed_settings_bad_types_and_wrong_identity() {
    for (mode, expected) in [
        (Mode::Drift, Error::Stale),
        (Mode::Signal, Error::Stale),
        (Mode::Withdraw, Error::Stale),
        (Mode::Crossed, Error::Rejected),
        (Mode::Card, Error::Rejected),
        (Mode::BadType, Error::Protocol),
    ] {
        let bus = Bus::private();
        let mut settings = Settings::default();
        start(&mut settings, op(Slot::One));
        let (done, calls) = bus.drive(&mut settings, mode);
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].op, op(Slot::One));
        assert_eq!(
            done.into_iter().next().unwrap().result.err(),
            Some(expected)
        );
        if mode == Mode::Drift {
            assert_eq!(calls, [2, 2, 2]);
        }
    }
}

#[test]
fn replacing_a_generation_drops_its_pending_reply_and_ignores_duplicate_messages() {
    let bus = Bus::private();
    let mut settings = Settings::default();
    let old = op(Slot::Two);
    start(&mut settings, old);
    assert!(settings.step(&bus.conn, 0).is_empty());
    let mut next = old;
    next.binding.generation += 1;
    start(&mut settings, next);
    settings.interrupt(old.binding);
    settings.cancel(old);
    let (done, calls) = bus.drive(&mut settings, Mode::Unrelated);
    assert_eq!(calls, [2, 2, 2]);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].op, next);
    assert!(done[0].allowed());
}

#[test]
fn distinct_buses_can_reuse_unique_names() {
    let one = Bus::private();
    let two = Bus::private();
    assert_eq!(one.conn.unique_name(), two.conn.unique_name());
    let mut settings = Settings::default();
    start(&mut settings, op(Slot::One));
    assert!(settings.step(&one.conn, 0).is_empty());
    let done = settings.step(&two.conn, 1);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].result.as_ref().err(), Some(&Error::Stale));
    assert!(settings.deadline_ns().is_none());
    start(&mut settings, op(Slot::Two));
    assert!(settings.step(&one.conn, 2).is_empty());
    let other = Message::new_signal(PATHS[0], PROFILE, "Updated").unwrap();
    let done = settings.dispatch(&two.conn, 3, &other);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].result.as_ref().err(), Some(&Error::Stale));
}
