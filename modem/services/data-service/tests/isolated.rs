//! Isolated owner fixture adapted from nm-client/tests/private_bus.rs.
//! No calls to the default system or user session connection.
use a22x_data_service::*;
use net::{nm::ROOT, IFACE, MODEMS, PORTS};
use nm::{MATCH_RULES, MM, NM};
mod common;
use common::*;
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

const DEVICE: &str = "/org/freedesktop/NetworkManager/Devices/3";
const ACTIVE: &str = "/org/freedesktop/NetworkManager/ActiveConnection/4";
const PATH: &str = "/org/freedesktop/NetworkManager/Settings/7";
const UUID: &str = "00000000-0000-0000-0000-000000000033";
const OTHER_PATH: &str = "/org/freedesktop/NetworkManager/Settings/9";
const PROPS: &str = "org.freedesktop.DBus.Properties";
const SETTINGS: &str = "org.freedesktop.NetworkManager.Settings.Connection";
static INDEX: AtomicU64 = AtomicU64::new(0);

fn object(path: &str) -> Path<'static> {
    Path::new(path).unwrap()
}
fn arg(v: impl RefArg + 'static) -> Variant<Box<dyn RefArg>> {
    Variant(Box::new(v))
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
    mm: Connection,
    nm: Connection,
    service: Service,
    mock: Mock,
    _daemon: Daemon,
}

impl Bus {
    fn new(slot: Slot) -> Self {
        Self::with_nm(slot, true)
    }

    fn with_nm(slot: Slot, claim: bool) -> Self {
        let socket = format!(
            "unix:abstract=/a22x-data-test-{}-{}",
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
        let mm = Connection::new_address(&addr).unwrap();
        let nm = Connection::new_address(&addr).unwrap();
        mm.request_name(MM, false, false, true).unwrap();
        if claim {
            nm.request_name(NM, false, false, true).unwrap();
        }
        let conn = Connection::new_address(&addr).unwrap();
        for rule in MATCH_RULES {
            conn.add_match_no_cb(rule).unwrap();
        }
        Self {
            conn,
            mm,
            nm,
            service: service(),
            mock: Mock::new(slot),
            _daemon: daemon,
        }
    }
}
#[derive(Clone, Copy)]
enum Response {
    Ok,
    Reject,
    Timeout,
}

struct Mock {
    slot: Slot,
    profile: Slot,
    dual_profiles: bool,
    device_auto: bool,
    profile_auto: bool,
    no_device_pin: bool,
    no_port_pin: bool,
    legacy_identifier: bool,
    state: u32,
    version: u64,
    edit: bool,
    duplicate: bool,
    ambiguous: bool,
    legacy: bool,
    online: bool,
    response: Response,
    writes: usize,
    get_settings: usize,
    alternatives: usize,
    version_reads: usize,
    reason: u32,
}

impl Mock {
    fn new(slot: Slot) -> Self {
        Self {
            slot,
            profile: slot,
            dual_profiles: false,
            device_auto: true,
            profile_auto: true,
            no_device_pin: false,
            no_port_pin: false,
            legacy_identifier: false,
            state: if slot == Slot::One { 100 } else { 40 },
            version: 4,
            edit: false,
            duplicate: false,
            ambiguous: false,
            legacy: false,
            online: true,
            response: Response::Ok,
            writes: 0,
            get_settings: 0,
            alternatives: 0,
            version_reads: 0,
            reason: 0,
        }
    }

    fn reply(&mut self, m: &Message) -> Option<Message> {
        let path = m.path().unwrap();
        let method = m.member().unwrap();
        let iface = m.interface().unwrap();
        let k = self.slot as usize;
        let reply = m.method_return();
        let active = self.state != 30;
        // These paths sort ahead of the two regular mobile profiles.
        let alternate = path
            .rsplit('/')
            .next()
            .and_then(|n| n.parse::<usize>().ok())
            .and_then(|n| n.checked_sub(100))
            .filter(|&n| n < self.alternatives);
        match &*method {
            "ListConnections" => {
                let paths = if self.duplicate {
                    vec![object(PATH), object(PATH)]
                } else if self.dual_profiles {
                    [object(PATH), object(OTHER_PATH)]
                        .into_iter()
                        .chain((0..self.alternatives).map(|i| {
                            object(&format!(
                                "/org/freedesktop/NetworkManager/Settings/{}",
                                100 + i
                            ))
                        }))
                        .collect()
                } else {
                    vec![object(PATH)]
                };
                Some(reply.append1(paths))
            }
            "GetAll" => {
                assert_eq!(&*iface, PROPS);
                let name: &str = m.read1().unwrap();
                let mut p = PropMap::new();
                match (&*path, name) {
                    (ROOT, NM) => {
                        p.insert("NetworkingEnabled".into(), arg(true));
                        p.insert("WwanEnabled".into(), arg(self.online));
                        p.insert("WwanHardwareEnabled".into(), arg(true));
                        p.insert("Devices".into(), arg(vec![object(DEVICE)]));
                        p.insert(
                            "ActiveConnections".into(),
                            arg(if active { vec![object(ACTIVE)] } else { vec![] }),
                        );
                    }
                    (DEVICE, "org.freedesktop.NetworkManager.Device") => {
                        p.insert("Managed".into(), arg(true));
                        p.insert("Autoconnect".into(), arg(self.device_auto));
                        p.insert("DeviceType".into(), arg(8u32));
                        p.insert("State".into(), arg(self.state));
                        p.insert("StateReason".into(), arg((self.state, self.reason)));
                        p.insert("Udi".into(), arg(MODEMS[k].to_string()));
                        p.insert(
                            "Interface".into(),
                            arg(if self.legacy { IFACE } else { PORTS[k] }.to_string()),
                        );
                        p.insert("IpInterface".into(), arg(IFACE.to_string()));
                        p.insert(
                            "ActiveConnection".into(),
                            arg(object(if active { ACTIVE } else { "/" })),
                        );
                        let mut available = vec![object(PATH)];
                        if self.ambiguous {
                            available.push(object("/org/freedesktop/NetworkManager/Settings/8"));
                        }
                        p.insert("AvailableConnections".into(), arg(available));
                    }
                    (DEVICE, "org.freedesktop.NetworkManager.Device.Modem") => {
                        p.insert("DeviceId".into(), arg(DEVICE_IDS[k].to_string()));
                    }
                    (ACTIVE, "org.freedesktop.NetworkManager.Connection.Active") => {
                        p.insert("Type".into(), arg("gsm".to_string()));
                        p.insert("Uuid".into(), arg(UUID.to_string()));
                        p.insert("Devices".into(), arg(vec![object(DEVICE)]));
                        p.insert("Connection".into(), arg(object(PATH)));
                        p.insert(
                            "State".into(),
                            arg(if self.state == 40 { 1u32 } else { 2u32 }),
                        );
                    }
                    (_, SETTINGS) if alternate.is_some() => {
                        self.version_reads += 1;
                        p.insert("VersionId".into(), arg(3u64));
                    }
                    (PATH | OTHER_PATH, SETTINGS) => {
                        self.version_reads += 1;
                        assert!(&*path == PATH || self.dual_profiles);
                        p.insert("VersionId".into(), arg(self.version));
                    }
                    _ => panic!("unexpected GetAll target"),
                }
                Some(reply.append1(p))
            }
            "GetSettings" if alternate.is_some() => {
                assert_eq!(&*iface, SETTINGS);
                self.get_settings += 1;
                let id = net::SIM_IDS[alternate.unwrap() % 2];
                Some(reply.append1(HashMap::from([
                    (
                        "connection",
                        PropMap::from([
                            ("type".into(), arg("gsm".to_string())),
                            ("autoconnect".into(), arg(true)),
                        ]),
                    ),
                    (
                        "gsm",
                        PropMap::from([("sim-id".into(), arg(id.to_string()))]),
                    ),
                    (
                        "ipv4",
                        PropMap::from([
                            ("method".into(), arg("auto".to_string())),
                            ("route-metric".into(), arg(1050i64)),
                        ]),
                    ),
                ])))
            }
            "GetSettings" => {
                assert!(&*path == PATH || self.dual_profiles && &*path == OTHER_PATH);
                assert_eq!(&*iface, SETTINGS);
                self.get_settings += 1;
                if self.edit {
                    self.version += 1;
                }
                let mut con = PropMap::new();
                con.insert("type".into(), arg("gsm".to_string()));
                con.insert("uuid".into(), arg(UUID.to_string()));
                con.insert("autoconnect".into(), arg(self.profile_auto));
                let mut gsm = PropMap::new();
                let i = if self.dual_profiles {
                    if &*path == PATH {
                        k
                    } else {
                        1 - k
                    }
                } else {
                    self.profile as usize
                };
                if !self.no_device_pin {
                    gsm.insert("device-id".into(), arg(DEVICE_IDS[i].to_string()));
                }
                if !self.no_port_pin {
                    con.insert("interface-name".into(), arg(PORTS[i].to_string()));
                }
                if self.legacy_identifier {
                    gsm.insert("sim-id".into(), arg("a22x-slot2".to_string()));
                }
                gsm.insert("unrelated-field".into(), arg(vec![1u8, 2, 3]));
                let mut ip = PropMap::new();
                let metric = if i == self.profile as usize {
                    1040i64
                } else {
                    1050
                };
                ip.insert("method".into(), arg("auto".to_string()));
                ip.insert("route-metric".into(), arg(metric));
                Some(reply.append1(HashMap::from([
                    ("connection", con),
                    ("gsm", gsm),
                    ("ipv4", ip),
                ])))
            }
            "DeactivateConnection" | "ActivateConnection" | "Disconnect" => {
                self.writes += 1;
                let success = match &*method {
                    "ActivateConnection" => {
                        assert_eq!((&*path, &*iface), (ROOT, NM));
                        let args: (Path<'_>, Path<'_>, Path<'_>) = m.read3().unwrap();
                        assert_eq!(args, (object(PATH), object(DEVICE), object("/")));
                        reply.append1(object(ACTIVE))
                    }
                    "DeactivateConnection" => {
                        assert_eq!((&*path, &*iface), (ROOT, NM));
                        assert_eq!(m.read1::<Path<'_>>().unwrap(), object(ACTIVE));
                        reply
                    }
                    _ => {
                        assert_eq!(
                            (&*path, &*iface),
                            (DEVICE, "org.freedesktop.NetworkManager.Device")
                        );
                        reply
                    }
                };
                match self.response {
                    Response::Ok => Some(success),
                    Response::Reject => Some(m.error(
                        &"org.freedesktop.NetworkManager.Error.Failed".into(),
                        c"synthetic",
                    )),
                    Response::Timeout => None,
                }
            }
            _ => panic!("unexpected method"),
        }
    }
}

impl Bus {
    fn drive(&mut self, now: u64) -> Update {
        self.drive_until(now, None)
    }

    fn drive_until(&mut self, now: u64, stage: Option<net::PreparationStage>) -> Update {
        self.drive_to(now, stage, None)
    }

    fn drive_to(
        &mut self,
        now: u64,
        stage: Option<net::PreparationStage>,
        mut replies: Option<usize>,
    ) -> Update {
        let stop = Instant::now() + Duration::from_secs(8);
        let mut u = self
            .service
            .step(&self.conn, &self.mm.unique_name(), now)
            .unwrap();
        loop {
            assert!(Instant::now() < stop, "no isolated completion");
            if !u.effects.is_empty() || !u.replies.is_empty() || u.owner_changed.is_some() {
                return u;
            }
            if stage.is_some()
                && self.service.retained().map(|r| r.stage) == stage
                && self.service.reply_serial().is_some()
            {
                return u;
            }
            if self.service.reply_serial().is_none() {
                if self.service.deadline_ns().is_none_or(|d| d > now) || u.resample {
                    return u;
                }
                u = self
                    .service
                    .step(&self.conn, &self.mm.unique_name(), now)
                    .unwrap();
                continue;
            }
            self.conn.channel().flush();
            self.nm.channel().read_write(Some(Duration::ZERO)).unwrap();
            while let Some(m) = self.nm.channel().pop_message() {
                if m.msg_type() != MessageType::MethodCall {
                    continue;
                }
                assert_eq!(m.destination().as_deref(), Some(&*self.nm.unique_name()));
                assert_eq!(m.sender().as_deref(), Some(&*self.conn.unique_name()));
                assert!(!m.get_auto_start());
                if let Some(reply) = self.mock.reply(&m) {
                    self.nm.send(reply).unwrap();
                    self.nm.channel().flush();
                } else {
                    return self
                        .service
                        .step(
                            &self.conn,
                            &self.mm.unique_name(),
                            self.service.deadline_ns().unwrap(),
                        )
                        .unwrap();
                }
            }
            if let Some(m) = self
                .conn
                .channel()
                .blocking_pop_message(Duration::from_millis(1))
                .unwrap()
            {
                let current = m.get_reply_serial() == self.service.reply_serial();
                let part = self.service.walk_reply(&self.conn, now, &m);
                assert!(self.service.walk_reply(&self.conn, u64::MAX, &m).is_none());
                assert!(self.service.walk_reply(&self.mm, now, &m).is_none());
                u = self.service.dispatch(&self.conn, now, &m).unwrap();
                if let Some(point) = part {
                    assert!(u.effects.is_empty());
                    assert!(u.replies.iter().all(|reply| reply.result.is_err()));
                    assert!(!u.settings_changed && u.owner_changed.is_none());
                    if self.service.reply_serial().is_some() {
                        assert!(point.continued(m.get_reply_serial(), self.service.read_point()));
                    }
                    assert!(self.service.walk_reply(&self.conn, now, &m).is_none());
                }
                if let Some(count) = replies.as_mut().filter(|_| current) {
                    *count -= 1;
                    if *count == 0 {
                        return u;
                    }
                }
            }
        }
    }

    fn connect(&mut self, b: Binding, serial: u64, now: u64) -> Update {
        let req = Request::SimpleConnect(bearer::Options {
            family: Some(bearer::Family::Ipv6),
            ..Default::default()
        });
        let u = self
            .service
            .prepare(b, serial, now, req, &self.nm.unique_name())
            .unwrap();
        assert!(u.effects.is_empty() && u.replies.is_empty());
        self.drive(now)
    }

    fn observe(&mut self, now: u64, b: Binding, physical: Binding) {
        let u = self.service.observe(b, now, cut(now, b, physical)).unwrap();
        assert!(u.replies.is_empty() && u.effects.is_empty());
    }
}

fn setup(mut update: Update, binding: Binding, serial: u64) -> Operation {
    assert_eq!(
        update.effects.len(),
        1,
        "expected one setup, got replies {:?}",
        update.replies
    );
    let Effect::Setup(setup) = update.effects.pop().unwrap() else {
        panic!("setup expected")
    };
    assert_eq!(setup.op, Operation { binding, serial });
    assert_eq!(setup.family, bearer::Family::Ipv6);
    assert_eq!(setup.session.family(), Some(bearer::Family::Dual));
    setup.op
}

#[test]
fn direct_connections_are_pinned_to_the_requested_slot_and_family() {
    for b in [ONE, TWO] {
        let mut bus = Bus::new(b.slot);
        bus.observe(S, b, b);
        let op = setup(bus.connect(b, 1, S), b, 1);
        assert!(bus.drive(S).effects.is_empty());
        let reply = bus
            .service
            .complete(op, 2 * S, Outcome::Confirmed, cut(2 * S, b, b))
            .unwrap();
        assert_eq!(
            reply.replies,
            [Reply {
                binding: b,
                serial: 1,
                result: Ok(bearer::Success::Path(bearer::path(b.slot)))
            }]
        );
        assert!(bus.service.bearer().connected(b.slot));
        assert!(bus.service.bearer().config(b.slot).ipv4.is_none());
        assert_eq!(
            bus.service
                .complete(op, 2 * S, Outcome::Confirmed, cut(2 * S, b, b))
                .err(),
            Some(Error::Stale)
        );
        let peer = if b == ONE { TWO } else { ONE };
        assert_eq!(
            bus.service
                .prepare(peer, 2, 2 * S, Request::BearerConnect, ":1.55")
                .err(),
            Some(Error::WrongState)
        );
        assert_eq!(bus.mock.writes, 0);
    }
}

#[test]
fn peer_and_sender_checks_precede_any_setup() {
    let mut bus = Bus::new(Slot::Two);
    bus.observe(S, ONE, ONE);
    let out = bus.connect(ONE, 1, S);
    assert!(out.effects.is_empty());
    assert_eq!(out.replies[0].result, Err(Error::WrongState));
    bus.observe(2 * S, TWO, ONE);
    let _ = bus
        .service
        .prepare(
            TWO,
            2,
            2 * S,
            Request::SimpleConnect(Default::default()),
            ":1.60",
        )
        .unwrap();
    let out = bus.drive(2 * S);
    assert!(out.effects.is_empty());
    assert_eq!(out.replies[0].result, Err(Error::WrongState));
}
fn held_setup(bus: &mut Bus) -> Operation {
    bus.observe(S, TWO, ONE);
    let hold = bus.connect(TWO, 1, S);
    assert!(hold.replies.is_empty() && hold.effects.is_empty());
    assert_eq!(bus.service.bearer().pending(), Some((TWO, 1)));
    let apn = net::Apn::new(6, "example", "", "").unwrap();
    let mut swap = bus
        .service
        .confirm(TWO, 11 * S, cut(11 * S, TWO, ONE), Some(apn))
        .unwrap();
    let Some(Effect::Switch { op, from }) = swap.effects.pop() else {
        panic!("missing switch")
    };
    assert_eq!(from.slot, Slot::One);
    assert_eq!(op.binding, TWO);
    assert!(swap.effects.is_empty());
    let out = bus
        .service
        .complete(op, 11 * S, Outcome::Confirmed, cut(11 * S, TWO, TWO))
        .unwrap();
    assert!(out.effects.is_empty() && out.replies.is_empty());
    bus.observe(13 * S - 1, TWO, TWO);
    assert!(bus.drive(13 * S - 1).effects.is_empty());
    bus.observe(13 * S, TWO, TWO);
    setup(bus.drive(13 * S), TWO, 1)
}

#[test]
fn retained_nm_activation_rechecks_after_switch_setup_and_settle() {
    for changed in [false, true] {
        let mut bus = Bus::new(Slot::Two);
        let op = held_setup(&mut bus);
        let reads = bus.mock.get_settings;
        assert!(reads >= 2);
        if changed {
            bus.mock.version += 1;
        }
        let out = bus
            .service
            .complete(op, 14 * S, Outcome::Confirmed, cut(14 * S, TWO, TWO))
            .unwrap();
        assert!(out.replies.is_empty() && out.effects.is_empty());
        assert!(!bus.service.bearer().connected(Slot::Two));
        let out = bus.drive(14 * S);
        assert!(out.effects.is_empty());
        assert_eq!(out.replies.len(), 1);
        assert_eq!(out.replies[0].serial, 1);
        assert_eq!(out.replies[0].result.is_ok(), !changed);
        assert_eq!(bus.service.bearer().connected(Slot::Two), !changed);
        assert!(bus.service.uncertain().is_none());
        assert_eq!(bus.mock.get_settings, reads);
        assert_eq!(bus.mock.writes, 0);
    }
}

#[test]
fn interrupted_setup_keeps_old_operation_until_reconciliation() {
    for interrupt in [false, true] {
        let mut bus = Bus::new(Slot::Two);
        bus.observe(S, TWO, TWO);
        let op = setup(bus.connect(TWO, 1, S), TWO, 1);
        let out = if interrupt {
            bus.service.interrupt(TWO).unwrap()
        } else {
            bus.service
                .complete(op, 2 * S, Outcome::Unknown, cut(2 * S, TWO, TWO))
                .unwrap()
        };
        assert_eq!(out.replies.len(), 1);
        assert!(out.replies[0].result.is_err());
        assert_eq!(bus.service.uncertain(), Some(op));
        let mut s = cut(3 * S, ONE, ONE);
        if interrupt {
            s.lines[1] = None;
        }
        let _ = bus.service.observe(ONE, 3 * S, s.clone()).unwrap();
        assert_eq!(
            bus.service
                .prepare(ONE, 2, 3 * S, Request::BearerConnect, ":1.1")
                .err(),
            Some(Error::WrongState)
        );
        assert_eq!(
            bus.service
                .reconciled(op, 3 * S, Outcome::Unknown, s.clone())
                .err(),
            Some(Error::Stale)
        );
        let u = bus
            .service
            .reconciled(op, 3 * S, Outcome::Rejected, s)
            .unwrap();
        assert!(u.resample && u.effects.is_empty() && u.replies.is_empty());
        assert!(bus.service.uncertain().is_none());
        assert_eq!(bus.mock.writes, 0);
    }
}

#[test]
fn settings_choice_is_only_a_store_until_owner_completes_it() {
    let mut bus = Bus::new(Slot::Two);
    bus.observe(S, ONE, ONE);
    assert_eq!(bus.service.moving_to(), None);
    let mut out = bus.drive(S);
    let Some(Effect::Store(store)) = out.effects.pop() else {
        panic!("missing Store")
    };
    assert_eq!(store.selected, Slot::Two);
    assert_eq!(bus.service.selected(), Some(Slot::One));
    // The user's new choice: a request for SIM2 may wait for the move.
    assert_eq!(bus.service.moving_to(), Some(Slot::Two));
    assert!(bus.service.choice_unsettled());
    assert!(bus.drive(S).effects.is_empty());
    let _ = bus
        .service
        .complete(store.op, 2 * S, Outcome::Unknown, cut(2 * S, ONE, ONE))
        .unwrap();
    assert_eq!(bus.service.uncertain(), Some(store.op));
    let _ = bus
        .service
        .reconciled(store.op, 3 * S, Outcome::Confirmed, cut(3 * S, TWO, ONE))
        .unwrap();
    bus.observe(4 * S, TWO, ONE);
    assert_eq!(bus.service.selected(), Some(Slot::Two));
    // The sample shows the stored choice: nothing left on its way.
    assert!(!bus.service.choice_unsettled());
    assert_eq!(bus.service.owner(), None);
    // Chosen, but no switch under way: no move that a request could wait for.
    assert_eq!(bus.service.moving_to(), None);
    assert_eq!(bus.mock.writes, 0);
}

#[test]
fn reconnect_is_only_an_offer_until_authorized_and_timeout_blocks_replay() {
    for response in [Response::Ok, Response::Reject, Response::Timeout] {
        let mut bus = Bus::new(Slot::Two);
        bus.observe(S, TWO, TWO);
        let op = setup(bus.connect(TWO, 1, S), TWO, 1);
        let _ = bus
            .service
            .complete(op, 2 * S, Outcome::Confirmed, cut(2 * S, TWO, TWO))
            .unwrap();
        let _ = bus.drive(2 * S);
        bus.mock.state = 30;
        let mut changed = cut(3 * S, TWO, TWO);
        changed.files.session = Some(bearer::Session::parse("test 2001:db8::4").unwrap());
        let _ = bus.service.observe(TWO, 3 * S, changed.clone()).unwrap();
        assert!(!bus.service.bearer().connected(Slot::Two));
        changed.files.now_ns = 6 * S;
        let _ = bus.service.observe(TWO, 6 * S, changed.clone()).unwrap();
        let mut out = bus.drive(6 * S);
        let Some(Effect::Nm(intent)) = out.effects.pop() else {
            panic!("missing NM")
        };
        assert_eq!(bus.mock.writes, 0);
        let op = intent.operation();
        assert_eq!(op.binding, TWO);
        bus.mock.response = response;
        let _ = bus
            .service
            .apply(&bus.conn, &bus.mm.unique_name(), 6 * S, intent)
            .unwrap();
        let _ = bus.drive(6 * S);
        assert_eq!(bus.mock.writes, 1);
        let unknown = matches!(response, Response::Timeout);
        assert_eq!(bus.service.uncertain(), unknown.then_some(op));
        if unknown {
            changed.files.now_ns = 31 * S;
            let _ = bus.service.observe(TWO, 31 * S, changed.clone()).unwrap();
            assert!(bus.drive(31 * S).effects.is_empty());
            let _ = bus
                .service
                .reconciled(op, 31 * S, Outcome::Rejected, changed)
                .unwrap();
            assert_eq!(bus.mock.writes, 1);
        }
    }
}
#[test]
fn disappearance_during_the_final_check_does_not_make_a_known_setup_unknown() {
    let mut bus = Bus::new(Slot::Two);
    let op = held_setup(&mut bus);
    let _ = bus
        .service
        .complete(op, 14 * S, Outcome::Confirmed, cut(14 * S, TWO, TWO))
        .unwrap();
    let out = bus
        .service
        .prepare(TWO, 2, 14 * S, Request::BearerDisconnect, ":1.1")
        .unwrap();
    assert_eq!(out.replies.len(), 2);
    assert_eq!(out.replies[0].serial, 1);
    assert_eq!(out.replies[1].serial, 2);
    assert!(bus.service.uncertain().is_none());
    assert!(!bus.service.bearer().connected(Slot::Two));
    assert!(bus.drive(14 * S).replies.is_empty());
}

#[test]
fn settings_read_cannot_hide_a_lost_dwell_witness() {
    let mut bus = Bus::new(Slot::Two);
    bus.observe(S, TWO, ONE);
    let _ = bus
        .service
        .step(&bus.conn, &bus.mm.unique_name(), S)
        .unwrap();
    assert!(bus.service.reply_serial().is_some());
    let mut lost = cut(S + 1, TWO, ONE);
    lost.lines[1].as_mut().unwrap().ready = false;
    let _ = bus.service.observe(TWO, S + 1, lost).unwrap();
    bus.observe(S + 2, TWO, ONE);
    let _ = bus.drive(S + 3);
    bus.observe(S + 4, TWO, ONE);
    for (time, wanted) in [(11 * S, false), (11 * S + 4, true)] {
        let apn = net::Apn::new(6, "example", "", "").unwrap();
        let out = bus
            .service
            .confirm(TWO, time, cut(time, TWO, ONE), Some(apn))
            .unwrap();
        assert_eq!(out.effects.len(), usize::from(wanted));
    }
}

#[test]
fn release_and_reacquisition_of_nm_cancels_the_original_held_request() {
    let mut bus = Bus::new(Slot::Two);
    bus.observe(S, TWO, ONE);
    let _ = bus.connect(TWO, 1, S);
    bus.nm.release_name(NM).unwrap();
    bus.nm.request_name(NM, false, false, true).unwrap();
    let stop = Instant::now() + Duration::from_secs(8);
    loop {
        assert!(Instant::now() < stop);
        let Some(m) = bus
            .conn
            .channel()
            .blocking_pop_message(Duration::from_millis(5))
            .unwrap()
        else {
            continue;
        };
        let u = bus.service.dispatch(&bus.conn, 2 * S, &m).unwrap();
        if u.owner_changed == Some(nm::Manager::Network) {
            assert!(bus.service.deadline_ns().unwrap() <= 2 * S);
            assert_eq!(
                u.replies,
                [Reply {
                    binding: TWO,
                    serial: 1,
                    result: Err(Error::WrongState)
                }]
            );
            break;
        }
    }
    assert!(bus.service.pending().is_none());
    assert!(bus.service.uncertain().is_none());
    assert_eq!(bus.mock.writes, 0);
}

#[test]
fn late_peer_cleanup_always_targets_the_old_generation_and_needs_admission() {
    for changed in [false, true] {
        let mut bus = Bus::new(Slot::Two);
        bus.mock.profile = Slot::One;
        bus.observe(S, ONE, TWO);
        let _ = bus.drive(S);
        let mut out = bus.service.confirm(ONE, S, cut(S, ONE, TWO), None).unwrap();
        let Some(Effect::Switch { op, .. }) = out.effects.pop() else {
            panic!("switch")
        };
        let _ = bus
            .service
            .complete(op, S, Outcome::Confirmed, cut(S, ONE, ONE))
            .unwrap();
        bus.observe(9 * S, ONE, ONE);
        let mut out = bus.drive(9 * S);
        let Some(Effect::Nm(intent)) = out.effects.pop() else {
            panic!("peer disconnect")
        };
        assert_eq!(intent.operation().binding, TWO);
        assert_eq!(bus.mock.writes, 0);
        if changed {
            bus.observe(10 * S, TWO, TWO);
            bus.observe(11 * S, ONE, ONE);
            assert_eq!(
                bus.service
                    .apply(&bus.conn, &bus.mm.unique_name(), 11 * S, intent)
                    .err(),
                Some(Error::Stale)
            );
            assert_eq!(bus.mock.writes, 0);
        } else {
            let _ = bus
                .service
                .apply(&bus.conn, &bus.mm.unique_name(), 9 * S, intent)
                .unwrap();
            let _ = bus.drive(9 * S);
            assert_eq!(bus.mock.writes, 1);
            bus.observe(10 * S, ONE, ONE);
            assert!(bus.drive(10 * S).effects.is_empty());
            assert_eq!(bus.mock.writes, 1);
        }
    }
}
#[test]
fn a_sim_name_or_a_device_name_without_a_port_holds_the_activation() {
    for change in 0..3 {
        let mut bus = Bus::new(Slot::Two);
        bus.mock.no_port_pin = change != 1;
        bus.mock.legacy_identifier = change != 0;
        bus.mock.no_device_pin = change == 2;
        bus.observe(S, TWO, ONE);
        assert!(bus.connect(TWO, 1, S).replies.is_empty(), "{change}");
    }
}

#[test]
fn missing_or_foreign_names_cannot_hold_an_activation() {
    for change in 0..2 {
        let mut bus = Bus::new(Slot::Two);
        match change {
            0 => bus.mock.no_device_pin = true,
            _ => bus.mock.profile = Slot::One,
        }
        bus.observe(S, TWO, ONE);
        let out = bus.connect(TWO, 1, S);
        assert!(out.effects.is_empty());
        assert_eq!(
            out.replies,
            [Reply {
                binding: TWO,
                serial: 1,
                result: Err(Error::WrongState)
            }]
        );
        assert!(bus.service.pending().is_none());
        assert_eq!(bus.mock.writes, 0);
    }
}

#[test]
fn setup_timeout_is_fenced_and_disconnect_after_dispatch_preserves_both_replies() {
    for timeout in [true, false] {
        let mut bus = Bus::new(Slot::One);
        bus.observe(S, ONE, ONE);
        let op = setup(bus.connect(ONE, 1, S), ONE, 1);
        let u = if timeout {
            bus.drive(31 * S)
        } else {
            bus.service
                .prepare(ONE, 2, 2 * S, Request::BearerDisconnect, ":1.1")
                .unwrap()
        };
        assert_eq!(u.replies.len(), if timeout { 1 } else { 2 });
        assert_eq!(
            u.replies[0],
            Reply {
                binding: ONE,
                serial: 1,
                result: Err(Error::WrongState)
            }
        );
        if !timeout {
            assert_eq!(u.replies[1].result, Ok(bearer::Success::Empty));
        }
        assert_eq!(bus.service.uncertain(), Some(op));
        assert_eq!(
            bus.service
                .complete(op, 32 * S, Outcome::Confirmed, cut(32 * S, ONE, ONE))
                .err(),
            Some(Error::Stale)
        );
        assert!(!bus.service.bearer().connected(Slot::One));
        assert_eq!(bus.mock.writes, 0);
    }
}

#[test]
fn changed_final_session_or_registration_prevents_publication() {
    for changed in [false, true] {
        let mut bus = Bus::new(Slot::Two);
        bus.observe(S, TWO, TWO);
        let req = Request::SimpleConnect(bearer::Options {
            family: Some(bearer::Family::Ipv6),
            roaming: bearer::Roaming::Home,
        });
        let _ = bus.service.prepare(TWO, 1, S, req, ":1.61").unwrap();
        let op = setup(bus.drive(S), TWO, 1);
        let mut s = cut(2 * S, TWO, TWO);
        if changed {
            s.files.session = Some(bearer::Session::parse("test 2001:db8::8").unwrap());
        } else {
            s.lines[1].as_mut().unwrap().registration = None;
        }
        let u = bus
            .service
            .complete(op, 2 * S, Outcome::Confirmed, s)
            .unwrap();
        assert_eq!(
            u.replies,
            [Reply {
                binding: TWO,
                serial: 1,
                result: Err(Error::WrongState)
            }]
        );
        assert!(!bus.service.bearer().connected(Slot::Two));
        assert!(bus.service.uncertain().is_none());
    }
}
#[test]
fn an_immediate_peer_reply_cannot_renumber_an_earlier_connect_or_its_barrier() {
    for outcome in [Outcome::Confirmed, Outcome::Unknown] {
        let mut bus = Bus::new(Slot::Two);
        bus.observe(S, TWO, TWO);
        let req = Request::SimpleConnect(bearer::Options {
            family: Some(bearer::Family::Ipv6),
            ..Default::default()
        });
        let _ = bus.service.prepare(TWO, 1, S, req, ":1.5").unwrap();
        let reply = bus
            .service
            .prepare(ONE, 2, S, Request::BearerDisconnect, ":1.6")
            .unwrap();
        assert_eq!(
            reply.replies,
            [Reply {
                binding: ONE,
                serial: 2,
                result: Ok(bearer::Success::Empty)
            }]
        );
        let op = setup(bus.drive(S), TWO, 1);
        let u = bus
            .service
            .complete(op, 2 * S, outcome, cut(2 * S, TWO, TWO))
            .unwrap();
        assert_eq!(u.replies.len(), 1);
        assert_eq!(u.replies[0].serial, 1);
        assert_eq!(u.replies[0].result.is_ok(), outcome == Outcome::Confirmed);
        if outcome == Outcome::Unknown {
            assert_eq!(bus.service.uncertain(), Some(op));
            let _ = bus
                .service
                .reconciled(op, 2 * S, Outcome::Rejected, cut(2 * S, TWO, TWO))
                .unwrap();
            assert!(bus.service.uncertain().is_none());
        }
    }
}
#[test]
fn original_python_first_activation_and_direct_decisions_match_nm_dispatch() {
    let source = if let Some(path) = std::env::var_os("A22X_ADMISSION_REFERENCE") {
        std::fs::read_to_string(path).unwrap()
    } else {
        let output = Command::new("python3")
            .args(["-IB", "tests/admission.py"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let mut bus = Bus::new(Slot::Two);
    let mut counts = [0usize; 3];
    let trace = std::env::var_os("A22X_SIM2_TRACE").is_some();
    for row in source.lines() {
        let input: Vec<u8> = row.split_whitespace().map(|n| n.parse().unwrap()).collect();
        let [selected, lane, disabled, visible, session, caller, busy, expected]: [u8; 8] =
            input.try_into().unwrap();
        let binding = if selected == 1 { ONE } else { TWO };
        let physical = if lane == 1 { ONE } else { TWO };
        bus.service = service();
        bus.mock = Mock::new(if busy == 1 { Slot::One } else { Slot::Two });
        let mut s = cut(S, binding, physical);
        s.files.mobile_enabled = disabled != 1;
        s.files.radio_on = disabled != 2;
        s.lines[1].as_mut().unwrap().visible = visible == 1;
        if session == 0 {
            s.files.session = None;
            s.files.status.pdn = Some(0);
        }
        let _ = bus.service.observe(TWO, S, s.clone()).unwrap();
        let sender = if caller == 1 {
            bus.nm.unique_name().to_string()
        } else {
            ":1.999".to_string()
        };
        let req = Request::SimpleConnect(bearer::Options::default());
        let actual = match bus.service.prepare(TWO, 1, S, req, &sender) {
            Err(Error::WrongState) => 0,
            Err(e) => panic!("unexpected direct {e:?}"),
            Ok(u) => {
                assert!(u.replies.is_empty() && u.effects.is_empty());
                let mut out = bus.drive(S);
                if let Some(Effect::Setup(setup)) = out.effects.pop() {
                    let _ = bus
                        .service
                        .complete(setup.op, S, Outcome::Rejected, s)
                        .unwrap();
                    2
                } else if out.replies.first().is_some_and(|r| r.result.is_err()) {
                    0
                } else {
                    assert_eq!(
                        bus.service.pending(),
                        Some(Operation {
                            binding: TWO,
                            serial: 1
                        }),
                        "{row}"
                    );
                    let _ = bus.service.interrupt(TWO).unwrap();
                    1
                }
            }
        };
        assert_eq!(actual, expected, "{row}");
        if trace {
            println!(
                "ADMIT\t{selected} {lane} {disabled} {visible} {session} {caller} {busy} {actual}"
            );
        }
        counts[actual as usize] += 1;
        assert_eq!(bus.mock.writes, 0);
    }
    assert_eq!(counts, [115, 3, 2]);
    println!("Python SIM2 admission 120 cases, refuse / hold / setup {counts:?}");
}

#[test]
fn shutdown_drops_only_the_queued_background_nm_read() {
    for wwan in [false, true] {
        let mut bus = Bus::new(Slot::Two);
        if wwan {
            bus.service = Service::monitored();
            for binding in [ONE, TWO] {
                let _ = bus.service.bind(binding).unwrap();
            }
        }
        bus.observe(S, TWO, TWO);
        let u = bus
            .service
            .step(&bus.conn, &bus.mm.unique_name(), S)
            .unwrap();
        assert!(u.replies.is_empty() && u.effects.is_empty());
        assert!(bus.service.reply_serial().is_some() && bus.service.in_flight());
        let selected = bus.service.selected();
        bus.service.retire_survey().unwrap();
        assert_eq!(bus.service.reply_serial(), None);
        assert_eq!(bus.service.pending(), None);
        assert_eq!(bus.service.uncertain(), None);
        assert_eq!(bus.service.selected(), selected);
        assert_eq!(bus.mock.writes, 0);
        bus.service.retire_survey().unwrap();
    }
}

#[test]
fn shutdown_cannot_hide_a_choice_store_or_its_unknown_result() {
    let mut bus = Bus::new(Slot::Two);
    bus.observe(S, ONE, ONE);
    let Some(Effect::Store(store)) = bus.drive(S).effects.pop() else {
        panic!("missing store")
    };
    assert!(bus.service.retire_survey().is_err());
    assert_eq!(bus.service.pending(), Some(store.op));
    let _ = bus
        .service
        .complete(store.op, 2 * S, Outcome::Unknown, cut(2 * S, ONE, ONE))
        .unwrap();
    assert!(bus.service.retire_survey().is_err());
    assert_eq!(bus.service.uncertain(), Some(store.op));
}

#[test]
fn monitored_probe_is_single_use_and_rechecked_against_bus_owner() {
    for enabled in [false, true] {
        let mut bus = Bus::new(Slot::Two);
        bus.service = Service::monitored();
        for b in [ONE, TWO] {
            let _ = bus.service.bind(b).unwrap();
        }
        bus.mock.online = enabled;
        let mut data = cut(S, TWO, TWO);
        data.files.mobile_enabled = !enabled;
        let first = bus.service.observe(TWO, S, data).unwrap();
        assert!(first.effects.is_empty());
        let u = bus.drive(S);
        assert_eq!(u.wwan_enabled, Some(enabled));
        assert!(u.resample && u.effects.is_empty() && u.replies.is_empty());
        assert_eq!(bus.mock.get_settings, 0);
        assert!(bus.service.wwan_pending());
        let change = bus.service.take_wwan(S).unwrap().unwrap();
        assert_eq!(change.event().enabled(), enabled);
        assert!(bus.service.take_wwan(S).unwrap().is_none());
        assert!(bus.service.confirms_wwan(&bus.conn, &change, S));
        assert!(!bus.service.confirms_wwan(&bus.mm, &change, S));
        assert!(!bus.service.confirms_wwan(&bus.conn, &change, 4 * S));
        bus.nm.release_name(NM).unwrap();
        // Even a release queued behind the caller's last dispatch must
        // revoke a local marker change. The owner check never starts NM.
        assert!(!bus.service.confirms_wwan(&bus.conn, &change, S + 1));
        assert_eq!(bus.mock.writes, 0);
    }
}

#[test]
fn monitored_probe_expires_or_is_revoked_without_fallback() {
    for case in 0..5 {
        let mut bus = Bus::new(Slot::One);
        bus.service = Service::monitored();
        for b in [ONE, TWO] {
            let _ = bus.service.bind(b).unwrap();
        }
        bus.mock.online = false;
        bus.observe(S, ONE, ONE);
        assert_eq!(bus.drive(S).wwan_enabled, Some(false));
        assert!(bus.service.wwan_pending());
        match case {
            0 => {
                let _ = bus.service.interrupt(ONE).unwrap();
            }
            1 => {
                let _ = bus.service.interrupt(TWO).unwrap();
            }
            2 => {
                let _ = bus.service.reset(S).unwrap();
            }
            3 => {
                assert!(bus.service.take_wwan(4 * S).unwrap().is_none());
            }
            _ => {
                bus.nm.release_name(NM).unwrap();
                let until = Instant::now() + Duration::from_secs(8);
                while bus.service.wwan_pending() {
                    assert!(Instant::now() < until);
                    if let Some(m) = bus
                        .conn
                        .channel()
                        .blocking_pop_message(Duration::from_millis(5))
                        .unwrap()
                    {
                        let _ = bus.service.dispatch(&bus.conn, S, &m).unwrap();
                    }
                }
                assert!(bus.service.wwan_event().is_none());
            }
        }
        assert!(!bus.service.wwan_pending());
        assert!(bus.service.take_wwan(4 * S).unwrap().is_none());
        assert_eq!(bus.mock.writes, 0);
    }
}

/// A call or a change of the data SIM can keep the owner busy for longer
/// than one offer lives. The switch must still arrive in the end.
#[test]
fn a_busy_owner_does_not_lose_the_end_of_the_flight_mode() {
    for enabled in [true, false] {
        let mut bus = Bus::new(Slot::One);
        bus.service = Service::monitored();
        for b in [ONE, TWO] {
            let _ = bus.service.bind(b).unwrap();
        }
        bus.mock.online = enabled;
        let sample = |now, on| {
            let mut s = cut(now, ONE, ONE);
            s.files.mobile_enabled = on;
            s
        };
        for t in 1..20 {
            let now = t * S;
            let _ = bus
                .service
                .observe(ONE, now, sample(now, !enabled))
                .unwrap();
            assert!(bus.drive(now).effects.is_empty());
        }
        let now = 20 * S;
        let _ = bus
            .service
            .observe(ONE, now, sample(now, !enabled))
            .unwrap();
        let _ = bus.drive(now);
        let change = bus.service.take_wwan(now).unwrap().expect("still offered");
        assert_eq!(change.event().enabled(), enabled);
        assert!(bus.service.confirms_wwan(&bus.conn, &change, now));
        // Once the marker is right nothing asks any more.
        for t in 21..60 {
            let now = t * S;
            let _ = bus.service.observe(ONE, now, sample(now, enabled)).unwrap();
            let _ = bus.drive(now);
            assert!(!bus.service.wwan_pending());
        }
        assert_eq!(bus.mock.writes, 0);
    }
}

#[test]
fn monitored_acquisition_replaces_loss_and_supersedes_the_startup_value() {
    let mut bus = Bus::with_nm(Slot::Two, false);
    bus.service = Service::monitored();
    for b in [ONE, TWO] {
        let _ = bus.service.bind(b).unwrap();
    }
    bus.observe(S, TWO, TWO);
    assert_eq!(bus.drive(S).owner_changed, Some(nm::Manager::Network));
    assert!(!bus.service.wwan_pending());
    assert_eq!(bus.service.deadline_ns(), Some(31 * S));
    bus.mock.online = false;
    bus.nm.request_name(NM, false, false, true).unwrap();
    let until = Instant::now() + Duration::from_secs(8);
    while bus.service.deadline_ns().unwrap() > 2 * S {
        assert!(Instant::now() < until);
        if let Some(m) = bus
            .conn
            .channel()
            .blocking_pop_message(Duration::from_millis(5))
            .unwrap()
        {
            let _ = bus.service.dispatch(&bus.conn, 2 * S, &m).unwrap();
        }
    }
    assert_eq!(bus.drive(2 * S).wwan_enabled, Some(false));
    assert!(bus.service.wwan_pending());
    let initial = bus.service.wwan_event().unwrap();
    for enabled in [true, false, false] {
        let previous = bus.service.wwan_event().unwrap();
        let signal = Message::new_signal(ROOT, PROPS, "PropertiesChanged")
            .unwrap()
            .append3(
                NM,
                HashMap::from([("WwanEnabled", Variant(enabled))]),
                Vec::<String>::new(),
            );
        bus.nm.send(signal).unwrap();
        bus.nm.channel().flush();
        loop {
            assert!(Instant::now() < until);
            if let Some(m) = bus
                .conn
                .channel()
                .blocking_pop_message(Duration::from_millis(5))
                .unwrap()
            {
                let u = bus.service.dispatch(&bus.conn, 2 * S, &m).unwrap();
                if u.wwan_enabled == Some(enabled) {
                    break;
                }
            }
        }
        assert_ne!(bus.service.wwan_event().unwrap(), previous);
        assert_eq!(bus.service.wwan_pending(), !enabled);
    }
    let latest = bus.service.take_wwan(2 * S).unwrap().unwrap();
    assert_ne!(latest.event(), &initial);
    assert!(bus.service.confirms_wwan(&bus.conn, &latest, 2 * S));
    assert_eq!((bus.mock.get_settings, bus.mock.writes), (0, 0));
}

#[test]
fn absent_nm_waits_for_the_next_settings_poll_on_both_slots() {
    for b in [ONE, TWO] {
        let mut bus = Bus::with_nm(b.slot, false);
        for at in [S, 31 * S] {
            bus.observe(at, b, b);
            let u = bus.drive(at);
            assert_eq!(u.owner_changed, Some(nm::Manager::Network));
            assert!(u.resample && u.effects.is_empty() && u.replies.is_empty());
            let due = at + 30 * S;
            assert_eq!(bus.service.deadline_ns(), Some(due));
            bus.observe(at, b, b);
            for now in [at, at + 1, at + S, due - 1] {
                let u = bus
                    .service
                    .step(&bus.conn, &bus.mm.unique_name(), now)
                    .unwrap();
                assert!(u.effects.is_empty() && u.replies.is_empty() && !u.resample);
                assert!(bus.service.reply_serial().is_none());
                assert!(bus.service.pending().is_none());
                assert_eq!(bus.service.deadline_ns(), Some(due));
            }
        }
        assert_eq!(bus.mock.writes, 0);
    }
}

#[test]
fn nm_appearance_wakes_the_delayed_choice_without_waiting_for_the_timer() {
    let mut bus = Bus::with_nm(Slot::Two, false);
    bus.observe(S, ONE, ONE);
    assert_eq!(bus.drive(S).owner_changed, Some(nm::Manager::Network));
    assert_eq!(bus.service.deadline_ns(), Some(31 * S));
    bus.nm.request_name(NM, false, false, true).unwrap();
    let stop = Instant::now() + Duration::from_secs(8);
    while bus.service.deadline_ns().unwrap() > 2 * S {
        assert!(Instant::now() < stop, "acquisition did not wake the choice");
        if let Some(m) = bus
            .conn
            .channel()
            .blocking_pop_message(Duration::from_millis(5))
            .unwrap()
        {
            let u = bus.service.dispatch(&bus.conn, 2 * S, &m).unwrap();
            assert!(u.effects.is_empty() && u.replies.is_empty());
        }
    }
    let mut out = bus.drive(2 * S);
    let Some(Effect::Store(store)) = out.effects.pop() else {
        panic!("one new settings walk expected")
    };
    assert_eq!(store.selected, Slot::Two);
    assert_eq!(bus.service.selected(), Some(Slot::One));
    assert_eq!(bus.mock.writes, 0);
}

#[test]
fn foreground_work_and_connection_reset_bypass_an_absent_nm_delay() {
    let mut bus = Bus::with_nm(Slot::Two, false);
    bus.observe(S, TWO, TWO);
    assert_eq!(bus.drive(S).owner_changed, Some(nm::Manager::Network));
    assert_eq!(bus.service.deadline_ns(), Some(31 * S));

    // An explicit request still checks its own owner and gets one answer.
    let u = bus.connect(TWO, 1, 2 * S);
    assert_eq!(u.owner_changed, Some(nm::Manager::Network));
    assert_eq!(
        u.replies,
        [Reply {
            binding: TWO,
            serial: 1,
            result: Err(Error::WrongState)
        }]
    );
    assert!(u.effects.is_empty() && bus.service.pending().is_none());
    assert_eq!(bus.service.deadline_ns(), Some(32 * S));
    let _ = bus.service.reset(3 * S).unwrap();
    bus.observe(3 * S, TWO, TWO);
    assert!(bus.service.deadline_ns().unwrap() <= 3 * S);
    assert_eq!(bus.drive(3 * S).owner_changed, Some(nm::Manager::Network));
    assert_eq!(bus.service.deadline_ns(), Some(33 * S));
    assert_eq!(bus.mock.writes, 0);
}

#[test]
fn unrelated_acquisitions_do_not_wake_the_delayed_choice() {
    let mut bus = Bus::with_nm(Slot::One, false);
    bus.observe(S, ONE, ONE);
    assert_eq!(bus.drive(S).owner_changed, Some(nm::Manager::Network));
    let signal = |name: &str, sender: &str, new: &str| {
        let mut m = Message::new_signal(
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "NameOwnerChanged",
        )
        .unwrap()
        .append3(name, "", new);
        m.set_sender(Some(
            dbus::strings::BusName::new(sender.to_owned()).unwrap(),
        ));
        m
    };
    let dbus = "org.freedesktop.DBus";
    for (conn, message) in [
        (&bus.mm, signal(NM, dbus, ":1.43")),
        (&bus.conn, signal(MM, dbus, ":1.43")),
        (&bus.conn, signal(NM, ":1.99", ":1.43")),
        (&bus.conn, signal(NM, dbus, "")),
        (&bus.conn, signal(NM, dbus, ":1.43").append1("extra")),
    ] {
        let u = bus.service.dispatch(conn, 2 * S, &message).unwrap();
        assert!(!u.resample && u.effects.is_empty() && u.replies.is_empty());
        assert_eq!(bus.service.deadline_ns(), Some(31 * S));
    }
}

#[path = "sim2/sequences.rs"]
mod sequences;

/// After the data came back to a SIM, the service activates its profile
/// itself. A profile edit (GNOME Settings writes both profiles when the
/// data SIM is chosen, NM stamps a profile it activates) must not cancel
/// that, and a Connect which MM holds for the same SIM must not compete
/// with it.
#[test]
fn a_profile_edit_keeps_the_activation_and_a_held_connect_takes_its_place() {
    for held in [false, true] {
        let mut bus = Bus::new(Slot::Two);
        bus.observe(S, TWO, TWO);
        let op = setup(bus.connect(TWO, 1, S), TWO, 1);
        let _ = bus
            .service
            .complete(op, 2 * S, Outcome::Confirmed, cut(2 * S, TWO, TWO))
            .unwrap();
        let _ = bus.drive(2 * S);
        bus.mock.state = 30;
        let mut changed = cut(3 * S, TWO, TWO);
        changed.files.session = Some(bearer::Session::parse("test 2001:db8::4").unwrap());
        let _ = bus.service.observe(TWO, 3 * S, changed.clone()).unwrap();
        assert!(!bus.service.bearer().connected(Slot::Two));
        // A profile is edited while the activation waits for its time.
        bus.nm
            .send(Message::new_signal(PATH, SETTINGS, "Updated").unwrap())
            .unwrap();
        bus.nm.channel().flush();
        let stop = Instant::now() + Duration::from_secs(5);
        let signal = loop {
            assert!(Instant::now() < stop, "no settings signal");
            bus.conn
                .channel()
                .read_write(Some(Duration::from_millis(50)))
                .unwrap();
            if let Some(m) = bus.conn.channel().pop_message() {
                if m.member().as_deref() == Some("Updated") {
                    break m;
                }
            }
        };
        let _ = bus.service.dispatch(&bus.conn, 4 * S, &signal).unwrap();
        bus.service.set_held([false, held]);
        changed.files.now_ns = 6 * S;
        let _ = bus.service.observe(TWO, 6 * S, changed.clone()).unwrap();
        let out = bus.drive(6 * S);
        let activation = |u: &Update| u.effects.iter().any(|e| matches!(e, Effect::Nm(_)));
        assert_eq!(activation(&out), !held, "held={held}");
        if held {
            // The held Connect ended without data: the service activates.
            bus.service.set_held([false; 2]);
            changed.files.now_ns = 7 * S;
            let _ = bus.service.observe(TWO, 7 * S, changed.clone()).unwrap();
            assert!(activation(&bus.drive(7 * S)));
        }
    }
}

#[test]
fn monitored_choice_rests_only_after_two_matching_reads_and_wakes_on_profile_edit() {
    let mut bus = Bus::new(Slot::Two);
    bus.service = Service::monitored();
    for b in [ONE, TWO] {
        let _ = bus.service.bind(b).unwrap();
    }
    bus.observe(S, TWO, TWO);
    // Initial WWAN read, then the first complete profile list.
    for _ in 0..2 {
        assert!(bus.drive(S).effects.is_empty());
    }
    assert_eq!(bus.mock.get_settings, 1);
    assert_eq!(bus.service.deadline_ns(), Some(31 * S));
    assert!(bus.drive(31 * S).effects.is_empty());
    assert_eq!(bus.mock.get_settings, 2);
    assert_eq!(bus.service.deadline_ns(), Some(331 * S));
    assert!(bus.drive(61 * S).effects.is_empty());
    assert_eq!(bus.mock.get_settings, 2);
    // Change the selected profile on the watched private connection.
    bus.mock.profile = Slot::One;
    bus.mock.version += 1;
    bus.nm
        .send(Message::new_signal(PATH, SETTINGS, "Updated").unwrap())
        .unwrap();
    bus.nm.channel().flush();
    let stop = Instant::now() + Duration::from_secs(5);
    while !bus.service.choice_unsettled() {
        assert!(Instant::now() < stop, "no settings signal");
        if let Some(m) = bus
            .conn
            .channel()
            .blocking_pop_message(Duration::from_millis(5))
            .unwrap()
        {
            let _ = bus.service.dispatch(&bus.conn, 62 * S, &m).unwrap();
        }
    }
    assert_eq!(bus.service.deadline_ns(), Some(63 * S + S / 2));
    let mut changed = bus.drive(63 * S + S / 2);
    let Some(Effect::Store(store)) = changed.effects.pop() else {
        panic!("no new choice");
    };
    assert_eq!(store.selected, Slot::One);
    assert_eq!(bus.mock.get_settings, 3);
    assert_eq!(bus.mock.writes, 0);
}

// Model an idle data turn after Store. When the current IMS turn is busy,
// MM withholds confirm(); no switch or NM action may leave this service.
fn lane_wait(from: Binding, to: Binding, watched: bool, lte: bool) -> (Bus, u64) {
    let mut bus = Bus::new(if watched { from.slot } else { to.slot });
    bus.service = Service::monitored().with_staged_links();
    for b in [ONE, TWO] {
        let _ = bus.service.bind(b).unwrap();
    }
    bus.observe(S, from, from);
    let at = if watched {
        for _ in 0..2 {
            assert!(bus.drive(S).effects.is_empty());
        }
        bus.mock.profile = to.slot;
        bus.mock.version += 1;
        let signal = nm_edit(&bus);
        let update = bus.service.dispatch(&bus.conn, 2 * S, &signal).unwrap();
        assert!(update.settings_changed && update.effects.is_empty());
        3 * S + S / 2
    } else {
        S
    };
    let mut initial = bus.drive(at);
    if initial.effects.is_empty() {
        initial = bus.drive(at);
    }
    let Some(Effect::Store(store)) = initial.effects.pop() else {
        panic!("no profile selection");
    };
    assert_eq!(store.op.binding, from);
    assert_eq!(store.selected, to.slot);
    let mut sample = cut(at, to, from);
    sample.lines[1].as_mut().unwrap().rat = if lte {
        net::PacketRat::Lte
    } else {
        net::PacketRat::Other(0)
    };
    let update = bus
        .service
        .complete(store.op, at, Outcome::Confirmed, sample.clone())
        .unwrap();
    assert!(update.effects.is_empty());
    let update = bus.service.observe(to, at, sample).unwrap();
    assert!(update.effects.is_empty());
    (bus, at)
}

fn ready_lane(at: u64, from: Binding, to: Binding) -> Snapshot {
    let mut sample = cut(at, to, from);
    sample.lines[1].as_mut().unwrap().rat = net::PacketRat::Lte;
    sample
}

#[test]
fn dds_lane_busy_turn_requests_a_new_sample_then_one_confirmed_switch() {
    for (from, to) in [(ONE, TWO), (TWO, ONE)] {
        let (mut bus, start) = lane_wait(from, to, true, true);
        let now = start + S / 2;
        if to == TWO {
            assert_eq!(bus.service.deadline_ns(), Some(now), "keep PS dwell");
        }
        let first = bus
            .service
            .observe(to, now, ready_lane(now, from, to))
            .unwrap();
        assert!(first.effects.is_empty() && bus.service.pending().is_none());
        let next = now + 450_000_000;
        assert_eq!(bus.service.deadline_ns(), Some(next), "lost lane check");
        assert!(!bus.drive(next - 1).resample);
        let due = bus.drive(next);
        assert!(due.resample && due.effects.is_empty());
        let observed = bus
            .service
            .observe(to, next, ready_lane(next, from, to))
            .unwrap();
        assert!(observed.effects.is_empty());
        let apn = (to == TWO).then(|| net::Apn::new(6, "example", "", "").unwrap());
        let issue = bus
            .service
            .confirm(to, next, ready_lane(next, from, to), apn)
            .unwrap();
        let [Effect::Switch { op, from: old }] = issue.effects.as_slice() else {
            panic!("need two fresh lane samples and one switch");
        };
        assert_eq!(old.slot, from.slot);
        assert_eq!(op.binding, to);
        assert_eq!(bus.service.pending(), Some(*op));
        let later = next + 450_000_000;
        assert!(!bus.drive(later).resample);
        let repeat = bus
            .service
            .observe(to, later, ready_lane(later, from, to))
            .unwrap();
        assert!(repeat.effects.is_empty());
        let done = bus
            .service
            .complete(*op, later, Outcome::Confirmed, ready_lane(later, from, to))
            .unwrap();
        assert!(done.resample && done.effects.is_empty());
        assert_eq!(bus.mock.writes, 0);
    }
}

#[test]
fn dds_lane_busy_turns_have_a_fixed_budget_and_no_periodic_wake() {
    let (mut bus, start) = lane_wait(TWO, ONE, true, true);
    for pass in 1..=4 {
        let due = start + pass * 450_000_000;
        assert_eq!(bus.service.deadline_ns(), Some(due));
        let wake = bus.drive(due);
        assert!(wake.resample && wake.effects.is_empty());
        let out = bus
            .service
            .observe(ONE, due, ready_lane(due, TWO, ONE))
            .unwrap();
        assert!(out.effects.is_empty() && bus.service.pending().is_none());
    }
    for at in [start + 2 * S, start + 5 * S, start + 12 * S] {
        let out = bus
            .service
            .observe(ONE, at, ready_lane(at, TWO, ONE))
            .unwrap();
        assert!(out.effects.is_empty());
        assert_eq!(bus.service.deadline_ns(), Some(start + 30 * S));
    }
    assert_eq!(bus.mock.writes, 0);
}

#[test]
fn dds_lane_never_shortens_other_deadlines_or_revives_an_invalid_choice() {
    let (bus, at) = lane_wait(TWO, ONE, false, true);
    assert_eq!(
        bus.service.deadline_ns(),
        Some(at + 30 * S),
        "periodic walk"
    );
    let (bus, at) = lane_wait(ONE, TWO, true, false);
    assert_eq!(
        bus.service.deadline_ns(),
        Some(at + 10 * S),
        "non-LTE dwell"
    );
    for event in ["blocked", "absent", "moving", "failed", "editing"] {
        let (mut bus, at) = lane_wait(TWO, ONE, true, true);
        let now = at + 1;
        let mut sample = ready_lane(now, TWO, ONE);
        let mut expected = at + 30 * S;
        match event {
            "blocked" => sample.files.mobile_enabled = false,
            "absent" => sample.lines[0].as_mut().unwrap().present = false,
            "moving" => sample.files.lane.as_mut().unwrap().want = 1,
            "failed" => sample.files.lane.as_mut().unwrap().fail = 1,
            "editing" => {
                let signal = nm_edit(&bus);
                let out = bus.service.dispatch(&bus.conn, now, &signal).unwrap();
                assert!(out.settings_changed);
                expected = now + S + S / 2;
            }
            _ => unreachable!(),
        }
        let out = bus.service.observe(ONE, now, sample).unwrap();
        assert!(out.effects.is_empty());
        assert_eq!(bus.service.deadline_ns(), Some(expected), "{event}");
        assert_eq!(bus.mock.writes, 0);
    }
}

#[test]
fn monitored_round_trip_keeps_each_confirmation_and_does_not_wait_thirty_seconds() {
    let mut bus = Bus::new(Slot::Two);
    bus.service = Service::monitored();
    for b in [ONE, TWO] {
        let _ = bus.service.bind(b).unwrap();
    }
    let cut_for = |when, selected, lane, switches| {
        let mut sample = cut(when, selected, lane);
        sample.files.lane.as_mut().unwrap().switches = switches;
        sample.lines[1].as_mut().unwrap().rat = net::PacketRat::Lte;
        sample
    };
    bus.observe(S, ONE, ONE);
    let mut initial = bus.drive(S);
    if initial.effects.is_empty() {
        initial = bus.drive(S);
    }
    let Some(Effect::Store(store)) = initial.effects.pop() else {
        panic!("no initial data selection");
    };
    assert_eq!(store.selected, Slot::Two);
    let _ = bus
        .service
        .complete(store.op, S, Outcome::Confirmed, cut_for(S, TWO, ONE, 1))
        .unwrap();
    for (pass, (from, to)) in [(ONE, TWO), (TWO, ONE), (ONE, TWO)].into_iter().enumerate() {
        let count = 1 + pass as u64;
        let at = (1 + pass as u64 * 4) * S;
        let mut held = [false; 2];
        held[to.slot as usize] = true;
        bus.service.set_held(held);
        if pass > 0 {
            bus.mock.profile = to.slot;
            bus.mock.version += 1;
            bus.nm
                .send(Message::new_signal(PATH, SETTINGS, "Updated").unwrap())
                .unwrap();
            bus.nm.channel().flush();
            let stop = Instant::now() + Duration::from_secs(5);
            while !bus.service.choice_unsettled() {
                assert!(Instant::now() < stop, "no settings signal");
                if let Some(m) = bus
                    .conn
                    .channel()
                    .blocking_pop_message(Duration::from_millis(5))
                    .unwrap()
                {
                    let _ = bus.service.dispatch(&bus.conn, at - S - S / 2, &m).unwrap();
                }
            }
            let mut selected = bus.drive(at);
            let Some(Effect::Store(store)) = selected.effects.pop() else {
                panic!("no new choice on pass {pass}");
            };
            assert_eq!(store.selected, to.slot);
            let _ = bus
                .service
                .complete(
                    store.op,
                    at,
                    Outcome::Confirmed,
                    cut_for(at, to, from, count),
                )
                .unwrap();
        }
        let first = bus
            .service
            .observe(to, at, cut_for(at, to, from, count))
            .unwrap();
        assert!(first.effects.is_empty());
        let next = at + S;
        let profile = (to == TWO).then(|| net::Apn::new(6, "example", "", "").unwrap());
        let mut second = bus
            .service
            .confirm(to, next, cut_for(next, to, from, count), profile)
            .unwrap();
        let Some(Effect::Switch { op, from: old }) = second.effects.pop() else {
            panic!("pass {pass} blocked until {:?}", bus.service.deadline_ns());
        };
        assert_eq!(old.slot, from.slot);
        assert_eq!(op.binding, to);
        // Observe the module's actual new lane only after accepting the write.
        let _ = bus
            .service
            .complete(op, next, Outcome::Confirmed, cut_for(next, to, from, count))
            .unwrap();
        let _ = bus
            .service
            .observe(to, next + S, cut_for(next + S, to, to, count + 1))
            .unwrap();
        assert_eq!(bus.service.owner(), Some(to.slot));
    }
    assert_eq!(bus.mock.writes, 0);
}

fn nm_edit(bus: &Bus) -> Message {
    nm_edit_on(bus, PATH)
}

fn nm_edit_on(bus: &Bus, path: &str) -> Message {
    bus.nm
        .send(Message::new_signal(path, SETTINGS, "Updated").unwrap())
        .unwrap();
    bus.nm.channel().flush();
    let stop = Instant::now() + Duration::from_secs(3);
    loop {
        assert!(Instant::now() < stop, "no settings signal");
        if let Some(m) = bus
            .conn
            .channel()
            .blocking_pop_message(Duration::from_millis(5))
            .unwrap()
        {
            if m.member().as_deref() == Some("Updated") {
                assert_eq!(m.sender().as_deref(), Some(&*bus.nm.unique_name()));
                return m;
            }
        }
    }
}

#[test]
fn watched_dds_signals_keep_the_first_quiet_deadline_across_a_due_survey() {
    let mut bus = Bus::new(Slot::Two);
    bus.service = Service::monitored();
    for b in [ONE, TWO] {
        let _ = bus.service.bind(b).unwrap();
    }
    bus.observe(S, TWO, TWO);
    for _ in 0..2 {
        assert!(bus.drive(S).effects.is_empty());
    }
    assert_eq!(bus.mock.get_settings, 1);
    // Initial read at 1 s, fallback at 31 s. The selector sends two
    // notifications just before the fallback. Only the settled read
    // carries the watched choice needed after the lane has moved.
    bus.mock.profile = Slot::One;
    bus.mock.version += 1;
    let first = 30 * S + 69_000_000;
    for at in [first, first + 1_000_000] {
        let signal = nm_edit(&bus);
        let event = bus.service.dispatch(&bus.conn, at, &signal).unwrap();
        assert!(event.settings_changed && event.effects.is_empty());
    }
    let due = first + S + S / 2;
    for at in [31 * S, due - 1] {
        let early = bus.drive(at);
        assert!(
            early.effects.is_empty(),
            "premature Store during quiet window"
        );
        assert_eq!(bus.mock.get_settings, 1);
        assert_eq!(bus.service.selected(), Some(Slot::Two));
    }
    let Some(Effect::Store(store)) = bus.drive(due).effects.pop() else {
        panic!("no watched Store");
    };
    assert_eq!(store.op.binding, TWO);
    assert_eq!(store.selected, Slot::One);
    assert_eq!(bus.mock.get_settings, 2);
    let out = bus
        .service
        .complete(store.op, due, Outcome::Confirmed, cut(due, ONE, TWO))
        .unwrap();
    assert!(out.effects.is_empty());
    assert_eq!(bus.service.selected(), Some(Slot::One));
    assert!(!bus.service.choice_unsettled());
    assert!(bus.drive(due + 1).effects.is_empty());
    assert_eq!(bus.mock.writes, 0);
}

fn cold_setup(line: Binding, held: bool) -> (Bus, Operation, u64) {
    let mut bus = Bus::new(line.slot);
    bus.service = Service::monitored().with_staged_links();
    for b in [ONE, TWO] {
        let _ = bus.service.bind(b).unwrap();
    }
    bus.observe(S, line, if held { ONE } else { line });
    // Finish WWAN and profile reads before NM starts the bound activation.
    for _ in 0..2 {
        assert!(bus.drive(S).effects.is_empty());
    }
    let (op, now) = if held {
        (held_setup(&mut bus), 13 * S)
    } else {
        (setup(bus.connect(line, 1, S), line, 1), S)
    };
    (bus, op, now)
}

#[test]
fn cold_activation_profile_edit_must_not_lose_an_external_setup() {
    for (line, held) in [(TWO, false), (ONE, false), (TWO, true)] {
        for outcome in [Outcome::Rejected, Outcome::Confirmed, Outcome::Unknown] {
            let (mut bus, op, now) = cold_setup(line, held);
            bus.service.dispatch_setup(op, now + 1).unwrap();
            for delta in [149_000_000, 150_000_000] {
                let signal = nm_edit(&bus);
                assert!(bus.service.before_poll(&bus.conn, &signal));
                let out = bus
                    .service
                    .dispatch(&bus.conn, now + delta, &signal)
                    .unwrap();
                assert!(out.settings_changed);
                // a22x-modemd::receive fences an unmatched live child.
                assert_eq!(bus.service.pending(), Some(op));
                assert_eq!(bus.service.retiring_setup(), Some(op));
                assert!(bus.service.uncertain().is_none());
                assert!(out.replies.is_empty() && out.effects.is_empty());
                assert_eq!(
                    bus.service.dispatch_setup(op, now + delta),
                    Err(Error::Stale)
                );
            }
            let middle = now + 155_000_000;
            bus.observe(middle, line, line);
            let u = bus.drive(middle);
            assert!(u.effects.is_empty() && u.replies.is_empty());
            assert_eq!(bus.service.retiring_setup(), Some(op));
            let at = now + 160_000_000;
            let fresh = cut(at, line, line);
            let out = bus
                .service
                .complete(op, at, outcome, fresh.clone())
                .unwrap();
            assert!(out.effects.is_empty());
            assert_eq!(out.replies.len(), 1);
            let reply = &out.replies[0];
            assert_eq!((reply.binding, reply.serial), (line, 1));
            assert!(reply.result.is_err());
            assert!(!bus.service.bearer().connected(line.slot));
            assert_eq!(
                bus.service.uncertain(),
                (outcome == Outcome::Unknown).then_some(op)
            );
            assert!(bus.service.pending().is_none() && bus.service.retiring_setup().is_none());
            assert!(bus.service.complete(op, at, outcome, fresh).is_err());
            assert_eq!(bus.mock.writes, 0);
        }
    }
}

#[test]
fn an_edit_before_handoff_and_name_loss_after_handoff_stay_distinct() {
    let (mut bus, op, now) = cold_setup(TWO, false);
    let signal = nm_edit(&bus);
    let out = bus.service.dispatch(&bus.conn, now + 1, &signal).unwrap();
    assert!(out.settings_changed && out.replies[0].result.is_err());
    assert!(bus.service.pending().is_none() && bus.service.uncertain().is_none());
    assert_eq!(bus.service.dispatch_setup(op, now + 2), Err(Error::Stale));

    let (mut bus, op, now) = cold_setup(TWO, false);
    bus.service.dispatch_setup(op, now + 1).unwrap();
    let signal = nm_edit(&bus);
    let _ = bus.service.dispatch(&bus.conn, now + 2, &signal).unwrap();
    assert_eq!(bus.service.retiring_setup(), Some(op));
    bus.nm.release_name(NM).unwrap();
    let end = Instant::now() + Duration::from_secs(3);
    loop {
        assert!(Instant::now() < end);
        if let Some(m) = bus
            .conn
            .channel()
            .blocking_pop_message(Duration::from_millis(5))
            .unwrap()
        {
            let out = bus.service.dispatch(&bus.conn, now + 3, &m).unwrap();
            if out.owner_changed == Some(nm::Manager::Network) {
                assert!(out.replies[0].result.is_err());
                assert_eq!(bus.service.uncertain(), Some(op));
                assert!(bus.service.retiring_setup().is_none());
                assert!(bus.service.pending().is_none());
                break;
            }
        }
    }
}

#[test]
fn an_edit_does_not_extend_a_deadline_or_survive_card_removal() {
    for expired in [true, false] {
        let (mut bus, op, now) = cold_setup(TWO, false);
        bus.service.dispatch_setup(op, now + 1).unwrap();
        let signal = nm_edit(&bus);
        let _ = bus.service.dispatch(&bus.conn, now + 2, &signal).unwrap();
        let u = if expired {
            bus.drive(now + bearer::SETUP_NS)
        } else {
            bus.service.interrupt(TWO).unwrap()
        };
        assert_eq!(u.replies.len(), 1);
        assert!(u.replies[0].result.is_err());
        assert_eq!(bus.service.uncertain(), Some(op));
        assert!(bus.service.retiring_setup().is_none());
        assert_eq!(bus.mock.writes, 0);
    }
}

// A lane write can finish well before its PDN reaches phase 5. Exercise the
// monitored NM walk, the file Store and both local samples on a private bus.
fn slow_move(from: Binding, to: Binding, event: &str) -> usize {
    let mut bus = Bus::new(to.slot);
    bus.service = Service::monitored().with_staged_links();
    for b in [ONE, TWO] {
        let _ = bus.service.bind(b).unwrap();
    }
    bus.mock.profile = from.slot;
    bus.mock.state = 30;
    bus.mock.dual_profiles = true;
    bus.mock.device_auto = false;
    let (event, refused) = match event.strip_suffix("+refused") {
        Some(event) => (event, true),
        None => (event, false),
    };
    if refused {
        // The Connect of the start, while the other SIM had the data.
        bus.service.connect_refused(to.slot);
    }
    let sample = |now, selected, lane, phase| {
        let mut s = cut(now, selected, lane);
        let l = s.files.lane.as_mut().unwrap();
        l.switches = if lane == from { 1 } else { 2 };
        l.phase = phase;
        s.lines[1].as_mut().unwrap().rat = net::PacketRat::Lte;
        if phase != 5 {
            s.files.owner = None;
            s.files.session = None;
            s.files.status.pdn = Some(phase);
        }
        s
    };
    let updated = |bus: &mut Bus, at| {
        let signal = nm_edit(bus);
        let update = bus.service.dispatch(&bus.conn, at, &signal).unwrap();
        assert!(update.settings_changed);
        assert!(update.effects.is_empty());
    };
    bus.observe(S, from, from);
    for _ in 0..2 {
        assert!(bus.drive(S).effects.is_empty());
    }
    assert_eq!(bus.mock.get_settings, 2);
    bus.mock.profile = to.slot;
    bus.mock.version += 1;
    updated(&mut bus, 2 * S);
    updated(&mut bus, 2 * S + 1);
    let at = 3 * S + S / 2;
    let Some(Effect::Store(store)) = bus.drive(at).effects.pop() else {
        panic!("no watched Store");
    };
    assert_eq!(store.selected, to.slot);
    let _ = bus
        .service
        .complete(store.op, at, Outcome::Confirmed, sample(at, to, from, 5))
        .unwrap();
    let _ = bus
        .service
        .observe(to, at, sample(at, to, from, 5))
        .unwrap();
    let at = 4 * S;
    let apn = (to == TWO).then(|| net::Apn::new(6, "example", "", "").unwrap());
    let Some(Effect::Switch { op, .. }) = bus
        .service
        .confirm(to, at, sample(at, to, from, 5), apn)
        .unwrap()
        .effects
        .pop()
    else {
        panic!("no confirmed lane request");
    };
    let _ = bus
        .service
        .complete(op, at, Outcome::Confirmed, sample(at, to, to, 1))
        .unwrap();
    for t in 5..14 {
        let now = t * S;
        if event != "delay" && t == if event == "late" { 13 } else { 6 } {
            if event == "changed-version" {
                bus.mock.version += 1;
            }
            updated(&mut bus, now);
            updated(&mut bus, now + 1);
        }
        let now = now + 2;
        let out = bus
            .service
            .observe(to, now, sample(now, to, to, 3))
            .unwrap();
        assert!(out.effects.is_empty());
        assert!(bus.drive(now).effects.is_empty());
        assert_eq!(bus.mock.writes, 0);
    }
    match event {
        "manual" => bus.mock.reason = 39,
        "profile-off" => bus.mock.profile_auto = false,
        "new-version" => bus.mock.version += 1,
        _ => {}
    }
    let mut now = if event == "expired" {
        33 * S + S / 2
    } else {
        14 * S
    };
    let out = bus
        .service
        .observe(to, now, sample(now, to, to, 5))
        .unwrap();
    assert!(out.effects.is_empty());
    assert_eq!(bus.service.owner(), Some(to.slot));
    if event == "late" {
        assert!(bus.drive(now).effects.is_empty());
        assert_eq!(
            bus.mock.get_settings, 4,
            "must finish the quiet window first"
        );
        now += S / 2;
        let update = bus.drive(now);
        assert!(update.effects.is_empty() && update.resample);
        let _ = bus
            .service
            .observe(to, now, sample(now, to, to, 5))
            .unwrap();
    }
    let mut out = bus.drive(now);
    if let Some(Effect::Nm(intent)) = out.effects.pop() {
        assert_eq!(intent.operation().binding, to);
        assert_eq!(bus.mock.writes, 0);
        let _ = bus
            .service
            .apply(&bus.conn, &bus.mm.unique_name(), now, intent)
            .unwrap();
        assert!(bus.drive(now).effects.is_empty());
    }
    assert!(out.effects.is_empty());
    if refused {
        // Without the Connect which follows, the activation is repeated:
        // see a_refused_activation_is_repeated_with_pauses.
        return bus.mock.writes;
    }
    bus.mock.reason = 0;
    bus.mock.profile_auto = true;
    let now = now + 20 * S;
    let _ = bus
        .service
        .observe(to, now, sample(now, to, to, 5))
        .unwrap();
    assert!(bus.drive(now).effects.is_empty(), "replayed the move");
    bus.mock.writes
}

#[test]
fn slow_dds_wait_alone_preserves_first_activation() {
    for (from, to) in [(TWO, ONE), (ONE, TWO)] {
        assert_eq!(slow_move(from, to, "delay"), 1);
    }
}

#[test]
fn slow_dds_rechecks_an_unchanged_profile_after_switch() {
    for (from, to) in [(TWO, ONE), (ONE, TWO)] {
        assert_eq!(slow_move(from, to, "stamp"), 1);
    }
}

#[test]
fn slow_dds_does_not_spend_its_only_activation_during_a_profile_recheck() {
    assert_eq!(slow_move(TWO, ONE, "late"), 1);
}

#[test]
fn slow_dds_never_overrides_manual_stop_or_profile_drift() {
    for event in [
        "manual",
        "profile-off",
        "changed-version",
        "new-version",
        "expired",
    ] {
        assert_eq!(slow_move(TWO, ONE, event), 0, "{event}");
    }
}

/// 22.12.: SIM1 was refused at the start, then chosen in Settings. Its
/// session came too late for the one activation which a choice grants, and
/// nothing else ever lifted the latch of the device.
#[test]
fn a_late_session_still_ends_the_latch_of_our_own_refusal() {
    for (from, to) in [(TWO, ONE), (ONE, TWO)] {
        for event in ["expired", "changed-version", "delay"] {
            let event = format!("{event}+refused");
            assert_eq!(slow_move(from, to, &event), 1, "{event}");
        }
    }
    for event in ["manual+refused", "profile-off+refused"] {
        assert_eq!(slow_move(TWO, ONE, event), 0, "{event}");
    }
}

/// The chosen SIM has its session and nobody edits anything. `turn` gives
/// the service one sample and lets it finish, `true` for an activation.
fn chosen_bus(to: Binding) -> Bus {
    let mut bus = Bus::new(to.slot);
    bus.service = Service::monitored().with_staged_links();
    for b in [ONE, TWO] {
        let _ = bus.service.bind(b).unwrap();
    }
    bus.mock.state = 30;
    bus.mock.dual_profiles = true;
    bus.mock.device_auto = false;
    bus
}

fn chosen_turn(bus: &mut Bus, to: Binding, now: u64) -> bool {
    let mut offered = false;
    for step in 0..4 {
        let at = now + step;
        let mut s = cut(at, to, to);
        s.files.mobile_enabled = bus.mock.online;
        let u = bus.service.observe(to, at, s).unwrap();
        assert!(u.effects.is_empty() && u.replies.is_empty());
        let mut u = bus.drive(at);
        while let Some(change) = bus.service.take_wwan(at).unwrap() {
            drop(change); // the owner writes its marker; `online` shows it
        }
        match u.effects.pop() {
            Some(Effect::Nm(intent)) => {
                assert_eq!(intent.operation().binding, to);
                assert!(!offered, "two activations in one turn");
                offered = true;
                let _ = bus
                    .service
                    .apply(&bus.conn, &bus.mm.unique_name(), at, intent)
                    .unwrap();
                assert!(bus.drive(at).effects.is_empty());
            }
            Some(_) => panic!("only an activation is due"),
            None => {}
        }
    }
    offered
}

fn chosen_edit(bus: &mut Bus, now: u64) {
    bus.mock.version += 1;
    let signal = nm_edit(bus);
    let u = bus.service.dispatch(&bus.conn, now, &signal).unwrap();
    assert!(u.settings_changed && u.effects.is_empty());
}

#[test]
fn data_off_and_on_connects_the_chosen_sim_after_our_refusal() {
    for to in [ONE, TWO] {
        let mut bus = chosen_bus(to);
        bus.service.connect_refused(to.slot);
        // Data is off on the chosen SIM: nothing may turn it on.
        bus.mock.profile_auto = false;
        for t in 1..200 {
            assert!(!chosen_turn(&mut bus, to, t * S), "{t}");
        }
        // Two walks over both profiles, then rest until something changes.
        // With one every 30 s the phone never slept with data off.
        assert_eq!(bus.mock.get_settings, 4);
        // The user turns it on. NetworkManager itself stays latched.
        bus.mock.profile_auto = true;
        chosen_edit(&mut bus, 200 * S);
        let on = (200..210)
            .filter(|t| chosen_turn(&mut bus, to, t * S + 100))
            .count();
        assert_eq!((on, bus.mock.writes), (1, 1));
        // NetworkManager calls Connect: the latch is over, nothing repeats.
        let u = bus.connect(to, 1, 211 * S);
        assert!(!u.effects.is_empty() || bus.service.pending().is_some());
        assert_eq!(bus.mock.writes, 1);
    }
}

#[test]
fn the_flight_mode_keeps_the_latch_and_its_end_connects_the_chosen_sim() {
    let mut bus = chosen_bus(ONE);
    bus.service.connect_refused(Slot::One);
    bus.mock.online = false;
    for t in 1..120 {
        assert!(!chosen_turn(&mut bus, ONE, t * S), "{t}");
    }
    bus.mock.online = true;
    bus.mock.reason = 58; // unavailable -> disconnected, modem available
    let mut p = PropMap::new();
    p.insert("WwanEnabled".into(), arg(true));
    bus.nm
        .send(
            Message::new_signal(ROOT, PROPS, "PropertiesChanged")
                .unwrap()
                .append3(NM, p, Vec::<String>::new()),
        )
        .unwrap();
    bus.nm.channel().flush();
    let stop = Instant::now() + Duration::from_secs(3);
    while Instant::now() < stop {
        let m = bus
            .conn
            .channel()
            .blocking_pop_message(Duration::from_millis(5))
            .unwrap();
        let Some(m) = m.filter(|m| m.member().as_deref() == Some("PropertiesChanged")) else {
            continue;
        };
        let _ = bus.service.dispatch(&bus.conn, 120 * S, &m).unwrap();
        break;
    }
    let on = (121..140)
        .filter(|t| chosen_turn(&mut bus, ONE, t * S))
        .count();
    assert_eq!((on, bus.mock.writes), (1, 1));
}

/// One turn with this packet registration of the chosen SIM. `alone`: the
/// other slot is empty. True for an activation by the service.
fn registered_turn(
    bus: &mut Bus,
    to: Binding,
    alone: bool,
    now: u64,
    registration: Option<(i32, u32)>,
) -> (bool, Vec<Reply>) {
    let mut s = cut(now, to, to);
    let line = s.lines[to.slot as usize].as_mut().unwrap();
    line.registration = registration.map(|(packet, advertised)| bearer::Registration {
        binding: to,
        packet,
        advertised,
    });
    if alone {
        s.lines[1 - to.slot as usize] = None;
    }
    let first = bus.service.observe(to, now, s).unwrap();
    assert!(first.effects.is_empty());
    let mut replies = first.replies;
    let mut u = bus.drive(now);
    replies.append(&mut u.replies);
    let offered = match u.effects.pop() {
        Some(Effect::Nm(intent)) => {
            assert_eq!(intent.operation().binding, to);
            let _ = bus
                .service
                .apply(&bus.conn, &bus.mm.unique_name(), now, intent)
                .unwrap();
            assert!(bus.drive(now).effects.is_empty());
            true
        }
        Some(_) => panic!("only an activation is due"),
        None => false,
    };
    (offered, replies)
}

/// Live 25.12.2026: four refusals within five seconds, then the line was at
/// home, and NetworkManager slept for five minutes. Its device is not latched
/// in that case. The service brings the data up itself, once, as soon as the
/// registration allows it, and never abroad.
#[test]
fn a_passing_refusal_ends_with_the_registration_and_not_after_five_minutes() {
    const HOME: Option<(i32, u32)> = Some((2, 1));
    const ABROAD: Option<(i32, u32)> = Some((6, 5));
    for to in [ONE, TWO] {
        for alone in [false, true] {
            for before in [None, ABROAD] {
                let case = format!("{:?} {alone} {before:?}", to.slot);
                let mut bus = chosen_bus(to);
                bus.mock.device_auto = true;
                if alone {
                    let _ = bus
                        .service
                        .interrupt(if to == ONE { TWO } else { ONE })
                        .unwrap();
                }
                registered_turn(&mut bus, to, alone, S, before);
                // The request itself is refused, whichever way.
                bus.service.connect_failed(to.slot);
                for t in 2..200 {
                    let (on, replies) = registered_turn(&mut bus, to, alone, t * S, before);
                    assert!(!on && replies.is_empty(), "{case} {t}");
                }
                let at = (200..210)
                    .filter(|t| registered_turn(&mut bus, to, alone, t * S, HOME).0)
                    .collect::<Vec<_>>();
                assert_eq!((at.len(), bus.mock.writes), (1, 1), "{case} {at:?}");
                assert!(at[0] <= 203, "{case} {at:?}");
            }
        }
    }
}

#[test]
fn a_passing_refusal_never_overrides_a_manual_disconnect_or_data_off() {
    for to in [ONE, TWO] {
        for manual in [true, false] {
            let mut bus = chosen_bus(to);
            bus.service.connect_failed(to.slot);
            if manual {
                bus.mock.reason = 39;
            } else {
                bus.mock.device_auto = true;
                bus.mock.profile_auto = false;
            }
            for t in 1..200 {
                let (on, _) = registered_turn(&mut bus, to, false, t * S, Some((2, 1)));
                assert!(!on, "{manual} {t}");
            }
            assert_eq!(bus.mock.writes, 0);
        }
    }
}

#[test]
fn a_request_refused_for_its_registration_is_remembered_until_the_next_one() {
    for to in [ONE, TWO] {
        for before in [None, Some((6, 5))] {
            let mut bus = chosen_bus(to);
            bus.mock.device_auto = true;
            registered_turn(&mut bus, to, false, S, before);
            // At home only, as the profiles of the phone ask for it.
            let options = bearer::Options {
                family: Some(bearer::Family::Ipv6),
                roaming: bearer::Roaming::Home,
            };
            let sender = bus.nm.unique_name();
            let request = Request::SimpleConnect(options);
            let _ = bus.service.prepare(to, 1, 2 * S, request, &sender).unwrap();
            let mut errors = 0;
            for t in 2..6 {
                let (on, replies) = registered_turn(&mut bus, to, false, t * S, before);
                assert!(!on);
                errors += replies.iter().filter(|r| r.result.is_err()).count();
            }
            assert_eq!(errors, 1, "refused once and at once");
            let on = (6..12)
                .filter(|t| registered_turn(&mut bus, to, false, t * S, Some((2, 1))).0)
                .count();
            assert_eq!(on, 1, "{before:?}");
        }
    }
}

#[test]
fn without_a_refusal_of_ours_a_latched_device_stays_alone() {
    // A manual disconnect, a wrong PIN or `nmcli device set`: not ours.
    let mut bus = chosen_bus(ONE);
    for t in 1..200 {
        assert!(!chosen_turn(&mut bus, ONE, t * S), "{t}");
    }
    // Neither does the refused SIM get anything while it is not chosen.
    let mut bus = chosen_bus(ONE);
    bus.service.connect_refused(Slot::Two);
    for t in 1..200 {
        assert!(!chosen_turn(&mut bus, ONE, t * S), "{t}");
    }
    assert_eq!(bus.mock.writes, 0);
}

#[test]
fn a_refused_activation_is_repeated_with_pauses_and_without_a_storm() {
    let mut bus = chosen_bus(ONE);
    bus.service.connect_refused(Slot::One);
    bus.mock.response = Response::Reject;
    let on: Vec<u64> = (1..=600)
        .filter(|t| chosen_turn(&mut bus, ONE, t * S))
        .collect();
    assert_eq!(on.len(), bus.mock.writes);
    assert!((10..=31).contains(&on.len()), "{on:?}");
    assert!(on.windows(2).all(|w| w[1] - w[0] >= 19), "{on:?}");
}

// The second choice may arrive before the first 30 s fallback survey.
// Complete the first move and its one directed NM activation on a private
// bus. A second pair can advance a read only. It must not issue a switch.
#[test]
fn paired_dds_return_before_fallback_reads_both_profiles_again() {
    round_trip(0);
}

#[test]
fn the_unedited_1050_profile_does_not_delay_or_duplicate_activation() {
    round_trip(1);
}

fn round_trip(alternatives: usize) {
    for (from, to) in [(ONE, TWO), (TWO, ONE)] {
        let profiles = alternatives + 2;
        let mut bus = Bus::new(to.slot);
        bus.service = Service::monitored().with_staged_links();
        for b in [ONE, TWO] {
            let _ = bus.service.bind(b).unwrap();
        }
        bus.mock.profile = from.slot;
        bus.mock.state = 30;
        bus.mock.dual_profiles = true;
        bus.mock.alternatives = alternatives;
        bus.mock.device_auto = false;
        bus.observe(S, from, from);
        for _ in 0..2 {
            assert!(bus.drive(S).effects.is_empty());
        }
        let sample = |now, chosen, lane| {
            let mut s = ready_lane(now, lane, chosen);
            s.files.lane.as_mut().unwrap().switches = if lane == from { 1 } else { 2 };
            s
        };
        let pair = |bus: &mut Bus, at, slot| {
            let reads = bus.mock.get_settings;
            let versions = bus.mock.version_reads;
            bus.mock.profile = slot;
            bus.mock.version += 1;
            for (offset, path) in [(0, PATH), (1_000_000, OTHER_PATH)] {
                let signal = nm_edit_on(bus, path);
                assert!(bus.service.before_poll(&bus.conn, &signal));
                let update = bus
                    .service
                    .dispatch(&bus.conn, at + offset, &signal)
                    .unwrap();
                assert!(update.settings_changed && update.effects.is_empty());
                assert_eq!(
                    bus.service.paired_choice_deadline_ns(),
                    (offset != 0).then_some(at + offset)
                );
                if offset == 0 {
                    assert!(bus.drive(at).effects.is_empty());
                }
            }
            assert_eq!(bus.mock.get_settings, reads);
            assert_eq!(bus.service.pending(), None);
            let effects = bus.drive(at + 1_000_000).effects;
            assert_eq!(bus.service.paired_choice_deadline_ns(), None);
            assert_eq!(bus.mock.get_settings, reads + profiles);
            assert_eq!(bus.mock.version_reads, versions + 2 * profiles);
            effects
        };
        let [Effect::Store(store)] = pair(&mut bus, 2 * S, to.slot)[..] else {
            panic!("first pair did not advance a full read");
        };
        assert_eq!((store.op.binding, store.selected), (from, to.slot));
        let at = 2 * S + 10_000_000;
        let _ = bus
            .service
            .complete(store.op, at, Outcome::Confirmed, sample(at, to, from))
            .unwrap();
        let _ = bus.service.observe(to, at, sample(at, to, from)).unwrap();
        let apn = (to == TWO).then(|| net::Apn::new(6, "example", "", "").unwrap());
        let next = 3 * S;
        let update = bus
            .service
            .confirm(to, next, sample(next, to, from), apn)
            .unwrap();
        let [Effect::Switch { op, .. }] = update.effects[..] else {
            panic!("no switch")
        };
        let _ = bus
            .service
            .complete(op, next, Outcome::Confirmed, sample(next, to, to))
            .unwrap();
        let ready = 7 * S;
        let _ = bus
            .service
            .observe(to, ready, sample(ready, to, to))
            .unwrap();
        let Some(Effect::Nm(intent)) = bus.drive(ready).effects.pop() else {
            panic!("first activation")
        };
        let _ = bus
            .service
            .apply(&bus.conn, &bus.mm.unique_name(), ready, intent)
            .unwrap();
        assert!(bus.drive(ready).effects.is_empty());
        assert_eq!(bus.mock.writes, 1);
        let reads = bus.mock.get_settings;
        let [Effect::Store(back)] = pair(&mut bus, 10 * S, from.slot)[..] else {
            panic!("return waited despite two distinct authenticated updates");
        };
        assert_eq!((back.op.binding, back.selected), (to, from.slot));
        assert_eq!(bus.mock.get_settings, reads + profiles);
        assert_eq!(bus.mock.writes, 1);
        assert_eq!(bus.service.selected(), Some(to.slot));
    }
}

#[test]
fn only_an_authenticated_pair_while_idle_can_advance_the_next_turn() {
    for case in [
        "busy1",
        "busy2",
        "duplicate",
        "third",
        "wrong-bus",
        "owner",
        "radio-off",
        "mobile-off",
    ] {
        let mut bus = Bus::new(TWO.slot);
        bus.service = Service::monitored().with_staged_links();
        for b in [ONE, TWO] {
            let _ = bus.service.bind(b).unwrap();
        }
        bus.mock.dual_profiles = true;
        bus.mock.profile = ONE.slot;
        bus.observe(S, ONE, ONE);
        for _ in 0..2 {
            assert!(bus.drive(S).effects.is_empty());
        }
        if matches!(case, "radio-off" | "mobile-off") {
            let mut sample = cut(S + 1, ONE, ONE);
            sample.files.mobile_enabled = case != "mobile-off";
            sample.files.radio_on = case != "radio-off";
            let out = bus.service.observe(ONE, S + 1, sample).unwrap();
            assert!(out.effects.is_empty());
        }
        bus.service.set_held([case == "busy1", case == "busy2"]);
        let reads = bus.mock.get_settings;
        for (i, path) in [PATH, OTHER_PATH].into_iter().enumerate() {
            let signal = nm_edit_on(&bus, if case == "duplicate" { PATH } else { path });
            let now = 2 * S + i as u64;
            if case == "wrong-bus" && i == 1 {
                assert!(!bus.service.before_poll(&bus.mm, &signal));
                break;
            }
            assert!(bus.service.before_poll(&bus.conn, &signal));
            let out = bus.service.dispatch(&bus.conn, now, &signal).unwrap();
            assert!(out.settings_changed && out.effects.is_empty());
            let pair = i == 1 && matches!(case, "third" | "owner");
            assert_eq!(
                bus.service.paired_choice_deadline_ns(),
                pair.then_some(now),
                "{case}"
            );
        }
        if case == "third" {
            let signal = nm_edit(&bus);
            let out = bus.service.dispatch(&bus.conn, 2 * S + 2, &signal).unwrap();
            assert!(out.settings_changed && out.effects.is_empty());
            assert!(bus.drive(2 * S + 2).effects.is_empty());
        }
        if case == "owner" {
            bus.nm.release_name(NM).unwrap();
            let end = Instant::now() + Duration::from_secs(3);
            loop {
                assert!(Instant::now() < end);
                if let Some(m) = bus
                    .conn
                    .channel()
                    .blocking_pop_message(Duration::from_millis(5))
                    .unwrap()
                {
                    let out = bus.service.dispatch(&bus.conn, 2 * S + 2, &m).unwrap();
                    if out.owner_changed == Some(nm::Manager::Network) {
                        assert!(out.effects.is_empty());
                        break;
                    }
                }
            }
        }
        assert_eq!(bus.service.paired_choice_deadline_ns(), None, "{case}");
        assert_eq!((bus.mock.get_settings, bus.mock.writes), (reads, 0));
    }
}

fn moved(now: u64) -> Snapshot {
    let mut cut = ready_lane(now, TWO, TWO);
    cut.files.lane.as_mut().unwrap().switches = 2;
    cut.files.status.stamps_ms = [1000, 100, 110, 150, 260].map(Some);
    cut.lines[0].as_mut().unwrap().rat = net::PacketRat::Lte;
    cut.lines[0].as_mut().unwrap().profile = net::ProfileWork::Disabled;
    cut
}

fn moved_bus(at_deadline: bool) -> (Bus, u64) {
    let (mut bus, _) = lane_wait(ONE, TWO, true, true);
    bus.mock.slot = TWO.slot;
    bus.mock.state = 30;
    bus.mock.device_auto = false;
    let at = 4 * S;
    let apn = Some(net::Apn::new(6, "example", "", "").unwrap());
    let update = bus
        .service
        .confirm(TWO, at, ready_lane(at, ONE, TWO), apn)
        .unwrap();
    let [Effect::Switch { op, .. }] = update.effects[..] else {
        panic!("no switch")
    };
    let _ = bus
        .service
        .complete(op, at, Outcome::Confirmed, moved(at))
        .unwrap();
    assert!(bus.drive(at).effects.is_empty());
    let ready = at + 2 * S;
    let _ = bus
        .service
        .observe(ONE, ready - 1, moved(ready - 1))
        .unwrap();
    assert!(bus.drive(ready - 1).effects.is_empty());
    assert_eq!(bus.service.pending(), None);
    let ready = ready + if at_deadline { S } else { 0 };
    let _ = bus.service.observe(ONE, ready, moved(ready)).unwrap();
    let _ = bus
        .service
        .step(&bus.conn, &bus.mm.unique_name(), ready)
        .unwrap();
    assert!(
        bus.service.reply_serial().is_some(),
        "reconnect read missing"
    );
    assert_eq!(bus.service.pending().unwrap().binding, TWO);
    assert_eq!(bus.mock.writes, 0);
    (bus, ready)
}

fn lost_primary(now: u64) -> Snapshot {
    let mut cut = moved(now);
    let line = cut.lines[0].as_mut().unwrap();
    line.state = 6;
    line.registration = None;
    line.rat = net::PacketRat::Unconfirmed;
    cut
}

#[test]
fn raw_primary_cut_is_distinct_from_the_published_data_overlay() {
    for (state, proof, public, ps, lte) in [
        (6, None, 7, "lost", "unknown"),
        (7, None, 7, "lost", "unknown"),
        (8, None, 8, "lost", "confirmed"),
        (8, Some((2, 1)), 8, "retained", "confirmed"),
        (8, Some((6, 5)), 8, "changed", "confirmed"),
    ] {
        let (mut bus, ready) = moved_bus(false);
        let now = ready + 15_000_000;
        let mut cut = moved(now);
        let primary = cut.lines[0].as_mut().unwrap();
        primary.state = state;
        primary.registration = proof.map(|(packet, advertised)| bearer::Registration {
            binding: ONE,
            packet,
            advertised,
        });
        if state != 8 {
            primary.rat = net::PacketRat::Unconfirmed;
        } else {
            // A simultaneous target change also withdraws the read.
            cut.lines[1].as_mut().unwrap().ready = false;
        }
        let u = bus.service.observe(ONE, now, cut).unwrap();
        assert!(u.effects.is_empty() && bus.service.pending().is_none());
        assert_eq!(bus.service.primary_state(), public);
        let line = bus.service.take_reconnect_time().unwrap();
        let cause = if state == 6 {
            "early-peer-unread"
        } else {
            "early-change"
        };
        assert!(line.contains(&format!(
            "discard={cause} raw1={state} ps1={ps} lte1={lte} "
        )));
        if state == 7 {
            let at = now + 10_000_000;
            let _ = bus.service.observe(ONE, at, moved(at)).unwrap();
            assert!(bus.service.pending().is_none());
        }
        assert_eq!(bus.mock.writes, 0);
    }
}

#[test]
fn reconnect_records_only_the_stage_and_scope_of_a_local_withdrawal() {
    // At 2 owner replies the NM root call is pending. At 3 replies its
    // contents were processed. Never mix those cases or the regular timer.
    for (late, replies, peer, cause) in [
        (false, 0, true, "early-peer-unread"),
        (false, 1, true, "early-peer-unread"),
        (false, 2, true, "early-peer-unread"),
        (false, 3, true, "early-peer-other"),
        (false, 0, false, "early-change"),
        (true, 0, true, "regular-peer"),
        (true, 0, false, "regular-change"),
    ] {
        let (mut bus, ready) = moved_bus(late);
        if replies > 0 {
            let u = bus.drive_to(ready, None, Some(replies));
            assert!(u.effects.is_empty() && bus.service.reply_serial().is_some());
        }
        let lost = ready + 15_000_000;
        let mut cut = lost_primary(lost);
        if !peer {
            cut.lines[1].as_mut().unwrap().registration = None;
        }
        let u = bus.service.observe(ONE, lost, cut).unwrap();
        assert!(u.effects.is_empty());
        assert_eq!(bus.service.pending(), None);
        let line = bus.service.take_reconnect_time().unwrap();
        assert_eq!(line, format!("data reconnect time SIM2 result=withdrawn discard={cause} raw1=6 ps1=lost lte1=unknown def_act_ms=10 act_cfg_ms=40 cfg_up_ms=110 up_seen_ms={} read_ms=0 offer_ms=-1 apply_ms=-1 end_ms=15", if late {5740} else {4740}));
        assert!(bus.service.take_reconnect_time().is_none());
        assert_eq!(bus.mock.writes, 0);
    }
}

// A confirmed synthetic Store and exact withdrawal of an active bearer, followed by
// a single acknowledged CP handoff on the same pair of SIM generations.
fn active_peer_drain(from: Binding, to: Binding) -> (Bus, u64) {
    let mut bus = Bus::new(to.slot);
    bus.service = Service::monitored().with_staged_links();
    for b in [ONE, TWO] {
        let _ = bus.service.bind(b).unwrap();
    }
    bus.mock.profile = from.slot;
    bus.mock.dual_profiles = true;
    bus.mock.alternatives = 1;
    bus.mock.state = 30;
    bus.mock.device_auto = false;
    let now = S;
    bus.observe(now, from, from);
    for _ in 0..2 {
        assert!(bus.drive(now).effects.is_empty());
    }
    let op = setup(bus.connect(from, 1, now), from, 1);
    bus.service.dispatch_setup(op, now + 1).unwrap();
    let done = now + 100_000_000;
    let u = bus
        .service
        .complete(op, done, Outcome::Confirmed, cut(done, from, from))
        .unwrap();
    assert!(u.replies[0].result.is_ok());
    assert!(bus.service.bearer().connected(from.slot));
    bus.mock.profile = to.slot;
    bus.mock.version += 1;
    let at = 3 * S + S / 2;
    for (now, path) in [(at - 1_000_000, PATH), (at, OTHER_PATH)] {
        let sig = nm_edit_on(&bus, path);
        let u = bus.service.dispatch(&bus.conn, now, &sig).unwrap();
        assert!(u.settings_changed && u.effects.is_empty());
    }
    assert_eq!(bus.service.paired_choice_deadline_ns(), Some(at));
    let [Effect::Store(store)] = bus.drive(at).effects[..] else {
        panic!("no store")
    };
    assert_eq!((store.op.binding, store.selected), (from, to.slot));
    let _ = bus
        .service
        .complete(store.op, at, Outcome::Confirmed, ready_lane(at, from, to))
        .unwrap();
    assert!(!bus.service.bearer().connected(from.slot));
    let _ = bus
        .service
        .observe(to, at, ready_lane(at, from, to))
        .unwrap();
    let next = 4 * S;
    let apn = (to == TWO).then(|| net::Apn::new(6, "example", "", "").unwrap());
    let [Effect::Switch { op, .. }] = bus
        .service
        .confirm(to, next, ready_lane(next, from, to), apn)
        .unwrap()
        .effects[..]
    else {
        panic!("no switch")
    };
    let mut switched = ready_lane(next, to, to);
    switched.files.lane.as_mut().unwrap().switches = 2;
    switched.files.lane.as_mut().unwrap().phase = 1;
    switched.files.status.pdn = Some(1);
    switched.files.session = None;
    switched.files.owner = None;
    let _ = bus
        .service
        .complete(op, next, Outcome::Confirmed, switched)
        .unwrap();
    assert_eq!(bus.service.bearer().inspection_at(to), Some(at + 2 * S));
    (bus, at + 2 * S)
}

fn settled_target(at: u64, to: Binding) -> Snapshot {
    let mut s = ready_lane(at, to, to);
    s.files.lane.as_mut().unwrap().switches = 2;
    s.files.status.stamps_ms = [1000, 3100, 3150, 4050, 4270].map(Some);
    s.lines[0].as_mut().unwrap().rat = net::PacketRat::Lte;
    s
}

#[test]
fn the_drain_clock_cannot_replace_the_local_cut_or_admit_a_second_activation() {
    for (from, to) in [(ONE, TWO), (TWO, ONE)] {
        for case in [
            "sample-first",
            "timer-first",
            "retire-old",
            "retire-new",
            "edited",
            "held",
            "manual",
            "version",
            "missing",
            "timeout",
        ] {
            let (mut bus, at) = active_peer_drain(from, to);
            let before = at - 110_000_000;
            let reads = bus.mock.get_settings;
            let versions = bus.mock.version_reads;
            let _ = bus
                .service
                .observe(to, before, settled_target(before, to))
                .unwrap();
            assert!(bus.drive(before).effects.is_empty());
            assert_eq!(bus.service.target_sample_deadline_ns(), Some(at));
            assert_eq!(bus.service.deadline_ns(), Some(at));
            assert!(bus.drive(at - 1).effects.is_empty());
            assert_eq!(bus.mock.get_settings, reads);
            assert_eq!(bus.mock.version_reads, versions);
            assert!(bus.service.pending().is_none() && bus.service.reply_serial().is_none());
            assert_eq!(bus.mock.writes, 0);
            let mut fresh = settled_target(at, to);
            match case {
                "timer-first" => {
                    let due = bus.drive(at);
                    assert!(due.effects.is_empty() && due.resample);
                    assert_eq!(bus.service.target_sample_deadline_ns(), Some(at));
                    assert_eq!(bus.mock.version_reads, versions);
                    assert!(bus.service.pending().is_none());
                }
                "retire-old" | "retire-new" => {
                    let u = bus
                        .service
                        .interrupt(if case == "retire-old" { from } else { to })
                        .unwrap();
                    assert!(u.effects.is_empty());
                    assert!(bus.service.target_sample_deadline_ns().is_none());
                    assert_eq!(bus.mock.writes, 0);
                    continue;
                }
                "held" => {
                    bus.service.set_held([true; 2]);
                    assert_eq!(bus.service.target_sample_deadline_ns(), None);
                }
                "edited" => {
                    let sig = nm_edit(&bus);
                    let u = bus.service.dispatch(&bus.conn, at, &sig).unwrap();
                    assert!(u.settings_changed && u.effects.is_empty());
                }
                "manual" => bus.mock.reason = 39,
                "version" => bus.mock.version += 1,
                "missing" => {
                    fresh.files.status.pdn = Some(1);
                    fresh.files.owner = None;
                    fresh.files.session = None;
                    fresh.files.lane.as_mut().unwrap().phase = 1;
                }
                "timeout" => bus.mock.response = Response::Timeout,
                _ => {}
            }
            let _ = bus.service.observe(to, at, fresh).unwrap();
            assert_eq!(bus.service.target_sample_deadline_ns(), None);
            let mut out = bus.drive(at);
            assert_eq!(bus.mock.writes, 0);
            if !matches!(case, "sample-first" | "timer-first" | "timeout") {
                assert!(out.effects.is_empty(), "unexpected offer {case}");
                continue;
            }
            let Some(Effect::Nm(intent)) = out.effects.pop() else {
                panic!("no offer {case}")
            };
            assert!(out.effects.is_empty());
            let op = intent.operation();
            assert_eq!(op.binding, to);
            assert_eq!(bus.mock.get_settings, reads + 1);
            assert_eq!(bus.mock.version_reads, versions + 2);
            let _ = bus
                .service
                .apply(&bus.conn, &bus.mm.unique_name(), at, intent)
                .unwrap();
            assert!(bus.drive(at).effects.is_empty());
            assert_eq!(bus.mock.writes, 1);
            assert_eq!(bus.service.uncertain(), (case == "timeout").then_some(op));
            assert!(bus.drive(7 * S).effects.is_empty());
            assert_eq!(bus.mock.writes, 1);
        }
    }
}

// The primary raw-PS witness is separate from the public RAT overlay.
// Model exactly the data projections created by Controller::snapshot.
fn data_rat(now: u64, b: Binding, sa: bool, roaming: bool) -> Snapshot {
    let mut s = cut(now, b, b);
    let line = s.lines[b.slot as usize].as_mut().unwrap();
    line.rat = match (sa, b.slot) {
        (false, _) => net::PacketRat::Lte,
        (true, Slot::One) => net::PacketRat::Unconfirmed,
        (true, Slot::Two) => net::PacketRat::Standalone,
    };
    if b == ONE {
        line.profile = net::ProfileWork::Disabled;
        s.files.status.registered = Some(8);
        s.files.status.state = Some(if roaming { 6 } else { 2 });
    }
    if roaming {
        line.registration = Some(bearer::Registration {
            binding: b,
            packet: 6,
            advertised: 5,
        });
    }
    s
}
fn rat_bus(b: Binding, first: Snapshot) -> Bus {
    let mut bus = Bus::new(b.slot);
    bus.service = Service::monitored().with_staged_links();
    for x in [ONE, TWO] {
        let _ = bus.service.bind(x).unwrap();
    }
    let out = bus.service.observe(b, S, first).unwrap();
    assert!(out.effects.is_empty() && out.replies.is_empty());
    for _ in 0..2 {
        assert!(bus.drive(S).effects.is_empty());
    }
    bus
}

#[test]
fn existing_packet_session_survives_sa_and_returns_to_lte_without_a_new_setup() {
    for b in [ONE, TWO] {
        for roaming in [false, true] {
            for first_sa in [true, false] {
                let sample = |now, sa| data_rat(now, b, sa, roaming);
                let mut bus = rat_bus(b, sample(S, first_sa));
                let code = if roaming { 6 } else { 2 };
                assert_eq!(
                    bus.service.secondary_sa_packet(b, S),
                    (b == TWO && first_sa).then_some(code)
                );
                let request = Request::SimpleConnect(bearer::Options {
                    family: Some(bearer::Family::Ipv6),
                    roaming: if roaming {
                        bearer::Roaming::Away
                    } else {
                        bearer::Roaming::Home
                    },
                });
                let start = bus
                    .service
                    .prepare(b, 1, S, request, &bus.nm.unique_name())
                    .unwrap();
                assert!(start.effects.is_empty() && start.replies.is_empty());
                let op = setup(bus.drive(S), b, 1);
                assert_eq!(bus.service.secondary_sa_packet(b, S), None);
                bus.service.dispatch_setup(op, S + 1).unwrap();
                let reply = bus
                    .service
                    .complete(op, S + 2, Outcome::Confirmed, sample(S + 2, first_sa))
                    .unwrap();
                assert_eq!(reply.replies.len(), 1);
                assert!(reply.replies[0].result.is_ok());
                let active = bus.service.projection(b).unwrap();
                for (now, sa) in [(2 * S, false), (3 * S, true), (4 * S, false)] {
                    let u = bus.service.observe(b, now, sample(now, sa)).unwrap();
                    assert!(u.replies.is_empty() && u.effects.is_empty());
                    assert!(bus.drive(now).effects.is_empty());
                    assert_eq!(bus.service.secondary_sa_packet(b, now), None);
                    assert!(bus.service.bearer().connected(b.slot));
                    assert!(active
                        .changes(bus.service.projection(b).unwrap(), true)
                        .unwrap()
                        .is_empty());
                }
                assert_eq!(bus.mock.writes, 0);
            }
        }
    }
}

#[test]
fn standalone_observation_needs_the_explicit_current_healthy_session_and_watched_choice() {
    let mut bus = rat_bus(TWO, data_rat(S, TWO, true, false));
    assert_eq!(bus.service.secondary_sa_packet(TWO, S), Some(2));
    assert_eq!(bus.service.secondary_sa_packet(ONE, S), None);
    assert_eq!(bus.service.secondary_sa_packet(TWO, S + 1), None);
    let replacement = Binding {
        generation: TWO.generation + 1,
        ..TWO
    };
    assert_eq!(bus.service.secondary_sa_packet(replacement, S), None);
    bus.service.set_held([true, false]);
    assert_eq!(bus.service.secondary_sa_packet(TWO, S), None);
    bus.service.set_held([false, true]);
    assert_eq!(bus.service.secondary_sa_packet(TWO, S), Some(2));
    bus.service.set_held([false, false]);
    for bad in 0..25 {
        let now = 2 * S + bad;
        let mut s = data_rat(now, TWO, true, false);
        let line = s.lines[1].as_mut().unwrap();
        match bad {
            0 => line.held = true,
            1 => line.ready = false,
            2 => line.present = false,
            3 => line.visible = false,
            4 => line.rat = net::PacketRat::Lte,
            5 => line.rat = net::PacketRat::Other(3),
            6 => line.rat = net::PacketRat::Unconfirmed,
            7 => line.registration.as_mut().unwrap().advertised = 5,
            8 => line.profile = net::ProfileWork::Resolved(replacement),
            9 => line.profile = net::ProfileWork::Pending,
            10 => line.unlock_required = 2,
            11 => s.files.status.faults[1] = None,
            12 => s.files.status.pdn = Some(1),
            13 => s.files.session = None,
            14 => s.files.lane.as_mut().unwrap().fail = 1,
            15 => s.files.radio_on = false,
            16 => s.files.mobile_enabled = false,
            17 => line.state = 7,
            18 => line.profile = net::ProfileWork::Submitted(TWO),
            19 => line.profile = net::ProfileWork::Disabled,
            20 => line.registration = None,
            21 => line.registration.as_mut().unwrap().packet = 0,
            22 => {
                s.files.lane.as_mut().unwrap().phase = 4;
                s.files.owner = None;
            }
            23 => {
                s.files.lane.as_mut().unwrap().want = 1;
                s.files.owner = None;
            }
            _ => {
                s.files.lane.as_mut().unwrap().step = 1;
                s.files.owner = None;
            }
        }
        let u = bus.service.observe(TWO, now, s).unwrap();
        assert!(u.effects.is_empty());
        assert_eq!(
            bus.service.secondary_sa_packet(TWO, now),
            None,
            "case {bad}"
        );
        let at = now + 1;
        let _ = bus
            .service
            .observe(TWO, at, data_rat(at, TWO, true, false))
            .unwrap();
        assert_eq!(
            bus.service.secondary_sa_packet(TWO, at),
            Some(2),
            "after {bad}"
        );
    }
    let signal = nm_edit(&bus);
    let update = bus.service.dispatch(&bus.conn, 3 * S, &signal).unwrap();
    assert!(update.settings_changed && update.effects.is_empty());
    assert_eq!(bus.service.secondary_sa_packet(TWO, 2 * S + 25), None);
    assert_eq!(bus.mock.writes, 0);
}

#[test]
fn standalone_observation_cannot_override_the_peer_drain_or_roaming_policy() {
    let (mut bus, at) = active_peer_drain(ONE, TWO);
    bus.service.set_held([false, true]);
    for now in [at - 1, at] {
        let mut s = settled_target(now, TWO);
        s.lines[1].as_mut().unwrap().rat = net::PacketRat::Standalone;
        let u = bus.service.observe(TWO, now, s).unwrap();
        assert!(u.replies.is_empty() && u.effects.is_empty());
        assert_eq!(
            bus.service.secondary_sa_packet(TWO, now),
            (now == at).then_some(2)
        );
        assert_eq!(bus.mock.writes, 0);
    }
    for b in [ONE, TWO] {
        for roaming in [false, true] {
            let mut bus = rat_bus(b, data_rat(S, b, true, roaming));
            let opts = bearer::Options {
                roaming: if roaming {
                    bearer::Roaming::Home
                } else {
                    bearer::Roaming::Away
                },
                family: None,
            };
            let u = bus
                .service
                .prepare(b, 1, S, Request::SimpleConnect(opts), &bus.nm.unique_name())
                .unwrap();
            assert!(u.replies.is_empty() && u.effects.is_empty());
            let u = bus.drive(S);
            assert!(u.effects.is_empty());
            assert_eq!(u.replies.len(), 1);
            assert_eq!(u.replies[0].result, Err(Error::WrongState));
            assert!(!bus.service.bearer().connected(b.slot));
            assert_eq!(bus.mock.writes, 0);
        }
    }
}
