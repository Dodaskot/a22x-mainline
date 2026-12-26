//! Single MM executor for the effects of a22x-audio-core on both slots.
//! All descriptors are explicitly supplied. This library never opens a bus,
//! starts a service, schedules a thread or transmits DTMF.
//!
//! All now_ns and deadline_ns values use CLOCK_BOOTTIME. The core provides
//! the voice helper's separate CLOCK_MONOTONIC tokens in control effects.
//!
//! ```
//! use a22x_audio_core::{Error, State, Update};
//! use a22x_audio_io::{AudioIo, Config, Notice};
//!
//! // MM chooses the installed, BOOT or selected layout before dispatch.
//! fn selected(config: Config) -> Result<AudioIo, a22x_audio_io::Error> {
//!     AudioIo::open_selected(config)
//! }
//! fn receive(core: &mut State, now_ns: u64, notice: &Notice) -> Result<Update, Error> {
//!     core.observe(notice.binding(), now_ns, notice.event())
//! }
//! assert_eq!(a22x_audio_io::STATUS, "a22x-voice-bt-status");
//! ```
#![deny(unsafe_op_in_unsafe_fn)]

mod files;
mod process;

use a22x_audio_core::{
    Binding, Command, Control, Effect, Event, Helper, Outcome, Route, Session, Ticket, HFP_STOP_MS,
    VOICE_STOP_MS, WAKE_STOP_MS,
};
use files::{Commit, Files, Publication, Stamp};
pub use files::{CONTROL, STATUS, TONE};
use process::{Process, Program};
use std::fs::File;

const CHECK_NS: u64 = 250_000_000;
const STOP_POLL_NS: u64 = 20_000_000;
/// While a headset has the call. Nobody hears anything after the helper.
const LINKED_NS: u64 = 100_000_000;
/// For one attempt to clean up without a call. The next one comes later.
const CLEAN_NS: u64 = 4_000_000_000;
const REAP_NS: u64 = 1_000_000_000;
/// A voice which has not reported yet is asked often, but not for ever.
const READY_NS: u64 = 15_000_000_000;
const SELECTED_RUNTIME: &str = "/run/a22x-selected";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Busy,
    Io,
    Malformed,
    Stale,
    Uncertain,
    UnsafeFile,
    Unsupported,
    WrongState,
}

impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::Io
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// The owner verifies the role and provenance of both opened programs.
/// The same UID owns the directory, commands and helper status files.
pub struct Config {
    pub root: File,
    pub uid: u32,
    pub voice: File,
    pub inhibit: File,
    /// MM's silent output descriptor. No output is captured or logged here.
    pub sink: File,
}

#[must_use]
pub struct Completion {
    pub ticket: Ticket,
    pub io_serial: u64,
    pub outcome: Outcome,
    status: Option<String>,
}

impl Completion {
    pub fn event(&self) -> Event<'_> {
        Event::Completed {
            ticket: self.ticket,
            outcome: self.outcome,
            status: self.status.as_deref(),
        }
    }
}

#[must_use]
pub enum Notice {
    Completed(Completion),
    Exited {
        session: Session,
        status: Option<String>,
    },
}

impl Notice {
    pub fn binding(&self) -> Binding {
        match self {
            Self::Completed(c) => c.ticket.binding(),
            Self::Exited { session, .. } => session.start.binding(),
        }
    }

    pub fn event(&self) -> Event<'_> {
        match self {
            Self::Completed(c) => c.event(),
            Self::Exited { session, status } => Event::Exited {
                session: *session,
                status: status.as_deref(),
            },
        }
    }
}

#[derive(Clone, Copy)]
struct Stop {
    session: Session,
    ticket: Ticket,
    serial: u64,
    deadline: u64,
    forced: bool,
}

/// A route still lacking positive local confirmation after its owner exited.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Release {
    pub session: Session,
    pub token: u64,
    pub io_serial: u64,
}

struct Dispute {
    ticket: Ticket,
    serial: u64,
    op: Publication,
    before: Option<Stamp>,
}

struct Ringback {
    publication: Ticket,
    voice: Option<Session>,
    tone: files::Tone,
}

pub struct AudioIo {
    voice: Program,
    inhibit: Program,
    sink: File,
    speech: Option<Process>,
    speech_since: u64,
    wake: Option<Process>,
    owner: Option<Binding>,
    // Generation and last core effect sequence, retained across SIM turns.
    seen: [(u64, u64); 2],
    serial: u64,
    now: u64,
    last_poll: u64,
    stop: Option<Stop>,
    dispute: Option<Dispute>,
    rejected_removal: Option<(Ticket, u64, Publication)>,
    hfp: Option<Release>,
    /// The last voice helper was killed or has failed.
    unclean: bool,
    cleaner: Option<Process>,
    cleanings: u32,
    clean_at: u64,
    last_token: u64,
    confirmed_control: Option<Control>,
    ringback: Option<Ringback>,
    terminal: bool,
    // Drop the writer lock only after both Process values have been dropped.
    files: Files,
}

pub type Io = AudioIo;

impl AudioIo {
    /// The BOOT layout selects the bundled HFP component under /run/a22x.
    pub fn open_boot(config: Config) -> Result<Self> {
        let mut io = Self::open(config)?;
        io.voice.runtime = Some("/run/a22x");
        Ok(io)
    }

    /// Explicit runtime selected by the portable MM unit. Never fall back to
    /// the BOOT or installed layout when this configuration fails.
    pub fn open_selected(config: Config) -> Result<Self> {
        let mut io = Self::open(config)?;
        io.voice.runtime = Some(SELECTED_RUNTIME);
        Ok(io)
    }

    /// Reports the fixed layout chosen by MM when opening the verified
    /// programs. Does not read the environment or authorize a call.
    pub fn selected_runtime(&self) -> bool {
        self.voice.runtime == Some(SELECTED_RUNTIME)
    }

    pub fn open(config: Config) -> Result<Self> {
        process::check_fd(&config.root, false)?;
        process::check_fd(&config.sink, true)?;
        let voice = Program::new(config.voice, config.uid)?;
        let inhibit = Program::new(config.inhibit, config.uid)?;
        Ok(Self {
            files: Files::open(config.root, config.uid)?,
            voice,
            inhibit,
            sink: config.sink,
            speech: None,
            speech_since: 0,
            wake: None,
            owner: None,
            seen: [(0, 0); 2],
            serial: 0,
            now: 0,
            last_poll: 0,
            stop: None,
            dispute: None,
            rejected_removal: None,
            hfp: None,
            unclean: false,
            cleaner: None,
            cleanings: 0,
            clean_at: 0,
            last_token: 0,
            confirmed_control: None,
            ringback: None,
            terminal: false,
        })
    }

    pub fn owner(&self) -> Option<Binding> {
        self.owner
    }

    /// Last admitted attempt, including a rejected cleanup. The global MM
    /// allocator can avoid needing this accessor by using apply directly.
    pub fn last_io_serial(&self) -> u64 {
        self.serial
    }

    pub fn session(&self, helper: Helper) -> Option<Session> {
        self.child(helper).as_ref().map(|p| p.session)
    }

    /// Clearing public Bluetooth flags cannot settle an outstanding token.
    /// Both a live owner and its final status can still owe route release.
    pub fn local_route_ready(&self) -> bool {
        !self.terminal
            && self.stop.is_none()
            && self.hfp.is_none()
            && self.rejected_removal.is_none()
            && self.uncertain().is_none()
    }

    /// Discovery may span several event-loop turns. Before accepting a
    /// sample, require the same live helper and an undisputed local route.
    /// A reaped helper is still reported by poll() with its final status.
    pub fn headset_ready(&mut self, session: Session) -> bool {
        session.helper == Helper::Voice
            && self.owner == Some(session.start.binding())
            && self.local_route_ready()
            && self
                .process(session)
                .is_ok_and(|p| matches!(p.exited(), Ok(false)))
    }

    fn child(&self, helper: Helper) -> &Option<Process> {
        match helper {
            Helper::Voice => &self.speech,
            Helper::Inhibit => &self.wake,
        }
    }

    fn child_mut(&mut self, helper: Helper) -> &mut Option<Process> {
        match helper {
            Helper::Voice => &mut self.speech,
            Helper::Inhibit => &mut self.wake,
        }
    }

    fn process(&mut self, session: Session) -> Result<&mut Process> {
        self.child_mut(session.helper)
            .as_mut()
            .filter(|p| p.session == session)
            .ok_or(Error::Stale)
    }

    pub fn uncertain(&self) -> Option<(Binding, u64)> {
        if let Some(d) = &self.dispute {
            return Some((d.ticket.binding(), d.serial));
        }
        [&self.speech, &self.wake].into_iter().find_map(|child| {
            let proc = child.as_ref()?;
            Some((proc.session.start.binding(), proc.disputed?))
        })
    }

    /// The old helper may have published a final status just before exit.
    /// No new audio lease is admitted while this release is unresolved.
    pub fn pending_release(&self) -> Option<Release> {
        self.hfp.filter(|_| self.speech.is_none())
    }

    /// Check only a fresh, exact reverted acknowledgement. Neither process
    /// exit nor a different or malformed token can establish local routing.
    pub fn reconcile_release(&mut self, release: Release) -> Result<()> {
        if self.pending_release() != Some(release) {
            return Err(Error::Stale);
        }
        // Its last step switches the driver off, after the word.
        if self.cleaner.is_some() {
            return Err(Error::Uncertain);
        }
        if !self
            .files
            .status(release.token)?
            .is_some_and(|s| s.ends_with(" reverted"))
        {
            return Err(Error::Uncertain);
        }
        self.hfp = None;
        (self.cleanings, self.clean_at) = (0, 0);
        Ok(())
    }

    /// The last helper was killed with the end of its call, and the next call
    /// can be one of the other SIM, which waits for this word. The caller
    /// checks core.quiescent() and asks again with every turn.
    pub fn clean(&mut self, now: u64) {
        let Some(release) = self.pending_release().filter(|_| self.stop.is_none()) else {
            return;
        };
        if let Some(cleaner) = self.cleaner.as_mut() {
            // Dropping it kills and reaps one which does not end.
            if cleaner.exited() != Ok(false) || now >= self.clean_at {
                self.cleaner = None;
            }
        } else if now >= self.clean_at {
            self.clean_at = now.saturating_add(CLEAN_NS << self.cleanings.min(6));
            self.cleanings += 1;
            let (session, token) = (release.session, release.token);
            self.cleaner = self.voice.clean(session, &self.sink, token).ok();
        }
    }

    /// The caller checks core.quiescent() before transferring the shared lease.
    pub fn release(&mut self, binding: Binding) -> Result<()> {
        if self.terminal || self.owner != Some(binding) {
            return Err(Error::Stale);
        }
        if self.pending_release().is_some() {
            return Err(Error::Uncertain);
        }
        if self.stop.is_some()
            || self.uncertain().is_some()
            || self.speech.is_some()
            || self.wake.is_some()
            || self.confirmed_control.is_some()
            || !self.files.clear()?
        {
            return Err(Error::Busy);
        }
        self.rejected_removal = None;
        self.owner = None;
        Ok(())
    }

    fn admit(&mut self, binding: Binding, serial: u64, now: u64, effect: &Effect) -> Result<()> {
        let ticket = effect.ticket;
        let (generation, sequence) = self.seen[binding.slot as usize];
        if self.terminal
            || binding != ticket.binding()
            || binding.generation == 0
            || binding.generation < generation
            || (binding.generation == generation && ticket.sequence() <= sequence)
            || serial <= self.serial
            || now < self.now
        {
            return Err(Error::Stale);
        }
        if matches!(effect.command, Command::Dtmf { .. }) {
            return Err(Error::Unsupported);
        }
        if self.stop.is_some() || self.owner.is_some_and(|owner| owner != binding) {
            return Err(Error::Busy);
        }
        // Independent termination stays available during uncertain publication.
        if self.uncertain().is_some() && !matches!(effect.command, Command::Stop { .. }) {
            return Err(Error::Uncertain);
        }
        self.seen[binding.slot as usize] = (binding.generation, ticket.sequence());
        self.owner = Some(binding);
        self.serial = serial;
        self.now = now;
        Ok(())
    }

    /// Convenience form with an allocator local to this executor.
    pub fn execute(&mut self, effect: &Effect, now_ns: u64) -> Result<Option<Completion>> {
        let serial = self.serial.checked_add(1).ok_or(Error::Stale)?;
        self.apply(effect.ticket.binding(), serial, now_ns, effect)
    }

    /// Explicit MM I/O serial. A successful None means a Stop is in progress.
    /// No other effect is submitted until poll reports its completion.
    pub fn apply(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        effect: &Effect,
    ) -> Result<Option<Completion>> {
        self.admit(binding, serial, now_ns, effect)?;
        let ticket = effect.ticket;
        let mut outcome = Outcome::Confirmed;
        match effect.command {
            Command::Control(ctl) => {
                if let Some(control) = ctl {
                    self.validate(control)?;
                }
                outcome = self.publish(ticket, serial, Publication::Control(ctl))?;
            }
            Command::Ringback(on) => {
                outcome = self.publish(ticket, serial, Publication::Tone(on))?;
            }
            Command::Start(session) | Command::PrepareReceive { session, .. } => {
                let prepare = matches!(effect.command, Command::PrepareReceive { .. });
                if session.start != ticket || self.session(session.helper).is_some() {
                    return Err(Error::Busy);
                }
                self.files.check()?;
                let program = match session.helper {
                    Helper::Voice => {
                        if !self.files.local_control(self.confirmed_control)? {
                            return Err(Error::WrongState);
                        }
                        &self.voice
                    }
                    Helper::Inhibit => &self.inhibit,
                };
                // Only the helper itself can put the mixer right. A request
                // whose owner is gone passes to its successor.
                if session.helper == Helper::Voice {
                    self.cleaner = None;
                }
                let open = self.hfp.map(|release| release.token);
                let left = open
                    .or(self.unclean.then_some(0))
                    .filter(|_| session.helper == Helper::Voice);
                let child = program.start(session, &self.sink, prepare, left)?;
                if session.helper == Helper::Voice {
                    self.unclean = false;
                    if let Some(release) = self.hfp.as_mut() {
                        release.session = session;
                    }
                }
                // On an initial RingingOut roster the core publishes the
                // tone immediately before starting the matching voice.
                if session.helper == Helper::Voice && !prepare {
                    if let Some(r) = self.ringback.as_mut().filter(|r| {
                        r.voice.is_none()
                            && r.publication.binding() == binding
                            && r.publication.sequence().checked_add(1) == Some(ticket.sequence())
                    }) {
                        r.voice = Some(session);
                    }
                }
                *self.child_mut(session.helper) = Some(child);
                self.last_poll = now_ns;
                if session.helper == Helper::Voice {
                    self.speech_since = now_ns;
                }
            }
            Command::ActivateReceive(session) => {
                if session.helper != Helper::Voice
                    || self.session(Helper::Voice) != Some(session)
                    || session.start.binding() != binding
                {
                    return Err(Error::Stale);
                }
                self.files.check()?;
                let open = self.hfp.map(|release| release.token);
                if open != self.process(session)?.left.filter(|_| open.is_some())
                    || !self.files.local_control(self.confirmed_control)?
                {
                    return Err(Error::WrongState);
                }
                self.process(session)?.activate()?;
            }
            Command::Stop { session, grace_ms } => {
                let allowed = match session.helper {
                    Helper::Voice => matches!(grace_ms, VOICE_STOP_MS | HFP_STOP_MS),
                    Helper::Inhibit => grace_ms == WAKE_STOP_MS,
                };
                if !allowed || session.start.binding() != binding {
                    return Err(Error::Stale);
                }
                let child = self.process(session)?;
                if child.disputed.is_some() {
                    return Err(Error::Uncertain);
                }
                if child.token.is_some() && grace_ms != HFP_STOP_MS {
                    return Err(Error::Malformed);
                }
                if child.exited()? {
                    let status = self.finish(session);
                    return Ok(Some(Completion {
                        ticket,
                        io_serial: serial,
                        outcome,
                        status,
                    }));
                }
                child.terminate()?;
                self.stop = Some(Stop {
                    session,
                    ticket,
                    serial,
                    forced: false,
                    deadline: now_ns.saturating_add(u64::from(grace_ms) * 1_000_000),
                });
                self.last_poll = now_ns;
                return Ok(None);
            }
            Command::Dtmf { .. } => return Err(Error::Unsupported),
        }
        Ok(Some(Completion {
            ticket,
            io_serial: serial,
            outcome,
            status: None,
        }))
    }

    fn validate(&mut self, ctl: Control) -> Result<()> {
        if ctl.bt.is_some() != (ctl.route == Route::Bluetooth)
            || ctl.bt.is_some() && ctl.bt_release.is_some()
        {
            return Err(Error::Malformed);
        }
        if let Some(token) = ctl.bt.or(ctl.bt_release) {
            let child = self.speech.as_mut().ok_or(Error::WrongState)?;
            if token == 0 || child.exited()? {
                return Err(Error::WrongState);
            }
            if child.token.is_none() && self.hfp.is_some() {
                return Err(Error::Busy);
            }
            if ctl.bt_release.is_some() && (child.token != Some(token) || self.hfp.is_none()) {
                return Err(Error::Stale);
            }
            if child.token != Some(token)
                && (token <= self.last_token || self.files.status(token)?.is_some())
            {
                return Err(Error::Stale);
            }
            if let Some(old) = child.token {
                if token < old {
                    return Err(Error::Stale);
                }
                if token == old && ctl.bt.is_some() && self.hfp.is_none() {
                    return Err(Error::Stale);
                }
                if token != old && self.hfp.is_some() {
                    if !self
                        .files
                        .status(old)?
                        .is_some_and(|s| s.ends_with(" reverted"))
                    {
                        return Err(Error::Busy);
                    }
                    self.hfp = None;
                }
            }
        }
        Ok(())
    }

    fn track_token(&mut self, op: Publication, serial: u64) {
        if let Publication::Control(Some(Control {
            bt: Some(token), ..
        })) = op
        {
            if let Some(p) = self.speech.as_mut() {
                if p.token != Some(token) {
                    self.last_token = token;
                    self.hfp = Some(Release {
                        session: p.session,
                        token,
                        io_serial: serial,
                    });
                    p.token = Some(token);
                }
            }
        }
    }

    fn publish(&mut self, ticket: Ticket, serial: u64, op: Publication) -> Result<Outcome> {
        if matches!(op, Publication::Tone(_)) {
            // Neither a failed write nor later content-only reconciliation
            // can grant a terminal right to remove this pathname.
            self.ringback = None;
        }
        let commit = match self.files.publish(op, serial) {
            Ok(commit) => commit,
            Err(error) => {
                if matches!(op, Publication::Control(None) | Publication::Tone(false)) {
                    self.rejected_removal = Some((ticket, serial, op));
                }
                return Err(error);
            }
        };
        // A failed post-publication sync can still have exposed a new token.
        self.track_token(op, serial);
        match commit {
            Commit::Done(tone) => {
                if let Some(tone) = tone {
                    self.ringback = Some(Ringback {
                        publication: ticket,
                        voice: self.session(Helper::Voice),
                        tone,
                    });
                }
                if let Publication::Control(ctl) = op {
                    self.confirmed_control = ctl;
                }
                Ok(Outcome::Confirmed)
            }
            Commit::Unknown { before } => {
                self.dispute = Some(Dispute {
                    ticket,
                    serial,
                    op,
                    before,
                });
                Ok(Outcome::Unknown)
            }
        }
    }

    /// Re-read and sync the actual file. Never repeat a publication.
    pub fn reconcile(&mut self, binding: Binding, serial: u64) -> Result<Event<'static>> {
        if self.stop.is_some() {
            return Err(Error::Busy);
        }
        if self.dispute.is_none() {
            // A rejected end-of-call unlink also blocks the core. Confirm only
            // an independently observed absence, without reissuing unlink.
            let (ticket, _, op) = self
                .rejected_removal
                .filter(|(t, s, _)| t.binding() == binding && *s == serial)
                .ok_or(Error::Stale)?;
            if !self.files.reconcile(op, None)? {
                return Err(Error::Uncertain);
            }
            if matches!(op, Publication::Control(None)) {
                self.confirmed_control = None;
            }
            self.rejected_removal = None;
            return Ok(Event::Reconciled {
                ticket,
                applied: true,
            });
        }
        let d = self
            .dispute
            .as_ref()
            .filter(|d| d.ticket.binding() == binding && d.serial == serial)
            .ok_or(Error::Stale)?;
        let applied = self.files.reconcile(d.op, d.before)?;
        let ticket = d.ticket;
        if let (true, Publication::Control(ctl)) = (applied, d.op) {
            self.confirmed_control = ctl;
        }
        if !applied && self.hfp.is_some_and(|route| route.io_serial == serial) {
            self.hfp = None;
            if let Some(child) = self.speech.as_mut() {
                child.token = None;
            }
        }
        self.dispute = None;
        Ok(Event::Reconciled { ticket, applied })
    }

    /// Missing or unrelated status never releases an old route.
    pub fn bluetooth_status(&mut self, session: Session) -> Result<Option<String>> {
        let child = self
            .speech
            .as_ref()
            .filter(|p| p.session == session)
            .ok_or(Error::Stale)?;
        let Some(token) = child.token.or(child.left) else {
            return Ok(None);
        };
        let status = self.files.status(token)?;
        if status.as_deref().is_some_and(|s| s.ends_with(" reverted")) {
            self.hfp = None;
        }
        Ok(status)
    }

    /// The modem has confirmed the speech channel of this very helper, and
    /// nobody is ending it.
    pub fn speech_ready(&self, session: Session) -> bool {
        self.stop.is_none()
            && self
                .speech
                .as_ref()
                .is_some_and(|p| p.session == session && p.ready())
    }

    fn finish(&mut self, session: Session) -> Option<String> {
        // Obtain the last generation-bound sample after reap, before removing
        // the session. Invalid inputs are passed to the core as missing.
        let status = self.bluetooth_status(session).ok().flatten();
        if session.helper == Helper::Voice {
            self.unclean = self.speech.as_ref().is_some_and(|p| !p.clean);
        }
        *self.child_mut(session.helper) = None;
        status
    }

    /// Terminal path for the still-admitted MM owner. Never completes an
    /// audio-core ticket, reconciles external effects or releases a lease.
    /// The caller must exit on success and on failure alike.
    pub fn finish_local_ringback(
        &mut self,
        voice: Session,
        mut permitted: impl FnMut() -> bool,
    ) -> Result<()> {
        let binding = voice.start.binding();
        if self.owner != Some(binding)
            || voice.helper != Helper::Voice
            || self.session(Helper::Voice) != Some(voice)
            || !self.local_route_ready()
            || self.confirmed_control.is_some()
        {
            return Err(Error::Stale);
        }
        let ring = self
            .ringback
            .take()
            .filter(|r| r.voice == Some(voice) && r.publication.binding() == binding)
            .ok_or(Error::Stale)?;
        self.terminal = true;
        let files = &self.files;
        self.speech.as_mut().ok_or(Error::Stale)?.finish_voice(|| {
            if !permitted() {
                return Err(Error::Stale);
            }
            files.check_tone(&ring.tone)
        })?;
        if !permitted() {
            return Err(Error::Stale);
        }
        files.finish_tone(ring.tone)
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        if let Some(stop) = self.stop {
            return Some(
                stop.deadline
                    .min(self.last_poll.saturating_add(STOP_POLL_NS)),
            );
        }
        if self.pending_release().is_some() {
            return Some(match self.cleaner {
                Some(_) => self.last_poll.saturating_add(LINKED_NS),
                None => self.clean_at.max(self.last_poll.saturating_add(LINKED_NS)),
            });
        }
        let waits = self.speech.as_ref().is_some_and(Process::may_report)
            && self.now < self.speech_since.saturating_add(READY_NS);
        let pause = match self.hfp {
            _ if waits => STOP_POLL_NS,
            Some(_) => LINKED_NS,
            None => CHECK_NS,
        };
        (self.speech.is_some() || self.wake.is_some())
            .then_some(self.last_poll.saturating_add(pause))
    }

    /// Nonblocking reap. A timeout authorizes one forced termination of the
    /// same owned process, never a repeated TERM or a second launch.
    pub fn poll(&mut self, now_ns: u64) -> Result<Option<Notice>> {
        if self.terminal || now_ns < self.now {
            return Err(Error::Stale);
        }
        self.now = now_ns;
        self.last_poll = now_ns;
        if let Some(mut stop) = self.stop {
            let child = self.process(stop.session)?;
            let (outcome, status) = match child.exited() {
                Ok(true) => (Outcome::Confirmed, self.finish(stop.session)),
                Ok(false) if now_ns < stop.deadline => return Ok(None),
                Ok(false) if !stop.forced && child.force().is_ok() => {
                    stop.forced = true;
                    stop.deadline = now_ns.saturating_add(REAP_NS);
                    self.stop = Some(stop);
                    return Ok(None);
                }
                _ => {
                    child.disputed = Some(stop.serial);
                    (Outcome::Unknown, None)
                }
            };
            self.stop = None;
            return Ok(Some(Notice::Completed(Completion {
                ticket: stop.ticket,
                io_serial: stop.serial,
                outcome,
                status,
            })));
        }
        if let Some(voice) = self.speech.as_mut() {
            voice.listen();
        }
        for helper in [Helper::Voice, Helper::Inhibit] {
            if let Some(child) = self.child_mut(helper).as_mut() {
                if child.exited()? {
                    let session = child.session;
                    let status = self.finish(session);
                    return Ok(Some(Notice::Exited { session, status }));
                }
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
#[path = "../tests/support/dir.rs"]
mod dir;

#[cfg(test)]
mod tests {
    use super::*;
    use a22x_audio_core::{Request, State};
    use a22x_telephony::subscription::Slot;
    use std::{fs, os::unix::fs::MetadataExt};

    #[test]
    fn an_unknown_tone_cannot_gain_ownership_from_readback() {
        use a22x_audio_core::{Bearer, Call, Calls, Phase, RINGBACK};
        use a22x_telephony::{
            backend::Backend,
            subscription::{Line, LineState, Selection},
        };
        use std::num::NonZeroU32;
        let temp = dir::Temp::new();
        temp.program(b"\x7fELF");
        let mut io = AudioIo::open(temp.config()).unwrap();
        let owner = Binding {
            slot: Slot::One,
            generation: 1,
        };
        let mut backend = Backend::new(NonZeroU32::MIN);
        backend
            .update_line(Line {
                owner,
                state: LineState::Home,
            })
            .unwrap();
        let call = Call {
            id: backend
                .create_call(Selection::Explicit(owner.slot), "0".into())
                .unwrap(),
            bearer: Bearer::Ims,
            phase: Phase::RingingOut,
            closing: false,
        };
        let mut core = State::new(owner);
        let ring = core
            .observe(
                owner,
                1,
                Event::Calls(Calls {
                    list: &[call],
                    volte_path: Some(call.id),
                    ..Default::default()
                }),
            )
            .unwrap()
            .effect
            .unwrap();
        assert!(matches!(ring.command, Command::Ringback(true)));
        io.files.fail_sync_once = true;
        let lost = io.execute(&ring, 1).unwrap().unwrap();
        assert_eq!(lost.outcome, Outcome::Unknown);
        assert!(io.ringback.is_none());
        assert_eq!(fs::read_to_string(temp.0.join(TONE)).unwrap(), RINGBACK);
        assert!(matches!(
            io.reconcile(owner, lost.io_serial),
            Ok(Event::Reconciled { applied: true, .. })
        ));
        assert!(io.ringback.is_none());
        assert!(temp.0.join(TONE).exists());
    }

    #[test]
    fn lost_sync_confirmation_is_not_replayed() {
        let temp = dir::Temp::new();
        // Non-runnable placeholder. File-only test never calls Start.
        temp.program(b"\x7fELF");
        let mut io = AudioIo::open(temp.config()).unwrap();
        let binding = Binding {
            slot: Slot::One,
            generation: 1,
        };
        let mut core = State::new(binding);
        let effect = core
            .prepare(binding, 1, 10, Request::SetMute(true))
            .unwrap()
            .effect
            .unwrap();
        io.files.fail_sync_once = true;
        let done = io.apply(binding, 52, 10, &effect).unwrap().unwrap();
        assert_eq!(done.outcome, Outcome::Unknown);
        let update = core.observe(binding, 10, done.event()).unwrap();
        assert!(!update.reply.unwrap().accepted);
        let ctl = temp.0.join(CONTROL);
        let inode = ctl.metadata().unwrap().ino();
        assert_eq!(io.uncertain(), Some((binding, 52)));
        assert!(matches!(
            io.apply(binding, 53, 11, &effect),
            Err(Error::Stale)
        ));
        assert!(matches!(io.reconcile(binding, 53), Err(Error::Stale)));
        assert!(!core.properties().mute);
        let reconciled = io.reconcile(binding, 52).unwrap();
        let update = core.observe(binding, 12, reconciled).unwrap();
        assert!(update.reply.is_none() && update.effect.is_none());
        assert_eq!(ctl.metadata().unwrap().ino(), inode);
        assert!(core.properties().mute && !core.uncertain());
        assert!(io.uncertain().is_none());
        assert!(matches!(io.reconcile(binding, 52), Err(Error::Stale)));

        let clear = core
            .prepare(binding, 2, 13, Request::SetMute(false))
            .unwrap()
            .effect
            .unwrap();
        io.files.fail_sync_once = true;
        let done = io.apply(binding, 60, 13, &clear).unwrap().unwrap();
        assert_eq!(done.outcome, Outcome::Unknown);
        assert!(!ctl.exists());
        fs::write(&ctl, "unrelated replacement").unwrap();
        assert!(matches!(io.reconcile(binding, 60), Err(Error::Uncertain)));
        assert_eq!(fs::read_to_string(&ctl).unwrap(), "unrelated replacement");
        fs::remove_file(ctl).unwrap();
        assert!(matches!(
            io.reconcile(binding, 60),
            Ok(Event::Reconciled { applied: true, .. })
        ));
    }
}
