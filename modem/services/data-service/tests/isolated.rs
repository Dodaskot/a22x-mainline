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
    reason: u32,
}

impl Mock {
    fn new(slot: Slot) -> Self {
        Self {
            slot,
            profile: slot,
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
        match &*method {
            "ListConnections" => {
                let paths = if self.duplicate {
                    vec![object(PATH), object(PATH)]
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
                        p.insert("Autoconnect".into(), arg(true));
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
                    (PATH, SETTINGS) => {
                        p.insert("VersionId".into(), arg(self.version));
                    }
                    _ => panic!("unexpected GetAll target"),
                }
                Some(reply.append1(p))
            }
            "GetSettings" => {
                assert_eq!(&*path, PATH);
                assert_eq!(&*iface, SETTINGS);
                self.get_settings += 1;
                if self.edit {
                    self.version += 1;
                }
                let mut con = PropMap::new();
                con.insert("type".into(), arg("gsm".to_string()));
                con.insert("uuid".into(), arg(UUID.to_string()));
                con.insert("autoconnect".into(), arg(true));
                let mut gsm = PropMap::new();
                let i = self.profile as usize;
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
                ip.insert("route-metric".into(), arg(1040i64));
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
                u = self.service.dispatch(&self.conn, now, &m).unwrap();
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
    let mut out = bus.drive(S);
    let Some(Effect::Store(store)) = out.effects.pop() else {
        panic!("missing Store")
    };
    assert_eq!(store.selected, Slot::Two);
    assert_eq!(bus.service.selected(), Some(Slot::One));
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
    assert_eq!(bus.service.owner(), None);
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
