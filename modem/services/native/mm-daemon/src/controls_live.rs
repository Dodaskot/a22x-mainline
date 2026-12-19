// SPDX-License-Identifier: GPL-2.0-or-later
//! The bus, the marker files and the kernel nodes around `controls`.
use super::{failure, invalid, modem, sim, Manager, Message, MethodErr, Radio, Result, Slot, SIM};
use crate::{
    controls::{
        lte, tray, unlocked, AccessPoint, ApnStep, Facility, Flight, FlightMode, Lte, Progress,
        Ready, Reselect, Secret, SettingsPort, Switches, Tray, Unlock, Wanted, PIN,
        PRIMARY_UNLOCK_NS, PUK, READY, SECONDARY_UNLOCK_NS,
    },
    profiles::Wake,
    source::{Source, Witness},
    transport::Control,
};
use a22x_n084_io::{clock, Networks, Power};
use a22x_sim_settings::{CardKey, Error};
use dbus::channel::Sender;
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

const NODES: &str = "sys/kernel/debug/a22x_sms";
const VERIFY: &str = "sim2_verify_v1";
const REQUEST: &str = "sim2_settings_v1";
const RESULT: &str = "sim2_result_v1";
const APN: &str = "apn";
const MANUAL: &str = "etc/a22x/apn";
/// D18 looked every two seconds.
const APN_NS: u64 = 2_000_000_000;
const RADIO_OFF: &str = "run/a22x-radio-off";
const DATA_OFF: &str = "run/a22x-data-off";
const NETWORKS: &str = "var/lib/a22x-modem/network-mode";

struct Waiting {
    message: Message,
    slot: Slot,
    since: u64,
    limit: u64,
}

struct Setting {
    message: Message,
    flow: Facility,
}

#[derive(Default)]
pub(super) struct Controls {
    flight: FlightMode,
    asleep: crate::controls::Asleep,
    tray: Tray,
    ready: Ready,
    early: crate::early_access::Early,
    wake: Wake,
    unlock: Option<Waiting>,
    setting: Option<Setting>,
    /// Cards which already got one code. The kernel refuses a second one.
    unlock_spent: Option<CardKey>,
    setting_spent: Option<CardKey>,
    /// The PIN request of SIM2 as read back after a change.
    pub(super) facility: Option<(CardKey, bool)>,
    networks_done: bool,
    access: AccessPoint,
    access_at: u64,
    access_note: &'static str,
}

/// One write to a root-only node. `Ok(false)` is the kernel's own refusal
/// before it has published anything.
fn write_node(root: &Path, uid: u32, name: &str, bytes: &[u8]) -> std::result::Result<bool, Error> {
    let mode = if name == APN { 0o600 } else { 0o200 };
    let file = open_node(root, uid, name, mode, true)?;
    match (&file).write(bytes) {
        Ok(n) if n == bytes.len() => Ok(true),
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(
                    libc::EBUSY
                        | libc::EAGAIN
                        | libc::ESTALE
                        | libc::ETIMEDOUT
                        | libc::EINVAL
                        | libc::EALREADY
                )
            ) =>
        {
            Ok(false)
        }
        _ => Err(Error::Aborted),
    }
}

fn open_node(
    root: &Path,
    uid: u32,
    name: &str,
    mode: u32,
    write: bool,
) -> std::result::Result<File, Error> {
    let file = OpenOptions::new()
        .write(write)
        .read(!write)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(root.join(NODES).join(name))
        .map_err(|_| Error::Unsupported)?;
    let meta = file.metadata().map_err(|_| Error::Protocol)?;
    if !meta.is_file() || meta.uid() != uid || meta.nlink() != 1 || meta.mode() & 0o7777 != mode {
        return Err(Error::Rejected);
    }
    Ok(file)
}

struct Nodes<'a> {
    root: &'a Path,
    uid: u32,
    now: u64,
    alive: bool,
}

impl SettingsPort for Nodes<'_> {
    fn now_ns(&self) -> u64 {
        self.now
    }
    fn alive(&mut self) -> bool {
        self.alive
    }
    fn write(&mut self, frame: &[u8]) -> std::result::Result<bool, Error> {
        write_node(self.root, self.uid, REQUEST, frame)
    }
    fn read(&mut self) -> std::result::Result<Vec<u8>, Error> {
        // The kernel defers a reading while it updates the record.
        for _ in 0..4 {
            let mut raw = vec![0; 513];
            match open_node(self.root, self.uid, RESULT, 0o400, false)?.read(&mut raw) {
                Ok(size) => {
                    raw.truncate(size);
                    return Ok(raw);
                }
                Err(e) if e.raw_os_error() == Some(libc::EAGAIN) => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
        Err(Error::Aborted)
    }
}

/// A small file which only root can have written.
fn private_text(path: &Path, uid: u32) -> Option<String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o022 != 0 || meta.len() > 512 {
        return None;
    }
    let mut text = String::new();
    file.take(513).read_to_string(&mut text).ok()?;
    Some(text)
}

/// D18 created and removed these markers without any content.
fn mark(path: &Path, present: bool) -> std::io::Result<()> {
    let result = if present {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
            .map(|_| ())
    } else {
        std::fs::remove_file(path)
    };
    use std::io::ErrorKind::{AlreadyExists, NotFound};
    match result {
        Err(e) if present && e.kind() == AlreadyExists => Ok(()),
        Err(e) if !present && e.kind() == NotFound => Ok(()),
        other => other,
    }
}

/// The user's choice survives a power cut: the old file or the whole new one.
fn save_networks(path: &Path, mask: u32) -> std::io::Result<()> {
    let next = PathBuf::from(format!("{}.new", path.display()));
    let _ = std::fs::remove_file(&next);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&next)?;
    file.write_all(format!("{mask}\n").as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&next, path)
}

/// The method arguments as checked codes. Nothing else may hold them.
fn codes(m: &Message, method: &str) -> Option<(Secret, Option<Secret>)> {
    match method {
        "SendPin" => Some((Secret::digits(m.read1::<&str>().ok()?, 4..=8)?, None)),
        "SendPuk" => {
            let (puk, pin) = m.read2::<&str, &str>().ok()?;
            Some((
                Secret::digits(puk, 8..=8)?,
                Some(Secret::digits(pin, 4..=8)?),
            ))
        }
        "EnablePin" => {
            let (pin, _) = m.read2::<&str, bool>().ok()?;
            Some((Secret::digits(pin, 4..=8)?, None))
        }
        _ => None,
    }
}

fn second_card(radio: Radio) -> Option<CardKey> {
    match radio.owner {
        Witness::Secondary(g) => Some(CardKey {
            run_ns: g.card.run_ns,
            epoch: g.card.epoch,
            card_event: g.card.card_event,
        }),
        Witness::Primary(_) => None,
    }
}

impl Manager<'_> {
    fn root(&self) -> Option<PathBuf> {
        Some(self.policy?.profile.root.clone())
    }

    /// PIN and PUK of either card. `Ok(None)` keeps the caller waiting for
    /// the lock which the card reports afterwards.
    pub(super) fn sim_request(
        &mut self,
        m: &Message,
    ) -> std::result::Result<Option<Message>, MethodErr> {
        let path = m.path().ok_or_else(invalid)?;
        let method = m.member().ok_or_else(invalid)?;
        let (fields, _) = self.discover(&path)?;
        if !fields.contains_key(SIM) {
            return Err(MethodErr::no_interface(SIM));
        }
        crate::bus::validate_with(m, SIM, &method, self.methods())?;
        let slot = Slot::ALL
            .into_iter()
            .find(|&s| *path == *sim(s))
            .ok_or_else(|| failure("WrongState"))?;
        let supported = match slot {
            Slot::One => matches!(&*method, "SendPin" | "SendPuk"),
            Slot::Two => matches!(&*method, "SendPin" | "EnablePin"),
        };
        if !supported || self.policy.is_none() {
            return Err(failure("Unsupported"));
        }
        if !self.allowed(m, false)
            || !self
                .policy
                .is_some_and(|p| p.permit_write(self.connection, None))
        {
            return Err(failure("Unauthorized"));
        }
        if !self.owns_mm() {
            return Err(failure("WrongState"));
        }
        if self.controls.unlock.is_some() || self.controls.setting.is_some() {
            return Err(failure("InProgress"));
        }
        let (_, radio) = self
            .sim_evidence(slot)
            .ok_or_else(|| failure("WrongState"))?;
        let radio_on = self
            .data
            .as_ref()
            .and_then(crate::data::Controller::radio_on);
        let key = second_card(radio);
        let ready = match (slot, &*method) {
            (Slot::One, "SendPin") => radio.unlock == PIN,
            (Slot::One, _) => radio.unlock == PUK,
            (Slot::Two, "SendPin") => {
                radio.unlock == PIN
                    && radio_on == Some(true)
                    && key.is_some()
                    && key != self.controls.unlock_spent
            }
            _ => radio_on == Some(true) && key.is_some() && key != self.controls.setting_spent,
        };
        if !ready {
            return Err(failure("WrongState"));
        }
        let (first, second) = codes(m, &method).ok_or_else(|| failure("InvalidArgs"))?;
        let now = clock().map_err(|_| failure("Failed"))?.boot_ns;
        if &*method == "EnablePin" {
            let (_, target) = m.read2::<&str, bool>().map_err(|_| invalid())?;
            if self.second_setting(radio) != Some(!target) {
                return Err(failure("WrongState"));
            }
            if !self.pending.is_empty() || !self.work.profile_idle(&self.backend) {
                return Err(failure("InProgress"));
            }
            let key = key.ok_or_else(|| failure("WrongState"))?;
            self.controls.setting = Some(Setting {
                message: m.duplicate().map_err(|_| failure("Failed"))?,
                flow: Facility::new(key, target, first, now),
            });
            return Ok(None);
        }
        let limit = match slot {
            Slot::One => {
                let body = Secret::primary(&first, second.as_ref());
                if !self
                    .work
                    .io()
                    .and_then(|io| io.control(Control::Pin(body.bytes())))
                    .map_err(|_| failure("Failed"))?
                {
                    return Err(failure("InProgress"));
                }
                PRIMARY_UNLOCK_NS
            }
            Slot::Two => {
                let key = key.ok_or_else(|| failure("WrongState"))?;
                let root = self.root().ok_or_else(|| failure("Unsupported"))?;
                let body = Secret::secondary(key, &first);
                let sent = write_node(&root, self.uid, VERIFY, body.bytes());
                if sent != Ok(false) {
                    self.controls.unlock_spent = Some(key);
                }
                if !sent.map_err(|_| failure("Failed"))? {
                    return Err(failure("WrongState"));
                }
                SECONDARY_UNLOCK_NS
            }
        };
        crate::note("SIM code sent");
        self.controls.unlock = Some(Waiting {
            message: m.duplicate().map_err(|_| failure("Failed"))?,
            slot,
            since: now,
            limit,
        });
        Ok(None)
    }

    /// The last confirmed PIN request of SIM2, from our own change or from
    /// the regular reading of the same card.
    pub(super) fn second_setting(&self, radio: Radio) -> Option<bool> {
        let own = self
            .controls
            .facility
            .filter(|(key, _)| Some(*key) == second_card(radio))
            .map(|(_, enabled)| enabled);
        own.or_else(|| self.facility.measured(radio))
    }

    pub(super) fn second_mask(&self, radio: Radio, observed: Option<u32>) -> Option<u32> {
        self.controls
            .facility
            .filter(|(key, _)| Some(*key) == second_card(radio))
            .map(|(_, enabled)| u32::from(enabled))
            .or(observed)
    }

    /// Choose the networks of the SIM which carries the data, and keep the
    /// choice for later starts.
    pub(super) fn set_networks(&mut self, m: &Message) -> std::result::Result<(), MethodErr> {
        if m.path().is_none_or(|p| *p != *modem(Slot::One)) {
            return Err(failure("Unsupported"));
        }
        let (allowed, preferred) = m.read1::<(u32, u32)>().map_err(|_| invalid())?;
        let networks = Networks::from_mask(allowed)
            .filter(|_| preferred == 0)
            .ok_or_else(|| failure("Unsupported"))?;
        if !self
            .policy
            .is_some_and(|p| p.operational() && p.permit_write(self.connection, None))
        {
            return Err(failure("Unauthorized"));
        }
        if !self.pending.is_empty() || !self.work.profile_idle(&self.backend) {
            return Err(failure("InProgress"));
        }
        let root = self.root().ok_or_else(|| failure("Unsupported"))?;
        if root.join(RADIO_OFF).symlink_metadata().is_ok() {
            return Err(failure("WrongState"));
        }
        if !self
            .send_networks(networks)
            .map_err(|_| failure("Failed"))?
        {
            return Err(failure("InProgress"));
        }
        save_networks(&root.join(NETWORKS), allowed).map_err(|_| failure("Failed"))?;
        self.controls.networks_done = true;
        Ok(())
    }

    fn send_networks(&mut self, networks: Networks) -> std::result::Result<bool, Error> {
        let slot = self
            .data
            .as_ref()
            .and_then(crate::data::Controller::data_sim)
            .unwrap_or(Slot::One);
        let sent = self.work.io()?.control(Control::Networks(slot, networks))?;
        if sent {
            if let Some(modes) = &mut self.modes {
                modes.choose(slot, networks.mask());
            }
        }
        Ok(sent)
    }

    fn answer(&self, m: &Message, result: std::result::Result<(), MethodErr>) -> Result<()> {
        let reply = match result {
            Ok(()) => m.method_return(),
            Err(e) => e.to_message(m),
        };
        self.connection
            .send(reply)
            .map_err(|_| "bus disconnected")?;
        Ok(())
    }

    /// Once per service turn, after the card and radio observations.
    pub(super) fn controls_turn(&mut self, source: &Source) -> Result<()> {
        if !self
            .policy
            .is_some_and(crate::admission::Admission::operational)
        {
            // The one thing which cannot wait for the adapter: with its radio
            // off the modem does not announce the cards, the adapter waits
            // for the cards before it binds, and this service would wait for
            // the adapter. While the adapter is not bound nobody else writes.
            if self.policy.is_some_and(|p| p.waiting_for_pair()) {
                let now = clock().map_err(|_| "control clock")?;
                self.asleep_turn(source, now.monotonic_ns);
            }
            return Ok(());
        }
        let now = clock().map_err(|_| "control clock")?;
        self.unlock_turn(now.boot_ns)?;
        self.setting_turn(source, now.boot_ns)?;
        self.early_turn(source, now.boot_ns);
        self.flight_turn(now.monotonic_ns);
        self.asleep_turn(source, now.monotonic_ns);
        self.tray_turn(source, now.monotonic_ns);
        self.ready_turn(now.monotonic_ns);
        self.networks_turn();
        self.access_turn(source, now.boot_ns, now.monotonic_ns / 1_000_000);
        Ok(())
    }

    fn unlock_turn(&mut self, now: u64) -> Result<()> {
        let Some(wait) = &self.controls.unlock else {
            return Ok(());
        };
        let lock = self.sim_evidence(wait.slot).map(|(_, radio)| radio.unlock);
        let verdict = unlocked(lock, wait.since, now, wait.limit);
        if verdict == Unlock::Wait {
            return Ok(());
        }
        let Some(wait) = self.controls.unlock.take() else {
            return Ok(());
        };
        crate::note(if verdict == Unlock::Done {
            "SIM unlocked"
        } else {
            "SIM still locked"
        });
        let result = match (verdict, wait.slot) {
            (Unlock::Done, _) => Ok(()),
            (_, Slot::One) => Err((
                format!("{}.Error.MobileEquipment.IncorrectPassword", crate::bus::MM),
                "Incorrect PIN or PUK",
            )
                .into()),
            _ => Err(failure("Failed")),
        };
        self.answer(&wait.message, result)
    }

    fn setting_turn(&mut self, source: &Source, now: u64) -> Result<()> {
        let Some(mut item) = self.controls.setting.take() else {
            return Ok(());
        };
        let key = item.flow.key();
        let root = self.root().ok_or("control root")?;
        let alive = self
            .sim_evidence(Slot::Two)
            .is_some_and(|(_, r)| r.unlock == READY && second_card(r) == Some(key))
            && source.profile_sample.is_some_and(|s| s.key() == key)
            && self.work.profile_idle(&self.backend);
        let progress = item.flow.step(&mut Nodes {
            root: &root,
            uid: self.uid,
            now,
            alive,
        });
        if item.flow.spent() {
            self.controls.setting_spent = Some(key);
        }
        match progress {
            Progress::Wait => {
                self.controls.setting = Some(item);
                Ok(())
            }
            Progress::Done => {
                let (_, target) = item
                    .message
                    .read2::<&str, bool>()
                    .map_err(|_| "setting arguments")?;
                self.controls.facility = Some((key, target));
                self.answer(&item.message, Ok(()))
            }
            Progress::Failed => self.answer(&item.message, Err(failure("Failed"))),
        }
    }

    fn flight_turn(&mut self, now_ns: u64) {
        let Some(root) = self.root() else { return };
        let Some((blocked, _)) = self.controls.wake.sample(&root, now_ns) else {
            return;
        };
        let exists = |name: &str| root.join(name).symlink_metadata().is_ok();
        let step = self.controls.flight.step(Switches {
            now_ns,
            blocked,
            data_off: exists(DATA_OFF),
            radio_off: exists(RADIO_OFF),
            ims_busy: !self.live.idle(),
            second_ready: self.radios[1].is_some(),
        });
        let (slot, off) = match step {
            Flight::Keep | Flight::AwaitIms => return,
            Flight::Primary { off } => (Slot::One, off),
            Flight::Secondary { off } => (Slot::Two, off),
        };
        let power = if off { Power::Off } else { Power::On };
        let sent = self
            .work
            .io()
            .and_then(|io| io.control(Control::Radio(slot, power)));
        // Not sent: the next turn decides again from fresh switches. The
        // second SIM follows only once.
        if sent != Ok(true) {
            return;
        }
        if slot == Slot::One {
            if mark(&root.join(RADIO_OFF), off).is_err() {
                crate::note("radio marker not written");
            }
            self.controls.flight.switched(off, now_ns);
        }
        crate::note(match (slot, off) {
            (Slot::One, true) => "radio off (airplane mode)",
            (Slot::One, false) => "radio on",
            (_, true) => "SIM2 radio off",
            _ => "SIM2 radio on",
        });
    }

    /// Switch on a radio which the modem itself had kept off.
    fn asleep_turn(&mut self, source: &Source, now_ns: u64) {
        let Some(root) = self.root() else { return };
        let exists = |name: &str| root.join(name).symlink_metadata().is_ok();
        let wanted_off = exists(RADIO_OFF);
        // A line is enough. With its radio off a card is not announced ready
        // for half a minute.
        let card = self.radios.iter().any(Option::is_some);
        // "registered" is the mask of registered domains, "act" the radio
        // technology: 255 while there is none and nothing is searched.
        let searching = source
            .nodes
            .read(crate::nodes::Node::State)
            .ok()
            .and_then(|raw| {
                let text = String::from_utf8_lossy(&raw).into_owned();
                let field = |key: &str| {
                    text.split_ascii_whitespace()
                        .find_map(|part| part.strip_prefix(key)?.parse::<u32>().ok())
                };
                Some(field("registered=")? != 0 || field("act=")? != 255)
            });
        if self.controls.asleep.seen((wanted_off, card, searching)) {
            eprintln!(
                "a22x-modemd: radio wake rule: off wanted {wanted_off}, card {card}, searching {searching:?}"
            );
        }
        if !self
            .controls
            .asleep
            .step(wanted_off, card, searching, now_ns)
        {
            return;
        }
        let sent = self
            .work
            .io()
            .and_then(|io| io.control(Control::Radio(Slot::One, Power::On)));
        self.controls.asleep.switched(sent == Ok(true), now_ns);
        if sent == Ok(true) {
            self.controls.flight.switched(false, now_ns);
            crate::note("radio on: the modem had kept it off");
        }
    }

    /// Give SIM2 the access point of its last start before its radio.
    fn early_turn(&mut self, source: &Source, now_ns: u64) {
        use crate::early_access::{Step, View};
        let Some(root) = self.root() else { return };
        let Some(sec) = source.nodes.read(crate::nodes::Node::Sec).ok() else {
            return;
        };
        let sec = String::from_utf8_lossy(&sec);
        let idle = self.work.profile_idle(&self.backend);
        // The card itself is enough, its announcement can come later.
        let card = self.radios[Slot::Two as usize]
            .filter(|radio| radio.unlock == READY)
            .and_then(second_card);
        let lte = source
            .profile_sample
            .and_then(|s| s.sample().ps())
            .is_some_and(|ps| ps.act == 33 && matches!(ps.code, 2 | 6));
        let given = self.data.as_ref().and_then(|d| d.given_profile()).copied();
        let view = View {
            now_ns,
            card,
            registered: self.backend.line(Slot::Two).state.registered(),
            lte,
            radio_off: root.join(RADIO_OFF).symlink_metadata().is_ok()
                || root.join(DATA_OFF).symlink_metadata().is_ok(),
            idle,
            given: given.as_ref(),
        };
        let step = self.controls.early.step(&view, &root, self.uid, &sec);
        match step {
            Step::Keep => (),
            Step::Ask => {
                let sent = self
                    .work
                    .io()
                    .and_then(|io| io.control(Control::SecondIdentity));
                if sent == Ok(true) {
                    self.controls.early.asked(&sec, now_ns);
                }
            }
            Step::Give(body) => {
                let sent = self
                    .work
                    .io()
                    .and_then(|io| io.control(Control::SecondAttach(&body)));
                crate::note(if sent == Ok(true) {
                    "SIM2 starts with its last access point"
                } else {
                    "SIM2 access point not given"
                });
            }
            Step::Store => crate::note("SIM2 access point kept for the next start"),
        }
        let hold = self.controls.early.holds();
        if let Some(data) = &mut self.data {
            data.hold_second_radio(hold);
        }
    }

    fn ready_turn(&mut self, now_ns: u64) {
        let card = self
            .sim_evidence(Slot::Two)
            .filter(|(_, radio)| radio.unlock == READY)
            .filter(|_| self.backend.line(Slot::Two).state.registered())
            .and_then(|(_, radio)| second_card(radio));
        let Some(service) = self.controls.ready.step(card, now_ns) else {
            return;
        };
        let sent = self
            .work
            .io()
            .and_then(|io| io.control(Control::SecondService(service)));
        if sent == Ok(true) {
            self.controls.ready.sent(service);
            if service == a22x_n084_io::Service::Calls {
                crate::note("SIM2 is ready for messages and calls");
            }
        }
    }

    fn tray_turn(&mut self, source: &Source, now_ns: u64) {
        let Some(root) = self.root() else { return };
        let card = source
            .nodes
            .read(crate::nodes::Node::Card)
            .ok()
            .and_then(|raw| tray(&String::from_utf8_lossy(&raw)));
        let radio_off = root.join(RADIO_OFF).symlink_metadata().is_ok();
        let step = self.controls.tray.step(card, radio_off, now_ns);
        let power = match step {
            Reselect::Keep => return,
            Reselect::Off => Power::Off,
            Reselect::On => Power::On,
        };
        let sent = self
            .work
            .io()
            .and_then(|io| io.control(Control::Radio(Slot::One, power)))
            == Ok(true);
        self.controls.tray.switched(step, sent, now_ns);
        if sent && step == Reselect::Off {
            crate::note("SIM put in: radio restarted for a new network selection");
        }
    }

    /// The modem starts with all networks. A narrower choice is given again
    /// once after each start.
    fn networks_turn(&mut self) {
        if self.controls.networks_done
            || self.radios.iter().any(Option::is_none)
            || !self.pending.is_empty()
            || !self.work.profile_idle(&self.backend)
        {
            return;
        }
        let saved = self.policy.and_then(|p| p.profile.saved_modes());
        match saved.and_then(Networks::from_mask) {
            Some(Networks::Upto5g) | None => self.controls.networks_done = true,
            Some(networks) => {
                if self.send_networks(networks) != Ok(false) {
                    self.controls.networks_done = true;
                }
            }
        }
    }

    /// Give the module the configured access point of SIM1 when its own
    /// differs, and the matching LTE profile once after that.
    fn access_turn(&mut self, source: &Source, now: u64, now_ms: u64) {
        if now < self.controls.access_at {
            return;
        }
        self.controls.access_at = now + APN_NS;
        let Some(root) = self.root() else { return };
        let Some(owner) = self.authority_binding(Slot::One) else {
            return;
        };
        let Some(data) = &mut self.data else { return };
        let selected = data.data_sim() == Some(Slot::One);
        let (access, session) = (data.primary_access(owner), data.primary_session());
        // The journal of a phone is all there is to learn from.
        let reason = match &access {
            _ if session || !selected => "",
            None => "SIM1 waits for its home network",
            Some(access) if access.apn.is_none() => "SIM1 has no access point in the catalogue",
            Some(_) => "",
        };
        if self.controls.access_note != reason {
            self.controls.access_note = reason;
            if !reason.is_empty() {
                crate::note(reason);
            }
        }
        let Some(access) = access else { return };
        let manual = root.join(MANUAL);
        let is_manual = manual.symlink_metadata().is_ok();
        let want = if is_manual {
            private_text(&manual, self.uid).and_then(|text| Wanted::manual(&text))
        } else {
            access.apn.and_then(|(kind, name, user, password)| {
                Wanted {
                    kind,
                    name,
                    user,
                    password,
                }
                .checked()
            })
        };
        let body = access.body.filter(|_| !is_manual);
        let mut raw = String::new();
        if open_node(&root, self.uid, APN, 0o600, false)
            .ok()
            .and_then(|file| file.take(8193).read_to_string(&mut raw).ok())
            .is_none()
        {
            return;
        }
        let quiet = self.pending.is_empty()
            && self.work.profile_idle(&self.backend)
            && self.live.idle()
            && root.join(RADIO_OFF).symlink_metadata().is_err()
            && root.join(DATA_OFF).symlink_metadata().is_err()
            && self
                .policy
                .and_then(|p| p.profile.saved_modes())
                .is_some_and(|m| m & 8 != 0);
        let ready = match source.nodes.read(crate::nodes::Node::State) {
            Ok(state) => lte(&String::from_utf8_lossy(&state), now_ms),
            Err(_) => Lte::Wait,
        };
        let ready = if ready == Lte::Ready && !quiet {
            Lte::Wait
        } else {
            ready
        };
        if !is_manual
            && self
                .controls
                .access
                .default_stands(&raw, selected, session, now)
        {
            return;
        }
        let step = self.controls.access.step(
            &access.home,
            want.as_ref(),
            &raw,
            session,
            body.is_some(),
            ready,
            now,
        );
        match step {
            ApnStep::Keep => (),
            ApnStep::Write(line) => {
                let sent = write_node(&root, self.uid, APN, line.bytes());
                if sent != Ok(true) {
                    self.controls.access.refused();
                }
                crate::note(if sent == Ok(true) {
                    "access point given to the module"
                } else {
                    "access point refused by the module"
                });
            }
            ApnStep::Attach => {
                let Some(body) = body else { return };
                let sent = self
                    .work
                    .io()
                    .and_then(|io| io.control(Control::Attach(&body)));
                crate::note(if sent == Ok(true) {
                    "automatic LTE profile submitted"
                } else {
                    "automatic LTE profile not sent"
                });
            }
        }
    }

    pub(super) fn controls_busy(&self) -> bool {
        self.controls.unlock.is_some()
            || self.controls.setting.is_some()
            || self.controls.asleep.waiting()
    }
}

#[cfg(test)]
#[path = "controls_live_tests.rs"]
mod tests;
