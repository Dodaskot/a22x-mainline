// SPDX-License-Identifier: GPL-2.0-or-later
//! Wi-Fi calling of both lines: which card may use it, the current uplink,
//! the address of the operator's ePDG there, and one path per line. The
//! access selector decides, with the evidence which this module collects.
//!
//! Flight mode ends the cellular registration, not this one, and so does the
//! VoLTE switch of a line, which leaves the other line and the mobile network
//! as they are. A line is only moved here while it has positively no cellular
//! IMS, and falls back to the cellular owner with the end of its path. The two lines share nothing but
//! the uplink.
//!
//! A line stays here with a client of its own while somebody in the session
//! of the user can carry the sound of its calls. Without that it registers
//! once, withdraws, and says how far it has come.
use super::{
    access_cut::{self, Evidence, Policy},
    air::{self, Air, Order},
    probe::{Outcome, Probe},
    swu::Carrier,
    Binding, Home, Process, Slot,
};
#[cfg(all(feature = "swu", not(test)))]
use crate::wifi_awake::{Line, Mapping};
use crate::wifi_sound::Voice;
use a22x_carrier_profile::{ApnType, Ip, Profile, Proof};
use a22x_ims_access::{
    swu::{card, Basis, Disclosure, End, Outer, Path, Settings, Trust, Versions},
    Clock, Entropy, Modem, Net, Query, Reply,
};
use a22x_ims_line_native::{
    access::{
        lifecycle::{Services, Usage, WifiProfile},
        Calls, Sample, Selector, Ticket, Uplink as Network,
    },
    Scope,
};
use a22x_ims_runtime::service::dispatch::cp;
use a22x_telephony::subscription::{Line as View, LineState};
use a22x_wifi_line::{
    cards::{Cards, Choice, Key},
    resolve::Failure,
    uplink::{Host, Link, Observer, Uplink, Wifi},
};
use dbus::Message;
use std::{
    io,
    net::IpAddr,
    num::{NonZeroU32, NonZeroU64},
    os::fd::RawFd,
    path::PathBuf,
    rc::Rc,
};

const SECOND: u64 = 1_000_000_000;
/// How old the strength of the Wi-Fi may be during a call.
const CALL_NS: u64 = 5 * SECOND;
/// A process which fails so often in one call cannot carry it.
const RESUMES: u8 = 10;
const ASK_NS: u64 = 3 * SECOND;
/// After the start of the phone LTE can take this long to come.
const ABSENT_NS: u64 = 30 * SECOND;
/// A line which has had LTE and is without it for this long is not only
/// between two cells. An older network then does not keep it from Wi-Fi: the
/// order is VoLTE, Wi-Fi, circuit.
const LOST_NS: u64 = 10 * SECOND;
/// A registration over Wi-Fi goes back to LTE when LTE has stayed for this
/// long, so that the edge of a cell does not send it to and fro.
const RETURN_NS: u64 = 15 * SECOND;
/// LTE is there, but the operator refuses VoLTE or does not answer. A slow
/// first registration has taken up to 51 s.
const DUMB_NS: u64 = 90 * SECOND;
/// For so long nothing is expected of VoLTE after that. An LTE which comes
/// later gets another chance.
const DUMB_REST_NS: u64 = 1800 * SECOND;
/// After the cellular client. The network still clears its connection then,
/// and takes the new one down with it: on 23 and 24 December the ePDG closed
/// the first tunnel 0.06 to 0.8 s after it was up, on both cards, and a later
/// one stood.
const SETTLE_NS: u64 = 4 * SECOND;
const SAMPLE_NS: u64 = SECOND;
const CONNECT_NS: u64 = 40 * SECOND;
/// A session which starts anew is back by then.
const SOUNDLESS_NS: u64 = 30 * SECOND;
/// Pauses after an attempt which nobody has refused.
const PAUSES: [u64; 4] = [30 * SECOND, 120 * SECOND, 600 * SECOND, 1800 * SECOND];

/// The same for a path which its line was using. An ePDG can close a path
/// right after it was opened, while the network still clears the former one.
const AGAIN: [u64; 5] = [
    3 * SECOND,
    15 * SECOND,
    60 * SECOND,
    600 * SECOND,
    1800 * SECOND,
];
/// A registration which has stood for this long ends a row of failures.
const STOOD_NS: u64 = 300 * SECOND;

/// Answers of the name service. Some once, at the end.
pub(super) trait Names {
    fn fd(&self) -> Option<RawFd>;
    fn deadline(&self) -> u64;
    fn poll(&mut self, now: u64) -> Option<Result<Vec<IpAddr>, Failure>>;
}

impl Names for a22x_wifi_line::resolve::Lookup {
    fn fd(&self) -> Option<RawFd> {
        self.fd()
    }
    fn deadline(&self) -> u64 {
        self.deadline_ns()
    }
    fn poll(&mut self, now: u64) -> Option<Result<Vec<IpAddr>, Failure>> {
        self.poll(now)
    }
}

/// Everything outside of this module. Both lines have their own modem port.
pub(super) trait World: Host {
    fn modem(&mut self, owner: Binding, run: &mut dyn FnMut(&mut dyn Modem));
    fn names(&mut self, name: &str, link: &Uplink, now: u64) -> Box<dyn Names>;
    fn outer(&mut self, index: NonZeroU32, gateway: IpAddr) -> io::Result<Box<dyn Outer>>;
    fn entropy(&mut self) -> io::Result<Box<dyn Entropy>>;
    fn trust(&mut self) -> io::Result<Rc<dyn Trust>>;
    /// Of the operator of this card. The default profile without one.
    fn terms(&mut self, owner: Binding, home: Home) -> Option<Terms>;
}

/// One line in one turn of the service.
#[derive(Clone, Copy)]
pub(super) struct Cut {
    pub(super) view: View,
    pub(super) home: Option<Home>,
    pub(super) process: Option<Process>,
    /// The owner and worker of the cellular client.
    pub(super) running: Option<(Binding, u64)>,
    /// Nothing of a cellular client is left, not even its withdrawal.
    pub(super) idle: bool,
    /// The user has switched the mobile radio off.
    pub(super) flight: bool,
    /// The user wants no IMS over the mobile network on this line.
    pub(super) barred: bool,
    /// The phone is on LTE or 5G with this card, which IMS needs.
    pub(super) packet: bool,
    /// What is left of the cellular client, for the journal.
    pub(super) waits: Option<&'static str>,
}

/// What the operator of a line has for the way over Wi-Fi.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct Terms {
    /// The host name of its ePDG.
    pub(super) name: String,
    pub(super) apn: String,
    pub(super) opaque: bool,
    pub(super) versions: Versions,
    pub(super) proxies: Option<(u16, u16)>,
    pub(super) groups: Vec<u16>,
    pub(super) basis: Basis,
}

impl Terms {
    /// None: no network code of a home network.
    pub(super) fn new(profile: &Profile, home: Home) -> Option<Self> {
        Some(Self {
            name: profile.wifi_gateway.of(home.as_str())?,
            apn: profile.wifi_apn.name().into(),
            opaque: profile.wifi_apn_type == ApnType::Opaque,
            versions: match profile.wifi_ip {
                Ip::V4 => Versions::Four,
                Ip::V6 => Versions::Six,
                // Whoever has both asks for both (TS 24.302 7.2.2.1).
                Ip::Both | Ip::Any => Versions::Both,
            },
            basis: match profile.wifi_proof {
                Proof::Certificate => Basis::Certificate,
                Proof::Eap => Basis::Eap,
            },
            proxies: profile.wifi_pcscf.0,
            groups: profile.wifi_groups.iter().map(|g| g.number()).collect(),
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum State {
    #[default]
    Off,
    /// Allowed, but nobody has asked for an attempt since the start.
    Resting,
    /// Allowed, and this is what it waits for.
    NoUplink,
    /// There is a Wi-Fi, but without the Internet.
    NoInternet,
    Cellular,
    /// Allowed, but not in the network of another operator.
    Roaming,
    /// This operator proves itself without a certificate, and the user has
    /// not allowed that the number of the card goes out before.
    Consent,
    Looking,
    Connecting,
    Connected,
    /// The line is registered this way, and can call and be called.
    Registered,
    /// The operator has granted a registration, which is withdrawn again.
    Proven,
    NoSound,
    Unresolved(Failure),
    NoTrust,
    Path(End),
    Registrar(Outcome),
}

impl State {
    /// Fixed words and public codes only.
    pub(super) fn label(self) -> String {
        match self {
            Self::Off => "off".into(),
            Self::Resting => "resting".into(),
            Self::NoUplink => "no-wifi".into(),
            Self::NoInternet => "no-internet".into(),
            Self::Cellular => "cellular".into(),
            Self::Roaming => "roaming".into(),
            Self::Consent => "needs-early-identity".into(),
            Self::Looking => "looking".into(),
            Self::Connecting => "connecting".into(),
            Self::Connected => "connected".into(),
            Self::Registered => "registered".into(),
            Self::Proven => "proven".into(),
            Self::NoSound => "no-sound".into(),
            Self::Unresolved(f) => format!("dns-{f:?}").to_lowercase(),
            Self::NoTrust => "no-anchors".into(),
            Self::Path(end @ End::Refused(code)) => match end.reason() {
                Some(reason) => format!("epdg-refused-{code}-{reason}"),
                None => format!("epdg-refused-{code}"),
            },
            Self::Path(End::Group(id)) => format!("epdg-needs-group-{id}"),
            Self::Path(End::Certificate(d)) => format!("certificate-{d:?}").to_lowercase(),
            Self::Path(end) => format!("epdg-{end:?}").to_lowercase(),
            Self::Registrar(Outcome::Refused(code)) => format!("sip-refused-{code}"),
            Self::Registrar(o) => format!("sip-{o:?}").to_lowercase(),
        }
    }
}

enum Name {
    Unknown,
    Asked(u64),
    Known(Key),
}

struct Address {
    epoch: NonZeroU64,
    all: Vec<IpAddr>,
    next: usize,
}

/// What follows the last attempt.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    Now,
    At(u64),
    /// Not on this uplink, or not before the user asks again.
    Uplink(NonZeroU64),
    Never,
}

/// When an allowed line tries it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Attempts {
    /// While nobody can carry the sound of a call, one for every choice of
    /// the user, whatever its end. With sound as below, also after a start
    /// of the phone and for a card which was allowed before.
    Asked,
    /// Whenever the line needs it, as a service does. Only once there is
    /// a media path.
    #[cfg_attr(not(test), allow(dead_code))]
    Needed,
}

/// A client which stays on the path of its line.
struct Service {
    scope: Scope,
    since_ns: u64,
    /// The selector knows of the registration.
    told: bool,
    /// Since when, for the present registration, and whether there was one.
    registered_ns: Option<u64>,
    ever: bool,
    soundless_ns: Option<u64>,
    /// Until the client has taken it.
    offer: Option<Offer>,
}

pub(super) struct Offer {
    pub(super) home: Home,
    pub(super) air: air::Shared,
    pub(super) net: Box<dyn Net>,
    /// The access point, in place of a serving cell.
    pub(super) node: [u8; 6],
}

struct Seat {
    owner: Option<Binding>,
    name: Name,
    /// A choice of the user, until the card is known.
    wish: Option<Choice>,
    /// The same for the permission while roaming.
    wish_roaming: Option<bool>,
    wish_first: Option<bool>,
    /// The cellular client leaves for Wi-Fi, which is ready.
    yields: bool,
    /// The present uplink, and since when it is fit for calls.
    fit: Option<(NonZeroU64, u64)>,
    absent_ns: Option<u64>,
    /// It had a cellular client before.
    cell: bool,
    /// Since when it is without LTE, or has it again.
    lost_ns: Option<u64>,
    back_ns: Option<u64>,
    /// It had LTE at some time.
    seen: bool,
    /// Since when it has LTE and no registration there.
    dumb_ns: Option<u64>,
    /// When LTE was found to be of no use for calls.
    gave_up_ns: Option<u64>,
    /// The next moment at which one of these times is over.
    due_ns: Option<u64>,
    looking: Option<(NonZeroU64, Box<dyn Names>)>,
    /// The ones with which the name was looked up.
    terms: Option<Terms>,
    address: Option<Address>,
    permit: NonZeroU64,
    next: Next,
    /// Nothing but the missing sound has kept it from an attempt so far.
    fresh: bool,
    failed: usize,
    ticket: Option<Ticket>,
    probe: Option<Probe>,
    outcome: Option<Outcome>,
    service: Option<Service>,
    state: State,
    waits: Option<&'static str>,
    /// Of the last path: a certificate or only EAP-AKA, and its answer.
    certified: Option<bool>,
    answer: String,
}

impl Seat {
    fn new(attempts: Attempts) -> Self {
        Self {
            owner: None,
            name: Name::Unknown,
            wish: None,
            wish_roaming: None,
            wish_first: None,
            yields: false,
            fit: None,
            absent_ns: None,
            cell: false,
            lost_ns: None,
            back_ns: None,
            seen: false,
            dumb_ns: None,
            gave_up_ns: None,
            due_ns: None,
            looking: None,
            terms: None,
            address: None,
            permit: NonZeroU64::MIN,
            next: match attempts {
                Attempts::Asked => Next::Never,
                Attempts::Needed => Next::Now,
            },
            fresh: true,
            failed: 0,
            ticket: None,
            probe: None,
            outcome: None,
            service: None,
            state: State::Off,
            waits: None,
            certified: None,
            answer: String::new(),
        }
    }

    /// Everything about a card, but never a permit number again.
    fn vacate(&mut self, attempts: Attempts) {
        let permit = self.permit.saturating_add(1);
        *self = Self {
            permit,
            ..Self::new(attempts)
        };
    }

    fn renew(&mut self) {
        self.permit = self.permit.saturating_add(1);
        self.next = Next::Now;
        self.fresh = false;
    }
}

pub(super) struct Provider {
    dir: PathBuf,
    cards: Option<Cards>,
    observer: Option<Observer>,
    trust: Option<Rc<dyn Trust>>,
    selector: Selector,
    carrier: Carrier,
    seats: [Seat; 2],
    epoch: u64,
    attempts: Attempts,
    /// Somebody can carry the sound of a call.
    sound: bool,
    /// The line whose call has the sound now.
    plays: Option<Slot>,
    /// Its terms, for another process when this one is lost.
    terms: Option<cp::Sound>,
    /// How often the call has gone on with another one, and when that one
    /// could not play last: its sound server may just be starting as well.
    resumed: u8,
    refused: Option<std::time::Instant>,
}

/// No SIM is asked for a packet of a standing tunnel.
#[cfg_attr(test, allow(dead_code))]
struct Nobody;

impl Modem for Nobody {
    fn submit(&mut self, _: &Query<'_>) -> Result<bool, a22x_ims_access::Fault> {
        Ok(false)
    }
    fn reply(&mut self, _: Reply) -> Option<a22x_ims_access::Sensitive> {
        None
    }
    fn equipment(&mut self) -> Result<a22x_ims_access::Receipt, a22x_ims_access::Fault> {
        Err(a22x_ims_access::Fault::Lost)
    }
    fn radio(
        &mut self,
    ) -> Result<a22x_ims_access::RadioGeneration, a22x_ims_access::EquipmentError> {
        Err(a22x_ims_access::EquipmentError::Unavailable)
    }
}

fn owned(cuts: &[Option<Cut>; 2], slot: Slot) -> Option<Cut> {
    cuts[slot as usize].filter(|c| c.view.owner.slot == slot && c.view.owner.generation != 0)
}

impl Provider {
    /// run is new for every service run. A file which cannot be trusted
    /// allows no card, and the next choice of the user replaces it.
    pub(super) fn new(dir: PathBuf, uid: u32, run: NonZeroU64, attempts: Attempts) -> Self {
        Self {
            cards: Cards::load(&dir, uid).ok().flatten(),
            dir,
            observer: None,
            trust: None,
            selector: Selector::new(run),
            carrier: Carrier::default(),
            seats: [Seat::new(attempts), Seat::new(attempts)],
            epoch: 0,
            attempts,
            sound: false,
            plays: None,
            terms: None,
            resumed: 0,
            refused: None,
        }
    }

    pub(super) fn fds(&self) -> Vec<RawFd> {
        let mut fds = self.carrier.fds();
        fds.extend(self.observer.as_ref().and_then(Observer::fd));
        for seat in &self.seats {
            fds.extend(seat.looking.as_ref().and_then(|(_, l)| l.fd()));
            fds.extend(seat.probe.iter().flat_map(Probe::fds));
        }
        fds
    }

    /// None while no card is allowed: this module then costs nothing.
    pub(super) fn deadline(&self) -> Option<u64> {
        let seats = self.seats.iter().flat_map(|s| {
            let asked = match s.name {
                Name::Asked(until) => Some(until.min(until - ASK_NS + SECOND / 50)),
                _ => None,
            };
            let pause = match s.next {
                Next::At(at) => Some(at),
                _ => None,
            };
            [
                asked,
                s.due_ns.filter(|_| self.allowed(s)),
                pause.filter(|_| self.allowed(s)),
                s.looking.as_ref().map(|(_, l)| l.deadline()),
                s.probe.as_ref().map(Probe::deadline),
            ]
        });
        seats
            .flatten()
            .chain(self.carrier.deadline())
            .chain(self.observer.as_ref().map(Observer::deadline_ns))
            .min()
    }

    fn chosen(&self, seat: &Seat) -> Choice {
        match (&seat.name, &self.cards) {
            (Name::Known(key), Some(cards)) => cards.choice(key),
            _ => Choice::Off,
        }
    }

    fn allowed(&self, seat: &Seat) -> bool {
        self.chosen(seat) != Choice::Off
    }

    #[cfg(test)]
    pub(super) fn state(&self, slot: Slot) -> State {
        self.seats[slot as usize].state
    }

    /// The choice and the state of a line.
    #[cfg(test)]
    pub(super) fn seen(&self, slot: Slot) -> (Option<Choice>, State) {
        let seat = &self.seats[slot as usize];
        let known = seat.owner.and_then(|owner| self.choice(owner));
        (known.map(|(choice, _)| choice), seat.state)
    }

    /// How the ePDG of the last attempt has proven itself.
    pub(super) fn proof(&self, slot: Slot) -> &'static str {
        match self.seats[slot as usize].certified {
            Some(true) => "certificate",
            Some(false) => "eap",
            None => "",
        }
    }

    /// One line for the journal. No value of an exchange is part of it.
    pub(super) fn told(&self, slot: Slot) -> String {
        let seat = &self.seats[slot as usize];
        let mut out = seat.state.label();
        match (seat.state, seat.waits) {
            (State::Cellular | State::NoUplink | State::NoInternet, Some(part)) => {
                out += &format!(", waits for the cellular {part}");
            }
            (
                State::Connected
                | State::Registered
                | State::Proven
                | State::Path(_)
                | State::Registrar(_),
                _,
            ) => {
                if !self.proof(slot).is_empty() {
                    out += &format!(", proof {}", self.proof(slot));
                }
                if !seat.answer.is_empty() {
                    out += &format!(", answer {}", seat.answer);
                }
            }
            _ => {}
        }
        if matches!(seat.next, Next::At(_)) && self.allowed(seat) {
            out += ", tries again";
        }
        out
    }

    /// The line has a registration here which stays.
    pub(super) fn registered(&self, slot: Slot) -> bool {
        // An ended path still has its word until its client has left.
        self.seats[slot as usize].state == State::Registered && self.carrier.ended(slot).is_none()
    }

    /// The tunnels, for the sleep of the phone.
    #[cfg(all(feature = "swu", not(test)))]
    pub(super) fn awake(&self) -> [Option<Line>; 2] {
        Slot::ALL.map(|slot| {
            let (index, s) = self.carrier.standing(slot)?;
            Some(Line {
                registered: self.registered(slot),
                mapping: s.ends.map(|(own, gateway)| Mapping {
                    index: index.get(),
                    own,
                    gateway,
                }),
                sent_ns: s.sent_ns,
                heard_ns: s.heard_ns,
                duty_ns: s.duty_ns,
            })
        })
    }

    /// When the line tries it again by itself.
    pub(super) fn next_try(&self, slot: Slot) -> Option<u64> {
        let seat = &self.seats[slot as usize];
        match seat.next {
            Next::At(at) if self.allowed(seat) && !self.holds(slot) => Some(at),
            _ => None,
        }
    }

    /// Of the access point which carries the calls, in percent.
    #[cfg_attr(test, allow(dead_code))]
    pub(super) fn strength(&self) -> Option<u8> {
        self.observer.as_ref()?.strength()
    }

    /// A call of this line has its sound here.
    pub(super) fn call(&self, slot: Slot) -> bool {
        self.plays == Some(slot)
    }

    /// The line would come here at once, but for the cellular client.
    #[cfg_attr(test, allow(dead_code))]
    pub(super) fn waits(&self, slot: Slot) -> bool {
        self.seats[slot as usize].waits.is_some()
    }

    /// The path of a line for its client, once.
    pub(super) fn offer(&mut self, slot: Slot) -> Option<Offer> {
        self.seats[slot as usize].service.as_mut()?.offer.take()
    }

    /// For a client which starts again on the same path.
    #[cfg_attr(test, allow(dead_code))]
    pub(super) fn net(&self, slot: Slot) -> Option<Box<dyn Net>> {
        self.carrier.net(slot)
    }

    /// Only packets, between two turns. The SIM is asked in a turn.
    #[cfg_attr(test, allow(dead_code))]
    pub(super) fn carry(&mut self, now: u64) {
        for slot in Slot::ALL {
            self.carrier.poll(slot, now, &mut Nobody);
        }
    }

    /// The orders of both clients for the sound, after their turn.
    pub(super) fn play(&mut self, voice: &mut Voice) {
        self.sound = voice.ready();
        for slot in Slot::ALL {
            let Some(guest) = self.carrier.guest(slot).cloned() else {
                if self.plays == Some(slot) {
                    voice.stop();
                    self.plays = None;
                }
                continue;
            };
            let mut air = guest.borrow_mut();
            air.sound = self.sound;
            while let Some(order) = air.orders.pop_front() {
                if self.plays.is_none_or(|s| s == slot) {
                    voice.stop();
                    self.plays = None;
                    (self.resumed, self.refused) = (0, None);
                }
                let Order::Start(sound) = order else { continue };
                // The sound belongs to one call. The other line has it.
                let free = self.plays.is_none();
                let ports = free.then(|| self.carrier.media(slot, cp::RTP, sound.remote));
                let began = match ports {
                    Some(Ok(ports)) => voice.start(&sound, ports),
                    _ => false,
                };
                if began {
                    self.plays = Some(slot);
                    self.terms = Some(sound);
                } else {
                    air.verdict = Some(false);
                }
            }
            if self.plays != Some(slot) {
                continue;
            }
            // Nobody waits for the word about a call which goes on.
            let refused = match voice.result() {
                word if self.resumed == 0 => {
                    air.verdict = word.or(air.verdict);
                    word == Some(false)
                }
                Some(false) => {
                    self.refused = Some(std::time::Instant::now());
                    false
                }
                _ => false,
            };
            let rests = |at: std::time::Instant| at.elapsed().as_secs() < 1;
            if voice.plays() || self.refused.is_some_and(rests) {
                continue;
            }
            if refused || self.resumed == RESUMES {
                self.plays = None;
            } else if voice.ready() {
                // The process has ended in the middle of the call, and the
                // session has started another one.
                self.resumed += 1;
                let peer = self
                    .terms
                    .map(|t| (t, self.carrier.media(slot, cp::RTP, t.remote)));
                if let Some((terms, Ok(ports))) = peer {
                    voice.resume(&terms, ports);
                }
            }
        }
    }

    /// True while this line has a path. A cellular client waits for its end,
    /// as both would ask the same SIM.
    pub(super) fn holds(&self, slot: Slot) -> bool {
        self.carrier.owner(slot).is_some()
    }

    /// None while the card of this line is not known yet.
    pub(super) fn choice(&self, owner: Binding) -> Option<(Choice, State)> {
        let seat = &self.seats[owner.slot as usize];
        if seat.owner != Some(owner) {
            return None;
        }
        let empty = self.cards.as_ref().is_none_or(Cards::is_empty);
        let open = seat.wish.is_some() || seat.wish_roaming.is_some();
        if !open && (empty || matches!(seat.name, Name::Known(_))) {
            Some((self.chosen(seat), seat.state))
        } else {
            None
        }
    }

    /// Remember it for the card in this line. The same choice again starts
    /// a new attempt.
    pub(super) fn choose(&mut self, owner: Binding, choice: Choice) -> bool {
        let seat = &mut self.seats[owner.slot as usize];
        if seat.owner != Some(owner) {
            return false;
        }
        seat.wish = Some(choice);
        true
    }

    /// Whether the card in this line may use it while roaming.
    pub(super) fn roaming(&self, owner: Binding) -> bool {
        let seat = &self.seats[owner.slot as usize];
        match (&seat.name, &self.cards) {
            (Name::Known(key), Some(cards)) if seat.owner == Some(owner) => cards.roaming(key),
            _ => false,
        }
    }

    /// Only a new permission is a reason for a new attempt.
    pub(super) fn choose_roaming(&mut self, owner: Binding, roaming: bool) -> bool {
        let seat = &mut self.seats[owner.slot as usize];
        if seat.owner != Some(owner) {
            return false;
        }
        seat.wish_roaming = Some(roaming);
        true
    }

    /// Whether Wi-Fi comes before VoLTE for the card in this line: what the
    /// user has just said, also before it is on the disk.
    pub(super) fn first(&self, owner: Binding) -> bool {
        let seat = &self.seats[owner.slot as usize];
        match (&seat.name, &self.cards) {
            (Name::Known(key), Some(cards)) if seat.owner == Some(owner) => {
                self.allowed(seat) && seat.wish_first.unwrap_or(cards.first(key))
            }
            _ => false,
        }
    }

    pub(super) fn choose_first(&mut self, owner: Binding, first: bool) -> bool {
        let seat = &mut self.seats[owner.slot as usize];
        if seat.owner != Some(owner) {
            return false;
        }
        seat.wish_first = Some(first);
        true
    }

    /// The cellular client of this line makes room, after its calls.
    #[cfg_attr(test, allow(dead_code))]
    pub(super) fn yields(&self, slot: Slot) -> bool {
        self.seats[slot as usize].yields
    }

    pub(super) fn reply(&mut self, message: &Message, now: u64, host: &mut dyn Host) -> bool {
        self.observer
            .as_mut()
            .is_some_and(|o| o.reply(message, now, host))
    }

    /// The end of the service.
    pub(super) fn stop(&mut self, now: u64) {
        for seat in &mut self.seats {
            seat.probe = None;
        }
        for slot in Slot::ALL {
            self.carrier.abandon(slot, now);
        }
        self.observer = None;
    }

    /// Read the card of a line once, and only for a reason.
    fn name(&mut self, slot: Slot, now: u64, world: &mut dyn World) {
        let seat = &mut self.seats[slot as usize];
        let Some(owner) = seat.owner else { return };
        let wanted = seat.wish.is_some()
            || seat.wish_roaming.is_some()
            || seat.wish_first.is_some()
            || self.cards.as_ref().is_some_and(|c| !c.is_empty());
        if !wanted {
            return;
        }
        if self.cards.is_none() {
            self.cards = Cards::new().ok();
        }
        let Some(cards) = &mut self.cards else { return };
        match seat.name {
            Name::Unknown => {
                let mut sent = false;
                world.modem(owner, &mut |m| {
                    sent = m.submit(&Query::Identity) == Ok(true);
                });
                if sent {
                    seat.name = Name::Asked(now + ASK_NS);
                }
            }
            Name::Asked(until) => {
                let mut key = None;
                world.modem(owner, &mut |m| {
                    key = m
                        .reply(Reply::Identity)
                        .and_then(|r| card(&r, cards.salt()));
                });
                match key {
                    Some(key) => seat.name = Name::Known(key),
                    None if now >= until => seat.name = Name::Unknown,
                    None => {}
                }
            }
            Name::Known(_) => {}
        }
        if let (Name::Known(key), Some(allow)) = (&seat.name, seat.wish) {
            let mut new = cards.clone();
            // Only a saved choice is a choice.
            if new.set(*key, allow) && (new == *cards || new.save(&self.dir).is_ok()) {
                *cards = new;
                seat.renew();
                seat.failed = 0;
            }
            seat.wish = None;
        }
        if let (Name::Known(key), Some(roaming)) = (&seat.name, seat.wish_roaming) {
            let mut new = cards.clone();
            new.set_roaming(key, roaming);
            if new != *cards && new.save(&self.dir).is_ok() {
                *cards = new;
                if roaming {
                    seat.renew();
                    seat.failed = 0;
                }
            }
            seat.wish_roaming = None;
        }
        if let (Name::Known(key), Some(first)) = (&seat.name, seat.wish_first) {
            let mut new = cards.clone();
            new.set_first(key, first);
            if new == *cards || new.save(&self.dir).is_ok() {
                *cards = new;
            }
            seat.wish_first = None;
        }
    }

    /// The network name of a line's ePDG on the current uplink.
    fn look(&mut self, slot: Slot, home: Home, now: u64, world: &mut dyn World) {
        let Some(up) = self.observer.as_ref().and_then(Observer::uplink) else {
            return;
        };
        let early = self.chosen(&self.seats[slot as usize]) == Choice::Early;
        let seat = &mut self.seats[slot as usize];
        if seat.looking.as_ref().is_some_and(|(e, _)| *e != up.epoch) {
            seat.looking = None;
        }
        if seat.address.as_ref().is_some_and(|a| a.epoch != up.epoch) {
            seat.address = None;
        }
        // The permission may be gone since the address was found.
        let asks = |t: &Terms| t.basis == Basis::Eap && !early;
        if seat.terms.as_ref().is_some_and(asks) {
            (seat.looking, seat.address, seat.terms) = (None, None, None);
        }
        if seat.address.is_some() {
            return;
        }
        if let Some((epoch, lookup)) = &mut seat.looking {
            let Some(done) = lookup.poll(now) else { return };
            match done {
                Ok(all) => {
                    let epoch = *epoch;
                    seat.address = Some(Address {
                        epoch,
                        all,
                        next: 0,
                    });
                }
                Err(why) => {
                    seat.state = State::Unresolved(why);
                    seat.next = pause(&mut seat.failed, now, &PAUSES);
                }
            }
            seat.looking = None;
        } else if let Some(terms) = seat.owner.and_then(|o| world.terms(o, home)) {
            if asks(&terms) {
                seat.state = State::Consent;
                return;
            }
            seat.state = State::Looking;
            seat.looking = Some((up.epoch, world.names(&terms.name, up, now)));
            seat.terms = Some(terms);
        }
    }

    /// One turn, after both cellular clients had theirs. calls spans both
    /// SIMs, as everywhere.
    pub(super) fn turn(
        &mut self,
        clock: Clock,
        cuts: &[Option<Cut>; 2],
        calls: Calls,
        world: &mut dyn World,
    ) -> Result<(), a22x_ims_line_native::Error> {
        let now = clock.boot_ns;
        for slot in Slot::ALL {
            let cut = owned(cuts, slot);
            let seat = &mut self.seats[slot as usize];
            let owner = cut.map(|c| c.view.owner);
            if seat.owner != owner {
                seat.vacate(self.attempts);
                seat.owner = owner;
            }
            // A client which is still starting may ask the same question. One
            // which only withdraws does not.
            let calm = |c: Cut| match c.process {
                Some(p) => p.registered,
                None => c.running.is_none(),
            };
            if cut.is_some_and(calm) {
                self.name(slot, now, world);
            }
        }
        let used = Slot::ALL
            .into_iter()
            .any(|s| self.allowed(&self.seats[s as usize]) || self.carrier.owner(s).is_some());
        if !used {
            self.observer = None;
            self.trust = None;
            for seat in &mut self.seats {
                seat.state = State::Off;
                (seat.looking, seat.address) = (None, None);
            }
            return Ok(());
        }
        if self.observer.is_none() {
            self.observer = Observer::open(now).ok();
        }
        if self.trust.is_none() {
            self.trust = world.trust().ok();
        }
        if let Some(observer) = &mut self.observer {
            if self.plays.is_some() {
                observer.refresh_by(now + CALL_NS);
            }
            observer.poll(now, world);
        }
        let mut lines = [None, None];
        for slot in Slot::ALL {
            if let Some(cut) = owned(cuts, slot) {
                lines[slot as usize] = self.line(slot, cut, now, calls, world);
            }
        }
        let up = self.observer.as_ref().and_then(Observer::uplink);
        let sample = Sample {
            sampled_ns: now,
            until_ns: now + SAMPLE_NS,
            wlan: up.map(|u| Network {
                epoch: u.epoch,
                ifindex: u.index,
            }),
            calls,
            lines,
        };
        for slot in Slot::ALL {
            self.move_line(slot, clock, cuts, world)?;
        }
        self.carrier.observe(&mut self.selector, &sample)?;
        self.act(now, sample, cuts, world)?;
        for slot in Slot::ALL {
            let end = self.carrier.ended(slot);
            if self.carrier.finish(slot, &mut self.selector)?.is_some() {
                self.finished(slot, end, now);
            }
        }
        Ok(())
    }

    /// The evidence for one line, and the lookup which it needs first.
    fn line(
        &mut self,
        slot: Slot,
        cut: Cut,
        now: u64,
        calls: Calls,
        world: &mut dyn World,
    ) -> Option<a22x_ims_line_native::access::Subscriber> {
        let up = self.observer.as_ref().and_then(Observer::uplink);
        // A path which stands is judged by its own answers.
        let open = up.is_some_and(|u| !u.doubtful);
        let up = up.map(|u| u.epoch);
        let wifi = self.observer.as_ref().map_or(Wifi::Absent, Observer::wifi);
        let allowed = self.allowed(&self.seats[slot as usize]);
        let permitted = self.roaming(cut.view.owner);
        let first = self.first(cut.view.owner);
        let trusted = self.trust.is_some();
        let roaming = cut.view.state == LineState::Roaming;
        let busy = self.carrier.owner(slot).is_some();
        let seat = &mut self.seats[slot as usize];
        // No client, no registration, and not only for a moment. A radio
        // which is switched off is proof enough, and so is the user's wish.
        let none = cut.idle && cut.process.is_none() && cut.running.is_none();
        seat.absent_ns = none.then(|| seat.absent_ns.unwrap_or(now));
        seat.cell |= !none;
        let stands = (seat.service.as_ref()).is_some_and(|s| s.registered_ns.is_some());
        if cut.view.state.registered() && cut.packet {
            seat.seen = true;
            seat.back_ns = seat.back_ns.or(Some(now));
            seat.lost_ns = None;
        } else {
            seat.back_ns = None;
            // A call over the circuit takes the phone away from LTE itself.
            let own = calls != Calls::Idle && !busy;
            seat.lost_ns = seat.lost_ns.filter(|_| !own).or(Some(now));
        }
        let after = |since: Option<u64>, time| since.map(|t: u64| t.saturating_add(time));
        let past = |due: Option<u64>| due.is_some_and(|t| now >= t);
        let speaks = cut.process.is_some_and(|p| p.registered);
        // Neither a call nor a line which is not on the cell tells anything.
        let waits = seat.back_ns.is_some() && !speaks && !busy && !seat.yields;
        seat.dumb_ns = (waits && calls == Calls::Idle && !cut.flight && !cut.barred)
            .then(|| seat.dumb_ns.unwrap_or(now));
        if past(after(seat.dumb_ns, DUMB_NS)) {
            seat.gave_up_ns = seat.gave_up_ns.or(Some(now));
        }
        let again = after(seat.gave_up_ns, DUMB_REST_NS);
        if speaks || again.is_some_and(|t| seat.back_ns.is_some_and(|back| back >= t)) {
            seat.gave_up_ns = None;
        }
        let first = first || allowed && seat.gave_up_ns.is_some();
        let settled = after(seat.absent_ns, if seat.cell { SETTLE_NS } else { 0 });
        let lost = after(seat.lost_ns, if seat.seen { LOST_NS } else { ABSENT_NS });
        let back = after(seat.back_ns.filter(|_| stands), RETURN_NS);
        let wish = cut.flight || cut.barred || seat.yields;
        let absent = past(settled) && (wish || past(lost) || stands && !past(back));
        // Only what is still to come: LTE itself can stay away for days.
        let dumb = after(seat.dumb_ns, DUMB_NS).filter(|_| allowed);
        seat.due_ns = [settled, lost, back, dumb]
            .into_iter()
            .flatten()
            .filter(|t| *t > now)
            .min();
        if self.sound && seat.fresh && allowed && seat.next == Next::Never {
            seat.renew();
        }
        match seat.next {
            Next::At(at) if now >= at => seat.renew(),
            Next::Uplink(old) if up.is_some_and(|e| e != old) => seat.renew(),
            _ => {}
        }
        let ready = allowed && seat.next == Next::Now;
        seat.waits = cut.waits.filter(|_| ready && !busy);
        if !allowed {
            seat.state = State::Off;
        } else if seat.state == State::Off && !ready {
            seat.state = State::Resting;
        } else if !busy && ready {
            if roaming && !permitted {
                seat.state = State::Roaming;
            } else if !open {
                seat.state = match wifi {
                    Wifi::Closed => State::NoInternet,
                    _ => State::NoUplink,
                };
            } else if !absent {
                seat.state = State::Cellular;
                // VoLTE stays until the way over Wi-Fi is known.
                if let Some(home) = cut.home.filter(|_| first && trusted) {
                    self.look(slot, home, now, world);
                }
            } else if self.trust.is_none() {
                seat.state = State::NoTrust;
            } else if let Some(home) = cut.home {
                self.look(slot, home, now, world);
            }
        }
        let seat = &mut self.seats[slot as usize];
        let found = seat.address.as_ref().is_some_and(|a| Some(a.epoch) == up);
        // As long with Wi-Fi as LTE has to stay on the way back.
        seat.fit = up.filter(|_| open).map(|e| match seat.fit {
            Some((old, since)) if old == e => (e, since),
            _ => (e, now),
        });
        // No pause which is worth a new client of the cell in between.
        let soon = match seat.next {
            Next::Now => true,
            Next::At(at) => at.saturating_sub(now) <= RETURN_NS,
            _ => false,
        };
        // A call ends where it is.
        if calls == Calls::Idle || !first {
            let fit = past(after(seat.fit.map(|(_, t)| t), RETURN_NS));
            let way = open && soon && trusted && (!roaming || permitted);
            seat.yields = first && way && (busy || found && (seat.yields || fit));
        }
        let evidence = cut.home.map(|home| Evidence {
            line: cut.view,
            home,
            worker_idle: cut.idle,
            cellular_absent: Some(absent),
            policy: Policy {
                owner: cut.view.owner,
                home,
                epoch: seat.permit,
                wifi: Some(WifiProfile {
                    ims_pdn: Some(true),
                    wifi_enabled: Some(true),
                    wifi_services: Services {
                        mmtel: Some(true),
                        smsip: Some(true),
                    },
                    // Without a network nobody knows where the phone is.
                    usage: if roaming {
                        Usage::Roaming {
                            user_allowed: Some(permitted),
                            carrier_allowed: Some(allowed),
                        }
                    } else {
                        Usage::Home
                    },
                }),
                // The user has allowed it for a card whose operator offers
                // it. The ePDG itself has the last word.
                enabled: allowed,
                carrier: Some(allowed),
                // A path ends as soon as the cellular network is back.
                provisioned: Some(absent && (busy || ready && found && open)),
                location_allowed: Some(true),
            },
        });
        let owner = cut.view.owner;
        access_cut::project(slot, Some(owner), cut.process, cut.running, evidence)
    }

    /// Packets, SIM answers and the registration of one line.
    fn move_line(
        &mut self,
        slot: Slot,
        clock: Clock,
        cuts: &[Option<Cut>; 2],
        world: &mut dyn World,
    ) -> Result<(), a22x_ims_line_native::Error> {
        let seat = &mut self.seats[slot as usize];
        let Some(owner) = self.carrier.owner(slot) else {
            return Ok(());
        };
        if owned(cuts, slot).is_none_or(|c| c.view.owner != owner) {
            // Another card answers there now.
            (seat.probe, seat.service) = (None, None);
            self.carrier.abandon(slot, clock.boot_ns);
            return Ok(());
        }
        let carrier = &mut self.carrier;
        let mut outcome = None;
        world.modem(owner, &mut |modem| {
            carrier.poll(slot, clock.boot_ns, modem);
            if let Some(probe) = &mut seat.probe {
                outcome = probe.poll(clock, modem);
                carrier.poll(slot, clock.boot_ns, modem);
            }
        });
        if let Some((certified, answer)) = carrier.heard(slot) {
            seat.certified = certified.or(seat.certified);
            if seat.answer != answer {
                seat.answer = answer.into();
            }
        }
        if carrier.ended(slot).is_some() {
            seat.probe = None;
        }
        let sound = self.sound;
        if let (Some(service), Some(guest)) = (&mut seat.service, carrier.guest(slot)) {
            let air = guest.borrow();
            service.ever |= air.registered;
            service.registered_ns = air
                .registered
                .then(|| service.registered_ns.unwrap_or(clock.boot_ns));
            let stood = |t: u64| clock.boot_ns.saturating_sub(t) >= STOOD_NS;
            if service.registered_ns.is_some_and(stood) {
                seat.failed = 0;
            }
            if air.serves() {
                seat.state = if air.registered {
                    State::Registered
                } else {
                    State::Connected
                };
            }
            service.soundless_ns = (!sound).then(|| service.soundless_ns.unwrap_or(clock.boot_ns));
            let late = |since: u64, limit| clock.boot_ns.saturating_sub(since) >= limit;
            if seat.outcome.is_none() {
                if service.soundless_ns.is_some_and(|t| late(t, SOUNDLESS_NS)) {
                    outcome = Some(Outcome::Soundless);
                } else if !service.ever && late(service.since_ns, CONNECT_NS) {
                    outcome = Some(air.refused.map_or(Outcome::Silent, Outcome::Refused));
                }
            }
        }
        if let (Some(outcome), Some(ticket)) = (outcome, seat.ticket) {
            seat.probe = None;
            seat.outcome = Some(outcome);
            self.selector.revoke(ticket)?;
        }
        Ok(())
    }

    fn act(
        &mut self,
        now: u64,
        sample: Sample,
        cuts: &[Option<Cut>; 2],
        world: &mut dyn World,
    ) -> Result<(), a22x_ims_line_native::Error> {
        let early = Slot::ALL.map(|s| self.chosen(&self.seats[s as usize]) == Choice::Early);
        let sound = self.sound;
        let Self {
            selector,
            carrier,
            seats,
            trust,
            observer,
            epoch,
            ..
        } = self;
        let link: Option<&Link> = observer.as_ref().and_then(|o| Some(&o.uplink()?.link));
        let mut turn = selector.turn(now, sample)?;
        let mut failed = Vec::new();
        for slot in Slot::ALL {
            let seat = &mut seats[slot as usize];
            let home = owned(cuts, slot).and_then(|c| c.home);
            let mut opened = None;
            let open = |ticket: Ticket| {
                opened = Some(ticket);
                let address = seat.address.as_mut()?;
                let gateway = *address.all.get(address.next % address.all.len().max(1))?;
                address.next += 1;
                let terms = seat.terms.clone()?;
                let settings = Settings {
                    home: home?.as_str().into(),
                    apn: terms.apn,
                    opaque: terms.opaque,
                    versions: terms.versions,
                    proxies: terms.proxies,
                    groups: terms.groups,
                    gateway,
                    name: terms.name,
                    disclosure: if early[slot as usize] {
                        Disclosure::AtOnce
                    } else {
                        Disclosure::AfterCertificate
                    },
                    trust: trust.clone()?,
                    basis: terms.basis,
                };
                let outer = world.outer(ticket.network().ifindex, gateway).ok()?;
                let entropy = world.entropy().ok()?;
                Some(Path::new(settings, outer, entropy, now))
            };
            if let (Some(service), Some(ticket)) = (&mut seat.service, seat.ticket) {
                let guest = carrier.guest(slot).map(|g| g.borrow().registered);
                if !service.told && guest == Some(true) {
                    // Refused during a call, and asked again after it.
                    let told = turn.registered(ticket, service.scope, u64::MAX);
                    service.told = told.is_ok();
                }
            }
            let mut granted = None;
            let scope = |ticket: Ticket| {
                *epoch += 1;
                let scope = Scope {
                    binding: ticket.binding(),
                    worker_epoch: *epoch,
                    registration_epoch: *epoch,
                };
                granted = Some(scope);
                scope
            };
            let admitted = carrier.act(slot, &mut turn, (now, now + CONNECT_NS), open, scope)?;
            if let Some(ticket) = opened {
                (seat.ticket, seat.outcome) = (Some(ticket), None);
                (seat.certified, seat.answer) = (None, String::new());
                seat.state = State::Connecting;
            }
            if let Some(a) = admitted {
                seat.state = State::Connected;
                let node = link.map_or([0; 6], |l| l.node);
                if let Some((scope, home)) = granted.filter(|_| sound).zip(home) {
                    let air = Air::new(a.ticket.binding(), a.bound.session);
                    air.borrow_mut().sound = true;
                    carrier.host(slot, air.clone());
                    seat.service = Some(Service {
                        scope,
                        since_ns: now,
                        told: false,
                        registered_ns: None,
                        ever: false,
                        soundless_ns: None,
                        offer: Some(Offer {
                            home,
                            air,
                            net: a.net,
                            node,
                        }),
                    });
                    continue;
                }
                seat.probe = home.zip(world.entropy().ok()).and_then(|(home, entropy)| {
                    let owner = a.ticket.binding();
                    let session = a.bound.session;
                    Probe::new(owner, home.as_str(), session, node, a.net, entropy, now)
                });
                if seat.probe.is_none() {
                    failed.push(a.ticket);
                }
            }
        }
        failed.into_iter().try_for_each(|t| selector.revoke(t))
    }

    /// The line belongs to the cellular owner again. Decide about the next
    /// attempt, which never comes by itself after a refusal.
    fn finished(&mut self, slot: Slot, end: Option<End>, now: u64) {
        let up = self.observer.as_ref().and_then(Observer::uplink);
        let up = up.map(|u| u.epoch);
        let seat = &mut self.seats[slot as usize];
        seat.probe = None;
        let used = seat.service.take().is_some();
        let ticket = seat.ticket.take();
        if ticket.is_none() {
            // Its card has left meanwhile.
            return;
        }
        // An attempt which only the missing sound has ended.
        seat.fresh = matches!(seat.outcome, Some(Outcome::Granted | Outcome::Soundless))
            && self.attempts == Attempts::Asked;
        let there = up.or(ticket.map(|t| t.network().epoch));
        let elsewhere = there.map_or(Next::Now, Next::Uplink);
        let end = end.unwrap_or(End::Closed);
        (seat.state, seat.next) = match (seat.outcome.take(), end) {
            (Some(Outcome::Granted), _) => (State::Proven, Next::Never),
            (Some(Outcome::Soundless), _) => (State::NoSound, Next::Never),
            (Some(o @ Outcome::Silent), _) => {
                (State::Registrar(o), pause(&mut seat.failed, now, &PAUSES))
            }
            (Some(o), _) => (State::Registrar(o), Next::Never),
            // This side has ended it: the cellular IMS is back, the uplink or
            // the permission is gone.
            (None, End::Closed) => (State::Cellular, Next::Now),
            (None, End::Network) if up != ticket.map(|t| t.network().epoch) => {
                (State::NoUplink, Next::Now)
            }
            (None, end @ (End::Silent | End::Network | End::Released)) => {
                let waits: &[u64] = if used { &AGAIN } else { &PAUSES };
                (State::Path(end), pause(&mut seat.failed, now, waits))
            }
            // A foreign certificate is a matter of this network.
            (None, end @ End::Certificate(_)) => (State::Path(end), elsewhere),
            (None, end) => (State::Path(end), Next::Never),
        };
        // One request of the user is one probe. A line which was using its
        // path comes back by itself, but never after a refusal.
        if self.attempts == Attempts::Asked && !self.sound && !used {
            seat.next = Next::Never;
        }
        if seat.next == Next::Now {
            seat.renew();
        }
    }
}

/// The home network of a card. With the mobile radio off the service of the
/// cell names none: then the last one of this very card, or what the card
/// itself says, so that a phone which starts in flight mode knows it too.
pub(super) fn known_home(
    kept: &mut Option<(Binding, Home)>,
    owner: Binding,
    seen: Option<Home>,
    card: impl FnOnce() -> Option<Home>,
) -> Option<Home> {
    let last = kept.filter(|(of, _)| *of == owner).map(|(_, home)| home);
    let home = seen.or(last).or_else(card);
    *kept = home.map(|home| (owner, home));
    home
}

fn pause(failed: &mut usize, now: u64, waits: &[u64]) -> Next {
    let wait = waits[(*failed).min(waits.len() - 1)];
    *failed += 1;
    Next::At(now + wait)
}

#[cfg(test)]
#[path = "ims_wifi_tests.rs"]
pub(super) mod tests;
