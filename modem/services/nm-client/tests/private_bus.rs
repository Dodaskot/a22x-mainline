//! Only an explicitly spawned, private daemon with no service directory.
//! The client and two simulated owners are separate connections to it.
use a22x_nm_client::{
    policy::{
        self,
        nm::{Modem, ROOT},
        DEVICE_IDS, IFACE, MODEMS, PORTS,
    },
    *,
};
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

const S: u64 = 1_000_000_000;
const DEVICE: &str = "/org/freedesktop/NetworkManager/Devices/3";
const ACTIVE: &str = "/org/freedesktop/NetworkManager/ActiveConnection/4";
const PATH: &str = "/org/freedesktop/NetworkManager/Settings/7";
const REPLACEMENT: &str = "/org/freedesktop/NetworkManager/Settings/999";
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
fn op(slot: Slot, serial: u64) -> Operation {
    Operation {
        binding: Binding {
            slot,
            generation: 7,
        },
        serial,
    }
}
fn modem(slot: Slot) -> Modem<'static> {
    Modem {
        device_id: DEVICE_IDS[slot as usize],
        sim_id: "",
        sim_operator: "test-home",
        network: "test-network",
    }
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
    client: Client,
    mock: Mock,
    intermediate: usize,
    _daemon: Daemon,
}

impl Bus {
    fn new(slot: Slot) -> Self {
        let socket = format!(
            "unix:abstract=/a22x-nm-test-{}-{}",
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
        nm.request_name(NM, false, false, true).unwrap();
        let conn = Connection::new_address(&addr).unwrap();
        for rule in MATCH_RULES {
            conn.add_match_no_cb(rule).unwrap();
        }
        Self {
            conn,
            mm,
            nm,
            client: Client::new(),
            mock: Mock::new(slot),
            intermediate: 0,
            _daemon: daemon,
        }
    }

    fn start(&mut self, op: Operation, query: Query<'_>) {
        self.client
            .snapshot(&self.conn, &self.mm.unique_name(), op, 0, 5 * S, query)
            .unwrap();
    }

    fn drive(&mut self) -> Notice {
        let stop = Instant::now() + Duration::from_secs(8);
        loop {
            assert!(Instant::now() < stop, "no completion from isolated fixture");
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
                    // A profile edit of the user while the action is on its way.
                    if self.mock.edit_during_write
                        && m.member().as_deref() == Some("ActivateConnection")
                    {
                        let updated = Message::new_signal(PATH, SETTINGS, "Updated").unwrap();
                        self.nm.send(updated).unwrap();
                    }
                    self.nm.send(reply).unwrap();
                    self.nm.channel().flush();
                } else {
                    return self
                        .client
                        .poll(self.client.deadline_ns().unwrap())
                        .unwrap();
                }
            }
            if let Some(m) = self
                .conn
                .channel()
                .blocking_pop_message(Duration::from_millis(1))
                .unwrap()
            {
                let part = self.client.walk_reply(&self.conn, 1, &m);
                if part.is_some() {
                    self.intermediate += 1;
                    assert_eq!(m.msg_type(), MessageType::MethodReturn);
                    assert_eq!(m.sender().as_deref(), Some(&*self.nm.unique_name()));
                    let due = self.client.deadline_ns().unwrap();
                    assert!(self.client.walk_reply(&self.conn, due, &m).is_none());
                    assert!(self.client.walk_reply(&self.mm, 1, &m).is_none());
                }
                if let Some(notice) = self.client.dispatch(&self.conn, 1, &m) {
                    if let Some(expected) = part {
                        assert!(
                            matches!(&notice, Notice::Complete(Completion::Failed { op, .. })
                            if *op == expected)
                        );
                    }
                    return notice;
                }
                if part.is_some() {
                    assert!(self.client.walk_reply(&self.conn, 1, &m).is_none());
                    assert_ne!(self.client.reply_serial(), m.get_reply_serial());
                }
            }
        }
    }

    fn snapshot(&mut self, op: Operation, query: Query<'_>) -> Snapshot {
        self.start(op, query);
        match self.drive() {
            Notice::Complete(Completion::Read(s)) => {
                assert_eq!(s.operation(), op);
                assert_eq!(s.owner(), &*self.nm.unique_name());
                s
            }
            Notice::Complete(Completion::Failed { error, .. }) => panic!("read failed {error:?}"),
            _ => panic!("unexpected event"),
        }
    }

    fn apply(&mut self, intent: Intent) -> Outcome {
        let op = intent.operation();
        self.client
            .apply(&self.conn, &self.mm.unique_name(), op, 1, 5 * S, intent)
            .unwrap();
        match self.drive() {
            Notice::Complete(Completion::Applied {
                op: actual,
                outcome,
            }) => {
                assert_eq!(op, actual);
                outcome
            }
            _ => panic!("expected action completion"),
        }
    }
}

#[derive(Clone, Copy)]
enum Response {
    Ok,
    Reject,
    Timeout,
    Malformed,
}

struct Mock {
    edit_during_write: bool,
    slot: Slot,
    profile: Slot,
    profile_device: Option<&'static str>,
    profile_port: Option<&'static str>,
    sim_id: Option<&'static str>,
    radio_id: Option<&'static str>,
    state: u32,
    version: u64,
    edit: bool,
    replace: bool,
    drift: bool,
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
            profile_device: None,
            profile_port: None,
            sim_id: None,
            radio_id: None,
            state: if slot == Slot::One { 100 } else { 40 },
            version: 4,
            edit: false,
            replace: false,
            drift: false,
            duplicate: false,
            ambiguous: false,
            legacy: false,
            online: true,
            response: Response::Ok,
            writes: 0,
            edit_during_write: false,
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
                let current = if self.replace && self.get_settings != 0 {
                    REPLACEMENT
                } else {
                    PATH
                };
                match (&*path, name) {
                    (ROOT, NM) => {
                        if self.drift && self.get_settings > 0 {
                            self.version += 1;
                        }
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
                        let mut available = vec![object(current)];
                        if self.ambiguous {
                            available.push(object("/org/freedesktop/NetworkManager/Settings/8"));
                        }
                        p.insert("AvailableConnections".into(), arg(available));
                    }
                    (DEVICE, "org.freedesktop.NetworkManager.Device.Modem") => {
                        let slot = if self.legacy {
                            self.profile as usize
                        } else {
                            k
                        };
                        p.insert(
                            "DeviceId".into(),
                            arg(self.radio_id.unwrap_or(DEVICE_IDS[slot]).to_string()),
                        );
                    }
                    (ACTIVE, "org.freedesktop.NetworkManager.Connection.Active") => {
                        p.insert("Type".into(), arg("gsm".to_string()));
                        p.insert("Uuid".into(), arg(UUID.to_string()));
                        p.insert("Devices".into(), arg(vec![object(DEVICE)]));
                        p.insert("Connection".into(), arg(object(current)));
                        p.insert(
                            "State".into(),
                            arg(if self.state == 40 { 1u32 } else { 2u32 }),
                        );
                    }
                    (PATH | REPLACEMENT, SETTINGS) => {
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
                let i = self.profile as usize;
                let port = self
                    .profile_port
                    .unwrap_or(if self.legacy { IFACE } else { PORTS[i] });
                if !port.is_empty() {
                    con.insert("interface-name".into(), arg(port.to_string()));
                }
                let mut gsm = PropMap::new();
                let id = self.profile_device.unwrap_or(DEVICE_IDS[i]);
                if !id.is_empty() {
                    gsm.insert("device-id".into(), arg(id.to_string()));
                }
                if let Some(value) = self.sim_id {
                    gsm.insert("sim-id".into(), arg(value.to_string()));
                }
                gsm.insert("unrelated-field".into(), arg(vec![1u8, 2, 3]));
                let mut ip = PropMap::new();
                ip.insert("method".into(), arg("auto".to_string()));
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
                    Response::Malformed => Some(m.method_return().append1(false)),
                }
            }
            _ => panic!("unexpected method"),
        }
    }
}

#[test]
fn only_directed_interior_reads_may_share_the_last_local_sample() {
    let mut b = Bus::new(Slot::Two);
    b.snapshot(op(Slot::Two, 1), Query::Owner);
    b.snapshot(op(Slot::Two, 2), Query::Wwan);
    assert_eq!(b.intermediate, 0);
    b.snapshot(op(Slot::Two, 3), Query::Choice);
    assert!(b.intermediate >= 4);
    b.mock.state = 30;
    let s = b.snapshot(op(Slot::Two, 4), reconnect());
    let n = b.intermediate;
    assert!(n > 4);
    let intent = s.target(modem(Slot::Two), false).unwrap();
    assert_eq!(b.apply(intent), Outcome::Confirmed);
    assert_eq!(b.intermediate, n);
    assert_eq!(b.mock.writes, 1);
}

#[test]
fn settings_choice_and_peer_are_owner_pinned() {
    let mut b = Bus::new(Slot::Two);
    let s = b.snapshot(op(Slot::Two, 1), Query::Choice);
    assert_eq!(b.client.owner(), Some(&*b.nm.unique_name()));
    s.with_choice(|choice| {
        assert_eq!(choice.selected(), Some(Slot::Two));
        assert_eq!(choice.paths(), [None, Some(PATH)]);
        Ok(())
    })
    .unwrap();
    assert!(b
        .snapshot(op(Slot::Two, 2), Query::Wwan)
        .wwan_enabled()
        .unwrap());
    assert!(!b
        .snapshot(op(Slot::One, 3), Query::Peer(Slot::Two))
        .peer_idle()
        .unwrap());
    b.mock.state = 30;
    assert!(b
        .snapshot(op(Slot::One, 4), Query::Peer(Slot::Two))
        .peer_idle()
        .unwrap());
    assert_eq!(b.mock.writes, 0);
}

fn reconnect() -> Query<'static> {
    Query::Reconnect(policy::Target {
        interface: PORTS[1],
        path: Some(PATH),
    })
}

#[test]
fn retained_prepare_reads_same_paths_twice_then_final_directed_check() {
    let mut b = Bus::new(Slot::Two);
    let op = op(Slot::Two, 1);
    let mut state = policy::Preparation::default();
    let owner = b.nm.unique_name().to_string();
    state
        .begin(op.binding, op.serial, 0, &owner, &owner, false)
        .unwrap();
    let first = b.snapshot(op, Query::Preparing);
    assert_eq!(
        first.preparing(&mut state, 1, modem(Slot::Two)).unwrap().0,
        op.serial
    );
    state.repeat(op, 2).unwrap();
    let second = b.snapshot(op, Query::Preparing);
    let (id, pin) = second.preparing(&mut state, 3, modem(Slot::Two)).unwrap();
    assert_eq!(id, op.serial);
    state.start_recheck(op, 4).unwrap();
    let last = b.snapshot(op, Query::Recheck(&pin));
    assert_eq!(last.still_preparing(&mut state, 5), Ok(op.serial));
    assert_eq!(b.mock.get_settings, 2);
    assert_eq!(b.mock.writes, 0);
}

#[test]
fn explicit_target_rejection_never_selects_another_slot() {
    let mut b = Bus::new(Slot::Two);
    b.mock.state = 30;
    b.mock.profile = Slot::One;
    let snapshot = b.snapshot(op(Slot::Two, 1), reconnect());
    assert!(snapshot.target(modem(Slot::Two), false).is_err());
    b.mock.profile = Slot::Two;
    b.mock.response = Response::Reject;
    let snapshot = b.snapshot(op(Slot::Two, 2), reconnect());
    let intent = snapshot.target(modem(Slot::Two), false).unwrap();
    assert_eq!(b.apply(intent), Outcome::Rejected);
    assert_eq!(b.mock.writes, 1);
    assert!(b.client.uncertain().is_none());
    assert!(b.client.poll(50 * S).is_none());
    assert_eq!(
        b.client.snapshot(
            &b.conn,
            &b.mm.unique_name(),
            op(Slot::One, 3),
            0,
            S,
            reconnect()
        ),
        Err(Error::InvalidArgs)
    );
    b.start(op(Slot::One, 4), Query::Disconnect);
    assert!(matches!(
        b.drive(),
        Notice::Complete(Completion::Failed { .. })
    ));
    assert_eq!(b.mock.writes, 1);
}

#[test]
fn no_repeat_after_unknown_and_no_replay_after_reconciliation() {
    for response in [Response::Timeout, Response::Malformed] {
        let mut b = Bus::new(Slot::Two);
        let id = op(Slot::Two, 1);
        b.mock.response = response;
        let intent = b
            .snapshot(id, Query::Disconnect)
            .target(modem(Slot::Two), false)
            .unwrap();
        assert_eq!(b.apply(intent), Outcome::Unknown);
        assert_eq!(b.client.uncertain(), Some(id));
        let other = op(Slot::Two, 2);
        let intent = b
            .snapshot(other, Query::Disconnect)
            .target(modem(Slot::Two), false)
            .unwrap();
        assert_eq!(
            b.client
                .apply(&b.conn, &b.mm.unique_name(), other, 1, S, intent),
            Err(Error::InProgress)
        );
        b.client.reconciled(id, Outcome::Confirmed).unwrap();
        let intent = b
            .snapshot(id, Query::Disconnect)
            .target(modem(Slot::Two), false)
            .unwrap();
        assert_eq!(
            b.client
                .apply(&b.conn, &b.mm.unique_name(), id, 1, S, intent),
            Err(Error::Stale)
        );
        assert_eq!(b.mock.writes, 1);
    }
}

#[test]
fn matching_unique_names_on_distinct_buses_cannot_share_publications() {
    let mut a = Bus::new(Slot::One);
    let mut b = Bus::new(Slot::One);
    assert_eq!(a.conn.unique_name(), b.conn.unique_name());
    assert_eq!(a.nm.unique_name(), b.nm.unique_name());
    assert!(a
        .snapshot(op(Slot::One, 1), Query::Wwan)
        .wwan_enabled()
        .unwrap());
    let event = a.client.wwan_event().unwrap();
    assert!(a.client.confirms_wwan(&a.conn, &event));
    assert!(!a.client.observing(&b.conn));
    assert!(!a.client.confirms_wwan(&b.conn, &event));
    assert_eq!(
        a.client.snapshot(
            &b.conn,
            &b.mm.unique_name(),
            op(Slot::Two, 2),
            1,
            S,
            Query::Wwan
        ),
        Err(Error::Stale)
    );
    assert!(a.client.reset().is_none());
    std::mem::swap(&mut a.client, &mut b.client);
    assert!(b
        .snapshot(op(Slot::Two, 3), Query::Wwan)
        .wwan_enabled()
        .unwrap());
    assert!(!b.client.confirms_wwan(&b.conn, &event));
    assert!(b
        .client
        .confirms_wwan(&b.conn, &b.client.wwan_event().unwrap()));
    assert_eq!((a.mock.writes, b.mock.writes), (0, 0));
}

fn priority_signal(bus: &Bus) -> Message {
    let until = Instant::now() + Duration::from_secs(8);
    loop {
        assert!(Instant::now() < until, "missing ordered NM transition");
        if let Some(m) = bus
            .conn
            .channel()
            .blocking_pop_message(Duration::from_millis(5))
            .unwrap()
        {
            if bus.client.before_poll(&bus.conn, &m) {
                assert!(!bus.client.before_poll(&bus.mm, &m));
                return m;
            }
        }
    }
}

#[test]
fn dequeued_release_precedes_watch_up_down_and_marker_on_same_owner_return() {
    use policy::{Mode, Recovery};
    for mode in [Mode::Watch, Mode::Down, Mode::Up] {
        let mut bus = Bus::new(Slot::One);
        assert!(bus
            .snapshot(op(Slot::One, 1), Query::Wwan)
            .wwan_enabled()
            .unwrap());
        let event = bus.client.wwan_event().unwrap();
        let mut recovery = Recovery::default();
        let mut prior = None;
        if mode != Mode::Watch {
            let first = op(Slot::One, 2);
            recovery
                .prepare(first.binding, 2, 0, Mode::Watch, evidence(Mode::Watch))
                .unwrap();
            let view = bus.snapshot(
                first,
                Query::Recovery {
                    per_sim: true,
                    previous_profile: None,
                },
            );
            prior = view.profile_path().map(str::to_owned);
            assert!(view
                .recovery(&mut recovery, 1, evidence(Mode::Watch))
                .unwrap()
                .is_none());
        }
        if mode == Mode::Up {
            bus.mock.state = 30;
        }
        let request = op(Slot::One, 3);
        recovery
            .prepare(request.binding, 3, 0, mode, evidence(mode))
            .unwrap();
        let query = Query::Recovery {
            per_sim: true,
            previous_profile: prior.as_deref(),
        };
        let offer = if mode == Mode::Watch {
            bus.start(request, query);
            None
        } else {
            let offer = bus
                .snapshot(request, query)
                .recovery(&mut recovery, 1, evidence(mode))
                .unwrap();
            assert!(offer.is_some());
            offer
        };
        let owner = bus.nm.unique_name().to_string();
        bus.nm.release_name(NM).unwrap();
        bus.nm.request_name(NM, false, false, true).unwrap();
        assert_eq!(&*bus.nm.unique_name(), owner);
        let release = priority_signal(&bus);
        assert!(!network_appeared(&release));
        // Reading priority has no side effects. One dispatch retires this
        // exact registration, even though its textual owner is back.
        assert_eq!(bus.client.wwan_event().as_ref(), Some(&event));
        let Some(Notice::OwnerChanged {
            manager: Manager::Network,
            cancelled,
        }) = bus.client.dispatch(&bus.conn, 2, &release)
        else {
            panic!()
        };
        if mode == Mode::Watch {
            assert!(
                matches!(cancelled,Some(Completion::Failed{op,error:Error::Stale}) if op==request)
            );
        } else {
            assert!(cancelled.is_none());
        }
        recovery.forget();
        if let Some(intent) = offer {
            assert_eq!(
                bus.client
                    .apply(&bus.conn, &bus.mm.unique_name(), request, 3, S, intent),
                Err(Error::Stale)
            );
            recovery.reconciled(request, Outcome::Rejected).unwrap();
        }
        let acquisition = priority_signal(&bus);
        assert!(network_appeared(&acquisition));
        assert!(bus.client.dispatch(&bus.conn, 4, &acquisition).is_none());
        assert!(bus.client.network_present() && bus.client.owner().is_none());
        assert!(!bus.client.confirms_wwan(&bus.conn, &event));
        assert!(bus.client.wwan_event().is_none());
        assert!(bus.client.poll(5 * S).is_none());
        assert_eq!(
            recovery.prepare(request.binding, 4, 5 * S, Mode::Up, evidence(Mode::Up)),
            Err(Error::WrongState)
        );
        assert_eq!(bus.mock.writes, 0);
    }
}

#[test]
fn owner_loss_then_reacquisition_invalidates_old_capability() {
    for manager in [Manager::Modem, Manager::Network] {
        let mut b = Bus::new(Slot::Two);
        let id = op(Slot::Two, 1);
        let intent = b
            .snapshot(id, Query::Disconnect)
            .target(modem(Slot::Two), false)
            .unwrap();
        let (source, name) = if manager == Manager::Modem {
            (&b.mm, MM)
        } else {
            (&b.nm, NM)
        };
        source.release_name(name).unwrap();
        source.request_name(name, false, false, true).unwrap();
        let Notice::OwnerChanged {
            manager: service,
            cancelled: None,
        } = b.drive()
        else {
            panic!()
        };
        assert_eq!(service, manager);
        assert!(b.client.owner().is_none());
        assert_eq!(
            b.client
                .apply(&b.conn, &b.mm.unique_name(), id, 1, S, intent),
            Err(Error::Stale)
        );
        assert_eq!(b.mock.writes, 0);
    }
}

#[test]
fn preflight_rechecks_mm_even_if_no_name_change_signal_was_subscribed() {
    let mut b = Bus::new(Slot::Two);
    let id = op(Slot::Two, 1);
    let intent = b
        .snapshot(id, Query::Disconnect)
        .target(modem(Slot::Two), false)
        .unwrap();
    b.conn.remove_match_no_cb(MATCH_RULES[1]).unwrap();
    b.mm.release_name(MM).unwrap();
    b.client
        .apply(&b.conn, &b.mm.unique_name(), id, 1, S, intent)
        .unwrap();
    assert!(matches!(
        b.drive(),
        Notice::OwnerChanged {
            manager: Manager::Modem,
            cancelled: Some(Completion::Applied {
                outcome: Outcome::Rejected,
                ..
            })
        }
    ));
    assert_eq!(b.mock.writes, 0);
}

#[test]
fn changed_or_duplicate_choice_cannot_publish_partial_settings() {
    let mut b = Bus::new(Slot::Two);
    b.mock.edit = true;
    b.start(op(Slot::Two, 1), Query::Choice);
    assert!(matches!(
        b.drive(),
        Notice::Complete(Completion::Failed {
            error: Error::Protocol,
            ..
        })
    ));
    b.mock.edit = false;
    b.mock.duplicate = true;
    b.start(op(Slot::Two, 2), Query::Choice);
    assert!(matches!(
        b.drive(),
        Notice::Complete(Completion::Failed {
            error: Error::Protocol,
            ..
        })
    ));
    assert_eq!(b.mock.get_settings, 1);
}

#[test]
fn a_profile_edit_does_not_cancel_an_activation_already_sent() {
    let mut b = Bus::new(Slot::Two);
    b.mock.state = 30;
    b.mock.profile = Slot::Two;
    let id = op(Slot::Two, 2);
    let intent = b
        .snapshot(id, reconnect())
        .target(modem(Slot::Two), false)
        .unwrap();
    b.mock.edit_during_write = true;
    b.client
        .apply(&b.conn, &b.mm.unique_name(), id, 1, 5 * S, intent)
        .unwrap();
    // The edit is seen, but the activation on its way stays in flight.
    assert!(matches!(
        b.drive(),
        Notice::SettingsChanged { cancelled: None }
    ));
    assert!(b.client.uncertain().is_none());
    // Its own reply completes it.
    assert!(matches!(
        b.drive(),
        Notice::Complete(Completion::Applied {
            outcome: Outcome::Confirmed,
            ..
        })
    ));
    assert_eq!(b.mock.writes, 1);
    assert!(b.client.uncertain().is_none());
}

#[test]
fn settings_and_wwan_signals_obey_unique_sender() {
    let mut b = Bus::new(Slot::Two);
    let id = op(Slot::Two, 1);
    let intent = b
        .snapshot(id, Query::Disconnect)
        .target(modem(Slot::Two), false)
        .unwrap();
    let signal = || Message::new_signal(PATH, SETTINGS, "Updated").unwrap();
    let mut wrong = signal();
    wrong.set_sender(Some(b.mm.unique_name()));
    assert!(b.client.dispatch(&b.conn, 1, &wrong).is_none());
    b.nm.send(signal()).unwrap();
    assert!(matches!(
        b.drive(),
        Notice::SettingsChanged { cancelled: None }
    ));
    assert_eq!(
        b.client
            .apply(&b.conn, &b.mm.unique_name(), id, 1, S, intent),
        Err(Error::Stale)
    );
    let mut fields = PropMap::new();
    fields.insert("WwanEnabled".into(), arg(false));
    b.nm.send(
        Message::new_signal(ROOT, PROPS, "PropertiesChanged")
            .unwrap()
            .append3(NM, fields, Vec::<String>::new()),
    )
    .unwrap();
    assert!(matches!(
        b.drive(),
        Notice::WwanEnabled {
            enabled: false,
            cancelled: None
        }
    ));
    assert_eq!(b.mock.writes, 0);
}

#[test]
fn wrong_sender_late_reply_and_interrupted_generation_do_not_consume_a_new_request() {
    let mut b = Bus::new(Slot::Two);
    let old = op(Slot::Two, 1);
    b.start(old, Query::Owner);
    let serial = b.client.reply_serial().unwrap();
    let mut call = Message::new_method_call(
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "GetNameOwner",
    )
    .unwrap();
    call.set_serial(serial);
    call.set_sender(Some(b.conn.unique_name()));
    let mut wrong = call.method_return().append1(b.mm.unique_name().to_string());
    wrong.set_sender(Some(b.nm.unique_name()));
    assert!(b.client.dispatch(&b.conn, 1, &wrong).is_none());
    assert_eq!(b.client.reply_serial(), Some(serial));
    assert_eq!(
        b.client
            .snapshot(&b.conn, &b.mm.unique_name(), old, 0, S, Query::Owner),
        Err(Error::InProgress)
    );
    assert!(matches!(
        b.client.interrupt(old.binding),
        Some(Completion::Failed {
            error: Error::Stale,
            ..
        })
    ));
    assert_eq!(
        b.client
            .snapshot(&b.conn, &b.mm.unique_name(), old, 0, S, Query::Owner),
        Err(Error::Stale)
    );
    let mut next = op(Slot::Two, 2);
    next.binding.generation += 1;
    b.snapshot(next, Query::Owner);
    b.start(next, Query::Choice);
    let due = b.client.deadline_ns().unwrap();
    assert!(b.client.poll(due - 1).is_none());
    assert!(matches!(
        b.client.poll(due),
        Some(Notice::Complete(Completion::Failed {
            error: Error::Timeout,
            ..
        }))
    ));
    assert!(b.client.poll(due + 1).is_none());
}

fn evidence(mode: policy::Mode) -> policy::Evidence<'static> {
    let up = mode != policy::Mode::Down;
    let sim = "/org/freedesktop/ModemManager1/SIM/0";
    policy::Evidence {
        revision: if mode == policy::Mode::Watch { 10 } else { 11 },
        owns_name: true,
        present: true,
        internet_held: false,
        ready: true,
        data_off: false,
        radio_off: false,
        session: up,
        connected: mode == policy::Mode::Watch,
        other: None,
        plane: Some(policy::Plane {
            lane: policy::Lane::parse("lane=0 phase=5 step=0 want=0 fail=0 switches=0").unwrap(),
            selected: Some(Slot::One),
            connected: false,
        }),
        modem: modem(Slot::One),
        sim,
        sim_slots: &["/org/freedesktop/ModemManager1/SIM/0"],
        primary_slot: 1,
        primary_port: PORTS[0],
        unlocked: true,
        active_sim: true,
        bearer_interface: IFACE,
        bearers: &["/org/freedesktop/ModemManager1/Bearer/0"],
        mms_busy: false,
        cards: "SIM1 READY events=3 latest=READY query=READY\n",
        status: policy::Status {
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

#[test]
fn active_watch_then_directed_release_then_exact_inactive_profile() {
    use policy::Mode;
    let mut b = Bus::new(Slot::One);
    let mut recovery = policy::Recovery::default();
    let mut previous: Option<String> = None;
    for (serial, mode) in [(1, Mode::Watch), (2, Mode::Down), (3, Mode::Up)] {
        let op = op(Slot::One, serial);
        let fresh = evidence(mode);
        recovery
            .prepare(op.binding, serial, 0, mode, fresh)
            .unwrap();
        let snapshot = b.snapshot(
            op,
            Query::Recovery {
                per_sim: true,
                previous_profile: previous.as_deref(),
            },
        );
        let path = snapshot.profile_path().unwrap().to_string();
        let intent = snapshot.recovery(&mut recovery, 1, fresh).unwrap();
        if mode == Mode::Watch {
            assert!(intent.is_none());
            assert_eq!(b.mock.writes, 0);
            previous = Some(path);
        } else {
            let outcome = b.apply(intent.unwrap());
            assert_eq!(outcome, Outcome::Confirmed);
            recovery
                .observe(op.binding, 2, policy::Event { serial, outcome })
                .unwrap();
            b.mock.state = 30;
            b.mock.reason = 39;
        }
    }
    assert_eq!(b.mock.get_settings, 6);
    assert_eq!(b.mock.writes, 2);
}

#[test]
fn a_new_snapshot_or_deadline_supersedes_a_pending_intent() {
    let mut b = Bus::new(Slot::Two);
    let id = op(Slot::Two, 1);
    let old = b
        .snapshot(id, Query::Disconnect)
        .target(modem(Slot::Two), false)
        .unwrap();
    let next = op(Slot::Two, 2);
    let new = b
        .snapshot(next, Query::Disconnect)
        .target(modem(Slot::Two), false)
        .unwrap();
    assert_eq!(
        b.client.apply(&b.conn, &b.mm.unique_name(), id, 1, S, old),
        Err(Error::Stale)
    );
    assert_eq!(
        b.client
            .apply(&b.conn, &b.mm.unique_name(), next, 5 * S, 6 * S, new),
        Err(Error::Timeout)
    );
    assert_eq!(b.mock.writes, 0);
}

#[test]
fn confirmed_reconnect_is_directed_and_matches_the_rechecked_profile() {
    let mut b = Bus::new(Slot::Two);
    b.mock.state = 30;
    let snapshot = b.snapshot(op(Slot::Two, 1), reconnect());
    let intent = snapshot.target(modem(Slot::Two), false).unwrap();
    assert_eq!(b.apply(intent), Outcome::Confirmed);
    assert_eq!(b.mock.writes, 1);
    b.mock.state = 100;
    let snapshot = b.snapshot(op(Slot::Two, 2), Query::Disconnect);
    let intent = snapshot.target(modem(Slot::Two), false).unwrap();
    assert_eq!(b.apply(intent), Outcome::Confirmed);
    assert_eq!(b.mock.writes, 2);
}

#[test]
fn disabled_wwan_stops_before_reading_any_profiles() {
    let mut b = Bus::new(Slot::Two);
    b.mock.online = false;
    b.start(op(Slot::Two, 1), reconnect());
    assert!(matches!(
        b.drive(),
        Notice::Complete(Completion::Failed {
            error: Error::Rejected,
            ..
        })
    ));
    assert_eq!((b.mock.get_settings, b.mock.writes), (0, 0));
}

#[test]
fn no_implicit_ordering_when_multiple_profiles_are_available() {
    let mut b = Bus::new(Slot::Two);
    b.mock.ambiguous = true;
    b.mock.state = 30;
    b.start(
        op(Slot::Two, 1),
        Query::Reconnect(policy::Target {
            interface: PORTS[1],
            path: None,
        }),
    );
    assert!(matches!(
        b.drive(),
        Notice::Complete(Completion::Failed {
            error: Error::WrongState,
            ..
        })
    ));
    assert_eq!((b.mock.get_settings, b.mock.writes), (0, 0));
    let s = b.snapshot(op(Slot::Two, 2), reconnect());
    assert_eq!(
        b.apply(s.target(modem(Slot::Two), false).unwrap()),
        Outcome::Confirmed
    );
    assert_eq!(b.mock.writes, 1);
}

#[test]
fn legacy_single_device_keeps_the_explicit_physical_lane() {
    let mut b = Bus::new(Slot::One);
    b.mock.state = 30;
    b.mock.legacy = true;
    b.mock.profile = Slot::Two;
    let id = op(Slot::Two, 1);
    let s = b.snapshot(
        id,
        Query::Reconnect(policy::Target {
            interface: IFACE,
            path: None,
        }),
    );
    let intent = s.target(modem(Slot::Two), false).unwrap();
    assert_eq!(intent.operation(), id);
    assert_eq!(b.apply(intent), Outcome::Confirmed);
    assert_eq!(b.mock.writes, 1);
}

#[test]
fn name_released_after_the_write_has_an_unknown_outcome() {
    let mut b = Bus::new(Slot::Two);
    let id = op(Slot::Two, 1);
    let intent = b
        .snapshot(id, Query::Disconnect)
        .target(modem(Slot::Two), false)
        .unwrap();
    b.client
        .apply(&b.conn, &b.mm.unique_name(), id, 1, 5 * S, intent)
        .unwrap();
    let stop = Instant::now() + Duration::from_secs(8);
    loop {
        assert!(Instant::now() < stop);
        b.conn.channel().flush();
        b.nm.channel().read_write(Some(Duration::ZERO)).unwrap();
        if let Some(m) = b.nm.channel().pop_message() {
            if m.msg_type() == MessageType::MethodCall {
                assert_eq!(m.member().as_deref(), Some("Disconnect"));
                b.nm.release_name(NM).unwrap();
                break;
            }
        }
        if let Some(m) = b
            .conn
            .channel()
            .blocking_pop_message(Duration::from_millis(1))
            .unwrap()
        {
            assert!(b.client.dispatch(&b.conn, 2, &m).is_none());
        }
    }
    assert!(matches!(
        b.drive(),
        Notice::OwnerChanged {
            manager: Manager::Network,
            cancelled: Some(Completion::Applied {
                outcome: Outcome::Unknown,
                ..
            })
        }
    ));
    assert_eq!(b.client.uncertain(), Some(id));
    assert!(b.client.poll(9 * S).is_none());
}

#[test]
fn discovery_follows_agreeing_public_names_only() {
    for slot in Slot::ALL {
        let mut b = Bus::new(slot);
        let mut serial = 0;
        for (device, port, id) in [
            (None, None, None),
            (None, None, Some("")),
            (Some(""), None, None),
            (None, Some(""), None),
            (Some("unknown"), None, None),
            (Some(DEVICE_IDS[1 - slot as usize]), None, None),
            (None, Some(PORTS[1 - slot as usize]), None),
            (None, Some(IFACE), None),
            (None, None, Some("a22x-slot1")),
            (None, None, Some("a22x-slot2")),
            (None, None, Some("foreign")),
        ] {
            b.mock.profile_device = device;
            b.mock.profile_port = port;
            b.mock.sim_id = id;
            let own = ["a22x-slot1", "a22x-slot2"][slot as usize];
            let good = match (device, port) {
                (None, None) | (None, Some("")) => ["", own].contains(&id.unwrap_or("")),
                // Without a device name the SIM name has to be there.
                (Some(""), None) => id == Some(own),
                _ => false,
            };
            serial += 1;
            b.snapshot(op(slot, serial), Query::Choice)
                .with_choice(|choice| {
                    assert_eq!(choice.selected(), good.then_some(slot));
                    assert_eq!(choice.paths()[slot as usize], good.then_some(PATH));
                    assert_eq!(choice.enabled()[1 - slot as usize], None);
                    Ok(())
                })
                .unwrap();
            b.mock.state = 30;
            serial += 1;
            let target = policy::Target {
                interface: PORTS[slot as usize],
                path: Some(PATH),
            };
            let s = b.snapshot(op(slot, serial), Query::Reconnect(target));
            assert_eq!(s.target(modem(slot), false).is_ok(), good);
        }
        assert_eq!(b.mock.writes, 0);
    }
}

#[test]
fn same_path_reassigned_to_peer_never_uses_an_old_choice() {
    let mut b = Bus::new(Slot::Two);
    let mut settings = policy::Settings::new(policy::Setting::Text("2"));
    let first = op(Slot::Two, 1);
    let poll = settings.poll(first.binding, 1, 0, true).unwrap().unwrap();
    let snap = b.snapshot(poll, Query::Choice);
    assert!(snap
        .complete_settings(&mut settings, 1, policy::Setting::Text("2"))
        .unwrap()
        .is_none());
    let saved = settings.reconnect_target(Slot::Two).unwrap();
    assert_eq!(saved.path, Some(PATH));
    b.mock.profile = Slot::One;
    b.mock.version += 1;
    b.mock.state = 30;
    let active = b.snapshot(op(Slot::Two, 2), Query::Reconnect(saved));
    assert!(active.target(modem(Slot::Two), false).is_err());
    let chosen = b.snapshot(op(Slot::Two, 3), Query::Choice);
    chosen
        .with_choice(|choice| {
            assert_eq!(choice.paths(), [Some(PATH), None]);
            assert_eq!(choice.selected(), Some(Slot::One));
            Ok(())
        })
        .unwrap();
    assert_eq!(b.mock.writes, 0);
}

#[test]
fn final_recheck_detects_changed_radio_name_without_another_get_settings() {
    let mut b = Bus::new(Slot::Two);
    let operation = op(Slot::Two, 1);
    let owner = b.nm.unique_name().to_string();
    let mut proof = policy::Preparation::default();
    proof
        .begin(operation.binding, 1, 0, &owner, &owner, false)
        .unwrap();
    let first = b.snapshot(operation, Query::Preparing);
    first.preparing(&mut proof, 1, modem(Slot::Two)).unwrap();
    proof.repeat(operation, 2).unwrap();
    let second = b.snapshot(operation, Query::Preparing);
    let (_, pin) = second.preparing(&mut proof, 3, modem(Slot::Two)).unwrap();
    proof.start_recheck(operation, 4).unwrap();
    b.mock.radio_id = Some(DEVICE_IDS[0]);
    b.start(operation, Query::Recheck(&pin));
    assert!(matches!(
        b.drive(),
        Notice::Complete(Completion::Failed { .. })
    ));
    assert_eq!((b.mock.get_settings, b.mock.writes), (2, 0));
}

#[test]
fn foreign_mm_identity_cannot_authorize_an_exact_profile() {
    let mut b = Bus::new(Slot::Two);
    b.mock.state = 30;
    let base = modem(Slot::Two);
    for (i, witness) in [
        Modem {
            device_id: DEVICE_IDS[0],
            ..base
        },
        Modem {
            sim_id: "a22x-slot1",
            ..base
        },
        Modem {
            sim_id: "foreign",
            ..base
        },
    ]
    .into_iter()
    .enumerate()
    {
        let s = b.snapshot(op(Slot::Two, i as u64 + 1), reconnect());
        assert!(s.target(witness, false).is_err());
    }
    assert_eq!(b.mock.writes, 0);
}

#[test]
fn generation_change_cancels_a_shared_choice_or_peer_read_only_once() {
    for query in [Query::Choice, Query::Peer(Slot::Two)] {
        let mut b = Bus::new(Slot::One);
        let poll = op(Slot::One, 1);
        let other = op(Slot::Two, 1).binding;
        b.start(poll, query);
        assert!(matches!(b.client.interrupt(other),
            Some(Completion::Failed{op,error:Error::Stale}) if op==poll));
        b.start(op(Slot::One, 2), Query::Choice);
        assert!(b.client.interrupt(other).is_none());
        let Notice::Complete(Completion::Read(new)) = b.drive() else {
            panic!("fresh walk failed")
        };
        new.with_choice(|choice| {
            assert_eq!(choice.selected(), Some(Slot::One));
            Ok(())
        })
        .unwrap();
        assert_eq!(b.mock.writes, 0);
    }
}

// The equivalent Python callback runner lives in network-core/tests.
// Counts are NM-visible calls, excluding the adapter's independent MM
// owner checks. Assertions use only synthetic fields in this private bus.
#[test]
fn asynchronous_recovery_receipts() {
    use policy::{Mode, Recovery};
    for scenario in [
        "watch", "busy", "offline", "deadline", "up", "down", "refused", "lost",
    ] {
        let mut b = Bus::new(Slot::One);
        let mut r = Recovery::default();
        let mode = match scenario {
            "up" | "refused" | "lost" => Mode::Up,
            "down" => Mode::Down,
            _ => Mode::Watch,
        };
        let request = op(Slot::One, 2);
        let mut profile = None;
        if mode != Mode::Watch {
            let previous = op(Slot::One, 1);
            let fresh = evidence(Mode::Watch);
            r.prepare(previous.binding, 1, 0, Mode::Watch, fresh)
                .unwrap();
            let report = b.snapshot(
                previous,
                Query::Recovery {
                    per_sim: true,
                    previous_profile: None,
                },
            );
            profile = report.profile_path().map(str::to_owned);
            assert!(report.recovery(&mut r, 1, fresh).unwrap().is_none());
        }
        b.mock.get_settings = 0;
        if mode == Mode::Up {
            b.mock.state = 30;
        }
        b.mock.online = scenario != "offline";
        b.mock.response = match scenario {
            "refused" => Response::Reject,
            "lost" => Response::Timeout,
            _ => Response::Ok,
        };
        let fresh = evidence(mode);
        r.prepare(request.binding, 2, 0, mode, fresh).unwrap();
        b.start(
            request,
            Query::Recovery {
                per_sim: true,
                previous_profile: profile.as_deref(),
            },
        );
        let busy = b.client.reply_serial().is_some() && r.deadline_ns().is_some();
        if scenario == "busy" {
            let serial = b.client.reply_serial();
            assert_eq!(
                r.prepare(request.binding, 3, 1, mode, fresh),
                Err(Error::InProgress)
            );
            assert_eq!(b.client.reply_serial(), serial);
        }
        let done = if scenario == "deadline" {
            b.client.poll(2 * S).unwrap()
        } else {
            b.drive()
        };
        match done {
            Notice::Complete(Completion::Read(report)) => {
                if let Some(intent) = report.recovery(&mut r, 1, fresh).unwrap() {
                    let outcome = b.apply(intent);
                    assert_eq!(
                        outcome,
                        match scenario {
                            "refused" => Outcome::Rejected,
                            "lost" => Outcome::Unknown,
                            _ => Outcome::Confirmed,
                        }
                    );
                    r.observe(request.binding, 2, policy::Event { serial: 2, outcome })
                        .unwrap();
                }
            }
            Notice::Complete(Completion::Failed { op, error }) => {
                assert!(matches!(scenario, "offline" | "deadline"));
                r.failed(op, error).unwrap();
            }
            _ => panic!(),
        }
        let pending = b.client.reply_serial().is_some() || r.deadline_ns().is_some();
        assert!(busy && !pending);
        let writes = b.mock.writes;
        let settings = b.mock.get_settings;
        let saved = r
            .prepare(request.binding, 4, 3 * S, Mode::Up, evidence(Mode::Up))
            .ok();
        if let Some(op) = saved {
            r.failed(op, Error::Protocol).unwrap();
        }
        let fresh_watch = r
            .prepare(
                request.binding,
                5,
                3 * S,
                Mode::Watch,
                policy::Evidence {
                    revision: 12,
                    ..evidence(Mode::Watch)
                },
            )
            .is_ok();
        assert_eq!(fresh_watch, scenario != "lost");
        assert_eq!(r.uncertain(), (scenario == "lost").then_some(request));
        assert_eq!(r.uncertain(), b.client.uncertain());
        println!(
            "NMROW\tstart\t{scenario}\t{},{},{settings},{writes},{},{}",
            u8::from(busy),
            u8::from(pending),
            u8::from(saved.is_some()),
            u8::from(fresh_watch)
        );
    }
}

#[test]
fn asynchronous_read_has_one_terminal_callback() {
    for scenario in ["online", "offline", "timeout", "owner"] {
        let mut b = Bus::new(Slot::One);
        if scenario == "owner" {
            b.nm.release_name(NM).unwrap();
        }
        b.mock.online = scenario != "offline";
        b.start(op(Slot::One, 1), Query::Wwan);
        let done = if scenario == "timeout" {
            b.client.poll(5 * S).unwrap()
        } else {
            b.drive()
        };
        let value = match done {
            Notice::Complete(Completion::Read(s)) => {
                u8::from(s.wwan_enabled().unwrap()).to_string()
            }
            Notice::Complete(Completion::Failed { .. })
            | Notice::OwnerChanged {
                cancelled: Some(_), ..
            } => "-".into(),
            _ => panic!(),
        };
        assert!(b.client.poll(6 * S).is_none());
        assert_eq!(b.client.reply_serial(), None);
        println!("NMROW\twalk\t{scenario}\t{value},1");
    }
}

#[test]
fn refuse_a_replaced_or_edited_recovery_profile_before_issuing_an_intent() {
    for fault in ["radio", "path", "edit", "replace", "drift"] {
        let mut b = Bus::new(Slot::One);
        b.mock.edit = fault == "edit";
        b.mock.replace = fault == "replace";
        b.mock.drift = fault == "drift";
        if fault == "radio" {
            b.mock.radio_id = Some(DEVICE_IDS[1]);
        }
        b.start(
            op(Slot::One, 1),
            Query::Recovery {
                per_sim: true,
                previous_profile: (fault == "path").then_some(REPLACEMENT),
            },
        );
        assert!(matches!(
            b.drive(),
            Notice::Complete(Completion::Failed { .. })
        ));
        assert_eq!(
            b.mock.get_settings,
            usize::from(matches!(fault, "edit" | "replace" | "drift"))
        );
        assert_eq!(b.mock.writes, 0);
    }
}
