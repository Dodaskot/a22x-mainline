// SPDX-License-Identifier: GPL-2.0-or-later
//! Exercise startup through the MM bus API. No system or session address is used.
use crate::{
    bus::{
        modem, sim, Managed, ObjectPath, DBUS, DBUS_PATH, EXT, MESSAGING, MM, MODEM, OFONO, OM,
        ROOT, USSD, VOICE,
    },
    mm_wait, ownership,
    service::Manager,
    source::{Lines, Radio, Witness},
    Result,
};
use a22x_mm_sim_state::{CardKey, Generation, LineState, Slot, Status};
use dbus::{blocking::Connection, channel::Sender, Message, MessageType};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader},
    os::unix::fs::MetadataExt,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicU32, Ordering},
    time::Duration,
};

const RUN: u64 = 41_333_789_012;
const LIMIT: Duration = Duration::from_secs(3);
static BUS_NUMBER: AtomicU32 = AtomicU32::new(0);
type Bindings = HashMap<ObjectPath, (ObjectPath, u32, u64, u32)>;
type Children = HashMap<ObjectPath, (u32, u64, bool)>;

pub(crate) struct Bus(Child);
impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(crate) struct Fixture {
    pub(crate) owner: Connection,
    pub(crate) observer: Connection,
    uid: u32,
    _bus: Bus,
}

impl Fixture {
    pub(crate) fn new() -> Result<Self> {
        let cfg = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../nm-client/tests/private-bus.conf"
        );
        let socket = format!(
            "unix:abstract=/a22x-mm-start-{}-{}",
            std::process::id(),
            BUS_NUMBER.fetch_add(1, Ordering::Relaxed)
        );
        let mut bus = Bus(Command::new("/usr/bin/dbus-daemon")
            .env_clear()
            .args([
                &format!("--config-file={cfg}"),
                &format!("--address={socket}"),
                "--nofork",
                "--print-address=1",
                "--nopidfile",
            ])
            .stdout(Stdio::piped())
            .spawn()?);
        let address = BufReader::new(bus.0.stdout.take().unwrap())
            .lines()
            .next()
            .ok_or("no private address")??;
        assert_eq!(address.split(',').next(), Some(socket.as_str()));
        Ok(Self {
            owner: mm_wait::connect(&address)?,
            observer: mm_wait::connect(&address)?,
            uid: std::fs::metadata("/proc/self")?.uid(),
            _bus: bus,
        })
    }

    fn has_owner(&self) -> Result<bool> {
        let (found,): (bool,) = self
            .observer
            .with_proxy(DBUS, DBUS_PATH, LIMIT)
            .method_call(DBUS, "NameHasOwner", (MM,))?;
        Ok(found)
    }

    // Use a marker on the same connection. No sleeps, public bus or
    // assumptions about how many signals dbus-daemon already queued.
    fn sample_signals(&self) -> Result<Vec<Message>> {
        self.owner
            .send(Message::new_signal(ROOT, EXT, "EndOfSample")?)
            .map_err(|_| "private owner disconnected")?;
        self.owner.channel().flush();
        let until = mm_wait::Deadline::after(|| LIMIT)?;
        let mut batch = Vec::new();
        while !until.due()? {
            let (message, _) = mm_wait::wait(self.observer.channel(), until, &[])?;
            let m = message.ok_or("private signal deadline")?;
            if m.sender().as_deref() != Some(&*self.owner.unique_name()) {
                continue;
            }
            assert_eq!(m.msg_type(), MessageType::Signal);
            if m.member().as_deref() == Some("EndOfSample") {
                return Ok(batch);
            }
            batch.push(m);
        }
        Err("private marker deadline".into())
    }

    // Both endpoints share the calling test thread. Dispatch only this observer's
    // own read, with a single absolute deadline across queued D-Bus signals.
    fn read(
        &self,
        manager: &mut Manager<'_>,
        path: &str,
        iface: &str,
        member: &str,
    ) -> Result<Message> {
        let until = mm_wait::Deadline::after(|| LIMIT)?;
        let serial = self
            .observer
            .send(Message::new_method_call(MM, path, iface, member)?)
            .map_err(|_| "private observer disconnected")?;
        self.observer.channel().flush();
        let next = |conn: &Connection| -> Result<Message> {
            while !until.due()? {
                let (message, ready) = mm_wait::wait(conn.channel(), until, &[])?;
                assert!(!ready);
                let message = message.ok_or("private bus timeout")?;
                if message.msg_type() != MessageType::Signal {
                    return Ok(message);
                }
            }
            Err("private bus deadline".into())
        };
        let request = next(&self.owner)?;
        assert_eq!(request.msg_type(), MessageType::MethodCall);
        assert_eq!(
            request.sender().as_deref(),
            Some(&*self.observer.unique_name())
        );
        assert_eq!(request.get_serial(), Some(serial));
        assert!(!Manager::mutating(&request));
        manager.accept(request)?;
        self.owner.channel().flush();
        let reply = next(&self.observer)?;
        assert_eq!(reply.sender().as_deref(), Some(&*self.owner.unique_name()));
        assert_eq!(reply.get_reply_serial(), Some(serial));
        assert_eq!(reply.msg_type(), MessageType::MethodReturn);
        Ok(reply)
    }

    fn observe(
        &self,
        manager: &mut Manager<'_>,
        visible: &[Slot],
        active: bool,
    ) -> Result<Managed> {
        let objects: Managed = self.read(manager, ROOT, OM, "GetManagedObjects")?.read1()?;
        // libmm-glib clients (GNOME Calls) crash on any other interface.
        for (path, fields) in &objects {
            for name in fields.keys() {
                assert!(crate::bus::mm_interface(name), "{name} on {path}");
            }
        }
        let (version, bindings, children): (u32, Bindings, Children) =
            self.read(manager, ROOT, EXT, "GetSnapshot")?.read3()?;
        assert_eq!(version, 1);
        assert!(children.is_empty());
        assert_eq!(objects.len(), visible.len());
        assert_eq!(bindings.len(), visible.len());
        let generation = manager.generations();
        for slot in Slot::ALL {
            let i = slot as usize;
            if !visible.contains(&slot) {
                assert_eq!(generation[i], 0);
                continue;
            }
            let path = modem(slot);
            let (card, number, token, flags) = &bindings[&path];
            assert_eq!(card, &sim(slot));
            assert_eq!(*number, u32::from(slot.number()));
            assert_ne!(*token, 0);
            assert_eq!(*token, generation[i]);
            assert_eq!(*flags, if active { 0x47 } else { 0 });
            let fields = &objects[&path];
            assert_eq!(fields[MODEM]["Sim"].0.as_str(), Some(&**card));
            assert_eq!(fields[MODEM]["MaxBearers"].0.as_u64(), Some(0));
            for name in [VOICE, MESSAGING, USSD] {
                assert_eq!(fields.contains_key(name), active);
            }
        }
        Ok(objects)
    }
}

pub(crate) fn ready() -> Lines {
    Slot::ALL.map(|slot| {
        Some(Radio {
            owner: match slot {
                Slot::One => Witness::Primary(2),
                Slot::Two => Witness::Secondary(Generation {
                    serial: 1,
                    card: CardKey {
                        run_ns: RUN,
                        epoch: 5,
                        card_event: 9,
                    },
                }),
            },
            status: LineState::Home,
            card: Status::Ready,
            unlock: 1,
            registration: 1,
            access: 1 << 14,
            packet: 2,
            packet_code: Some(2),
            packet_act: None,
            circuit: true,
            quality: (0, false),
            modem_state: None,
        })
    })
}

#[test]
fn preclaim_resampling_changes_the_baseline_without_leaking_a_signal() -> Result<()> {
    let bus = Fixture::new()?;
    bus.observer.add_match_no_cb(&format!(
        "type='signal',sender='{}'",
        bus.owner.unique_name()
    ))?;
    let mut manager = Manager::new(
        &bus.owner,
        bus.uid,
        None,
        None,
        #[cfg(not(feature = "guest"))]
        RUN,
    )?;
    let mut lines = ready();
    manager.update(lines, false)?;
    for radio in lines.iter_mut().flatten() {
        radio.quality = (35, true);
        radio.access = 1 << 5;
    }
    manager.update(lines, false)?;
    assert!(bus.sample_signals()?.is_empty());
    ownership::claim(&bus.owner, &[MM], None)?;
    let objects = bus.observe(&mut manager, &Slot::ALL, false)?;
    for slot in Slot::ALL {
        let modem = &objects[&modem(slot)][MODEM];
        assert_eq!(modem["AccessTechnologies"].0.as_u64(), Some(1 << 5));
    }
    manager.update(lines, true)?;
    assert!(bus.sample_signals()?.is_empty());
    for radio in lines.iter_mut().flatten() {
        radio.quality = (75, true);
        radio.access = 1 << 14;
    }
    manager.update(lines, true)?;
    let (status, batch): (Vec<_>, Vec<_>) = bus
        .sample_signals()?
        .into_iter()
        .partition(|m| m.member().as_deref() == Some("LineStatusChanged"));
    // Both lines moved from 3G to 4G: one word for the readers of both.
    let told = usize::from(cfg!(all(feature = "service", not(feature = "guest"))));
    assert_eq!((status.len(), batch.len()), (told, 2));
    for (m, slot) in batch.iter().zip(Slot::ALL) {
        assert_eq!(m.path().unwrap(), modem(slot));
        assert_eq!(m.member().as_deref(), Some("PropertiesChanged"));
        let (iface, fields, removed): (String, dbus::arg::PropMap, Vec<String>) = m.read3()?;
        assert_eq!(iface, MODEM);
        assert!(removed.is_empty());
        assert_eq!(fields.len(), 2);
        assert_eq!(fields["AccessTechnologies"].0.as_u64(), Some(1 << 14));
        assert!(fields.contains_key("SignalQuality"));
    }
    Ok(())
}

#[test]
fn first_snapshot_is_single_owner_and_survives_independent_withdrawal() -> Result<()> {
    let bus = Fixture::new()?;
    ownership::check(&bus.owner, &[MM, OFONO], None)?;
    let mut manager = Manager::new(
        &bus.owner,
        bus.uid,
        None,
        None,
        #[cfg(not(feature = "guest"))]
        RUN,
    )?;
    assert_eq!(manager.generations(), [0; 2]);
    manager.check_first_turn(false);
    let lines = ready();
    manager.update(lines, false)?;
    let first = manager.generations();
    manager.update(lines, false)?;
    assert_eq!(manager.generations(), first);
    assert!(!bus.has_owner()?);
    ownership::claim(&bus.owner, &[MM], None)?;
    assert!(bus.has_owner()?);
    assert!(ownership::claim(&bus.owner, &[MM], None).is_err());
    assert!(ownership::claim(&bus.observer, &[MM], None).is_err());
    bus.observe(&mut manager, &Slot::ALL, false)?;
    manager.update([None, lines[1]], true)?;
    bus.observe(&mut manager, &[Slot::Two], false)?;
    assert_eq!(manager.generations(), [0, first[1]]);
    manager.update([None; 2], true)?;
    bus.observe(&mut manager, &[], false)?;
    drop(manager);
    bus.owner.release_name(MM)?;
    assert!(!bus.has_owner()?);
    ownership::claim(&bus.observer, &[MM], None)?;
    Ok(())
}

#[cfg(not(feature = "service"))]
#[test]
fn first_datagram_turn_has_empty_calls_messages_sessions_and_bearers() -> Result<()> {
    use crate::{nodes::Nodes, source::Source, transport::Configuration};
    use std::{
        fs::{self, DirBuilder, OpenOptions, Permissions},
        io::{ErrorKind, Write},
        os::unix::{
            fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
            net::UnixDatagram,
        },
    };
    let bus = Fixture::new()?;
    let root = std::env::temp_dir().join(format!("mm-startup-{}", std::process::id()));
    let nodes = root.join("n084");
    for path in [&root, &nodes] {
        DirBuilder::new().mode(0o700).create(path)?;
    }
    let peer = UnixDatagram::bind(root.join("peer.sock"))?;
    fs::set_permissions(root.join("peer.sock"), Permissions::from_mode(0o600))?;
    peer.set_nonblocking(true)?;
    for (name, sample) in [
        ("state", "stop=0 finished=0 error=0 blocked=0 t_first=41333\nd17q_v=1 d17d_v=1 d17e_run=41333789012 d17d_run=41333789012\nregistered=12 domain=3 state=2 act=33 scg=0 rsrp=-92 nr_rsrp=0\n"),
        ("sim-card-status", "SIM1 READY events=2 latest=INIT_COMPLETE query=READY\nSIM2 NO_REPORT events=0 latest=NO_REPORT query=NOT_SENT\n"),
        ("sim2_v2", "version=2 run_ns=41333789012 channel=195 boundary=9 card_event=9 cs_event=10 ps_event=11 epoch=5 events=11 status=READY cs=6 ps=6 cs_act=33 ps_act=33\n"),
    ] {
        OpenOptions::new().create_new(true).write(true).mode(0o600)
            .open(nodes.join(name))?.write_all(sample.as_bytes())?;
    }
    let mut source =
        Source::new(Nodes::fixture(&root, bus.uid).unwrap(), 41_333, Some(RUN)).unwrap();
    let lines = source.sample().unwrap();
    assert!(lines.iter().all(Option::is_some));
    let mut manager = Manager::new(
        &bus.owner,
        bus.uid,
        Some(Configuration::Datagram(&root)),
        None,
        RUN,
    )?;
    manager.check_first_turn(true);
    manager.update(lines, false)?;
    let first = manager.generations();
    ownership::claim(&bus.owner, &[MM], None)?;
    manager.poll(&mut source)?;
    manager.update(source.sample().unwrap(), true)?;
    assert_eq!(manager.generations(), first);
    let objects = bus.observe(&mut manager, &Slot::ALL, true)?;
    for slot in Slot::ALL {
        let path = modem(slot);
        let fields = &objects[&path];
        assert_eq!(fields[USSD]["State"].0.as_u64(), Some(1));
        assert_eq!(fields[USSD]["NetworkRequest"].0.as_str(), Some(""));
        assert_eq!(fields[USSD]["NetworkNotification"].0.as_str(), Some(""));
        assert_eq!(fields[VOICE]["A22xCallManagement"].0.as_u64(), Some(0));
        for (iface, method) in [
            (VOICE, "ListCalls"),
            (MESSAGING, "List"),
            (MODEM, "ListBearers"),
        ] {
            let objects: Vec<ObjectPath> = bus.read(&mut manager, &path, iface, method)?.read1()?;
            assert!(objects.is_empty());
        }
    }
    assert_eq!(
        peer.recv(&mut [0]).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
    for child in fs::read_dir(root)? {
        assert!(!child?
            .file_name()
            .as_encoded_bytes()
            .starts_with(b"pending."));
    }
    Ok(())
}

// This path is independent of the private bus fixtures above. MM has a
// public READY pair, but its first independent producer read returned EAGAIN.
#[cfg(all(feature = "service", not(feature = "guest")))]
pub(crate) mod first_secondary {
    use a22x_profile_primary::secondary::DomainChange;
    use a22x_profile_service::{Clocks, Evidence, Observation, Snapshot};

    pub(crate) const FIRST: u64 = 685_000_000_000;
    pub(crate) const DUE: u64 = FIRST + 24_000_000;

    pub(crate) fn at(t: u64) -> Clocks {
        Clocks {
            boottime_ns: t,
            monotonic_ns: t,
        }
    }

    pub(crate) fn waiting() -> Snapshot {
        let current = Observation::parse(b"version=2 run_ns=8000000 channel=195 boundary=3 card_event=5 cs_event=0 ps_event=0 epoch=3 events=5 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1\n").unwrap();
        Snapshot {
            current,
            evidence: Evidence {
                current_line: true,
                same_bus_owned: true,
                no_flight: true,
                awake: true,
                idle: true,
                objects: true,
                query_idle: true,
                mms_idle: true,
                port_ready: true,
                observed_generation: Some(8),
                line_generation: Some(8),
                registration_count: Some(0),
                lost: Some(0),
                crosscheck: None,
                ..Default::default()
            },
        }
    }

    #[test]
    fn first_reread_requires_a_real_generation_and_the_same_unregistered_report() {
        let deferred = waiting();
        let first = || DomainChange::first(at(FIRST), deferred).unwrap();
        let mut good = deferred;
        good.evidence.crosscheck = Some(good.current);
        assert!(DomainChange::first(at(FIRST), good).is_none());
        assert_eq!(first().deadline_ns(), DUE);
        assert!(first().confirm(at(DUE - 1), good).is_none());
        let accepted = first().confirm(at(DUE), good).unwrap();
        assert!(!accepted.evidence.idle && !accepted.evidence.query_idle);
        assert!(first().confirm(at(DUE), deferred).is_none());
        for corrupt in [
            |e: &mut Evidence| e.observed_generation = None,
            |e: &mut Evidence| e.line_generation = None,
            |e: &mut Evidence| {
                e.observed_generation = Some(7);
                e.line_generation = Some(7);
            },
            |e: &mut Evidence| e.current_line = false,
            |e: &mut Evidence| e.same_bus_owned = false,
            |e: &mut Evidence| e.lost = Some(1),
            |e: &mut Evidence| e.registration_count = Some(1),
            |e: &mut Evidence| e.port_ready = false,
        ] {
            let mut initial = deferred;
            corrupt(&mut initial.evidence);
            assert!(DomainChange::first(at(FIRST), initial).is_none());
            let mut next = good;
            corrupt(&mut next.evidence);
            assert!(first().confirm(at(DUE), next).is_none());
        }
        let mut changed = good;
        changed.current = Observation::parse(b"version=2 run_ns=8000000 channel=195 boundary=3 card_event=6 cs_event=0 ps_event=0 epoch=3 events=6 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1\n").unwrap();
        changed.evidence.crosscheck = Some(changed.current);
        assert!(first().confirm(at(DUE), changed).is_none());
    }
}

/// The service of an idle phone, both SIM books read and nothing held, as
/// serve() steps it for ten quiet minutes: one read of the state node a
/// second, a complete turn every ten seconds, and no bus call of its own.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn an_idle_service_with_both_books_read_rests_between_turns() -> Result<()> {
    use crate::calm::simulate;
    let bus = Fixture::new()?;
    let mut manager = Manager::new(&bus.owner, bus.uid, None, None, RUN)?;
    let lines = ready();
    manager.update(lines, false)?;
    ownership::claim(&bus.owner, &[MM], None)?;
    manager.update(lines, true)?;
    manager.books_read_for_test();
    assert_eq!(manager.rest_reason(), "none");
    assert!(manager.rest().is_some_and(|d| d >= Duration::from_secs(10)));
    let period = manager.wait().as_nanos() as u64;
    let mut reasons = std::collections::HashMap::new();
    let (wakes, turns) = simulate(
        600,
        period,
        |_| {
            *reasons.entry(manager.rest_reason()).or_insert(0u32) += 1;
            manager.rest()
        },
        |_| 0,
    );
    // The first sample counts as an event, then one turn every ten seconds.
    assert!(
        turns <= 3 + 60,
        "{turns} turns in ten idle minutes: {reasons:?}"
    );
    // The owner's budget: two wakes a second on average, here about one.
    assert!(
        wakes <= 600 + 60 + 2,
        "{wakes} wakes in ten idle minutes: {reasons:?}"
    );
    assert_eq!(reasons.keys().collect::<Vec<_>>(), [&"none"]);
    Ok(())
}
