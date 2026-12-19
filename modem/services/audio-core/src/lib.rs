//! Single-writer MM call audio controller. This crate performs no I/O.
//!
//! Use one state per subscriber generation. The runtime owns the one physical
//! media lease, supplies complete call batches and drains each update before
//! the next input. Confirm a stop only after reaping the corresponding helper.
//! A status sample always belongs to the session that produced it.
//!
//! Every now_ns argument is CLOCK_BOOTTIME. Bluetooth tokens come from a
//! separate CLOCK_MONOTONIC sample taken after the voice helper starts.
//!
//! ```
//! use a22x_audio_core::{Binding, Command, Event, Outcome, Reply, Request, State};
//! use a22x_telephony::subscription::Slot;
//! let owner = Binding { slot: Slot::Two, generation: 1 };
//! let mut state = State::new(owner);
//! let intent = state.prepare(owner, 1, 200, Request::SetMute(true))?;
//! assert!(intent.reply.is_none() && !state.properties().mute);
//! let effect = intent.effect.unwrap();
//! assert!(matches!(effect.command, Command::Control(Some(ctl)) if ctl.mute));
//! // The adapter publishes the proposed control atomically.
//! let update = state.observe(owner, 201, Event::Completed {
//!     ticket: effect.ticket, outcome: Outcome::Confirmed, status: None,
//! })?;
//! assert_eq!(update.reply, Some(Reply { binding: owner, serial: 1, accepted: true }));
//! assert!(state.properties().mute);
//! # Ok::<(), a22x_audio_core::Error>(())
//! ```
#![forbid(unsafe_code)]

mod calls;
#[cfg(test)]
mod hfp_recovery;
mod route;
mod tones;

pub use a22x_telephony::{
    backend::{Id, Outcome},
    subscription::Binding,
    Error,
};
pub use calls::{Bearer, Call, Calls, Phase};
pub use route::{hands_free, Control, Properties, Route, HFP_HF, HFP_PROBE_MS, HFP_RESCAN_NS};
pub use tones::{Signal, GAP_NS, MAX_TONES, ON_NS};

use calls::View;
use route::{Bluetooth, Mixer, Poll};
use tones::Tones;

pub const VOICE_STOP_MS: u32 = 2_500;
pub const HFP_STOP_MS: u32 = 7_500;
pub const WAKE_STOP_MS: u32 = 500;
pub const RINGBACK: &str = "ringback\n";

pub enum Request<'a> {
    SetSpeaker(bool),
    SetMute(bool),
    /// Capture CLOCK_MONOTONIC after voice startup. Zero is fine for off.
    SetBluetooth {
        on: bool,
        monotonic_ns: u64,
    },
    SendDtmf {
        call: Id,
        tones: &'a str,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Helper {
    Voice,
    Inhibit,
}

/// A local effect identity, distinct from backend Start/Answer/Hangup tickets.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ticket {
    binding: Binding,
    sequence: u64,
}

impl Ticket {
    pub fn binding(self) -> Binding {
        self.binding
    }
    pub fn sequence(self) -> u64 {
        self.sequence
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Session {
    pub helper: Helper,
    pub start: Ticket,
}

/// The adapter atomically replaces or removes the control file. Stop includes
/// termination, bounded grace, forced termination if needed, and reaping.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Command {
    Control(Option<Control>),
    Ringback(bool),
    Start(Session),
    Stop { session: Session, grace_ms: u32 },
    Dtmf { call: Id, signal: Signal },
}

#[must_use]
pub struct Effect {
    pub ticket: Ticket,
    /// Original MM serial for requested and queued work.
    pub serial: Option<u64>,
    pub command: Command,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Reply {
    pub binding: Binding,
    pub serial: u64,
    pub accepted: bool,
}

#[must_use = "drain the effect and route any correlated reply"]
#[derive(Default)]
pub struct Update {
    pub effect: Option<Effect>,
    pub reply: Option<Reply>,
    pub fault: Option<Error>,
}

pub type Intent = Update;

pub enum Event<'a> {
    /// A complete batch. Apply held/active changes together.
    Calls(Calls<'a>),
    /// Read immediately before a transfer that requires local audio, too.
    BluetoothPoll {
        session: Session,
        status: Option<&'a str>,
    },
    /// A bounded discovery sample, revalidated against should_probe on delivery.
    Headset {
        session: Session,
        call: Id,
        connected: bool,
        monotonic_ns: u64,
    },
    /// Advance timers. Sample pending Bluetooth status before this event.
    Tick,
    /// The UI or call owner is switching away from this call.
    CancelTones(Id),
    /// The final status may have been published just before exit.
    Exited {
        session: Session,
        status: Option<&'a str>,
    },
    /// Independent evidence after a control or ringback write of unknown outcome.
    Reconciled { ticket: Ticket, applied: bool },
    /// Independent evidence that no disputed DTMF event remains in progress.
    ToneIdle { ticket: Ticket },
    /// Supply status at voice stop, None for non-stop effects.
    Completed {
        ticket: Ticket,
        outcome: Outcome,
        status: Option<&'a str>,
    },
}

#[derive(Clone, Copy, Default)]
enum Lease {
    #[default]
    Free,
    Running(Session),
    /// An unconfirmed start/stop cannot be retried or replaced.
    Uncertain(Session),
}

impl Lease {
    fn running(self) -> Option<Session> {
        match self {
            Self::Running(session) => Some(session),
            _ => None,
        }
    }

    fn session(self) -> Option<Session> {
        match self {
            Self::Running(session) | Self::Uncertain(session) => Some(session),
            Self::Free => None,
        }
    }
}

#[derive(Clone, Copy)]
struct Write {
    next: Mixer,
    serial: Option<u64>,
}

#[derive(Default)]
struct Plan {
    signal: Option<(Id, Signal, u64, bool)>,
    write: Option<Write>,
    ringback: Option<bool>,
    talk: Option<bool>,
    awake: Option<bool>,
}

struct Pending {
    ticket: Ticket,
    command: Command,
    write: Option<Write>,
    serial: Option<u64>,
    reply: bool,
}

pub struct State {
    owner: Binding,
    last_time: u64,
    serial: u64,
    sequence: u64,
    last_token: u64,
    auto_call: Option<Id>,
    auto_next: u64,
    mixer: Mixer,
    attempted: bool,
    voice: Lease,
    inhibit: Lease,
    view: View,
    tones: Tones,
    plan: Plan,
    pending: Option<Pending>,
    publication: Option<Pending>,
    disputed_tone: Option<Ticket>,
    retired: bool,
    cleanup_due: bool,
}

impl State {
    pub fn new(binding: Binding) -> Self {
        Self {
            owner: binding,
            last_time: 0,
            serial: 0,
            sequence: 0,
            last_token: 0,
            auto_call: None,
            auto_next: 0,
            mixer: Mixer::default(),
            attempted: false,
            voice: Lease::Free,
            inhibit: Lease::Free,
            view: View::default(),
            tones: Tones::default(),
            plan: Plan::default(),
            pending: None,
            publication: None,
            disputed_tone: None,
            retired: false,
            cleanup_due: false,
        }
    }

    pub fn properties(&self) -> Properties {
        self.mixer.properties()
    }

    pub fn control(&self) -> Option<Control> {
        self.mixer.control()
    }

    pub fn session(&self, helper: Helper) -> Option<Session> {
        self.lease(helper).session()
    }

    pub fn uncertain(&self) -> bool {
        self.publication.is_some()
            || self.disputed_tone.is_some()
            || matches!(self.voice, Lease::Uncertain(_))
            || matches!(self.inhibit, Lease::Uncertain(_))
    }

    pub fn local_audio_ready(&self) -> bool {
        !self.retired
            && self.pending.is_none()
            && self.mixer.bt == Bluetooth::Local
            && !self.uncertain()
    }

    pub fn require_local_audio(&self) -> Result<(), Error> {
        if self.local_audio_ready() {
            Ok(())
        } else {
            Err(Error::WrongState)
        }
    }

    pub fn tone_on(&self) -> bool {
        self.disputed_tone.is_some()
            || self.tones.on()
            || self
                .pending
                .as_ref()
                .is_some_and(|p| matches!(p.command, Command::Dtmf { .. }))
    }

    /// A loss of the active leg can be followed by its return before the
    /// next complete roster. Drop unsent digits even during helper shutdown.
    /// The one required stop for a sounding CS tone remains scheduled.
    pub fn cancel_tones(&mut self, call: Id) {
        self.tones.cancel_for(call);
    }

    /// Between calls the runtime can lend the shared helper to another SIM.
    /// Keep this state for the lifetime of the generation to retain its fences.
    pub fn quiescent(&self) -> bool {
        !self.view.awake
            && self.mixer == Mixer::default()
            && !self.tones.on()
            && self.tones.deadline().is_none()
            && !self.cleanup_due
            && !self.uncertain()
            && self.pending.is_none()
            && self.voice.session().is_none()
            && self.inhibit.session().is_none()
    }

    /// After interrupt, await this signal before discarding the generation.
    pub fn released(&self) -> bool {
        self.retired && self.quiescent()
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        if self.retired || self.pending.is_some() {
            return None;
        }
        if self.publication.is_some() {
            return self.tones.deadline();
        }
        self.mixer
            .deadline()
            .into_iter()
            .chain(self.tones.deadline())
            .min()
    }

    /// Pass enabled=false when auto-routing is disabled or no bus is available.
    pub fn should_probe(&self, now: u64, enabled: bool) -> Option<(Session, Id)> {
        let call = self.view.active?.id;
        let session = self.voice.running()?;
        (enabled
            && self.local_audio_ready()
            && self.view.solo
            && !self.view.busy
            && !self.mixer.speaker
            && self.auto_call != Some(call)
            && now >= self.auto_next
            && now >= self.last_time)
            .then_some((session, call))
    }

    fn lease(&self, helper: Helper) -> Lease {
        match helper {
            Helper::Voice => self.voice,
            Helper::Inhibit => self.inhibit,
        }
    }

    fn set_lease(&mut self, helper: Helper, value: Lease) {
        match helper {
            Helper::Voice => self.voice = value,
            Helper::Inhibit => self.inhibit = value,
        }
    }

    fn check(&self, binding: Binding, now: u64) -> Result<(), Error> {
        if binding.generation == 0 || binding != self.owner || now < self.last_time {
            return Err(Error::Stale);
        }
        Ok(())
    }

    /// Serials are nonzero and strictly increasing within this owner. An
    /// adapter should allocate these independently from per-client bus serials.
    pub fn prepare(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        request: Request<'_>,
    ) -> Result<Intent, Error> {
        self.check(binding, now_ns)?;
        if self.retired || serial <= self.serial {
            return Err(Error::Stale);
        }
        if self.pending.is_some() || self.uncertain() {
            return Err(Error::InProgress);
        }
        self.serial = serial;
        self.last_time = now_ns;
        if let Request::SendDtmf { call, tones } = request {
            let active = self
                .view
                .active
                .filter(|c| c.id == call)
                .ok_or(Error::WrongState)?;
            if self.view.switching {
                return Err(Error::InProgress);
            }
            if let Some((signal, origin)) = self.tones.enqueue(active, tones, serial)? {
                self.plan.signal = Some((call, signal, origin, true));
                return self.advance();
            }
            return Ok(self.reply(serial, true));
        }
        match self.route_request(now_ns, request)? {
            Some(accepted) => Ok(self.reply(serial, accepted)),
            None => {
                if let Some(write) = self.plan.write.as_mut() {
                    write.serial = Some(serial);
                }
                self.advance()
            }
        }
    }

    fn reply(&self, serial: u64, accepted: bool) -> Update {
        Update {
            reply: Some(Reply {
                binding: self.owner,
                serial,
                accepted,
            }),
            ..Update::default()
        }
    }

    /// Some is a final synchronous result. None awaits atomic publication.
    fn route_request(&mut self, now: u64, request: Request<'_>) -> Result<Option<bool>, Error> {
        let mut next = self.mixer;
        match request {
            Request::SetBluetooth {
                on: true,
                monotonic_ns,
            } => {
                if !self.view.solo
                    || self.view.busy
                    || self.voice.running().is_none()
                    || matches!(next.bt, Bluetooth::Blocked | Bluetooth::Releasing { .. })
                {
                    return Ok(Some(false));
                }
                if matches!(next.bt, Bluetooth::Requested { .. }) {
                    return Ok(Some(true));
                }
                let call = self.view.active.ok_or(Error::WrongState)?.id;
                if monotonic_ns <= self.last_token || monotonic_ns > now {
                    return Err(Error::Stale);
                }
                let token = monotonic_ns;
                self.last_token = token;
                // A manual selection is also an attempt for this call. Do
                // not reconnect automatically after failure or explicit off.
                // A stale probe or an in-progress switch never reaches here.
                self.auto_call = Some(call);
                next.speaker = false;
                next.bt = Bluetooth::Requested {
                    token,
                    call,
                    since: now,
                    active: false,
                };
            }
            Request::SetBluetooth { on: false, .. } => next.release(now),
            Request::SetSpeaker(on) => {
                next.speaker = on;
                if on {
                    next.release(now);
                }
            }
            Request::SetMute(on) => next.mute = on,
            Request::SendDtmf { .. } => return Err(Error::InvalidArgs),
        }
        self.write(next);
        Ok(None)
    }

    fn write(&mut self, next: Mixer) {
        self.plan.write = Some(Write { next, serial: None });
    }

    fn poll(&mut self, now: u64, status: Option<&str>, exited: bool) {
        match self.mixer.poll(now, status, exited) {
            Poll::None => (),
            Poll::Clear => {
                self.write(self.mixer);
                // A blocked graph is terminal for this helper.
                if self.mixer.bt == Bluetooth::Blocked {
                    self.plan.talk = Some(false);
                }
            }
            Poll::Confirm => self.write(self.mixer.confirming()),
        }
    }

    fn calls(&mut self, now: u64, view: View) {
        self.view = view;
        self.tones.check(view.active, view.switching);
        if !view.awake {
            self.mixer = Mixer::default();
            self.write(self.mixer);
        } else if let Bluetooth::Requested { call, .. } = self.mixer.bt {
            if !view.solo || view.active.map(|c| c.id) != Some(call) {
                self.mixer.release(now);
                self.write(self.mixer);
            }
        }
        self.plan.ringback = Some(view.ringback);
        self.plan.talk = Some(view.talk);
        self.plan.awake = Some(view.awake);
    }

    pub fn observe(
        &mut self,
        binding: Binding,
        now_ns: u64,
        event: Event<'_>,
    ) -> Result<Update, Error> {
        self.check(binding, now_ns)?;
        if let Event::Completed {
            ticket,
            outcome,
            status,
        } = event
        {
            if self.pending.as_ref().map(|p| p.ticket) != Some(ticket) {
                return Err(Error::Stale);
            }
            self.last_time = now_ns;
            return self.complete(ticket, outcome, status);
        }
        if self.pending.is_some() {
            return Err(Error::InProgress);
        }
        if let Event::Reconciled { ticket, applied } = event {
            if self.publication.as_ref().map(|p| p.ticket) != Some(ticket) {
                return Err(Error::Stale);
            }
            if !applied
                && self
                    .publication
                    .as_ref()
                    .is_some_and(|p| self.cleanup_write(p))
            {
                return Err(Error::WrongState);
            }
            self.pending = self.publication.take();
            self.last_time = now_ns;
            return self.complete(
                ticket,
                if applied {
                    Outcome::Confirmed
                } else {
                    Outcome::Rejected
                },
                None,
            );
        }
        if self.publication.is_some() && !matches!(event, Event::Tick | Event::ToneIdle { .. }) {
            return Err(Error::InProgress);
        }
        if self.retired && !matches!(event, Event::Exited { .. } | Event::ToneIdle { .. }) {
            return Err(Error::Stale);
        }
        match event {
            Event::Calls(calls) => self.calls(now_ns, calls.view(self.voice.running().is_some())?),
            Event::BluetoothPoll { session, status } => {
                if Some(session) != self.voice.running() {
                    return Err(Error::Stale);
                }
                self.poll(now_ns, status, false);
            }
            Event::Headset {
                session,
                call,
                connected,
                monotonic_ns,
            } => {
                if self.should_probe(now_ns, true) != Some((session, call)) {
                    return Err(Error::Stale);
                }
                if connected {
                    self.route_request(
                        now_ns,
                        Request::SetBluetooth {
                            on: true,
                            monotonic_ns,
                        },
                    )?;
                }
                self.auto_next = now_ns.saturating_add(HFP_RESCAN_NS);
            }
            Event::Exited { session, status } => {
                if self.session(session.helper) != Some(session) {
                    return Err(Error::Stale);
                }
                self.exited(session, status, now_ns);
            }
            Event::CancelTones(id) => self.cancel_tones(id),
            Event::ToneIdle { ticket } => {
                if self.disputed_tone != Some(ticket) {
                    return Err(Error::Stale);
                }
                self.disputed_tone = None;
                self.tones = Tones::default();
            }
            Event::Tick => {
                if self.publication.is_none() && self.mixer.deadline().is_some_and(|t| t <= now_ns)
                {
                    self.poll(now_ns, None, false);
                }
                if let Some((id, signal, serial)) = self.tones.due(now_ns, self.view.active) {
                    self.plan.signal = Some((id, signal, serial, false));
                }
            }
            Event::Completed { .. } | Event::Reconciled { .. } => return Err(Error::Stale),
        }
        self.last_time = now_ns;
        self.advance()
    }

    fn exited(&mut self, session: Session, status: Option<&str>, now: u64) {
        self.set_lease(session.helper, Lease::Free);
        if session.helper == Helper::Voice {
            self.poll(now, status, true);
            self.attempted = false;
        }
    }

    /// Stop accepting work. A result already in flight must still be consumed
    /// (Unknown if delivery is uncertain) before cleanup can finish.
    pub fn interrupt(&mut self, binding: Binding) -> Result<Update, Error> {
        self.check(binding, self.last_time)?;
        if self.retired {
            return Err(Error::Stale);
        }
        self.retired = true;
        self.cleanup_due = true;
        if self.pending.is_some() {
            return Ok(Update::default());
        }
        self.advance()
    }

    fn helper_command(&self, helper: Helper, wanted: bool, ticket: Ticket) -> Option<Command> {
        match (self.lease(helper), wanted) {
            (Lease::Free, true) if helper != Helper::Voice || self.mixer.bt == Bluetooth::Local => {
                Some(Command::Start(Session {
                    helper,
                    start: ticket,
                }))
            }
            (Lease::Running(session), false) => {
                let grace_ms = match helper {
                    Helper::Voice if self.attempted => HFP_STOP_MS,
                    Helper::Voice => VOICE_STOP_MS,
                    Helper::Inhibit => WAKE_STOP_MS,
                };
                Some(Command::Stop { session, grace_ms })
            }
            _ => None,
        }
    }

    /// Keep a single effect in flight. All pending work is represented by
    /// fixed-size fields, and helper disposition is checked at dispatch time.
    fn advance(&mut self) -> Result<Update, Error> {
        if self.cleanup_due {
            if self.publication.is_none() {
                self.cleanup_due = false;
                self.plan = Plan::default();
                self.calls(self.last_time, View::default());
            }
            // A disputed file publication must not leave a CS tone sounding.
            if let Some((id, signal, serial)) = self.tones.interrupt() {
                self.plan.signal = Some((id, signal, serial, false));
            }
        }
        let ticket = Ticket {
            binding: self.owner,
            sequence: self.sequence.checked_add(1).ok_or(Error::TooMany)?,
        };
        let mut serial = None;
        let mut write = None;
        let mut reply = false;
        let command = if let Some((call, signal, caller, respond)) = self.plan.signal.take() {
            serial = Some(caller);
            reply = respond;
            Command::Dtmf { call, signal }
        } else if self.publication.is_some() {
            // Hold the write barrier. Independent termination of helpers
            // remains possible on retirement or a terminal Bluetooth route.
            let shutting_down = self.retired || !self.view.awake;
            let stop = if shutting_down || self.mixer.bt == Bluetooth::Blocked {
                self.helper_command(Helper::Voice, false, ticket)
            } else {
                None
            };
            let stop = stop.or_else(|| {
                shutting_down
                    .then(|| self.helper_command(Helper::Inhibit, false, ticket))
                    .flatten()
            });
            let Some(command) = stop else {
                return Ok(Update::default());
            };
            command
        } else if let Some(change) = self.plan.write.take() {
            write = Some(change);
            serial = change.serial;
            reply = serial.is_some();
            Command::Control(change.next.control())
        } else if let Some(on) = self.plan.ringback.take() {
            Command::Ringback(on)
        } else if let Some(command) = self
            .plan
            .talk
            .take()
            .and_then(|wanted| self.helper_command(Helper::Voice, wanted, ticket))
            .or_else(|| {
                self.plan
                    .awake
                    .take()
                    .and_then(|wanted| self.helper_command(Helper::Inhibit, wanted, ticket))
            })
        {
            command
        } else {
            return Ok(Update::default());
        };
        self.sequence = ticket.sequence;
        self.pending = Some(Pending {
            ticket,
            command,
            write,
            serial,
            reply,
        });
        Ok(Update {
            effect: Some(Effect {
                ticket,
                serial,
                command,
            }),
            ..Update::default()
        })
    }

    fn cleanup_write(&self, pending: &Pending) -> bool {
        !self.view.awake
            && pending.serial.is_none()
            && matches!(
                pending.command,
                Command::Control(None) | Command::Ringback(false)
            )
    }

    fn complete(
        &mut self,
        ticket: Ticket,
        outcome: Outcome,
        status: Option<&str>,
    ) -> Result<Update, Error> {
        let mut pending = self.pending.take().ok_or(Error::Stale)?;
        debug_assert_eq!(pending.ticket, ticket);
        let accepted = outcome == Outcome::Confirmed;
        let reply = pending
            .serial
            .filter(|_| pending.reply)
            .map(|serial| Reply {
                binding: self.owner,
                serial,
                accepted: accepted && !self.retired,
            });
        if matches!(pending.command, Command::Control(_) | Command::Ringback(_))
            && (outcome == Outcome::Unknown || (!accepted && self.cleanup_write(&pending)))
        {
            pending.reply = false;
            self.attempted |= pending
                .write
                .is_some_and(|change| matches!(change.next.bt, Bluetooth::Requested { .. }));
            self.publication = Some(pending);
            self.tones.cancel();
            let mut update = self.advance()?;
            update.reply = reply;
            update.fault = Some(if outcome == Outcome::Unknown {
                Error::Aborted
            } else {
                Error::Rejected
            });
            return Ok(update);
        }
        match pending.command {
            Command::Control(_) => {
                let next = pending.write.ok_or(Error::Protocol)?.next;
                if accepted {
                    self.mixer = next;
                    self.attempted |= matches!(next.bt, Bluetooth::Requested { .. });
                }
            }
            Command::Start(session) => {
                let lease = match outcome {
                    Outcome::Confirmed => Lease::Running(session),
                    Outcome::Rejected => Lease::Free,
                    Outcome::Unknown => Lease::Uncertain(session),
                };
                self.set_lease(session.helper, lease);
            }
            Command::Stop { session, .. } => {
                if accepted {
                    self.exited(session, status, self.last_time);
                } else {
                    self.set_lease(session.helper, Lease::Uncertain(session));
                }
            }
            Command::Dtmf { call, signal } => {
                if outcome == Outcome::Unknown || (!accepted && signal == Signal::CsStop) {
                    self.disputed_tone = Some(ticket);
                }
                self.tones.complete(
                    self.last_time,
                    call,
                    signal,
                    pending.serial.ok_or(Error::Protocol)?,
                    outcome,
                );
            }
            Command::Ringback(_) => (),
        }
        let mut update = self.advance()?;
        update.reply = reply;
        update.fault = match outcome {
            Outcome::Confirmed => None,
            Outcome::Rejected => Some(Error::Rejected),
            Outcome::Unknown => Some(Error::Aborted),
        };
        Ok(update)
    }
}
