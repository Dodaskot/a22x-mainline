// SPDX-License-Identifier: GPL-2.0-or-later
//! What the user may change on the modem: flight mode, the networks of the
//! first SIM, and the PIN of either card. Decisions only, taken from plain
//! values. Every command is sent once. A refused or lost one is reported,
//! never repeated, because each wrong PIN costs one of the card's few tries.
use a22x_n084_io::Service;
use a22x_sim_settings::{CardKey, Error, Kind, Receipt};

type Result<T> = std::result::Result<T, Error>;
const SEC: u64 = 1_000_000_000;

/// Codes live only in this buffer, on their way from D-Bus to the modem.
pub(crate) struct Secret(Vec<u8>);

impl Secret {
    pub(crate) fn digits(text: &str, sizes: std::ops::RangeInclusive<usize>) -> Option<Self> {
        (sizes.contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit()))
            .then(|| Self(text.as_bytes().to_vec()))
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.0
    }

    /// A frame with codes in it.
    pub(crate) fn raw(frame: Vec<u8>) -> Self {
        Self(frame)
    }

    /// IPC_SEC_PIN_STATUS for PIN1: both lengths, then both codes padded to
    /// eight bytes. For a PUK the second code is the new PIN.
    pub(crate) fn primary(first: &Self, second: Option<&Self>) -> Self {
        let mut body = vec![0; 19];
        body[0] = 3;
        for (i, code) in [Some(first), second].into_iter().enumerate() {
            if let Some(code) = code {
                body[1 + i] = code.0.len() as u8;
                body[3 + 8 * i..][..code.0.len()].copy_from_slice(&code.0);
            }
        }
        Self(body)
    }

    /// The kernel's unlock request for SIM2 names the exact card it is for.
    /// With a second code the first one is the PUK and that is the new PIN.
    pub(crate) fn secondary(key: CardKey, code: &Self, second: Option<&Self>) -> Self {
        let mut body = Vec::with_capacity(40);
        for word in [key.run_ns, key.epoch, key.card_event] {
            body.extend_from_slice(&word.to_le_bytes());
        }
        body.extend_from_slice(&code.0);
        if let Some(pin) = second {
            body.extend_from_slice(&pin.0);
        }
        Self(body)
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.fill(0);
        std::hint::black_box(&self.0);
    }
}

// ---- flight mode

/// Airplane mode blocks Wi-Fi and Bluetooth and switches mobile data off
/// within a few seconds. The cellular tile alone does only the latter.
///
/// Later the user may switch Wi-Fi or Bluetooth on again and stays in flight
/// mode, as on every other phone. It ends with mobile broadband. The modem
/// forgets it with a restart of the phone, so it is written down.
const PAIR_NS: u64 = 6 * SEC;
/// Time for IMS to sign off before the radio goes.
const IMS_GRACE_NS: u64 = 3 * SEC;
const FOLLOW_NS: u64 = 300_000_000;
const FOLLOW_AGE_NS: u64 = 8 * SEC;
/// NetworkManager, which keeps the choice of the user, starts with the phone.
const RESUME_NS: u64 = 90 * SEC;

#[derive(Clone, Copy)]
pub(crate) struct Switches {
    pub now_ns: u64,
    pub blocked: bool,
    pub data_off: bool,
    /// What NetworkManager says itself, if it has done so.
    pub mobile: Option<bool>,
    /// The marker of a radio which MM itself has switched off.
    pub radio_off: bool,
    pub ims_busy: bool,
    pub second_ready: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Flight {
    Keep,
    /// The radio goes off as soon as IMS has signed off.
    AwaitIms,
    Primary {
        off: bool,
    },
    Secondary {
        off: bool,
    },
}

#[derive(Default)]
pub(crate) struct FlightMode {
    seen: bool,
    blocked: bool,
    data_off: bool,
    /// When everything was blocked last. That Wi-Fi comes back is no part of
    /// the choice.
    blocked_at: Option<u64>,
    off_at: Option<u64>,
    ims_since: Option<u64>,
    follow: Option<(bool, u64)>,
    /// The phone went off in flight mode: until then it can be confirmed.
    resume: Option<u64>,
    /// Flight mode was chosen and has not ended.
    pressed: bool,
    /// A call for help has ended it, whatever the switches still show.
    help: bool,
}

impl FlightMode {
    /// As Android does it: the radio comes on for a call for help and stays
    /// on. The next choice of the user about flight mode counts again.
    pub(crate) fn for_help(&mut self) {
        (self.help, self.resume, self.ims_since) = (true, None, None);
    }

    /// Before the first step, with what was written down before a restart.
    pub(crate) fn resume(&mut self, now_ns: u64) {
        self.resume = Some(now_ns.saturating_add(RESUME_NS));
    }

    /// Nobody may switch the radio on before this is settled.
    pub(crate) fn resuming(&self) -> bool {
        self.resume.is_some()
    }

    pub(crate) fn step(&mut self, s: Switches) -> Flight {
        if s.blocked != self.blocked {
            self.blocked = s.blocked;
            if s.blocked {
                self.blocked_at = Some(s.now_ns);
            }
        }
        // Switched off before this process started says nothing about when.
        if s.data_off && !self.data_off && self.seen {
            self.off_at = Some(s.now_ns);
            self.help = false;
        }
        self.help &= s.data_off;
        self.data_off = s.data_off;
        self.seen = true;
        let together = self
            .off_at
            .zip(self.blocked_at)
            .is_some_and(|(a, b)| a.abs_diff(b) < PAIR_NS);
        if self.resume.is_some_and(|until| s.now_ns >= until) || s.mobile == Some(true) {
            self.resume = None;
        }
        let resumed = self.resume.is_some() && s.mobile == Some(false);
        // Pressed is pressed: the user may switch Wi-Fi on again while IMS still
        // signs off and the radio has not gone yet.
        self.pressed = s.data_off && (self.pressed || together);
        let begins = self.pressed || resumed;
        let want = (s.data_off || resumed) && (s.radio_off || begins) && !self.help;
        if want != s.radio_off {
            self.follow = None;
            if want && s.ims_busy {
                let since = *self.ims_since.get_or_insert(s.now_ns);
                if s.now_ns.saturating_sub(since) < IMS_GRACE_NS {
                    return Flight::AwaitIms;
                }
            }
            return Flight::Primary { off: want };
        }
        self.ims_since = None;
        let Some((off, at)) = self.follow.filter(|&(_, at)| s.now_ns >= at) else {
            return Flight::Keep;
        };
        self.follow = None;
        if off != s.radio_off || s.now_ns - at >= FOLLOW_AGE_NS || !s.second_ready {
            return Flight::Keep;
        }
        Flight::Secondary { off }
    }

    /// The first SIM's radio was switched. The second follows once.
    pub(crate) fn switched(&mut self, off: bool, now_ns: u64) {
        (self.ims_since, self.resume) = (None, None);
        self.follow = Some((off, now_ns + FOLLOW_NS));
    }
}

// ---- a modem which has kept its radio off

/// The modem stores its own radio switch. A phone which Android left in
/// flight mode, or whose modem has never been switched on, starts with the
/// radio off although nobody here asked for that. With a card ready and no
/// search for this long, the radio is switched on once.
const ASLEEP_NS: u64 = 8_000_000_000;

#[derive(Default)]
pub(crate) struct Asleep {
    since: Option<u64>,
    done: bool,
    last: Option<(bool, bool, Option<bool>)>,
}

/// Whether the modem searches or is registered, None while that cannot be
/// read. `state` tells of SIM1 alone: "registered" is the mask of its domains,
/// "act" the radio technology, 255 while there is none and nothing is searched.
/// Without a card there, it says nothing about the radio, and SIM2 decides.
/// On 23.12. a phone with SIM2 alone had its radio switched "on" 9 s after the
/// start, which ended the data and the VoLTE client that were already there.
pub(crate) fn searching(
    state: &str,
    first: bool,
    second: Option<a22x_profile_native::Snapshot>,
) -> Option<bool> {
    if !first {
        return second.map(|s| {
            [s.cs(), s.ps()]
                .into_iter()
                .flatten()
                .any(|d| d.registered() || d.act != 255)
        });
    }
    let field = |key: &str| {
        state
            .split_ascii_whitespace()
            .find_map(|part| part.strip_prefix(key)?.parse::<u32>().ok())
    };
    Some(field("registered=")? != 0 || field("act=")? != 255)
}

impl Asleep {
    /// `searching` is None while the modem's state cannot be read.
    pub(crate) fn step(
        &mut self,
        wanted_off: bool,
        card: bool,
        searching: Option<bool>,
        now_ns: u64,
    ) -> bool {
        if self.done {
            return false;
        }
        match searching {
            Some(false) if card && !wanted_off => {
                let since = *self.since.get_or_insert(now_ns);
                now_ns.saturating_sub(since) >= ASLEEP_NS
            }
            Some(true) => {
                // It searches or is registered: its switch is on.
                self.done = true;
                false
            }
            _ => {
                self.since = None;
                false
            }
        }
    }

    /// Whether what the rule looks at has changed, for one journal line.
    pub(crate) fn seen(&mut self, view: (bool, bool, Option<bool>)) -> bool {
        !self.done && self.last.replace(view) != Some(view)
    }

    pub(crate) fn switched(&mut self, sent: bool, now_ns: u64) {
        self.done = sent;
        self.since = Some(now_ns);
    }

    /// The count is running: the service has to look again by itself, since
    /// a silent modem sends nothing that would wake it.
    pub(crate) fn waiting(&self) -> bool {
        !self.done && self.since.is_some()
    }
}

// ---- a card put into the first slot

const RESELECT_NS: u64 = 3 * SEC;

/// Whether a slot has a card. Nothing during initialisation or an
/// incomplete report.
pub(crate) fn present(report: &str, slot: &str) -> Option<bool> {
    let state = report
        .lines()
        .map(|line| line.split_ascii_whitespace().collect::<Vec<_>>())
        .find(|words| words.first() == Some(&slot))?;
    match *state.get(1)? {
        "CARD_NOT_PRESENT" | "CARD_ERROR" | "ABSENT" => Some(false),
        "READY" | "PIN_REQUIRED" | "PUK_REQUIRED" | "CARD_BLOCKED" | "SIM_LOCK_REQUIRED"
        | "LOCKED" => Some(true),
        other => other.starts_with("LOCK_").then_some(true),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Reselect {
    Keep,
    Off,
    On,
}

/// The modem keeps a refusal of LTE under the previous card. Its radio goes
/// off and on once, so that it selects a network for the new one. One for
/// each slot.
#[derive(Default)]
pub(crate) struct Tray {
    missing: bool,
    on_at: Option<u64>,
    /// A card which is gone for a moment after this switch was not pulled.
    settled_at: u64,
}

/// The radio of a slot is up and its card reported again long before.
const SETTLE_NS: u64 = 15 * SEC;

impl Tray {
    pub(crate) fn step(&mut self, card: Option<bool>, radio_off: bool, now_ns: u64) -> Reselect {
        if radio_off {
            // Flight mode has its own end.
            self.on_at = None;
        } else if self.on_at.is_some_and(|at| now_ns >= at) {
            return Reselect::On;
        }
        let Some(present) = card else {
            return Reselect::Keep;
        };
        if !present && (self.on_at.is_some() || now_ns < self.settled_at) {
            return Reselect::Keep;
        }
        let inserted = self.missing && present;
        self.missing = !present;
        if inserted && !radio_off && self.on_at.is_none() {
            Reselect::Off
        } else {
            Reselect::Keep
        }
    }

    pub(crate) fn switched(&mut self, step: Reselect, sent: bool, now_ns: u64) {
        if sent {
            self.settled_at = now_ns.saturating_add(SETTLE_NS);
        }
        self.on_at = match step {
            Reselect::Off if sent => Some(now_ns + RESELECT_NS),
            // The radio must not stay off because one command was refused.
            Reselect::On if !sent => Some(now_ns),
            _ => None,
        };
    }
}

/// The LTE profile of a card which was just put in, as soon as the card can
/// be read. The modem otherwise attaches with that of the card before: on
/// 23.12. LTE was refused 21 s later, the card came up on 2G and had its own
/// profile after 40 s. The stock firmware gives it 0.6 s after the card is
/// ready, before the search for a network. Any missing answer, and a card
/// which is registered already, take the ordinary way.
#[derive(Default)]
pub(crate) enum NewCard {
    #[default]
    Idle,
    /// Waits for the card, or for its code.
    Put,
    /// Its identity was asked for. Only a newer row is the answer.
    Asked { floor: u32, at: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NewCardStep {
    Keep,
    Ask,
    /// The digits of its network have to come after this row.
    Look(u32),
}

/// The answer comes within 10 ms.
const IDENTITY_NS: u64 = 1_500_000_000;

impl NewCard {
    pub(crate) fn step(&mut self, ready: bool, registered: bool, now_ns: u64) -> NewCardStep {
        match *self {
            Self::Idle => return NewCardStep::Keep,
            Self::Asked { at, .. } if now_ns.saturating_sub(at) >= IDENTITY_NS => {
                *self = Self::Idle
            }
            _ if registered => *self = Self::Idle,
            _ => (),
        }
        match *self {
            Self::Put if ready => NewCardStep::Ask,
            Self::Asked { floor, .. } => NewCardStep::Look(floor),
            _ => NewCardStep::Keep,
        }
    }

    pub(crate) fn put(&mut self) {
        *self = Self::Put;
    }

    pub(crate) fn asked(&mut self, floor: u32, at: u64) {
        *self = Self::Asked { floor, at };
    }

    pub(crate) fn done(&mut self) {
        *self = Self::Idle;
    }
}

/// Tells once that a card was put into the second slot.
#[derive(Default)]
pub(crate) struct Inserted {
    missing: bool,
}

impl Inserted {
    pub(crate) fn step(&mut self, card: Option<bool>) -> bool {
        let Some(present) = card else { return false };
        std::mem::replace(&mut self.missing, !present) && present
    }
}

// ---- messages and calls of SIM2

/// The network keeps a message back until the SIM says it is ready for
/// messages. Without this no message ever reached SIM2. Once per card, and
/// again on every new registration of it, at most every 30 s.
#[derive(Default)]
pub(crate) struct Ready {
    last: Option<(CardKey, u64)>,
    registered: bool,
    /// Registered again too soon. D18 dropped this one, and the network then
    /// kept the messages back until the next registration.
    again: bool,
    next: Option<Service>,
}

impl Ready {
    /// card: the present and registered second SIM.
    pub(crate) fn step(&mut self, card: Option<CardKey>, now_ns: u64) -> Option<Service> {
        const AGAIN_NS: u64 = 30 * SEC;
        let was = std::mem::replace(&mut self.registered, card.is_some());
        let Some(card) = card else {
            self.next = None;
            return None;
        };
        let due = match self.last.filter(|(key, _)| *key == card) {
            None => true,
            Some((_, at)) => {
                self.again |= !was;
                self.again && now_ns.saturating_sub(at) >= AGAIN_NS
            }
        };
        if due {
            self.again = false;
            self.last = Some((card, now_ns));
            self.next = Some(Service::Messages);
        }
        self.next
    }

    /// A refused write is tried again in the next turn.
    pub(crate) fn sent(&mut self, service: Service) {
        self.next = (service == Service::Messages).then_some(Service::Calls);
    }
}

// ---- PIN request of SIM2

const POLL_NS: u64 = 60_000_000;
const WINDOW_NS: u64 = 4 * SEC;
/// The kernel takes a request for 500 ms after its issue time.
const SUBMIT_NS: u64 = 400_000_000;

/// The kernel's request and result nodes of one card.
pub(crate) trait SettingsPort {
    fn now_ns(&self) -> u64;
    /// The same card is still present, unlocked and idle.
    fn alive(&mut self) -> bool;
    /// `Ok(false)`: certainly not sent. `Err`: unknown.
    fn write(&mut self, frame: &[u8]) -> Result<bool>;
    fn read(&mut self) -> Result<Vec<u8>>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Stage {
    Check,
    Change,
    Readback,
}

/// Turn the card's PIN request on or off: read it, change it with the code,
/// read it again. Only the second reading counts as success.
pub(crate) struct Facility {
    key: CardKey,
    target: bool,
    code: Option<Secret>,
    stage: Stage,
    issued: Option<u64>,
    first: u64,
    base: u64,
    next: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Progress {
    Wait,
    Done,
    Failed,
}

impl Facility {
    pub(crate) fn new(key: CardKey, target: bool, code: Secret, now_ns: u64) -> Self {
        Self {
            key,
            target,
            code: Some(code),
            stage: Stage::Check,
            issued: None,
            first: now_ns,
            base: 0,
            next: now_ns,
        }
    }

    pub(crate) fn key(&self) -> CardKey {
        self.key
    }

    /// The setting was certainly or possibly written.
    pub(crate) fn spent(&self) -> bool {
        self.code.is_none()
    }

    fn kind(&self) -> Kind {
        match (self.stage, self.target) {
            (Stage::Change, true) => Kind::Enabled,
            (Stage::Change, false) => Kind::Disabled,
            _ => Kind::Facility,
        }
    }

    fn frame(&self, issued: u64) -> Secret {
        let mut frame = Vec::with_capacity(64);
        let k = self.key;
        for word in [
            1,
            k.run_ns,
            k.epoch,
            k.card_event,
            issued,
            self.kind() as u64,
            self.base,
        ] {
            frame.extend_from_slice(&word.to_le_bytes());
        }
        if let (Stage::Change, Some(code)) = (self.stage, &self.code) {
            frame.extend_from_slice(code.bytes());
        }
        Secret(frame)
    }

    pub(crate) fn step(&mut self, port: &mut impl SettingsPort) -> Progress {
        let now = port.now_ns();
        if now < self.next {
            return Progress::Wait;
        }
        self.next = now + POLL_NS;
        match self.advance(port, now) {
            Ok(progress) => progress,
            Err(_) => Progress::Failed,
        }
    }

    fn advance(&mut self, port: &mut impl SettingsPort, now: u64) -> Result<Progress> {
        if !port.alive() {
            return Err(Error::Stale);
        }
        let Some(issued) = self.issued else {
            let sent = port.write(self.frame(now).bytes());
            if self.stage == Stage::Change && sent != Ok(false) {
                self.code = None;
            }
            if sent? {
                self.issued = Some(now);
            } else if now - self.first >= SUBMIT_NS {
                return Err(Error::Rejected);
            }
            return Ok(Progress::Wait);
        };
        let answer = match Receipt::parse(&port.read()?, self.key, issued, self.kind(), now)? {
            Receipt::Pending => {
                return if now - issued < WINDOW_NS {
                    Ok(Progress::Wait)
                } else {
                    Err(Error::Timeout)
                }
            }
            answer => answer,
        };
        let next = match (self.stage, answer) {
            (Stage::Check, Receipt::Facility { enabled, .. }) if enabled != self.target => {
                self.base = issued;
                Stage::Change
            }
            (Stage::Change, Receipt::Acknowledged { .. }) => {
                self.base = 0;
                Stage::Readback
            }
            (Stage::Readback, Receipt::Facility { enabled, .. }) if enabled == self.target => {
                return Ok(Progress::Done);
            }
            _ => return Err(Error::Rejected),
        };
        self.stage = next;
        self.issued = None;
        self.first = now;
        Ok(Progress::Wait)
    }
}

// ---- access point of the first SIM

/// The access point which the modem should use for SIM1's data.
#[derive(Clone, Eq, PartialEq)]
pub(crate) struct Wanted {
    pub kind: u8,
    pub name: String,
    pub user: String,
    pub password: String,
}

const APN_REPEAT_NS: u64 = 60 * SEC;
/// With this many changes in one run of the modem no session is renewed.
const RENEWALS: u32 = 3;

fn protocol(kind: u8) -> Option<&'static str> {
    Some(match kind {
        2 => "ip",
        5 => "ipv6",
        6 => "ipv4v6",
        _ => return None,
    })
}

fn word(text: &str, longest: usize) -> bool {
    (1..=longest).contains(&text.len()) && text.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

impl Wanted {
    /// /etc/a22x/apn: "ipv4v6 name" or "ipv4v6 name user password", with "-"
    /// for an empty field. It replaces the automatic choice, also when it
    /// is malformed.
    pub(crate) fn manual(text: &str) -> Option<Self> {
        let words: Vec<_> = text.split_ascii_whitespace().collect();
        let (kind, name, user, password) = match words[..] {
            [kind, name] => (kind, name, "-", "-"),
            [kind, name, user, password] => (kind, name, user, password),
            _ => return None,
        };
        let kind = match kind {
            "ip" => 2,
            "ipv6" => 5,
            "ipv4v6" => 6,
            _ => return None,
        };
        let field = |text: &str| {
            if text == "-" {
                String::new()
            } else {
                text.into()
            }
        };
        Self {
            kind,
            name: name.into(),
            user: field(user),
            password: field(password),
        }
        .checked()
    }

    pub(crate) fn checked(self) -> Option<Self> {
        let credential = |text: &str| text.is_empty() || word(text, 63) && text != "-";
        (protocol(self.kind).is_some()
            && word(&self.name, 99)
            && credential(&self.user)
            && credential(&self.password))
        .then_some(self)
    }

    /// Both address families are wanted.
    pub(crate) fn dual(&self) -> bool {
        self.kind == 6
    }

    pub(crate) fn line(&self, reopen: bool) -> Option<String> {
        let field = |text: &str| if text.is_empty() { "-" } else { text }.to_owned();
        Some(format!(
            "{} {} {} {}{}",
            protocol(self.kind)?,
            self.name,
            field(&self.user),
            field(&self.password),
            if reopen { " reopen" } else { "" }
        ))
    }
}

/// The module's own record. Lengths stand in for the credentials.
struct Current<'a>(Vec<(&'a str, &'a str)>);

impl<'a> Current<'a> {
    fn parse(text: &'a str) -> Option<Self> {
        let row: Vec<_> = text
            .split_ascii_whitespace()
            .filter_map(|word| word.split_once('='))
            .collect();
        (!row.is_empty() && row.len() <= 32).then_some(Self(row))
    }

    fn get(&self, key: &str) -> Option<&'a str> {
        self.0.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
    }

    fn kind(&self) -> Option<u8> {
        let text = self.get("type")?;
        u8::from_str_radix(text.strip_prefix("0x").unwrap_or(text), 16).ok()
    }

    fn same(&self, want: &Wanted) -> bool {
        let length = |key| self.get(key).and_then(|v| v.parse::<usize>().ok());
        self.kind() == Some(want.kind)
            && self.get("apn") == Some(&want.name)
            && length("user_len") == Some(want.user.len())
            && length("pass_len") == Some(want.password.len())
    }

    fn revision(&self) -> Option<u32> {
        let text = self.get("set")?;
        (self.get("epoch").is_none()
            && (1..=10).contains(&text.len())
            && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
        .filter(|n| *n < u32::MAX)
    }

    /// Exactly our own anonymous dual-stack change, applied and idle.
    fn applied(&self, name: &str, revision: u32) -> bool {
        self.revision() == Some(revision)
            && self.get("apn") == Some(name)
            && [
                ("pending", "0"),
                ("reopen", "0"),
                ("auth", "0x00"),
                ("type", "0x06"),
                ("user_len", "0"),
                ("pass_len", "0"),
            ]
            .iter()
            .all(|(k, v)| self.get(k) == Some(v))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Lte {
    /// Nothing to do, or the SIM is already on LTE.
    Done,
    /// The line is busy or the modem has just started.
    Wait,
    /// A settled 2G or 3G registration, from which a new profile leads to LTE.
    Ready,
}

/// Initial attach policy at the time of this data observation.
pub(crate) struct AttachState {
    pub(crate) body: bool,
    pub(crate) lte: Lte,
}

pub(crate) enum ApnStep {
    Keep,
    Write(Secret),
    /// The first attach may now use the same access point. Once per change.
    Attach,
}

#[derive(Default)]
pub(crate) struct AccessPoint {
    written: Option<(String, u64)>,
    attach: Option<(String, String, u32)>,
    /// Since when SIM1 has no address although no access point was named.
    without: Option<u64>,
}

/// One attach profile for each card of SIM1 which stays on 2G or 3G.
///
/// The modem attaches with the profile it got last, which is none after a
/// start and that of another card after a change. Networks refuse LTE for a
/// wrong one. Samsung's RIL sends one with every card; here a card which
/// reaches LTE by itself is left alone.
pub(crate) struct CardAttach<Card> {
    card: Option<Card>,
    since: Option<u64>,
    given: bool,
}

impl<Card> Default for CardAttach<Card> {
    fn default() -> Self {
        Self {
            card: None,
            since: None,
            given: false,
        }
    }
}

impl<Card: Copy + PartialEq> CardAttach<Card> {
    pub(crate) fn due(&mut self, card: Card, ready: bool, now_ns: u64) -> bool {
        if self.card != Some(card) {
            *self = Self {
                card: Some(card),
                since: None,
                given: false,
            };
        }
        if self.given || !ready {
            self.since = None;
            return false;
        }
        now_ns.saturating_sub(*self.since.get_or_insert(now_ns)) >= SETTLED_NS
    }

    pub(crate) fn sent(&mut self) {
        self.given = true;
    }
}

/// An older network has to hold this long before LTE is asked for.
const SETTLED_NS: u64 = 5 * SEC;

/// How long the network may take to give its own default access point.
const DEFAULT_NS: u64 = 5 * SEC;

impl AccessPoint {
    /// The module names no access point at its start, and the network then
    /// gives the default one of the card. Naming another one afterwards can
    /// be refused, so the catalogue is only for a card that gets no address.
    /// `selected` tells whether the mobile data belong to SIM1.
    pub(crate) fn default_stands(
        &mut self,
        current: &str,
        selected: bool,
        session: bool,
        now_ns: u64,
    ) -> bool {
        let blank = Current::parse(current).is_some_and(|row| row.get("apn") == Some(""));
        if !blank || !selected || session {
            self.without = None;
            return blank;
        }
        now_ns.saturating_sub(*self.without.get_or_insert(now_ns)) < DEFAULT_NS
    }

    /// `body` tells whether an LTE profile exists for this network.
    pub(crate) fn step(
        &mut self,
        home: &str,
        want: Option<&Wanted>,
        current: &str,
        session: bool,
        attach: AttachState,
        now_ns: u64,
    ) -> ApnStep {
        let AttachState { body, lte } = attach;
        let Some(want) = want else {
            self.attach = None;
            return ApnStep::Keep;
        };
        let Some(row) = Current::parse(current) else {
            return ApnStep::Keep;
        };
        if row.get("pending") == Some("1") {
            return ApnStep::Keep;
        }
        if row.same(want) {
            let Some((network, name, revision)) = &self.attach else {
                return ApnStep::Keep;
            };
            if network != home || !row.applied(name, *revision) || !body || lte == Lte::Done {
                self.attach = None;
                return ApnStep::Keep;
            }
            if lte == Lte::Wait {
                return ApnStep::Keep;
            }
            self.attach = None;
            return ApnStep::Attach;
        }
        self.attach = None;
        let Some(line) = want.line(session) else {
            return ApnStep::Keep;
        };
        // The same change again at most once a minute, also when refused.
        if self
            .written
            .as_ref()
            .is_some_and(|(old, at)| *old == line && now_ns.saturating_sub(*at) < APN_REPEAT_NS)
        {
            return ApnStep::Keep;
        }
        if body {
            self.attach = row
                .revision()
                .map(|n| (home.to_owned(), want.name.clone(), n + 1));
        }
        let secret = Secret(line.clone().into_bytes());
        self.written = Some((line, now_ns));
        ApnStep::Write(secret)
    }

    /// The same access point again for an open session which carries nothing.
    /// It never leads to an attach profile. Another name in the module is
    /// not for this place: `step` changes that one.
    pub(crate) fn renew(
        &mut self,
        want: Option<&Wanted>,
        current: &str,
        counted: bool,
        now_ns: u64,
    ) -> Option<Secret> {
        let (want, row) = (want?, Current::parse(current)?);
        let idle = ["pending", "reopen"]
            .iter()
            .all(|key| row.get(key) == Some("0"));
        // The module counts every change since its start. That count ends the
        // repeats also when this service was restarted in between. A newer
        // module counts them from the last change of the SIM (`counted`).
        if !idle
            || row.revision().is_none_or(|n| n >= RENEWALS && !counted)
            || !(row.get("apn") == Some("") || row.same(want))
        {
            return None;
        }
        let line = want.line(true)?;
        self.attach = None;
        self.written = Some((line.clone(), now_ns));
        Some(Secret(line.into_bytes()))
    }

    /// Only a change which the module took may lead to an attach profile.
    pub(crate) fn refused(&mut self) {
        self.attach = None;
    }
}

/// D18's conditions on the modem's state record.
pub(crate) fn lte(state: &str, now_ms: u64) -> Lte {
    let get = |key: &str| {
        state
            .split_ascii_whitespace()
            .filter_map(|w| w.split_once('='))
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v)
    };
    let started = get("t_first").and_then(|v| v.parse::<u64>().ok());
    if started.is_none_or(|t| t == 0 || now_ms < t + 16_000) {
        return Lte::Wait;
    }
    let registered = matches!(get("state"), Some("2" | "6"));
    let mask = get("registered").and_then(|v| v.parse::<u32>().ok());
    if registered && get("act") == Some("33") && mask.is_some_and(|m| m & 8 != 0) {
        return Lte::Done;
    }
    if registered
        && matches!(get("act"), Some("1" | "2" | "3"))
        // A network can take the calls of a card and refuse its data, and
        // an internet session may not come on 2G. Neither is a reason to
        // stay there. Only a session just being opened is left alone.
        && mask.is_some_and(|m| m & 12 != 0)
        && matches!(get("pdn"), Some("0" | "5"))
        && ["blocked", "stop", "finished", "error", "sms_bad"]
            .iter()
            .all(|k| get(k) == Some("0"))
        && get("sms_seen").is_some()
        && get("sms_seen") == get("sms_acked")
    {
        Lte::Ready
    } else {
        Lte::Wait
    }
}

// ---- unlocking

/// How long the card may take to become ready after a code.
pub(crate) const PRIMARY_UNLOCK_NS: u64 = 8 * SEC;
pub(crate) const SECONDARY_UNLOCK_NS: u64 = 10 * SEC;

/// Lock codes of ModemManager.
pub(crate) const READY: u32 = 1;
pub(crate) const PIN: u32 = 2;
pub(crate) const PUK: u32 = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Unlock {
    Wait,
    Done,
    StillLocked,
}

/// The module passes no verdict on. The lock which the card reports next is
/// the answer.
pub(crate) fn unlocked(lock: Option<u32>, since: u64, now: u64, limit: u64) -> Unlock {
    if lock == Some(READY) {
        Unlock::Done
    } else if now.saturating_sub(since) >= limit {
        Unlock::StillLocked
    } else {
        Unlock::Wait
    }
}

#[cfg(test)]
#[path = "controls_tests.rs"]
mod tests;
