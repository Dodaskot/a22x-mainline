// SPDX-License-Identifier: GPL-2.0-or-later
//! The bus, the marker files and the kernel nodes around `controls`.
use super::{
    failure, invalid, modem, sim, Binding, Manager, Message, MethodErr, Radio, Result, Slot, SIM,
};
use crate::bus::refused;
use crate::{
    controls::{
        lte, present, unlocked, AccessPoint, ApnStep, AttachState, CardAttach, Facility, Flight,
        FlightMode, Inserted, Lte, NewCard, NewCardStep, Progress, Ready, Reselect, Secret,
        SettingsPort, Switches, Tray, Unlock, Wanted, PIN, PRIMARY_UNLOCK_NS, PUK, READY,
        SECONDARY_UNLOCK_NS,
    },
    first_window::FirstWindow,
    nodes::Node,
    profiles::Wake,
    source::{Source, Witness},
    stall::{self, Counters, Stall, Verdict},
    transport::Control,
};
use a22x_n084_io::{clock, Networks, Power};
use a22x_radio_core::modes::n086::{Kind, Record};
use a22x_sim_settings::{CardKey, Error};
use dbus::channel::Sender;
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

#[path = "card_follow.rs"]
mod card_follow;
#[path = "mode_line.rs"]
mod mode_line;
#[path = "mode_wishes.rs"]
mod mode_wishes;
use mode_line::{Ask, Change, End};
use mode_wishes::{Step, Wishes};

const NODES: &str = "sys/kernel/debug/a22x_sms";
const VERIFY: &str = "sim2_verify_v1";
const REQUEST: &str = "sim2_settings_v1";
const RESULT: &str = "sim2_result_v1";
const APN: &str = "apn";
const FIRST_INTERNET: &str = "first_internet_v1";
const RESUME_INTERNET: &str = "resume_internet_v1";
const DATA_PATH: &str = "dpm_path_v1";
const DATA_LANE: &str = "data_lane";
const RECEIVED: &str = "sys/class/net/a22x0/statistics/rx_packets";
const MANUAL: &str = "etc/a22x/apn";
/// D18 looked every two seconds.
const APN_NS: u64 = 2_000_000_000;
/// While a new session has not shown yet whether it carries anything.
const STALL_NS: u64 = 1_000_000_000;
const RADIO_OFF: &str = "run/a22x-radio-off";
const DATA_OFF: &str = "run/a22x-data-off";
/// The same as RADIO_OFF, over a restart of the phone.
const FLIGHT: &str = "var/lib/a22x-modem/flight-mode";
const NETWORKS: &str = crate::admission::service::NETWORK_MODE;

/// At most this many mode changes wait for the modem.
const MODE_QUEUE: usize = 4;
/// A queued mode change is given up after this long.
const MODE_WAIT_NS: u64 = 20_000_000_000;

/// The answer to a client whose choice waits. `GetLineStatus` shows it as
/// `mode_pending` until it has reached the modem.
const LATER: &str = "the network mode is changed when the line is free";
/// The order for both SIMs begins right after the data has connected, and has
/// this long before each SIM is looked at by itself.
const LOOK_NS: u64 = 8_000_000_000;
/// The same without data, which may be off or have no network.
const LOOK_IDLE_NS: u64 = 60_000_000_000;
/// So long a new card has for its first IMS registration. Another network
/// mode makes the modem register anew, and what a line sends in that moment
/// is lost: on 24 December SIM1 asked for its address right then.
const REGISTERS_NS: u64 = 30_000_000_000;
/// After an order for both which has ended early.
const REREAD_NS: u64 = 1_000_000_000;

/// Whether this card is new and not registered yet. A card which never does
/// that, as one for data only, holds nothing up for longer than its time.
fn arrives(
    here: &mut Option<(Binding, u64)>,
    owner: Option<Binding>,
    registered: bool,
    now: u64,
) -> bool {
    if here.map(|(card, _)| card) != owner {
        *here = owner.map(|card| (card, now));
    }
    here.is_some_and(|(_, since)| !registered && now.saturating_sub(since) < REGISTERS_NS)
}

struct ModeRequest {
    /// None for a choice which has waited: its client has its answer.
    message: Option<Message>,
    slot: Slot,
    allowed: u32,
    since: u64,
    by: By,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum By {
    User,
    /// Nobody asked: see whether the modem holds the saved choice.
    Look,
    /// Only read it, after an order for both SIMs which has ended early.
    Reading,
}

/// The change in the modem now, for the front of the queue.
struct ModeChange {
    line: Change,
    /// The saved choices before it.
    previous: [u32; 2],
}

#[derive(Debug, PartialEq, Eq)]
enum ModeTurn {
    Wait,
    Apply,
    RadioOff,
    Expired,
}

/// What the first queued mode change does at this turn.
fn mode_turn(since: u64, now: u64, radio_off: bool, quiet: bool) -> ModeTurn {
    if radio_off {
        ModeTurn::RadioOff
    } else if now.saturating_sub(since) >= MODE_WAIT_NS {
        ModeTurn::Expired
    } else if quiet {
        ModeTurn::Apply
    } else {
        ModeTurn::Wait
    }
}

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
    flight_read: bool,
    asleep: crate::controls::Asleep,
    tray: [Tray; 2],
    new_cards: [NewCard; 2],
    second_put: Inserted,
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
    /// SetCurrentModes calls waiting for the modem, answered in order.
    modes_waiting: std::collections::VecDeque<ModeRequest>,
    /// The front request stays in the queue until its last reading.
    mode_change: Option<ModeChange>,
    /// What each SIM was looked at for, and when the next look is due.
    looked: [Option<(Binding, u32)>; 2],
    look_data: Option<Slot>,
    look_at: u64,
    /// The data connection when it was looked at last, and since when.
    look_link: (bool, u64),
    /// Which card is in each slot, and since when.
    here: [Option<(Binding, u64)>; 2],
    /// The commands of the order for both SIMs which is under way.
    order: u8,
    /// It has ended early: when each SIM is to be read again.
    reread_at: Option<u64>,
    wishes: Wishes,
    cards: card_follow::Follow,
    /// The SIMs which already got their choice at this start.
    networks_sent: [bool; 2],
    access: AccessPoint,
    attach: CardAttach<a22x_data_service::Binding>,
    first_checked_at: u64,
    first_finished: bool,
    first_wait: Option<&'static str>,
    first_window: FirstWindow,
    first_receipt: Option<(u64, [a22x_data_service::Binding; 2])>,
    resume_checked_at: u64,
    resume_tried: Option<(u64, u32)>,
    access_at: u64,
    access_note: &'static str,
    stall: Stall,
}

impl Controls {
    /// See `FlightMode::for_help`.
    pub(super) fn flight_for_help(&mut self) {
        self.flight.for_help();
    }
}

/// A copy of a method call to answer later. libdbus gives a copied message
/// serial 0, and building a reply to serial 0 aborts the process (it ended
/// MM on every deferred SetCurrentModes): the copy keeps the caller's.
pub(super) fn keep(m: &Message) -> std::result::Result<Message, MethodErr> {
    let serial = m.get_serial().ok_or_else(invalid)?;
    let mut copy = m.duplicate().map_err(|_| failure("Failed"))?;
    copy.set_serial(serial);
    Ok(copy)
}

/// One write to a root-only node. `Ok(false)` is the kernel's own refusal
/// before it has published anything.
fn write_node(root: &Path, uid: u32, name: &str, bytes: &[u8]) -> std::result::Result<bool, Error> {
    let mode = if matches!(name, APN | FIRST_INTERNET | RESUME_INTERNET | DATA_LANE) {
        0o600
    } else {
        0o200
    };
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

/// What the open session has sent and received so far. No answer when the
/// interface moved on in between.
fn data_path(root: &Path, uid: u32, slot: Slot) -> Option<Counters> {
    let received = || {
        let mut text = String::new();
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(root.join(RECEIVED))
            .ok()?;
        file.take(32).read_to_string(&mut text).ok()?;
        Some(text)
    };
    let before = received()?;
    let mut raw = String::new();
    open_node(root, uid, DATA_PATH, 0o400, false)
        .ok()?
        .take(2049)
        .read_to_string(&mut raw)
        .ok()?;
    let after = received()?;
    (raw.len() <= 2048)
        .then(|| Counters::parse(&raw, [&before, &after], slot))
        .flatten()
}

/// A single passive receipt for the offer accepted by this MM owner.
/// New numeric counters are compatible, incomplete or duplicate fields are not.
fn first_unused(root: &Path, uid: u32) -> Option<()> {
    let mut raw = String::new();
    open_node(root, uid, "data_start_v1", 0o400, false)
        .ok()?
        .take(513)
        .read_to_string(&mut raw)
        .ok()?;
    if raw.len() > 512 {
        return None;
    }
    let mut fields = std::collections::BTreeMap::new();
    for item in raw.strip_suffix('\n')?.split(' ') {
        let (key, value) = item.split_once('=')?;
        if key.is_empty()
            || !key
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
            || value.parse::<u64>().ok()?.to_string() != value
            || fields.insert(key, value).is_some()
        {
            return None;
        }
    }
    (fields.get("version") == Some(&"1")
        && fields.get("staged") == Some(&"1")
        && fields.get("closed") == Some(&"1")
        && fields.get("taken") == Some(&"0"))
    .then_some(())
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
pub(super) fn private_text(path: &Path, uid: u32) -> Option<String> {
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

/// Only the two-radio startup path reaches this function. A dual LTE/NR
/// pair must start with two owner-bound GETs, including an LTE ceiling.
fn startup_networks(saved: [u32; 2], data: Slot) -> Vec<(Slot, Networks)> {
    if saved.iter().all(|m| matches!(m, 14 | 30)) {
        return Vec::new();
    }
    Slot::ALL
        .into_iter()
        .filter_map(|slot| {
            let sent = crate::modes::target(slot, Some(data), saved[slot as usize]);
            (sent != 30)
                .then(|| Networks::from_mask(sent))
                .flatten()
                .map(|n| (slot, n))
        })
        .collect()
}

/// The choice for the only card. The modem starts with all networks, so the
/// widest one needs no command.
fn lone_networks(saved: [u32; 2], slot: Slot) -> Option<(Slot, Networks)> {
    let wanted = saved[slot as usize];
    (wanted != 30)
        .then(|| Networks::from_mask(wanted))
        .flatten()
        .map(|networks| (slot, networks))
}

fn save_networks(path: &Path, modes: [u32; 2]) -> std::io::Result<()> {
    save_text(path, &crate::admission::service::networks_text(modes))
}

/// The user's choice survives a power cut: the old file or the whole new one.
pub(super) fn save_text(path: &Path, text: &str) -> std::io::Result<()> {
    let next = PathBuf::from(format!("{}.new", path.display()));
    let _ = std::fs::remove_file(&next);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&next)?;
    file.write_all(text.as_bytes())?;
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

#[cfg(test)]
impl Controls {
    /// What the switches of flight mode, untouched since then, do to the
    /// radio now: on, off, or nothing.
    pub(super) fn flight_radio(&mut self, radio_off: bool, now_ns: u64) -> Option<bool> {
        let step = self.flight.step(Switches {
            now_ns,
            blocked: true,
            data_off: true,
            mobile: Some(false),
            radio_off,
            ims_busy: false,
            second_ready: false,
        });
        match step {
            Flight::Primary { off } => {
                self.flight.switched(off, now_ns);
                Some(!off)
            }
            _ => None,
        }
    }

    /// The next look at the modes is due now.
    pub(super) fn look_due(&mut self) {
        (self.look_at, self.look_link.1) = (1, 0);
    }

    /// An order for both SIMs has ended after so many commands.
    pub(super) fn order_ended(&mut self, commands: u8) {
        self.order = commands;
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
        let both = self.policy.is_some() && self.sim_locks_known();
        let supported = match slot {
            _ if both => true,
            Slot::One => matches!(&*method, "SendPin" | "SendPuk"),
            Slot::Two => matches!(&*method, "SendPin" | "SendPuk" | "EnablePin"),
        };
        if !supported || self.policy.is_none() {
            return Err(failure("Unsupported"));
        }
        if self.policy.is_some_and(|p| p.waiting_for_pair()) {
            return Err(refused("InProgress", "the service is just starting"));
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
        if both {
            return self.sim_lock_request(m, slot).map(|()| None);
        }
        // An older module: only what it knows, and only for some of the SIMs.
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
            (Slot::Two, "SendPin" | "SendPuk") => {
                radio.unlock == if &*method == "SendPuk" { PUK } else { PIN }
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
                message: keep(m)?,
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
                let body = Secret::secondary(key, &first, second.as_ref());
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
            message: keep(m)?,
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

    /// Choose the networks of one SIM, and keep the choice for later starts.
    /// Every refusal names its reason for the settings that show it. A
    /// valid request is queued and answered when the modem has shown the new
    /// mode for this SIM. A registered VoLTE client may stay open meanwhile.
    pub(super) fn set_networks(&mut self, m: &Message) -> std::result::Result<(), MethodErr> {
        let path = m.path().ok_or_else(invalid)?;
        let slot = Slot::ALL
            .into_iter()
            .find(|&s| *path == *modem(s))
            .ok_or_else(|| refused("Unsupported", "no such modem"))?;
        let (allowed, preferred) = m.read1::<(u32, u32)>().map_err(|_| invalid())?;
        if Networks::from_mask(allowed).is_none() {
            return Err(refused(
                "Unsupported",
                &format!("allowed modes {allowed:#x} are none of 2G, 2G+3G, 2G+3G+4G, 2G+3G+4G+5G"),
            ));
        }
        if preferred != 0 {
            return Err(refused(
                "Unsupported",
                "the modem takes allowed modes only, without a preferred one",
            ));
        }
        if !self
            .policy
            .is_some_and(|p| p.operational() && p.permit_write(self.connection, None))
        {
            return Err(refused(
                "Unauthorized",
                "only the user of the active session may change the network mode",
            ));
        }
        let root = self
            .root()
            .ok_or_else(|| refused("Unsupported", "no modem service"))?;
        if root.join(RADIO_OFF).symlink_metadata().is_ok() {
            return Err(refused("WrongState", "the radio is off (flight mode)"));
        }
        if self.radios[slot as usize].is_none_or(|r| !r.status.unlocked()) {
            return Err(refused(
                "WrongState",
                &format!("SIM{} is not ready", slot.number()),
            ));
        }
        if self.controls.modes_waiting.len() >= MODE_QUEUE {
            return Err(refused(
                "InProgress",
                "earlier network mode changes are still waiting for the modem",
            ));
        }
        let now = clock().map_err(|_| failure("Failed"))?.boot_ns;
        // A newer choice, also the present one, replaces a waiting one.
        self.controls.wishes.cancel(slot);
        if self.mode_call() {
            let saved = self.policy.and_then(|p| p.profile.saved_networks());
            if saved.is_some_and(|saved| saved[slot as usize] == allowed) {
                // Nothing to change and, during a call, nothing to ask.
                let kept = keep(m)?;
                return self.answer(&kept, Ok(())).map_err(|_| failure("Failed"));
            }
            let owner = self.backend.line(slot).owner;
            self.controls.wishes.keep(owner, allowed, true, now);
            eprintln!(
                "a22x-modemd: SIM{} networks {allowed} wait for the end of the call",
                slot.number()
            );
            return Err(refused("InProgress", LATER));
        }
        self.controls.modes_waiting.push_back(ModeRequest {
            message: Some(keep(m)?),
            slot,
            allowed,
            since: now,
            by: By::User,
        });
        Ok(())
    }

    /// The first queued mode change, once the modem may take a command: no
    /// MM request open and this line at rest (a registered VoLTE client
    /// counts as at rest). The other SIM keeps its own mode in the modem and
    /// is not asked. One command per turn, in order.
    pub(super) fn modes_turn(&mut self, source: &Source, now: u64) -> Result<()> {
        self.cards_turn(now);
        self.wishes_turn(now);
        self.look_turn(source, now);
        let Some(first) = self.controls.modes_waiting.front() else {
            return Ok(());
        };
        let (slot, allowed, since, by) = (first.slot, first.allowed, first.since, first.by);
        let root = self.root().ok_or("control root")?;
        let radio_off = root.join(RADIO_OFF).symlink_metadata().is_ok();
        if self.controls.mode_change.is_some() && !radio_off {
            return self.mode_step(source, slot, allowed, now);
        }
        let quiet = self.pending.is_empty()
            && self.mode_line_free(slot)
            && self
                .modes
                .as_ref()
                .is_some_and(|m| !m.reading_or_changing())
            && self.radios[slot as usize].is_some_and(|r| r.status.unlocked());
        match mode_turn(since, now, radio_off, quiet) {
            ModeTurn::Wait => Ok(()),
            ModeTurn::RadioOff => self.mode_finish(
                Err(refused("WrongState", "the radio is off (flight mode)")),
                now,
            ),
            ModeTurn::Expired => self.mode_later(now),
            // A call may have begun while the choice waited in the queue.
            ModeTurn::Apply if self.mode_call() => self.mode_later(now),
            ModeTurn::Apply => {
                let Some(previous) = self.policy.and_then(|p| p.profile.saved_networks()) else {
                    return self.mode_finish(Err(failure("Failed")), now);
                };
                let sent = crate::modes::target(slot, self.mode_line(), allowed);
                // Only what was read from the modem counts, not a target.
                let holds = by != By::Reading
                    && self
                        .modes
                        .as_ref()
                        .is_some_and(|m| m.values()[slot as usize] == (sent, 0));
                if holds {
                    let kept = self.keep_networks(slot, allowed, sent, previous);
                    return self.mode_finish(kept, now);
                }
                let owner = self.backend.line(slot).owner;
                let line = self
                    .mode_record(source, slot)
                    .and_then(|record| Change::new(owner, sent, &record));
                let Some(line) = line else {
                    return self
                        .mode_finish(Err(refused("Failed", "the modem mode cannot be read")), now);
                };
                let line = if by == By::Reading {
                    line.reading()
                } else {
                    line
                };
                if let Some(modes) = &mut self.modes {
                    modes.hold(true);
                }
                self.controls.mode_change = Some(ModeChange { line, previous });
                self.controls.networks_done = true;
                self.mode_step(source, slot, allowed, now)
            }
        }
    }

    /// One turn of the change in the modem.
    fn mode_step(&mut self, source: &Source, slot: Slot, allowed: u32, now: u64) -> Result<()> {
        // A call which began in between has the modem first, unless the
        // command is on its way already. A reading disturbs no call.
        let call = self.mode_call();
        let record = self.mode_record(source, slot);
        let owner = self.backend.line(slot).owner;
        let Some(change) = &mut self.controls.mode_change else {
            return Ok(());
        };
        let (wanted, previous) = (change.line.wanted, change.previous);
        if call && !change.line.commanded() {
            return self.mode_later(now);
        }
        let step = if change.line.owner == owner {
            change.line.step(record.as_ref(), now)
        } else {
            mode_line::Step::End(End::Gone)
        };
        let end = match step {
            mode_line::Step::Wait => return Ok(()),
            mode_line::Step::Taken => {
                // The modem has it: from here on it is the choice, also for
                // a service which starts again before the last reading.
                let kept = self.keep_networks(slot, allowed, 0, previous);
                return match kept {
                    Ok(()) => Ok(()),
                    Err(e) => self.mode_finish(Err(e), now),
                };
            }
            mode_line::Step::Send(ask) => {
                let Some(before) = record else {
                    return Ok(());
                };
                match self.send_mode(slot, ask, wanted) {
                    Ok(true) => {
                        if let Some(change) = &mut self.controls.mode_change {
                            change.line.sent(ask, before, now);
                        }
                        return Ok(());
                    }
                    // The module takes one command at a time.
                    Ok(false) => return Ok(()),
                    Err(_) => {
                        return self.mode_finish(
                            Err(refused("Failed", "the modem did not take the network mode")),
                            now,
                        )
                    }
                }
            }
            mode_line::Step::End(end) => end,
        };
        eprintln!(
            "a22x-modemd: SIM{} networks {allowed} as {wanted}: {end:?}",
            slot.number()
        );
        let reading = self
            .controls
            .modes_waiting
            .front()
            .is_some_and(|r| r.by == By::Reading);
        let result = match end {
            // The order for both SIMs, or the next look, does the rest.
            _ if reading => Ok(()),
            End::Holds { .. } => self.keep_networks(slot, allowed, wanted, previous),
            // The modem has said yes, only the last look at it is missing.
            End::Taken => Ok(()),
            End::Other(held) => {
                // Neither the settings nor the next start may take the
                // choice for the state of the modem.
                let back =
                    self.keep_networks(slot, previous[slot as usize], held.unwrap_or(0), previous);
                back.and(Err(refused(
                    "Failed",
                    "the modem kept another network mode",
                )))
            }
            End::Silent => Err(refused("Failed", "the modem did not answer")),
            End::Gone => Err(refused("WrongState", "the SIM has changed")),
        };
        self.mode_finish(result, now)
    }

    /// Save the choice of one SIM and show what its modem side holds, 0 for
    /// not read yet. The choice of the other SIM is read again: it may have
    /// been saved in between.
    fn keep_networks(
        &mut self,
        slot: Slot,
        choice: u32,
        held: u32,
        previous: [u32; 2],
    ) -> std::result::Result<(), MethodErr> {
        let root = self.root().ok_or_else(|| failure("Failed"))?;
        let on_file = self.policy.and_then(|p| p.profile.saved_networks());
        let mut saved = on_file.unwrap_or(previous);
        saved[slot as usize] = choice;
        if choice != previous[slot as usize] {
            // Remembered for the card at once, before somebody takes it out.
            self.controls.cards.look_now();
        }
        let stored = on_file == Some(saved) || save_networks(&root.join(NETWORKS), saved).is_ok();
        if let Some(modes) = &mut self.modes {
            modes.choose(slot, choice, held);
        }
        if stored {
            Ok(())
        } else {
            Err(refused(
                "Failed",
                "the network mode is set but could not be saved",
            ))
        }
    }

    /// Answer the front request, whoever made it.
    fn mode_finish(&mut self, result: std::result::Result<(), MethodErr>, now: u64) -> Result<()> {
        self.mode_drop();
        let Some(request) = self.controls.modes_waiting.pop_front() else {
            return Ok(());
        };
        if request.by != By::User {
            return Ok(());
        }
        let word = if result.is_ok() { "applied" } else { "refused" };
        self.mode_done(self.backend.line(request.slot).owner, word, now);
        match request.message {
            Some(message) => self.answer(&message, result),
            None => Ok(()),
        }
    }

    fn mode_drop(&mut self) {
        self.controls.mode_change = None;
        if let Some(modes) = &mut self.modes {
            modes.hold(false);
        }
    }

    /// Whether the modem holds the saved choice of each SIM. A service which
    /// was stopped in the middle of a change, or an order for both SIMs
    /// which ended early, leaves that open. Once for each card and each move
    /// of the data, after everything else had time to settle it. A command
    /// follows only if the modem holds something else.
    fn look_turn(&mut self, source: &Source, now: u64) {
        let registers = self.registers(now);
        let data = self.mode_line();
        let link = data.is_some_and(|slot| self.mode_link(slot));
        if self.controls.look_at == 0 || self.controls.look_data != data {
            self.controls.look_data = data;
            self.controls.look_link = (link, now);
            self.controls.look_at = now.saturating_add(LOOK_IDLE_NS);
            // Right for the earlier SIM says nothing about this one.
            self.controls.looked = [None; 2];
            if let Some(modes) = &mut self.modes {
                modes.forget();
            }
        }
        if self.controls.look_link.0 != link {
            self.controls.look_link = (link, now);
        }
        self.order_turn(now);
        if !self.controls.modes_waiting.is_empty() {
            return;
        }
        let quiet = !self.mode_call() && self.modes.as_ref().is_some_and(|m| m.resting());
        if self.controls.reread_at.is_some_and(|at| now >= at) {
            if quiet {
                return self.reread(source, now);
            }
            self.controls.reread_at = Some(now.saturating_add(REREAD_NS));
        }
        if now < self.look_due_at() {
            return;
        }
        let Some((slot, owner, allowed, sent)) = self.unlooked() else {
            return;
        };
        if !quiet || registers {
            self.controls.look_at = now.saturating_add(LOOK_NS);
            self.controls.look_link.1 = now;
            return;
        }
        self.controls.looked[slot as usize] = Some((owner, sent));
        self.controls.modes_waiting.push_back(ModeRequest {
            message: None,
            slot,
            allowed,
            since: now,
            by: By::Look,
        });
    }

    /// A new card may still be on its way to its first registration.
    fn registers(&mut self, now: u64) -> bool {
        #[cfg(test)]
        if let Some(lab) = &self.line_status.lab {
            return lab.registers;
        }
        let mut any = false;
        for slot in Slot::ALL {
            let owner = self.ground_binding(slot);
            let done = owner.map(|card| self.live.registration(&self.work, card) == Some(true));
            let here = &mut self.controls.here[slot as usize];
            any |= arrives(here, owner, done == Some(true), now);
        }
        any
    }

    /// The order for both SIMs starts from two readings only. One which
    /// ends after a command, as by a change of the data files on 23.12.,
    /// leaves that command as the last record, and no later order would
    /// begin: 5G stayed with the SIM which had lost the data.
    fn order_turn(&mut self, now: u64) {
        let Some(modes) = &self.modes else {
            return;
        };
        if let Some(commands) = modes.order() {
            self.controls.order = commands;
        } else if std::mem::take(&mut self.controls.order) > 2 && !modes.proven() {
            self.controls.reread_at = Some(now.saturating_add(REREAD_NS));
        }
    }

    fn reread(&mut self, source: &Source, now: u64) {
        self.controls.reread_at = None;
        for slot in Slot::ALL {
            let last = self.mode_record(source, slot);
            if last.is_none_or(|r| r.kind != Kind::Set) || self.ground_binding(slot).is_none() {
                continue;
            }
            self.controls.modes_waiting.push_back(ModeRequest {
                message: None,
                slot,
                allowed: self.modes.as_ref().map_or(30, |m| m.saved()[slot as usize]),
                since: now,
                by: By::Reading,
            });
        }
    }

    fn look_due_at(&self) -> u64 {
        let (link, since) = self.controls.look_link;
        if link {
            self.controls.look_at.min(since.saturating_add(LOOK_NS))
        } else {
            self.controls.look_at
        }
    }

    fn mode_link(&self, slot: Slot) -> bool {
        #[cfg(test)]
        if let Some(lab) = &self.line_status.lab {
            return lab.linked;
        }
        self.data.as_ref().is_some_and(|d| d.mode_connected(slot))
    }

    /// The SIM without the data first, as in the order for both.
    fn unlooked(&self) -> Option<(Slot, Binding, u32, u32)> {
        let data = self.mode_line()?;
        let modes = self.modes.as_ref()?;
        [Slot::ALL[1 - data as usize], data]
            .into_iter()
            .find_map(|slot| {
                let i = slot as usize;
                self.radios[i].filter(|r| r.status.unlocked())?;
                let owner = self.ground_binding(slot)?;
                let allowed = modes.saved()[i];
                let sent = crate::modes::target(slot, Some(data), allowed);
                (modes.values()[i] != (sent, 0) && self.controls.looked[i] != Some((owner, sent)))
                    .then_some((slot, owner, allowed, sent))
            })
    }

    /// A call of either line, also one which is just being set up, or which
    /// the other line may still be asked for.
    fn mode_call(&self) -> bool {
        self.work.ims_voice_pending(&self.backend) || self.work.help_rest
    }

    fn mode_line(&self) -> Option<Slot> {
        #[cfg(test)]
        if let Some(lab) = &self.line_status.lab {
            return lab.data;
        }
        // The only card has the data of the phone, whatever was chosen.
        if self.only_card.is_some() {
            return self.only_card;
        }
        self.data
            .as_ref()
            .and_then(crate::data::Controller::mode_sim)
    }

    /// No other work of this line in the modem, and no call, message or
    /// dialogue of either. What the other line is registering does not count.
    fn mode_line_free(&self, slot: Slot) -> bool {
        #[cfg(test)]
        if self
            .line_status
            .lab
            .as_ref()
            .is_some_and(|lab| !lab.free[slot as usize])
        {
            return false;
        }
        self.work.client_clear(&self.backend, slot) || self.work.ims_voice_pending(&self.backend)
    }

    fn mode_record(&self, source: &Source, slot: Slot) -> Option<Record> {
        #[cfg(test)]
        if let Some(lab) = &self.line_status.lab {
            return Some(lab.record(self.backend.line(slot).owner));
        }
        let node = match slot {
            Slot::One => Node::ModeOne,
            Slot::Two => Node::ModeTwo,
        };
        Record::parse(&source.nodes.read(node).ok()?).ok()
    }

    fn send_mode(&mut self, slot: Slot, ask: Ask, mask: u32) -> std::result::Result<bool, Error> {
        let networks = Networks::from_mask(mask).ok_or(Error::InvalidArgs)?;
        #[cfg(test)]
        if let Some(lab) = &mut self.line_status.lab {
            return lab.send(slot, ask == Ask::Set, networks);
        }
        self.work.io()?.control(match ask {
            Ask::Read => Control::ReadNetworks(slot),
            Ask::Set => Control::Networks(slot, networks),
        })
    }

    /// Record the end of a change, and a refusal also among the events.
    fn mode_done(&mut self, owner: Binding, word: &'static str, now: u64) {
        self.controls.wishes.done(owner, word, now);
        if word != "applied" {
            self.line_event(owner, "mode-refused");
        }
    }

    /// The first change cannot be made now. It waits, unsaved, and its
    /// client is told so.
    fn mode_later(&mut self, now: u64) -> Result<()> {
        let call = self.mode_call();
        self.mode_drop();
        let Some(request) = self.controls.modes_waiting.pop_front() else {
            return Ok(());
        };
        match request.by {
            By::User => {}
            // Not looked at after all: once more later.
            By::Look => {
                self.controls.looked[request.slot as usize] = None;
                return Ok(());
            }
            By::Reading => {
                self.controls.reread_at = Some(now.saturating_add(REREAD_NS));
                return Ok(());
            }
        }
        let owner = self.backend.line(request.slot).owner;
        self.controls.wishes.keep(owner, request.allowed, call, now);
        match request.message {
            Some(message) => self.answer(&message, Err(refused("InProgress", LATER))),
            None => Ok(()),
        }
    }

    fn wishes_turn(&mut self, now: u64) {
        let owners = Slot::ALL.map(|s| self.backend.line(s).owner);
        let ready = self.controls.modes_waiting.is_empty();
        let call = self.mode_call();
        match self.controls.wishes.step(owners, call, ready, now) {
            None => {}
            Some(Step::Ask(slot, allowed)) => {
                eprintln!(
                    "a22x-modemd: SIM{} networks {allowed} no longer wait",
                    slot.number()
                );
                self.controls.modes_waiting.push_back(ModeRequest {
                    message: None,
                    slot,
                    allowed,
                    since: now,
                    by: By::User,
                });
            }
            Some(Step::Expired(owner)) => {
                eprintln!(
                    "a22x-modemd: SIM{} networks unchanged, the line stayed busy",
                    owner.slot.number()
                );
                self.mode_done(owner, "busy", now);
            }
        }
    }

    /// A network mode is on its way to the modem.
    pub(super) fn mode_changing(&self) -> bool {
        !self.controls.modes_waiting.is_empty()
    }

    pub(super) fn mode_pending(&self, owner: Binding) -> Option<(u32, &'static str)> {
        self.controls.wishes.pending(owner)
    }

    pub(super) fn mode_result(&self, owner: Binding) -> Option<(&'static str, u64)> {
        self.controls.wishes.result(owner)
    }

    pub(super) fn mode_deadline(&self) -> Option<u64> {
        let look = self.unlooked().map(|_| self.look_due_at());
        let look = look.into_iter().chain(self.controls.reread_at);
        self.controls
            .wishes
            .deadline()
            .into_iter()
            .chain(look)
            .min()
    }

    fn send_networks(
        &mut self,
        slot: Slot,
        networks: Networks,
    ) -> std::result::Result<bool, Error> {
        #[cfg(test)]
        if let Some(lab) = &mut self.line_status.lab {
            return lab.take(slot, networks);
        }
        self.work.io()?.control(Control::Networks(slot, networks))
    }

    pub(super) fn answer(
        &self,
        m: &Message,
        result: std::result::Result<(), MethodErr>,
    ) -> Result<()> {
        // Never a reply to serial 0: libdbus aborts the process on it.
        if m.get_serial().is_none() {
            crate::note("a deferred reply had no caller serial, dropped");
            return Ok(());
        }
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
        self.sim_locks_turn(now.boot_ns)?;
        self.unlock_turn(now.boot_ns)?;
        self.setting_turn(source, now.boot_ns)?;
        self.early_turn(source, now.boot_ns);
        self.flight_turn(now.monotonic_ns);
        self.asleep_turn(source, now.monotonic_ns);
        self.tray_turn(source, now.monotonic_ns);
        for slot in Slot::ALL {
            self.new_card_turn(source, slot, now.monotonic_ns);
        }
        self.ready_turn(now.monotonic_ns);
        self.networks_turn();
        self.modes_turn(source, now.boot_ns)?;
        self.first_internet_turn(source, now.boot_ns, now.monotonic_ns);
        self.resume_internet_turn(source, now.boot_ns);
        self.access_turn(source, now.boot_ns, now.monotonic_ns / 1_000_000);
        // Last, so that every other control has had the modem first.
        self.serial_turn()?;
        self.books_turn()?;
        self.mailbox_turn()?;
        self.line_services_turn()?;
        self.mobile_data_turn()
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

    /// The mobile radio is off because of flight mode. Whatever shows flight
    /// mode has to ask here: the switches of Wi-Fi and Bluetooth say no more
    /// about it once one of them is on again.
    pub(super) fn flight_mode(&self) -> bool {
        self.root()
            .is_some_and(|root| root.join(RADIO_OFF).symlink_metadata().is_ok())
    }

    fn flight_turn(&mut self, now_ns: u64) {
        self.work.flight = self.flight_mode();
        let Some(root) = self.root() else { return };
        let Some((blocked, _)) = self.controls.wake.sample(&root, now_ns) else {
            return;
        };
        let exists = |name: &str| root.join(name).symlink_metadata().is_ok();
        let mobile = self.data.as_ref().and_then(|d| d.mobile_broadband());
        let resuming = self.controls.flight.resuming();
        let step = self.controls.flight.step(Switches {
            now_ns,
            blocked,
            data_off: exists(DATA_OFF) || mobile == Some(false),
            mobile,
            radio_off: exists(RADIO_OFF),
            ims_busy: !self.live.idle(),
            second_ready: self.radios[1].is_some(),
        });
        if resuming && !self.controls.flight.resuming() {
            // It has ended, or nobody can tell. Not again at the next start.
            let _ = mark(&root.join(FLIGHT), false);
        }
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
            let marks = [RADIO_OFF, FLIGHT].map(|name| mark(&root.join(name), off));
            if marks.iter().any(std::io::Result::is_err) {
                crate::note("radio marker not written");
            }
            self.controls.flight.switched(off, now_ns);
            let _ = self.send(super::signal(super::ROOT, super::EXT, "LineStatusChanged"));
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
        // With the marker of this start it goes on without a question.
        let read = std::mem::replace(&mut self.controls.flight_read, true);
        if !read && exists(FLIGHT) && !exists(RADIO_OFF) {
            self.controls.flight.resume(now_ns);
            crate::note("flight mode of the last start, until NetworkManager confirms it");
        }
        let wanted_off = exists(RADIO_OFF) || self.controls.flight.resuming();
        // A line is enough. With its radio off a card is not announced ready
        // for half a minute.
        let card = self.radios.iter().any(Option::is_some);
        let first = self.radios[Slot::One as usize].is_some();
        let second = source.profile_sample.map(|current| current.sample());
        let searching = source
            .nodes
            .read(crate::nodes::Node::State)
            .ok()
            .and_then(|raw| {
                crate::controls::searching(&String::from_utf8_lossy(&raw), first, second)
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
            Step::Fresh(digits) => {
                let access = self.data.as_mut().and_then(|d| d.new_card_access(digits));
                let given = access.and_then(|a| a.body).filter(|body| {
                    self.work
                        .io()
                        .and_then(|io| io.control(Control::SecondAttach(body)))
                        == Ok(true)
                });
                if let (Some(data), Some(body)) = (&mut self.data, &given) {
                    data.note_given(Some(body));
                }
                crate::note(if given.is_some() {
                    "SIM2 starts with the access point of its network"
                } else {
                    "SIM2 starts without an access point"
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

    /// Give a card which was put in its LTE profile, and to SIM1 also its
    /// access point, as soon as the card can be read. Each slot by itself. A
    /// file of the administrator goes first, as always.
    fn new_card_turn(&mut self, source: &Source, slot: Slot, now_ns: u64) {
        let second = slot == Slot::Two;
        let ready = self.radios[slot as usize].is_some_and(|r| r.unlock == READY);
        let registered = self.backend.line(slot).state.registered();
        let card = &mut self.controls.new_cards[slot as usize];
        let step = card.step(ready, registered, now_ns);
        if step == NewCardStep::Keep {
            return;
        }
        let Some(root) = self.root() else { return };
        let Some(sec) = source.nodes.read(crate::nodes::Node::Sec).ok() else {
            return;
        };
        let sec = String::from_utf8_lossy(&sec);
        let floor = match step {
            NewCardStep::Look(floor) => floor,
            _ => {
                let ask = if second {
                    Control::SecondIdentity
                } else {
                    Control::FirstIdentity
                };
                if self.work.io().and_then(|io| io.control(ask)) == Ok(true) {
                    let floor = crate::early_access::head(&sec);
                    self.controls.new_cards[slot as usize].asked(floor, now_ns);
                }
                return;
            }
        };
        let Some(digits) = crate::early_access::card_network(&sec, floor, second) else {
            return;
        };
        if !second && root.join(MANUAL).symlink_metadata().is_ok() {
            self.controls.new_cards[slot as usize].done();
            return;
        }
        let access = self.data.as_mut().and_then(|d| d.new_card_access(digits));
        let Some(body) = access.as_ref().and_then(|a| a.body) else {
            self.controls.new_cards[slot as usize].done();
            crate::note(if second {
                "SIM2: no LTE profile for the network of the new card"
            } else {
                "SIM1: no LTE profile for the network of the new card"
            });
            return;
        };
        let give = if second {
            Control::SecondAttach(&body)
        } else {
            Control::Attach(&body)
        };
        let sent = self.work.io().and_then(|io| io.control(give));
        if sent == Ok(false) {
            // Another command was on its way.
            return;
        }
        self.controls.new_cards[slot as usize].done();
        if sent != Ok(true) {
            return;
        }
        if second {
            if let Some(data) = &mut self.data {
                data.note_given(Some(&body));
            }
            crate::note("SIM2: LTE profile of the new card given");
            return;
        }
        let line = access
            .and_then(|a| a.apn)
            .and_then(|(kind, name, user, password)| {
                Wanted {
                    kind,
                    name,
                    user,
                    password,
                }
                .checked()?
                .line(false)
            });
        let point =
            line.is_some_and(|line| write_node(&root, self.uid, APN, line.as_bytes()) == Ok(true));
        crate::note(if point {
            "SIM1: LTE profile and access point of the new card given"
        } else {
            "SIM1: LTE profile of the new card given"
        });
    }

    fn tray_turn(&mut self, source: &Source, now_ns: u64) {
        let Some(root) = self.root() else { return };
        let report = source.nodes.read(crate::nodes::Node::Card).ok();
        let report = report.as_deref().map(String::from_utf8_lossy);
        let second = report.as_deref().and_then(|text| present(text, "SIM2"));
        if self.controls.second_put.step(second) {
            self.controls.new_cards[Slot::Two as usize].put();
            self.controls.early.changed();
            if let Some(data) = &mut self.data {
                data.note_given(None);
            }
            crate::note("SIM2 put in");
        }
        let radio_off = root.join(RADIO_OFF).symlink_metadata().is_ok();
        // The rule is that of the modem, not of a slot. Not during a call: the
        // new card waits for its end.
        let quiet = self.work.no_foreground_call(&self.backend) && !self.work.help_rest;
        for slot in Slot::ALL {
            let name = ["SIM1", "SIM2"][slot as usize];
            let card = report.as_deref().and_then(|text| present(text, name));
            let tray = &mut self.controls.tray[slot as usize];
            let step = tray.step(card.filter(|card| quiet || !card), radio_off, now_ns);
            let power = match step {
                Reselect::Keep => continue,
                Reselect::Off => Power::Off,
                Reselect::On => Power::On,
            };
            let sent = self
                .work
                .io()
                .and_then(|io| io.control(Control::Radio(slot, power)))
                == Ok(true);
            tray.switched(step, sent, now_ns);
            if sent && step == Reselect::Off {
                self.controls.new_cards[slot as usize].put();
                crate::note(match slot {
                    Slot::One => "SIM put in: radio restarted for a new network selection",
                    Slot::Two => "SIM2 put in: radio restarted for a new network selection",
                });
            }
        }
    }

    /// The modem starts with all networks. A narrower choice is given again
    /// once after each start, to each SIM. If both allow at least LTE,
    /// the paired owner reads the actual modes before any change.
    fn networks_turn(&mut self) {
        let only = self.only_card;
        if self.controls.networks_done
            || only.is_none() && self.radios.iter().any(Option::is_none)
            || only.is_some_and(|slot| {
                self.controls.networks_sent[slot as usize] || self.radios[slot as usize].is_none()
            })
            || !self.pending.is_empty()
            || self.work.help_rest
            || !self.work.profile_idle(&self.backend)
        {
            return;
        }
        let Some(saved) = self.policy.and_then(|p| p.profile.saved_networks()) else {
            self.controls.networks_done = true;
            return;
        };
        // Until a card has said which one it is, a narrower choice may be
        // that of the card before it. The modem allows everything meanwhile.
        let Some(saved) = self.networks_of_cards(saved) else {
            return;
        };
        let data = self
            .data
            .as_ref()
            .and_then(crate::data::Controller::data_sim)
            .unwrap_or(Slot::One);
        let next = match only {
            Some(slot) => lone_networks(saved, slot),
            None => startup_networks(saved, data)
                .into_iter()
                .find(|(slot, _)| !self.controls.networks_sent[*slot as usize]),
        };
        let Some((slot, sent)) = next else {
            match only {
                // The other card may still come: its choice is not settled.
                Some(slot) => self.controls.networks_sent[slot as usize] = true,
                None => self.controls.networks_done = true,
            }
            return;
        };
        // The module takes one command at a time: one SIM per turn, and a
        // busy modem is asked again on the next turn.
        if self.send_networks(slot, sent) != Ok(false) {
            self.controls.networks_sent[slot as usize] = true;
        }
    }

    // The automatic reopen is owned by the kernel. A profile may only be
    // attached to the exact close it observed. This work runs on existing
    // turns, with no reads while the data lane is established.
    fn resume_internet_turn(&mut self, source: &Source, now: u64) {
        if now < self.controls.resume_checked_at
            || self
                .data
                .as_ref()
                .and_then(|d| d.resume_candidate())
                .is_none()
            || !self.pending.is_empty()
            // Registered clients are at rest and stay as they are. A set-up
            // of the IMS session of SIM2 still goes first: it has the journal.
            || !self.work.profile_resting(&self.backend)
        {
            return;
        }
        self.controls.resume_checked_at = now.saturating_add(100_000_000);
        let Some(root) = self.root() else { return };
        let read = || {
            let file = open_node(&root, self.uid, RESUME_INTERNET, 0o600, false).ok()?;
            let mut raw = String::new();
            file.take(180).read_to_string(&mut raw).ok()?;
            (raw.len() < 180 && raw.starts_with("resume ")).then_some(raw)
        };
        let Some(raw) = read() else { return };
        let automatic = || {
            [MANUAL, RADIO_OFF, DATA_OFF].iter().all(|name| {
                matches!(root.join(name).symlink_metadata(),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound)
            })
        };
        let owners = [Slot::One, Slot::Two].map(|s| self.authority_binding(s));
        let [Some(primary), Some(peer)] = owners else {
            return;
        };
        if !automatic() {
            return;
        }
        let Some(data) = self.data.as_mut() else {
            return;
        };
        let Some((key, line)) = data.resume_internet(
            [primary, peer],
            source,
            &mut self.work,
            &raw,
            self.controls.resume_tried,
        ) else {
            return;
        };
        if !automatic()
            || read().as_ref() != Some(&raw)
            || [Slot::One, Slot::Two].map(|s| self.authority_binding(s)) != owners
        {
            return;
        }
        self.controls.resume_tried = Some(key);
        crate::note(
            if write_node(&root, self.uid, RESUME_INTERNET, line.as_bytes()) == Ok(true) {
                "resume internet profile staged"
            } else {
                "resume internet profile not accepted"
            },
        );
    }

    /// Only the initial Internet definition has this window. A write
    /// cannot create a new definition, start a handover or reopen a PDN.
    fn first_internet_turn(&mut self, source: &Source, now: u64, mono: u64) {
        if self.controls.first_finished || now < self.controls.first_checked_at {
            return;
        }
        let Some(root) = self.root() else { return };
        // The window keeps the pace of these turns, see `first_window`.
        self.controls.first_checked_at = now.saturating_add(100_000_000);
        let read = || {
            let file = open_node(&root, self.uid, FIRST_INTERNET, 0o600, false).ok()?;
            let mut raw = String::new();
            file.take(140).read_to_string(&mut raw).ok()?;
            Some(raw)
        };
        let Some(token) = read() else {
            self.controls.first_finished = true;
            self.controls.first_window.close();
            return;
        };
        if token == "closed\n" {
            self.controls.first_finished = true;
            self.controls.first_window.close();
            if let Some(reason) = self.controls.first_wait.take() {
                crate::note(reason);
            }
            return;
        }
        let automatic = || {
            [MANUAL, RADIO_OFF, DATA_OFF].iter().all(|name| {
                matches!(root.join(name).symlink_metadata(),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound)
            })
        };
        let owner = self.authority_binding(Slot::One);
        if let Some(run) = source.epoch() {
            let registered = self.radios[Slot::One as usize].is_some_and(|r| r.packet == 2);
            self.controls.first_window.seen(run, registered, mono);
        }
        let unwanted = !automatic() || self.data.as_mut().is_some_and(|d| d.first_unwanted(owner));
        if self.controls.first_window.release(unwanted, mono) {
            // A module which does not wait refuses this.
            let sent = write_node(&root, self.uid, FIRST_INTERNET, b"release");
            crate::note(if sent == Ok(true) {
                "first internet session released without a profile"
            } else {
                "first internet session was not waiting"
            });
        }
        if self.controls.first_window.released() {
            self.controls.first_window.close();
        }
        if unwanted || !token.starts_with("first ") {
            return;
        }
        self.controls.first_wait = Some("first internet profile held by foreground work");
        if !self.pending.is_empty() || !self.work.profile_idle(&self.backend) || !self.live.idle() {
            return;
        }
        self.controls.first_wait = Some("first internet profile awaiting owner");
        let Some(owner) = owner else {
            return;
        };
        let Some(data) = self.data.as_mut() else {
            return;
        };
        if data.data_sim() == Some(Slot::Two) {
            self.controls.first_wait = None;
            return;
        }
        self.controls.first_wait = Some("first internet profile awaiting home");
        if data.primary_home(owner).is_none() {
            return;
        }
        self.controls.first_wait = Some("first internet profile awaiting selection");
        let Some(line) = data.first_internet(owner, source, &mut self.work, &token) else {
            return;
        };
        self.controls.first_wait = Some("first internet profile binding changed");
        if !automatic()
            || read().as_ref() != Some(&token)
            || self.authority_binding(Slot::One) != Some(owner)
        {
            return;
        }
        let sent = write_node(&root, self.uid, FIRST_INTERNET, line.as_bytes());
        if sent == Ok(false) {
            // Another request was on its way. The window is still open.
            self.controls.first_wait = Some("first internet profile refused by the module");
            return;
        }
        self.controls.first_finished = true;
        self.controls.first_window.close();
        crate::note(if sent == Ok(true) {
            self.controls.first_receipt = source
                .epoch()
                .map(|run| (run, [owner, self.backend.line(Slot::Two).owner]));
            "first internet profile staged"
        } else {
            "first internet profile not accepted"
        });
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
        if data.settled_session().is_some_and(|session| {
            self.controls.stall.seen(session, now_ms);
            self.controls.stall.paced(session, now_ms)
        }) {
            self.controls.access_at = now + STALL_NS;
        }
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
        let state = source.nodes.read(crate::nodes::Node::State).ok();
        let state = state.as_deref().map(String::from_utf8_lossy);
        // A call or a handover ends the evidence.
        let second = self.radios[Slot::Two as usize]
            .is_some_and(|r| r.unlock == READY && r.packet == 2 && r.packet_act == Some(33));
        let session_now = data.settled_session().filter(|s| {
            let second = (s.slot == Slot::Two).then_some(second);
            !self.work.ims_voice_pending(&self.backend)
                && [RADIO_OFF, DATA_OFF].iter().all(|name| {
                    matches!(root.join(name).symlink_metadata(),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound)
                })
                && state
                    .as_deref()
                    .is_some_and(|state| stall::attached(state, second))
        });
        if let Some(current) = session_now {
            if self.controls.stall.wants(current) {
                let verdict = match data_path(&root, self.uid, current.slot) {
                    Some(seen) => {
                        let dual =
                            current.slot == Slot::Two || want.as_ref().is_some_and(Wanted::dual);
                        self.controls.stall.observe(current, seen, dual, now_ms)
                    }
                    None => {
                        self.controls.stall.pause();
                        Verdict::Wait
                    }
                };
                match verdict {
                    Verdict::Wait | Verdict::Alive(false) => (),
                    Verdict::Alive(true) => {
                        crate::note(stall::told(current.slot, stall::Told::Works));
                    }
                    // Other work goes first. A registration of either SIM
                    // may go on: the IMS sessions are not touched. Any call,
                    // message, dialogue or unresolved command has a veto.
                    Verdict::Reopen
                        if !self.pending.is_empty()
                            || !data.bearer_rests()
                            || !self.work.mode_wait_clear(&self.backend) => {}
                    Verdict::Reopen => {
                        let sent = if current.slot == Slot::Two {
                            // The module keeps the access point of SIM2.
                            write_node(&root, self.uid, DATA_LANE, b"reopen")
                        } else {
                            // Without a profile the same session would come back.
                            let Some(line) = self.controls.access.renew(
                                want.as_ref(),
                                &raw,
                                self.controls.stall.counted(),
                                now,
                            ) else {
                                self.controls.stall.pause();
                                return;
                            };
                            write_node(&root, self.uid, APN, line.bytes())
                        };
                        match sent {
                            // Refused before anything happened.
                            Ok(false) if current.slot == Slot::Two => {
                                self.controls.stall.unsupported(current);
                            }
                            Ok(false) => self.controls.stall.pause(),
                            _ => self.controls.stall.reopened(current, now_ms),
                        }
                        crate::note(stall::told(
                            current.slot,
                            if sent == Ok(true) {
                                stall::Told::Again
                            } else {
                                stall::Told::Refused
                            },
                        ));
                        return;
                    }
                }
            }
        } else {
            self.controls.stall.pause();
        }
        let quiet = self.pending.is_empty()
            && !self.work.help_rest
            // A registration or an IMS client of the other SIM, and a client
            // of this one which cannot register on 2G, are no work.
            && self.work.profile_resting(&self.backend)
            && self.live.registration(&self.work, owner) != Some(true)
            && root.join(RADIO_OFF).symlink_metadata().is_err()
            && root.join(DATA_OFF).symlink_metadata().is_err()
            && self
                .policy
                .and_then(|p| p.profile.saved_modes())
                .is_some_and(|m| m & 8 != 0);
        let ready = state.map_or(Lte::Wait, |state| lte(&state, now_ms));
        let ready = if ready == Lte::Ready && !quiet {
            Lte::Wait
        } else {
            ready
        };
        let on_2g = ready == Lte::Ready && body.is_some();
        if self.controls.attach.due(owner, on_2g, now) {
            if let Some(body) = &body {
                let sent = self
                    .work
                    .io()
                    .and_then(|io| io.control(Control::Attach(body)));
                if sent == Ok(true) {
                    self.controls.attach.sent();
                    self.controls.access.refused();
                    crate::note("SIM1 stays on 2G: LTE profile of this card submitted");
                    return;
                }
            }
        }
        if !is_manual
            && self
                .controls
                .access
                .default_stands(&raw, selected, session, now)
        {
            // Observe the first connected projection only. Never poll for
            // this result and never treat it as permission to change APN.
            if self.controls.first_receipt.is_some()
                && selected
                && session
                && data.mode_connected(Slot::One)
            {
                let receipt = self.controls.first_receipt.take();
                if let Some(reason) = receipt.and_then(|(run, owners)| {
                    (source.epoch() == Some(run) && owners[0] == owner).then_some(())?;
                    let reason = data.first_hint_note(owners, run, now)?;
                    first_unused(&root, self.uid)?;
                    Some(reason)
                }) {
                    crate::note(reason);
                }
            }
            return;
        }
        let step = self.controls.access.step(
            &access.home,
            want.as_ref(),
            &raw,
            session,
            AttachState {
                body: body.is_some(),
                lte: ready,
            },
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

    /// Times at which a turn is needed although nothing was reported.
    /// `None` while the first session waits for its profile: full pace.
    pub(super) fn internet_deadline(&self) -> Option<u64> {
        let now = clock().ok()?.monotonic_ns;
        if self.controls.first_window.open(now) {
            return None;
        }
        let undecided = self
            .data
            .as_ref()
            .and_then(crate::data::Controller::settled_session)
            .is_some_and(|s| self.controls.stall.paced(s, now / 1_000_000));
        Some(if undecided {
            self.controls.access_at
        } else {
            u64::MAX
        })
    }

    pub(super) fn controls_busy(&self) -> bool {
        self.controls.unlock.is_some()
            || self.controls.setting.is_some()
            || self.sim_locks_waiting()
            || self.controls.asleep.waiting()
            || !self.controls.modes_waiting.is_empty()
    }
}

#[cfg(test)]
#[path = "controls_live_tests.rs"]
mod tests;
