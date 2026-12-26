//! IMS call waiting, local hold and dialog changes for one SIM generation.
//!
//! The worker serializes all inputs. It provides clock samples in CLOCK_BOOTTIME
//! nanoseconds, owns the sole reader and implements [Control]. The state machine
//! has no transport, threads, devices, logging, or implicit fallback to CS.
//! Identity, media and SIP values must stay on the private control path.
#![forbid(unsafe_code)]

// The one address type of the service, see there.
#[allow(dead_code)]
#[path = "../../ims-core/src/address.rs"]
mod address;
mod audio;
mod commands;
mod conference;
mod dialing;
mod inbound;
mod leg;
mod sip;
mod timers;

#[cfg(test)]
extern crate self as a22x_ims_multi;
#[cfg(test)]
#[path = "../tests/support/ordering.rs"]
mod ordering;

use std::net::Ipv6Addr;
use std::sync::Arc;

pub use a22x_telephony::{subscription::Binding, Error};
use conference::Conference;
pub use dialing::DialEvent;
use dialing::Dialing;
use leg::{Dialog, Leg, Phase};
use timers::{Cache, Change, Repeat, Retry};

const SECOND: u64 = 1_000_000_000;
const LIFETIME: u64 = 32 * SECOND;
/// Interval of the in-dialog probe (RFC 5057) of an answered call whose
/// session the other side refreshes, or that has no session timer at all.
const PROBE: u64 = 15 * SECOND;
const T1: u64 = SECOND / 2;
const ALLOW: &str = "Allow: INVITE,ACK,CANCEL,BYE,UPDATE,PRACK,OPTIONS\r\n";
type Packet = Arc<str>;
type Result<T = ()> = std::result::Result<T, Error>;

/// The currently registered path. Supply a fresh configuration on replacement.
pub struct Config {
    pub me: Ipv6Addr,
    pub pc: u16,
    pub contact: String,
    pub server: String,
    pub ringing_ns: u64,
}

/// The path of this state's own requests.
struct Path {
    me: Ipv6Addr,
    port: u16,
    contact: String,
    server: String,
    ringing_ns: u64,
    /// Choose TCP for a request that would not fit into one datagram.
    adaptive: bool,
}

/// Only an already confirmed primary call can be handed off. Its media is
/// running. On a rejected handoff the primary controller retains ownership.
pub enum Handoff {
    Incoming {
        invite: String,
        primary_final: String,
        number: String,
        local_identity: String,
        local_sdp: String,
        peer_body: String,
        tag: String,
        early_replies: Vec<(String, String)>,
    },
    Outgoing {
        invite: String,
        answer: String,
        number: String,
        local_identity: String,
        local_sdp: String,
        peer_body: String,
        cseq: u32,
        ack: String,
        local_routes: Vec<String>,
    },
}

/// A refusal is a confirmed failure. Unknown dispatch is terminal and must
/// never be converted into a new attempt.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Delivery {
    Sent,
    Refused,
    Unknown,
}

impl Delivery {
    fn sent(self) -> Result<bool> {
        match self {
            Self::Sent => Ok(true),
            Self::Refused => Ok(false),
            Self::Unknown => Err(Error::Aborted),
        }
    }
}

/// Outcome of a media start. Pending is for an owner that queues the plan
/// and later gives the final result to [State::media_result]. Until then the
/// state admits no further input except a stop.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Acquired {
    Ready,
    Refused,
    Pending,
}

/// The SDP is the negotiated answer, regardless of which side called first.
pub struct Media<'a> {
    pub number: &'a str,
    pub incoming: bool,
    pub remote: Ipv6Addr,
    pub port: u16,
    pub body: &'a str,
}

/// Synchronous adapter for one binding. No method may re-enter this state.
/// The caller is responsible for serializing ownership across bindings.
pub trait Control {
    /// Supply fresh random bits for tags, branches, origin IDs and retry delays.
    fn random(&mut self) -> u64;
    /// Use the incoming-call SDP implementation with version 1 and ready=true.
    fn answer_sdp(&mut self, me: Ipv6Addr, sdp_id: u64, offer: &str) -> Result<String>;
    /// Answer an offer inside a conversation with the codec of `current`. An
    /// owner without this keeps to the formats of the first answer.
    fn answer_update(
        &mut self,
        _me: Ipv6Addr,
        _origin: (u64, u64),
        _offer: &str,
        _current: &str,
    ) -> Result<String> {
        Err(Error::Unsupported)
    }
    fn send(&mut self, packet: &str) -> Delivery;
    fn answer(&mut self, packet: &str) -> Delivery;
    fn replay(&mut self, packet: &str) -> Delivery;
    /// Strict prepare, start and call-list update. A false result still
    /// requires release, so the adapter must not attempt cleanup twice.
    fn acquire(&mut self, media: Media<'_>) -> bool;
    /// A synchronous owner keeps this default.
    fn acquire_media(&mut self, media: Media<'_>) -> Acquired {
        if self.acquire(media) {
            Acquired::Ready
        } else {
            Acquired::Refused
        }
    }
    /// Strict release. False permanently fences this state from new media.
    fn release(&mut self) -> bool;
    fn clear_call_list(&mut self);
    /// A synchronous plan owner can retain an error from release or final
    /// cleanup. Keep it visible even through a type-erased dispatcher port.
    /// Return the original error and whether its delivery was uncertain.
    fn terminal_failure(&self) -> Option<(Error, bool)> {
        None
    }
    /// Private control line without a trailing newline. Never log this value.
    fn line(&mut self, line: &str);
    fn idle_request(&mut self, message: &str);
    /// This INVITE of a new caller got 486 without becoming a call here.
    fn caller_refused(&mut self, _invite: &str) {}
    fn binding_loss(&self) -> bool;
    fn dialog_rejected(&self, identity: &str) -> bool;
    /// Only a CANCEL already queued for this INVITE may be returned.
    fn queued_cancel(&mut self, invite: &str) -> Option<String>;
    /// Refresh the clock after blocking operations. Pure simulations may use
    /// the timestamp of the input throughout each transition.
    fn now_ns(&self) -> Option<u64> {
        None
    }
}

// The first component of the controller key is a dialog position, not a SIM.
// A monotonically increasing serial prevents a delayed command hitting a
// replacement at the same position.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Key {
    position: u8,
    serial: u64,
}

impl Key {
    fn parse(value: &str) -> Option<Self> {
        let (position, serial) = value.split_once('-')?;
        let position = match position {
            "1" => 1,
            "2" => 2,
            "3" => 3,
            _ => return None,
        };
        // Exact spelling is significant. In particular 1-01 is not 1-1.
        if serial.starts_with('0') || !sip::digits(serial, 20) {
            return None;
        }
        Some(Self {
            position,
            serial: serial.parse().ok()?,
        })
    }
}

impl std::fmt::Display for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}-{}", self.position, self.serial)
    }
}

/// The caller's number, or an empty string if it is withheld or unusable.
pub fn caller(invite: &str) -> &str {
    sip::display_number(invite)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Action {
    Accept,
    Replace,
    Drop,
    Hold,
}

/// What the end of a queued media start continues.
#[derive(Clone, Copy)]
enum Start {
    Answer(Key),
    Resume(Key),
    /// The peer moved the stream of the call that already has the audio.
    Renew(Key),
}

impl Start {
    fn key(self) -> Key {
        match self {
            Self::Answer(key) | Self::Resume(key) | Self::Renew(key) => key,
        }
    }
}

/// A single worker owns this state for the lifetime of a single binding.
/// Create a new state when the binding changes. Preserve [State::serial].
pub struct State {
    owner: Binding,
    config: Path,
    serial: u64,
    now: u64,
    running: bool,
    finished: bool,
    fenced: bool,
    legs: Vec<Leg>,
    playing: Option<Key>,
    choice: Option<(Key, Action)>,
    change: Option<Change>,
    retry: Option<Retry>,
    replies: Cache<(Packet, Packet)>,
    acks: Cache<(Packet, Packet)>,
    ended: Cache<(Packet, Dialog)>,
    byes: Vec<Repeat>,
    /// In-dialog probe interval; 0 turns the probe off.
    probe_ns: u64,
    starting: Option<Start>,
    dialing: Option<Dialing>,
    conference: Option<Conference>,
    /// The address of the server which the owner gave with the last join.
    server: String,
    /// The conversation that a refused conference returns to.
    back: Option<Key>,
    /// The accepted or requested call that follows a peer which left while
    /// it was being put on hold.
    follow: Option<Key>,
    auto_return: bool,
    legacy: bool,
}

impl State {
    pub fn new(binding: Binding, config: Config, last_serial: u64) -> Result<Self> {
        if binding.generation == 0
            || config.pc == 0
            || !sip::field(&config.contact)
            || !sip::field(&config.server)
            || !audio::unicast(config.me)
        {
            return Err(Error::InvalidArgs);
        }
        Ok(Self {
            owner: binding,
            config: Path {
                me: config.me,
                port: config.pc,
                contact: config.contact,
                server: config.server,
                ringing_ns: config.ringing_ns,
                adaptive: false,
            },
            serial: last_serial,
            now: 0,
            running: false,
            finished: false,
            fenced: false,
            legs: Vec::with_capacity(2),
            playing: None,
            choice: None,
            change: None,
            retry: None,
            replies: Cache::new(),
            acks: Cache::new(),
            ended: Cache::new(),
            byes: Vec::new(),
            probe_ns: PROBE,
            starting: None,
            dialing: None,
            conference: None,
            server: String::new(),
            back: None,
            follow: None,
            auto_return: false,
            legacy: false,
        })
    }

    /// Change the in-dialog probe interval (default 15 s); 0 turns it off.
    /// The legacy Python reference that the parity test replays has none.
    pub fn probe_interval(&mut self, interval_ns: u64) {
        self.probe_ns = interval_ns;
        for leg in &mut self.legs {
            leg.probe = leg
                .probe
                .and((interval_ns > 0).then(|| self.now.saturating_add(interval_ns)));
        }
    }

    /// Requests inside a dialog name the protected server port in Via, where
    /// the proxy sends its responses (TS 24.229 5.1.2A.1.1), and use TCP
    /// when they are too long for a datagram (RFC 3261 18.1.1). Config.pc
    /// alone keeps the client port of the original worker.
    pub fn protected_server(&mut self, port: u16) -> Result {
        if port == 0 {
            return Err(Error::InvalidArgs);
        }
        self.config.port = port;
        self.config.adaptive = true;
        Ok(())
    }

    /// After the other side ends the conversation, the held call normally
    /// waits for the user (Telecom with CAPABILITY_SUPPORT_HOLD). An owner
    /// without a resume control has to ask for the automatic return.
    pub fn return_after_remote(&mut self, automatic: bool) {
        self.auto_return = automatic;
    }

    /// The exact rules of the original Python worker. Only its parity replay
    /// needs them: no probe, a return after every end, and no negotiation of
    /// a hold that the other side requests.
    pub fn legacy_rules(&mut self) {
        self.probe_interval(0);
        self.auto_return = true;
        self.legacy = true;
    }

    pub fn active(&self) -> bool {
        self.running
    }

    pub fn serial(&self) -> u64 {
        self.serial
    }

    fn set_clock(&mut self, binding: Binding, now_ns: u64) -> Result {
        if binding != self.owner || now_ns < self.now {
            return Err(Error::Stale);
        }
        self.now = now_ns;
        Ok(())
    }

    fn sample(&mut self, io: &dyn Control) {
        if let Some(now) = io.now_ns() {
            self.now = self.now.max(now);
        }
    }

    fn key(&self) -> Result<Key> {
        if self.legs.len() >= 2 {
            return Err(Error::TooMany);
        }
        let position = if self.legs.iter().any(|leg| leg.key.position == 1) {
            2
        } else {
            1
        };
        Ok(Key {
            position,
            serial: self.serial.checked_add(1).ok_or(Error::TooMany)?,
        })
    }

    fn leg(&self, key: Key) -> Option<&Leg> {
        self.legs.iter().find(|leg| leg.key == key)
    }

    // The leg vector preserves insertion order, including when a new
    // dialog reuses position 1 after the original primary has retired.
    fn remaining(&self, phase: Phase) -> Option<&Leg> {
        self.legs.iter().find(|leg| leg.phase == phase)
    }

    fn leg_mut(&mut self, key: Key) -> Result<&mut Leg> {
        self.legs
            .iter_mut()
            .find(|leg| leg.key == key)
            .ok_or(Error::NotFound)
    }

    fn alive(&self, key: Option<Key>) -> Option<Key> {
        key.filter(|key| self.leg(*key).is_some() || self.calling(*key))
    }

    fn add(&mut self, mut leg: Leg) {
        self.serial = leg.key.serial;
        if leg.probe.is_some() {
            leg.probe = (self.probe_ns > 0).then(|| self.now.saturating_add(self.probe_ns));
        }
        self.legs.push(leg);
    }

    fn event(io: &mut dyn Control, key: Key, state: &str, detail: &str) {
        if detail.is_empty() {
            io.line(&format!("multi {key} {state}"));
        } else {
            io.line(&format!("multi {key} {state} {detail}"));
        }
    }

    /// Validate the complete handoff before accepting ownership or emitting
    /// the first active event. Failed transfers have no cleanup side effects.
    pub fn start(
        &mut self,
        binding: Binding,
        now_ns: u64,
        first: Handoff,
        io: &mut dyn Control,
    ) -> Result {
        self.set_clock(binding, now_ns)?;
        if self.running {
            return Err(Error::InProgress);
        }
        if self.fenced {
            return Err(Error::Aborted);
        }
        let key = self.key()?;
        let (mut leg, early) = Leg::primary(key, first, self.now, io)?;
        if let Some(reply) = leg.initial_reply.take() {
            self.remember(leg.invite.clone(), reply);
        }
        for (request, reply) in early {
            self.remember(request.into(), reply.into());
        }
        self.add(leg);
        self.running = true;
        self.finished = false;
        self.playing = Some(key);
        Self::event(io, key, "active", "");
        Ok(())
    }

    fn transition(
        &mut self,
        binding: Binding,
        now_ns: u64,
        io: &mut dyn Control,
        step: impl FnOnce(&mut Self, &mut dyn Control) -> Result,
    ) -> Result {
        self.set_clock(binding, now_ns)?;
        if !self.running {
            return Err(Error::WrongState);
        }
        let result = step(self, io);
        match result {
            Err(Error::Aborted) => {
                self.fenced = true;
                self.shutdown("failed-transport", false, io);
            }
            Err(Error::Rejected) => {
                self.fenced = true;
                self.shutdown("failed-media", true, io);
            }
            Err(_) => self.shutdown("failed-service", false, io),
            Ok(()) => {}
        }
        if self.legs.is_empty() && self.dialing.is_none() {
            self.finish(io);
        }
        result
    }

    /// The worker can wake for a packet or command while a timer is due
    /// or the port already knows a dialog was rejected. Check both before
    /// consuming a crossed ACK. Losing registration alone need not end an
    /// established dialog.
    fn input(
        &mut self,
        binding: Binding,
        now_ns: u64,
        io: &mut dyn Control,
        step: impl FnOnce(&mut Self, &mut dyn Control) -> Result,
    ) -> Result {
        if self.starting.is_some() {
            return Err(Error::InProgress);
        }
        let mut blocked = false;
        let result = self.transition(binding, now_ns, io, |state, io| {
            if state.deadline_ns().is_some_and(|due| due <= state.now)
                || state
                    .legs
                    .iter()
                    .any(|leg| io.dialog_rejected(&leg.identity))
            {
                state.advance(io)?;
                if state.starting.is_some() {
                    // The input itself was not consumed.
                    blocked = true;
                    return Ok(());
                }
                if state.legs.is_empty() && state.dialing.is_none() {
                    return Ok(());
                }
            }
            step(state, io)
        });
        if blocked {
            return Err(Error::InProgress);
        }
        result
    }

    /// Value is the exact remainder after the controller's "multi " prefix.
    pub fn command(
        &mut self,
        binding: Binding,
        now_ns: u64,
        value: &str,
        io: &mut dyn Control,
    ) -> Result {
        self.input(binding, now_ns, io, |state, io| state.control(value, io))
    }

    pub fn legacy_hangup(&mut self, binding: Binding, now_ns: u64, io: &mut dyn Control) -> Result {
        self.input(binding, now_ns, io, |state, io| {
            if let [leg] = state.legs.as_slice() {
                state.act(leg.key, Action::Drop, io)?;
            }
            Ok(())
        })
    }

    pub fn inbound(
        &mut self,
        binding: Binding,
        now_ns: u64,
        message: &str,
        io: &mut dyn Control,
    ) -> Result {
        self.input(binding, now_ns, io, |state, io| state.receive(message, io))
    }

    /// The final result of a Pending [Control::acquire_media].
    pub fn media_result(
        &mut self,
        binding: Binding,
        now_ns: u64,
        started: bool,
        io: &mut dyn Control,
    ) -> Result {
        if self.starting.is_none() {
            return Err(Error::Stale);
        }
        self.transition(binding, now_ns, io, |state, io| {
            let start = state.starting.take().ok_or(Error::Stale)?;
            state.started(start, started, io)
        })
    }

    /// A queued release was refused. Two calls could share the channel, so
    /// this state never starts audio again and ends its calls.
    pub fn media_lost(&mut self, binding: Binding, now_ns: u64, io: &mut dyn Control) -> Result {
        self.starting = None;
        self.transition(binding, now_ns, io, |_, _| Err(Error::Rejected))
    }

    pub fn tick(&mut self, binding: Binding, now_ns: u64, io: &mut dyn Control) -> Result {
        if self.starting.is_some() {
            return Err(Error::InProgress);
        }
        self.transition(binding, now_ns, io, Self::advance)
    }

    /// Immediate service stop. A graceful "drop-all" command instead waits
    /// for any crossed final response or pending ACK.
    pub fn stop(&mut self, binding: Binding, now_ns: u64, io: &mut dyn Control) -> Result {
        self.end(binding, now_ns, "local", true, io)
    }

    pub fn session_lost(&mut self, binding: Binding, now_ns: u64, io: &mut dyn Control) -> Result {
        self.end(binding, now_ns, "failed-session", false, io)
    }

    fn end(
        &mut self,
        binding: Binding,
        now_ns: u64,
        cause: &'static str,
        notify: bool,
        io: &mut dyn Control,
    ) -> Result {
        self.set_clock(binding, now_ns)?;
        if self.running {
            self.shutdown(cause, notify, io);
            self.finish(io);
        }
        if self.fenced {
            Err(Error::Aborted)
        } else {
            Ok(())
        }
    }

    fn finish(&mut self, io: &mut dyn Control) {
        self.running = false;
        self.choice = None;
        self.change = None;
        self.retry = None;
        self.playing = None;
        self.follow = None;
        self.conference = None;
        self.back = None;
        self.replies.clear();
        self.acks.clear();
        self.ended.clear();
        self.byes.clear();
        io.clear_call_list();
        io.line("multi done");
    }
}
