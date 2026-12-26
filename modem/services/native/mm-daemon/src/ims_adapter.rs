//! One IMS runtime for the MM scheduler. C owns the ELF, marker, policy,
//! journal and poll loop. After update(Start), attach with a fresh Work serial.
//! Admission checks and reserves the actual command before the single write.
//! Feed each returned Receipt to local immediately, including Unknown.
//! On each turn consume Update in order. Before executing a requested action
//! reserve its Operation (including the CP step) and recheck the original
//! binding, worker_epoch, registration_epoch and deadline. Synchronous Ports
//! must do this in the callback itself. Their later receipts are final.
//! Process Withdraw by reference in voice first, then move it into USSD for
//! the retiring registration. Refresh registration from readiness after every
//! turn, since public and private notices can arrive in separate turns.
//! Never log subscriber payloads, infer network success from a pipe write,
//! reissue a declined operation or generate an automatic fallback here.

use super::Result;
use a22x_ims_runtime::{
    client::{self, MultiAction, UssiCommand, UssiEvent},
    service::dispatch::{cp, Transmission},
    Attempt, Binding, Command, Config, Decision, Delivery, Demand, Doubt, Error, EventKind, Input,
    Key, Notice, NoticeKind, Observation, Operation, Outcome, Output, Ports, Receipt, Runtime,
    Slot,
};
use a22x_ussd_service as ussd;
use std::os::fd::RawFd;

#[cfg(not(feature = "service"))]
#[path = "fixture_ims.rs"]
pub(crate) mod fixture;

#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "ims_capabilities.rs"]
pub(super) mod capabilities;
#[cfg(not(feature = "guest"))]
#[path = "profile_port.rs"]
pub(super) mod profile_port;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Route {
    /// voice_service::Service::observe_worker, with the original call target.
    Voice,
    /// ussd_service::State::ims_notice_at on SIM1.
    Ussi,
    /// Both consumers can retire the original epoch.
    Withdraw,
    /// One external action. A fresh MM admission is still required.
    Execute,
    /// Control receipt, cancellation, SDP, lease, fault or local bookkeeping.
    Owner,
}

#[must_use]
pub(crate) struct Event {
    pub(crate) worker_epoch: u64,
    pub(crate) registration_epoch: Option<u64>,
    pub(crate) route: Route,
    pub(crate) notice: Notice,
}

/// Different delivery layers use independent evidence. A CP plan can
/// complete with a mixture of verdicts, including explicit refusals.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ResultOf {
    Pipe(Delivery),
    Prepared,
    Delivery(Outcome),
    Control(cp::Verdict),
    Failed(Error),
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Completion {
    pub(crate) worker_epoch: u64,
    pub(crate) operation: Operation,
    pub(crate) serial: Option<u64>,
    pub(crate) result: ResultOf,
}

#[must_use]
#[derive(Default)]
pub(crate) struct Update {
    pub(crate) events: Vec<Event>,
    pub(crate) completed: Vec<Completion>,
    /// Current snapshot, not an instruction to submit a second operation.
    pub(crate) uncertain: Vec<Doubt>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Readiness {
    pub(crate) worker: bool,
    pub(crate) registered: bool,
    pub(crate) voice: bool,
    pub(crate) multi: bool,
    pub(crate) ussi: bool,
}

/// Why an incoming call ended, in one of a few fixed words: the worker's own
/// text can hold an answer of the network and stays out of the journal.
fn incoming_end(cause: &str) -> &'static str {
    ["remote", "declined", "busy", "unanswered", "unavailable"]
        .into_iter()
        .find(|known| *known == cause)
        .unwrap_or("other")
}

/// How a dialed call left IMS, in our own words. Other text never reaches the
/// journal.
fn outgoing_end(event: &client::CallEvent) -> (&'static str, &str) {
    const KNOWN: [&str; 6] = [
        "local",
        "remote",
        "busy",
        "declined",
        "no-such-number",
        "unavailable",
    ];
    match event {
        client::CallEvent::Fallback(_) => ("left IMS", "no INVITE was sent"),
        client::CallEvent::Ended(why) => {
            let own = |word: &str| {
                word.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-')
                    || word.len() == 3 && word.bytes().all(|b| b.is_ascii_digit())
            };
            let known =
                KNOWN.contains(&why.as_str()) || why.strip_prefix("failed:").is_some_and(own);
            ("ended", if known { why } else { "other" })
        }
        _ => ("changed", "other"),
    }
}

impl Event {
    /// Validate a new public call against the live registration, even when
    /// the worker itself survived an earlier registration loss. Existing
    /// legs may still report changes and finish on their original epoch.
    pub(super) fn check_arrival(
        &self,
        has_target: bool,
        current: Option<u64>,
        ready: Readiness,
    ) -> Result<()> {
        let allowed = match self.notice.kind {
            NoticeKind::Voice(EventKind::Incoming(_)) => ready.voice,
            NoticeKind::Voice(EventKind::Leg {
                state: client::LegState::Waiting,
                ..
            }) if !has_target => ready.registered,
            _ => return Ok(()),
        };
        if allowed && matches!(current, Some(1..)) && self.registration_epoch == current {
            Ok(())
        } else {
            Err(Error::Stale)
        }
    }
}

/// Voice and USSI can consume the loss of this particular process once.
/// A separate wait status still belongs to the scheduler after a pipe fault.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Audience {
    Starting,
    Ready,
    // route() stages a whole batch before the consumers can claim its loss.
    // Freeze eligibility at the first fault or wait, including before Ready.
    Closing { was_ready: bool },
    Retired,
}

impl Audience {
    fn open(self) -> bool {
        matches!(self, Self::Starting | Self::Ready)
    }
}

// The dial is the external serial of a written request. A later Hangup
// has its own receipt and cannot replace it. A group owns all legs until
// MultiDone, including the interval after the last Leg::Ended.
#[derive(Clone, Copy, Eq, PartialEq)]
enum VoiceKey {
    Dial {
        serial: u64,
        active: bool,
        hangup: Option<u64>,
    },
    Group,
}

enum VoiceWrite {
    Dial,
    Hangup,
    Other,
}

struct Worker {
    owner: Binding,
    epoch: u64,
    audience: Audience,
    // Keep the first actual wait result with the original child, even if
    // its consumer or the scheduler queue has already failed.
    waited: Option<(i32, bool)>,
    /// Last epoch observed before Close. A terminal notice can arrive after
    /// Runtime::epoch has already been cleared.
    registration: Option<u64>,
    /// Registration that actually reached the public pipe. The dispatcher
    /// can already be preparing the next epoch while older lines drain.
    published: Option<u64>,
    /// A registration withdrawal can precede the last call or group status.
    dialog_epoch: Option<u64>,
    voice_key: Option<VoiceKey>,
    ussi: Option<u64>,
    local: Option<Receipt>,
    // A caller can retain an Event after its deadline. Authorize only an
    // unconsumed entry emitted by this worker, even if a key is copied.
    offered: Vec<Operation>,
    // Exact pipe -> MM translation belongs to Runtime. This upper bound
    // rejects any serial outside the admitted interval for THIS worker.
    last_mm: u64,
    revoked: bool,
    prepare: Option<(client::Ticket, Key)>,
    // Only keys, never payloads. Runtime issues one bounded CP plan at
    // a time. Its individual steps receive their final verdicts together.
    // The last field tells a step whose answer the modem gives itself.
    cp: Vec<(Key, u8, bool)>,
}

impl Worker {
    fn new(owner: Binding, epoch: u64) -> Self {
        Self {
            owner,
            epoch,
            audience: Audience::Starting,
            waited: None,
            registration: None,
            published: None,
            dialog_epoch: None,
            voice_key: None,
            ussi: None,
            local: None,
            offered: Vec::new(),
            last_mm: epoch,
            revoked: false,
            prepare: None,
            cp: Vec::new(),
        }
    }

    fn finish_dialog(&mut self) -> Option<u64> {
        self.voice_key = None;
        self.dialog_epoch.take()
    }

    // A serial within this worker's admitted range can still belong to an
    // earlier dial. Check the original dial before public() changes ownership.
    fn matches_voice(&self, event: &EventKind, serial: Option<u64>) -> bool {
        match event {
            EventKind::Outgoing { dial, event } => {
                matches!(self.voice_key, Some(VoiceKey::Dial { serial: key, .. }) if key == *dial)
                    && (!matches!(event, client::CallEvent::Active) || serial == Some(*dial))
            }
            // A revoked batch can retain Ended while filtering its Incoming.
            // Without a public dialog there is no MM target. An already
            // announced call keeps its own epoch through Unregistered.
            EventKind::Active | EventKind::Ended(_) => {
                self.dialog_epoch.is_some() && self.voice_key.is_none()
            }
            EventKind::Incoming(_) => self.voice_key != Some(VoiceKey::Group),
            // Only the first Active can hand off an existing call. In
            // particular, a late leg cannot appropriate a new pending dial.
            EventKind::Leg {
                state: client::LegState::Active,
                ..
            } => {
                self.dialog_epoch.is_some()
                    && !matches!(self.voice_key, Some(VoiceKey::Dial { active: false, .. }))
            }
            EventKind::Leg { .. } | EventKind::MultiRefused(_) => {
                self.dialog_epoch.is_some() && self.voice_key == Some(VoiceKey::Group)
            }
            // D18 multi_observe permits done before the first leg only
            // when a local release crossed this outgoing call's Active.
            EventKind::MultiDone => {
                self.dialog_epoch.is_some()
                    && match self.voice_key {
                        Some(VoiceKey::Dial {
                            serial: dial,
                            active,
                            hangup,
                        }) => {
                            active
                                && hangup
                                    .is_some_and(|h| serial.is_none_or(|s| s == dial || s == h))
                        }
                        _ => true,
                    }
            }
            _ => true,
        }
    }

    fn observe_loss(&mut self, n: &Notice) -> bool {
        let NoticeKind::Withdraw(kind @ (EventKind::Fault(_) | EventKind::Exited { .. })) = &n.kind
        else {
            return true;
        };
        if n.binding != self.owner || n.serial.is_some() || n.operation.is_some() {
            return false;
        }
        if let EventKind::Exited {
            code,
            signal,
            planned,
        } = *kind
        {
            let rc = match (code, signal) {
                (Some(code @ 0..=255), None) => code,
                (None, Some(signal @ 1..=64)) => -signal,
                _ => return false,
            };
            if *self.waited.get_or_insert((rc, planned)) != (rc, planned) {
                return false;
            }
        }
        if self.audience.open() {
            self.audience = Audience::Closing {
                was_ready: self.audience == Audience::Ready,
            };
        }
        true
    }

    fn readiness(
        &self,
        running: bool,
        current: Option<u64>,
        registered: bool,
        usable: bool,
        multi: bool,
    ) -> Readiness {
        let worker = running && !self.revoked && self.waited.is_none() && self.audience.open();
        let registered = worker && registered && current.is_some() && self.published == current;
        let voice = registered && usable;
        Readiness {
            worker,
            registered,
            voice,
            multi: voice && multi,
            ussi: voice && self.owner.slot == Slot::One && self.ussi == current,
        }
    }

    fn public(&mut self, notice: &NoticeKind, current: Option<u64>) -> (Route, Option<u64>) {
        let previous = self.published.or(self.registration);
        match notice {
            NoticeKind::Withdraw(kind) => {
                // Unregistered may precede the loss of a still public call.
                // In that gap the dispatcher can already be preparing a new
                // registration. Never attribute the old dialog's loss to it.
                let retiring = if matches!(kind, EventKind::Fault(_) | EventKind::Exited { .. }) {
                    let dialog = self.finish_dialog();
                    self.published.or(dialog).or(self.registration)
                } else {
                    previous
                };
                self.ussi = None;
                self.published = None;
                self.registration = None;
                // Revocation has already retired both consumers. A normal
                // stop must still deliver their terminal notification.
                let route = if self.revoked
                    || self.audience == Audience::Retired
                    || !self.audience.open() && matches!(kind, EventKind::Unregistered(_))
                {
                    Route::Owner
                } else {
                    Route::Withdraw
                };
                (route, retiring.or(current))
            }
            NoticeKind::Publish(EventKind::Ready) => {
                self.audience = Audience::Ready;
                (Route::Voice, current.or(previous))
            }
            NoticeKind::Publish(EventKind::Registered) => {
                // An old cookie never grants a session on the next epoch.
                self.ussi = None;
                self.published = current;
                (Route::Voice, current)
            }
            NoticeKind::Publish(EventKind::AlarmUnavailable) => (Route::Owner, current),
            NoticeKind::Publish(_) => (Route::Voice, current.or(previous)),
            NoticeKind::Voice(event) => {
                let original = self.dialog_epoch.or(previous);
                match event {
                    EventKind::Incoming(_) => {
                        if self.voice_key.is_none() {
                            self.dialog_epoch = self.published;
                        }
                        return (Route::Voice, self.published);
                    }
                    EventKind::Outgoing {
                        event: client::CallEvent::Active,
                        ..
                    } => {
                        if let Some(VoiceKey::Dial { active, .. }) = &mut self.voice_key {
                            *active = true;
                        }
                    }
                    EventKind::Leg {
                        state: client::LegState::Active,
                        ..
                    } => {
                        self.voice_key = Some(VoiceKey::Group);
                    }
                    EventKind::Ended(cause) => {
                        #[cfg(not(test))]
                        if self.dialog_epoch.is_some() {
                            eprintln!(
                                "a22x-modemd: ims{} incoming call ended ({})",
                                self.owner.slot.number(),
                                incoming_end(cause)
                            );
                        }
                        #[cfg(test)]
                        let _ = incoming_end(cause);
                        self.finish_dialog();
                    }
                    EventKind::MultiDone
                    | EventKind::Outgoing {
                        event: client::CallEvent::Ended(_) | client::CallEvent::Fallback(_),
                        ..
                    } => {
                        #[cfg(not(test))]
                        if let EventKind::Outgoing { event, .. } = event {
                            let (what, why) = outgoing_end(event);
                            eprintln!(
                                "a22x-modemd: ims{} outgoing call {what} ({why})",
                                self.owner.slot.number()
                            );
                        }
                        self.finish_dialog();
                    }
                    _ => (),
                }
                (Route::Voice, original)
            }
            NoticeKind::Ussi(value) => {
                let epoch = self.published;
                if self.owner.slot != Slot::One || epoch.is_none() {
                    return (Route::Owner, epoch);
                }
                match value {
                    // A delayed Ready cannot create authority on the next
                    // registration. Existing terminal results keep their
                    // original session through the following withdrawal.
                    UssiEvent::Ready { .. } if epoch != current => return (Route::Owner, epoch),
                    UssiEvent::Ready { .. } => self.ussi = epoch,
                    UssiEvent::Error {
                        reason: ussd::Reason::Unsupported,
                        ..
                    } => self.ussi = None,
                    _ => (),
                }
                (Route::Ussi, epoch)
            }
            _ => (Route::Owner, current.or(previous)),
        }
    }

    fn complete(
        &self,
        out: &mut Update,
        operation: Operation,
        serial: Option<u64>,
        result: ResultOf,
    ) {
        out.completed.push(Completion {
            worker_epoch: self.epoch,
            operation,
            serial,
            result,
        });
    }

    fn receipt(&self, out: &mut Update, receipt: Receipt) {
        self.complete(
            out,
            Operation::Pipe(receipt.key),
            receipt.serial,
            ResultOf::Pipe(receipt.delivery),
        );
    }

    /// A plan which ended without a report. In doubt, no step may count as
    /// accepted or safe to submit again. Otherwise the driver has proved that
    /// no step is still open: a queued one was written, and one with a verdict
    /// had it before the next step, or was never written.
    fn end_control(&mut self, key: Key, uncertain: bool, out: &mut Update) {
        for &(_, step, answered) in self.cp.iter().filter(|(k, ..)| *k == key) {
            let result = match (uncertain, answered) {
                (true, _) => ResultOf::Unknown,
                (false, true) => ResultOf::Control(cp::Verdict::Refused),
                (false, false) => ResultOf::Control(cp::Verdict::Queued),
            };
            self.complete(out, Operation::Cp { key, step }, None, result);
        }
        self.cp.retain(|(k, ..)| *k != key);
    }

    fn retire(&mut self, out: &mut Update) {
        self.offered.clear();
        if let Some((_, key)) = self.prepare.take() {
            self.complete(
                out,
                Operation::Dispatch(key),
                None,
                ResultOf::Failed(Error::Aborted),
            );
        }
        while let Some(&(key, ..)) = self.cp.last() {
            self.end_control(key, true, out);
        }
    }

    fn action(&mut self, value: &Output, out: &mut Update) -> Route {
        match value {
            Output::Prepare { key, ticket, .. } | Output::Protected { key, ticket, .. } => {
                self.prepare = Some((*ticket, *key));
                return Route::Execute;
            }
            Output::Send { .. } => return Route::Execute,
            Output::Cp(intent) => {
                self.cp.push((
                    Key {
                        binding: self.owner,
                        serial: intent.token.serial,
                    },
                    intent.token.step,
                    matches!(intent.wait, cp::Wait::Verdict { .. }),
                ));
                return Route::Execute;
            }
            Output::Cancel { ticket, .. } => {
                if let Some((_, key)) = self.prepare.filter(|(t, _)| t == ticket) {
                    self.prepare = None;
                    self.complete(
                        out,
                        Operation::Dispatch(key),
                        None,
                        ResultOf::Failed(Error::Aborted),
                    );
                }
            }
            Output::InlineReceipt { key, outcome, .. } => {
                self.complete(
                    out,
                    Operation::Dispatch(*key),
                    None,
                    ResultOf::Delivery(*outcome),
                );
            }
            Output::ControlReceipt { key, report } => {
                for receipt in report.results() {
                    let op = Operation::Cp {
                        key: *key,
                        step: receipt.token.step,
                    };
                    self.complete(out, op, None, ResultOf::Control(receipt.verdict));
                }
                self.cp.retain(|(k, ..)| k != key);
            }
            Output::Declined(f) => {
                if self.prepare.is_some_and(|(_, k)| k == f.key) {
                    self.prepare = None;
                }
                if self.cp.iter().any(|(key, ..)| *key == f.key) {
                    self.end_control(f.key, f.uncertain, out);
                    return Route::Owner;
                }
                let op = Operation::Dispatch(f.key);
                // InlineReceipt and Declined may describe the same callback.
                if !out.completed.iter().any(|c| c.operation == op) {
                    let result = if f.uncertain {
                        ResultOf::Unknown
                    } else {
                        ResultOf::Failed(f.error)
                    };
                    self.complete(out, op, None, result);
                }
            }
            Output::SdpVersion { .. } | Output::Lease { .. } | Output::Sms(_) => (),
            // ims-service consumes both internally.
            Output::Publish(_) | Output::Observe { .. } => (),
        }
        Route::Owner
    }
}

pub(crate) struct Controller {
    #[cfg(not(feature = "service"))]
    lab: fixture::Lab,
    runtime: Runtime,
    workers: [Option<Worker>; 2],
    start: [Option<Binding>; 2],
    failed: bool,
    /// A line in doubt, whose worker is on its way out.
    fenced: [bool; 2],
    /// Its owner has not yet forgotten what that client had open.
    left: [bool; 2],
}

impl Controller {
    pub(crate) fn new(last: u64) -> Self {
        Self {
            #[cfg(not(feature = "service"))]
            lab: Default::default(),
            runtime: Runtime::with_serial(last),
            workers: [None, None],
            start: [None; 2],
            failed: false,
            fenced: [false; 2],
            left: [false; 2],
        }
    }

    fn worker(&self, b: Binding) -> Result<&Worker> {
        self.workers[b.slot as usize]
            .as_ref()
            .filter(|w| w.owner == b)
            .ok_or(Error::Stale)
    }

    pub(crate) fn binding(&self, slot: Slot) -> Option<Binding> {
        #[cfg(not(feature = "service"))]
        if let Some(owner) = self.lab.binding(slot) {
            return Some(owner);
        }
        self.runtime.binding(slot)
    }

    /// This worker is over with all its receipts. The slot keeps its record
    /// for the serial numbers of the next one.
    pub(crate) fn ended(&self, owner: Binding) -> bool {
        self.runtime.drained(owner)
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn phase(&self, owner: Binding) -> Option<a22x_ims_runtime::Phase> {
        self.runtime.phase(owner)
    }

    pub(crate) fn worker_epoch(&self, b: Binding) -> Option<u64> {
        #[cfg(not(feature = "service"))]
        if let Some(epoch) = self.lab.worker(b) {
            return Some(epoch);
        }
        self.worker(b).ok().map(|w| w.epoch)
    }

    pub(super) fn wait_status(&self, b: Binding, epoch: u64) -> Option<(i32, bool)> {
        self.worker(b).ok().filter(|w| w.epoch == epoch)?.waited
    }

    /// A private acceptance can precede Incoming on stdout. Conversely the
    /// client can have read Ended before its public notice reaches MM.
    pub(super) fn voice_busy(&self) -> bool {
        self.failed
            || self.workers.iter().flatten().any(|w| {
                self.uncertain(w.owner.slot).is_some()
                    || w.dialog_epoch.is_some()
                    || self.runtime.owns_voice(w.owner)
            })
    }

    pub(super) fn stopping_voice(&self, b: Binding) -> Option<u64> {
        let w = self.worker(b).ok()?;
        (w.audience == Audience::Ready
            && !w.revoked
            && !self.failed
            && matches!(
                self.runtime.phase(b),
                Some(
                    a22x_ims_runtime::Phase::Stopping
                        | a22x_ims_runtime::Phase::Terminating
                        | a22x_ims_runtime::Phase::Killing
                )
            ))
        .then_some(w.epoch)
    }

    pub(crate) fn registration_epoch(&self, b: Binding) -> Option<u64> {
        #[cfg(not(feature = "service"))]
        if self.lab.worker(b).is_some() {
            return self.lab.registration(b);
        }
        self.runtime.epoch(b)
    }

    pub(super) fn decision(&self, b: Binding, demand: Demand) -> Result<Decision> {
        self.runtime.decision(b, demand)
    }

    /// The end of the pause after a worker which ended by itself.
    pub(crate) fn pause(&self, slot: Slot) -> Option<u64> {
        self.runtime.cooldown(slot).until_ns()
    }

    pub(crate) fn update(&mut self, b: Binding, demand: Demand) -> Result<Decision> {
        let i = b.slot as usize;
        let decision = self.runtime.update(b, demand)?;
        self.start[i] = (decision == Decision::Start).then_some(b);
        if matches!(decision, Decision::Revoke(_)) {
            self.revoke(i);
        }
        Ok(decision)
    }

    pub(crate) fn attach(
        &mut self,
        b: Binding,
        serial: u64,
        config: Config,
        admit: impl FnOnce(Attempt) -> Result<()>,
    ) -> Result<()> {
        let i = b.slot as usize;
        if self.failed
            || self.workers[i]
                .as_ref()
                .is_some_and(|w| w.local.is_some() || w.waited.is_none())
            || self.uncertain(b.slot).is_some()
        {
            return Err(Error::InProgress);
        }
        if self.start[i] != Some(b) {
            return Err(Error::WrongState);
        }
        self.start[i] = None;
        self.runtime.attach(b, serial, config, admit)?;
        self.workers[i] = Some(Worker::new(b, serial));
        Ok(())
    }

    pub(crate) fn sms_line(
        &mut self,
        b: Binding,
        worker: u64,
        declared: bool,
        line: a22x_ims_runtime::service::dispatch::sms::submit::Line,
    ) -> Result<()> {
        if self.worker(b)?.epoch != worker {
            return Err(Error::Stale);
        }
        self.runtime.sms_line(b, declared, line)
    }

    pub(crate) fn sms_ready(&self, b: Binding) -> bool {
        self.readiness(b).voice && self.runtime.sms_ready(b)
    }

    pub(crate) fn readiness(&self, b: Binding) -> Readiness {
        #[cfg(not(feature = "service"))]
        if let Some(state) = self.lab.readiness(b) {
            return state;
        }
        let Ok(w) = self.worker(b) else {
            return Readiness::default();
        };
        if self.failed || w.audience != Audience::Ready {
            return Readiness::default();
        }
        w.readiness(
            self.runtime.ready(b) && self.uncertain(b.slot).is_none(),
            self.registration_epoch(b),
            self.runtime.registered(b),
            self.runtime.usable(b),
            self.runtime.multi_ready(b),
        )
    }

    /// Keep a live epoch during temporary LTE loss. An absent act prevents
    /// Start/Reply without making an old epoch eligible for selection again.
    pub(crate) fn ussd_registration(
        &self,
        b: Binding,
        policy: ussd::Policy,
    ) -> Option<ussd::Registration> {
        let ready = self.readiness(b);
        if b.slot != Slot::One
            || !ready.registered
            || !policy.present
            || !policy.enabled
            || policy.stopping
            || policy.pending_end
        {
            return None;
        }
        Some(ussd::Registration {
            owner: b,
            epoch: self.registration_epoch(b)?,
            availability: ussd::Availability {
                registered: true,
                worker_available: true,
                in_call: policy.in_call || self.runtime.owns_voice(b),
                connected: policy.connected,
                switching: policy.switching,
                act: policy.act.filter(|_| ready.ussi),
            },
        })
    }

    fn writable(&self, b: Binding) -> Result<()> {
        let worker = self.worker(b)?;
        if self.failed || worker.local.is_some() || self.uncertain(b.slot).is_some() {
            return Err(Error::InProgress);
        }
        if worker.revoked || !self.runtime.ready(b) {
            return Err(Error::WrongState);
        }
        Ok(())
    }

    pub(crate) fn submit(
        &mut self,
        b: Binding,
        serial: u64,
        value: Command<'_>,
        admit: impl FnOnce(Attempt) -> Result<()>,
    ) -> Result<Receipt> {
        #[cfg(not(feature = "service"))]
        if self.lab.worker(b).is_some() {
            return self.lab.submit(b, serial, value, admit);
        }
        self.writable(b)?;
        let ready = self.readiness(b);
        match &value {
            Command::Dial(_) | Command::Answer if !ready.voice => return Err(Error::WrongState),
            Command::Dial(_) if self.voice_busy() => return Err(Error::InProgress),
            Command::Multi { action, .. } if *action != MultiAction::Drop && !ready.multi => {
                return Err(Error::WrongState);
            }
            Command::DialLeg(_) | Command::Join(_) if !ready.multi => {
                return Err(Error::WrongState)
            }
            Command::Ussi(_) if b.slot != Slot::One => return Err(Error::Unsupported),
            Command::Ussi(UssiCommand::Cancel { .. }) => (),
            Command::Ussi(_) if !ready.ussi => return Err(Error::WrongState),
            // Enabling multiple dialogs precedes registration. Existing
            // calls and dialogs can still be released during radio loss.
            _ => (),
        }
        let write = match &value {
            Command::Dial(_) => VoiceWrite::Dial,
            Command::Hangup => VoiceWrite::Hangup,
            _ => VoiceWrite::Other,
        };
        let receipt = self.runtime.submit(b, serial, value, admit)?;
        self.remember(receipt, write);
        Ok(receipt)
    }

    pub(crate) fn observe(
        &mut self,
        b: Binding,
        serial: u64,
        value: Observation<'_>,
        admit: impl FnOnce(Attempt) -> Result<()>,
    ) -> Result<Receipt> {
        self.writable(b)?;
        match &value {
            Observation::Network(_) => (),
            Observation::Error { epoch }
            | Observation::Removed { epoch, .. }
            | Observation::Failure { epoch, .. } => {
                if self.registration_epoch(b) != Some(*epoch) {
                    return Err(Error::Stale);
                }
            }
            _ => return Err(Error::InvalidArgs),
        }
        let receipt = self.runtime.observe(b, serial, value, admit)?;
        self.remember(receipt, VoiceWrite::Other);
        Ok(receipt)
    }

    fn remember(&mut self, receipt: Receipt, write: VoiceWrite) {
        if let Some(w) = self.workers[receipt.key.binding.slot as usize]
            .as_mut()
            .filter(|w| w.owner == receipt.key.binding)
        {
            w.local = Some(receipt);
            if let Some(mm) = receipt.serial {
                w.last_mm = mm;
                if receipt.delivery == Delivery::Written {
                    match write {
                        VoiceWrite::Dial => {
                            w.dialog_epoch = w.published;
                            w.voice_key = Some(VoiceKey::Dial {
                                serial: mm,
                                active: false,
                                hangup: None,
                            });
                        }
                        VoiceWrite::Hangup => {
                            if let Some(VoiceKey::Dial { hangup, .. }) = &mut w.voice_key {
                                *hangup = Some(mm);
                            }
                        }
                        VoiceWrite::Other => (),
                    }
                }
            }
        }
    }

    /// Consume the exact private receipt once, even after an uncertain
    /// write revoked the stream. Never turn an entered write into Err.
    pub(crate) fn local(&mut self, b: Binding, serial: u64, receipt: Receipt) -> Result<Update> {
        #[cfg(not(feature = "service"))]
        if self.lab.worker(b).is_some() {
            return self.lab.local(b, serial, receipt);
        }
        let w = self.workers[b.slot as usize]
            .as_mut()
            .filter(|w| w.owner == b && w.local == Some(receipt) && receipt.serial == Some(serial))
            .ok_or(Error::Stale)?;
        w.local = None;
        let mut out = Update::default();
        w.receipt(&mut out, receipt);
        self.doubts(&mut out);
        Ok(out)
    }

    pub(crate) fn reader_available(&self, b: Binding) -> bool {
        self.readiness(b).worker && self.runtime.reader_available(b)
    }

    pub(crate) fn input(
        &mut self,
        b: Binding,
        input: Input<'_>,
        ports: &mut impl Ports,
    ) -> Result<Update> {
        if self.failed {
            return Err(Error::Aborted);
        }
        let w = self.worker(b)?;
        if w.revoked {
            return Err(Error::Stale);
        }
        let completion = match &input {
            Input::Begin { key, .. } | Input::Protected { key, .. } => {
                Some((*key, ResultOf::Prepared))
            }
            Input::Delivery { key, outcome } => Some((*key, ResultOf::Delivery(*outcome))),
            Input::Worker(_) | Input::Tick => return Err(Error::InvalidArgs),
            Input::Packet { .. } if !self.reader_available(b) => return Err(Error::WrongState),
            _ => None,
        };
        let notices = self.runtime.input(b, input, ports)?;
        if let (Some((key, _)), Some(worker)) = (completion, &mut self.workers[b.slot as usize]) {
            if worker.prepare.is_some_and(|(_, k)| k == key) {
                worker.prepare = None;
            }
            worker
                .offered
                .retain(|pending| *pending != Operation::Dispatch(key));
        }
        let mut out = self.route(notices);
        if let Some((key, result)) = completion {
            let op = Operation::Dispatch(key);
            // A timeout or refusal produced while applying the input is
            // authoritative. Never replace it with a caller's late success.
            if !out.completed.iter().any(|c| c.operation == op) {
                if let Some(w) = &self.workers[b.slot as usize] {
                    w.complete(&mut out, op, None, result);
                }
            }
        }
        Ok(out)
    }

    /// Registration must inspect the exact synchronous feedback batch before
    /// routing consumes it. A later receipt cannot validate this response.
    pub(crate) fn response_reserved(
        &mut self,
        registration: &mut a22x_ims_channel_native::Registration,
        ticket: client::Ticket,
        now_ns: u64,
        source: a22x_ims_channel_native::Path,
        text: &str,
        ports: &mut impl Ports,
    ) -> Result<Update> {
        if self.failed {
            return Err(Error::Aborted);
        }
        let binding = ticket.owner;
        if self.worker(binding)?.revoked || registration.ticket() != Some(ticket) {
            return Err(Error::Stale);
        }
        let epoch = match ticket.kind {
            client::Kind::Initial => ticket.serial,
            client::Kind::Refresh | client::Kind::Withdraw => {
                registration.epoch().ok_or(Error::Stale)?
            }
            client::Kind::Confirm => return Err(Error::WrongState),
        };
        if self.registration_epoch(binding) != Some(epoch) {
            return Err(Error::Stale);
        }
        let notices = registration.respond_service(ticket, now_ns, source, text, |input| {
            self.runtime.input(binding, input, ports)
        })?;
        Ok(self.route(notices))
    }

    pub(crate) fn step(&mut self, ports: &mut impl Ports) -> Result<Update> {
        if self.failed {
            return Err(Error::Aborted);
        }
        let notices = self.runtime.step(ports)?;
        Ok(self.route(notices))
    }

    /// Once the owner has failed, only the child pipes, deadlines and wait
    /// remain live. Do not feed receipts to a damaged queue, reconcile any
    /// operation, or enter a transport callback.
    pub(super) fn drain_failed(&mut self, queue_fault: bool) -> Result<Option<Vec<Event>>> {
        if !self.failed {
            if !queue_fault {
                return Ok(None);
            }
            #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
            for slot in Slot::ALL {
                eprintln!(
                    "a22x-modemd: IMS owner failed (queue={queue_fault}) ims{} {:?}",
                    slot.number(),
                    self.uncertain_all(slot).collect::<Vec<_>>()
                );
            }
            self.failed = true;
            self.shutdown()?;
            for slot in Slot::ALL {
                if let Some(b) = self.binding(slot).filter(|b| !self.runtime.drained(*b)) {
                    // Interrupt the dispatcher without revoking the MM
                    // audience. Only its original owner may retire a call.
                    self.runtime.interrupt(b)?;
                }
            }
        }
        let mut losses = Vec::new();
        for notice in self.runtime.step(&mut ())? {
            if !matches!(
                notice.kind,
                NoticeKind::Withdraw(EventKind::Fault(_) | EventKind::Exited { .. })
            ) {
                continue;
            }
            let b = notice.binding;
            let Some(w) = self.workers[b.slot as usize]
                .as_mut()
                .filter(|w| w.owner == b)
            else {
                continue;
            };
            if !w.observe_loss(&notice) {
                continue;
            }
            let (route, registration_epoch) = w.public(&notice.kind, None);
            if route == Route::Withdraw {
                losses.push(Event {
                    worker_epoch: w.epoch,
                    registration_epoch,
                    route,
                    notice,
                });
            }
        }
        if self.runtime.all_drained() && !self.reaped() {
            // No descriptor can subsequently provide the missing proof.
            return Err(Error::Protocol);
        }
        Ok(Some(losses))
    }

    /// See `Service::owed`.
    pub(super) fn owed(&self, slot: Slot) -> Option<bool> {
        self.runtime.owed(slot)
    }

    /// The client which was just attached has its sound on this side.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn apart(&mut self, b: Binding) -> Result<()> {
        self.runtime.apart(b)
    }

    /// End the worker of one line, at once and without another command. Its
    /// dialogs end with it. The other line goes on.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn fence(&mut self, slot: Slot) -> Result<()> {
        let i = slot as usize;
        let Some(b) = self.runtime.binding(slot).filter(|_| !self.fenced[i]) else {
            return Ok(());
        };
        self.fenced[i] = true;
        self.left[i] = true;
        self.start[i] = None;
        self.runtime.abandon(b)
    }

    /// The last words of the calls of a line. The caller sends them now.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn farewell(&mut self, slot: Slot) -> Vec<String> {
        let binding = self.runtime.binding(slot);
        binding.map_or_else(Vec::new, |b| self.runtime.farewell(b))
    }

    /// Whether the client which has just ended was in doubt. Asked once.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn left_in_doubt(&mut self, slot: Slot) -> bool {
        std::mem::take(&mut self.left[slot as usize])
    }

    /// The worker of this line has ended and its exit status is known.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn gone(&self, slot: Slot) -> Option<Binding> {
        let w = self.workers[slot as usize].as_ref()?;
        let b = self.runtime.binding(slot).filter(|b| *b == w.owner)?;
        (self.runtime.drained(b) && w.waited.is_some()).then_some(b)
    }

    /// True once, when nothing of a fenced line can act any more. Whatever
    /// its last command did, the next client sets the state of the line
    /// anew, and it knows of a sound channel that may still run.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn recovered(&mut self, slot: Slot) -> Result<bool> {
        let i = slot as usize;
        let Some(b) = self.gone(slot).filter(|_| self.fenced[i]) else {
            return Ok(false);
        };
        let doubts: Vec<_> = self.runtime.uncertain_all(slot).collect();
        for doubt in doubts {
            let serial = doubt.key.serial;
            self.runtime
                .reconcile(b, doubt.space, serial, a22x_ims_runtime::Outcome::Rejected)?;
        }
        if let Some(w) = &mut self.workers[i] {
            w.local = None;
        }
        self.fenced[i] = false;
        Ok(true)
    }

    pub(super) fn failed(&self) -> bool {
        self.failed
    }

    pub(super) fn reaped(&self) -> bool {
        self.runtime.all_drained() && self.workers.iter().flatten().all(|w| w.waited.is_some())
    }

    /// Claim before entering either consumer. A failed callback, an EOF on
    /// the second queue or a later wait status cannot replay the first one.
    /// A process that failed before Ready has no call view to retire.
    pub(super) fn claim_loss(&mut self, event: &Event) -> Result<bool> {
        let n = &event.notice;
        if event.route != Route::Withdraw
            || n.operation.is_some()
            || n.serial.is_some()
            || !matches!(
                n.kind,
                NoticeKind::Withdraw(EventKind::Fault(_) | EventKind::Exited { .. })
            )
        {
            return Err(Error::Protocol);
        }
        let w = self.workers[n.binding.slot as usize]
            .as_mut()
            .filter(|w| w.owner == n.binding && w.epoch == event.worker_epoch && !w.revoked)
            .ok_or(Error::Stale)?;
        if w.audience.open() {
            return Err(Error::Stale);
        }
        // A retained, unconsumed offer cannot outlive this worker. Already
        // entered operations still retain their independent journal keys.
        w.offered.clear();
        Ok(matches!(
            std::mem::replace(&mut w.audience, Audience::Retired),
            Audience::Closing { was_ready: true }
        ))
    }

    fn route(&mut self, notices: Vec<Notice>) -> Update {
        let mut out = Update::default();
        for notice in notices {
            let b = notice.binding;
            let i = b.slot as usize;
            let Some(w) = self.workers[i].as_mut().filter(|w| w.owner == b) else {
                // A stale event must never acquire a replacement's epoch.
                continue;
            };
            if (w.revoked || !w.audience.open())
                && matches!(
                    notice.kind,
                    NoticeKind::Publish(_) | NoticeKind::Voice(_) | NoticeKind::Ussi(_)
                )
            {
                continue;
            }
            let current = self.runtime.epoch(b);
            let valid_loss = w.observe_loss(&notice);
            let serial_in_range = |n: u64| w.epoch < n && n <= w.last_mm;
            if !valid_loss
                || !notice.serial.is_none_or(serial_in_range)
                || notice.operation.is_some_and(|op| match op {
                    Operation::Pipe(key) | Operation::Dispatch(key) | Operation::Cp { key, .. } => {
                        key.binding != b || key.serial == 0
                    }
                })
                || matches!(&notice.kind, NoticeKind::Voice(EventKind::Outgoing{dial,..}) if !serial_in_range(*dial))
            {
                out.events.push(Event {
                    worker_epoch: w.epoch,
                    registration_epoch: current,
                    route: Route::Owner,
                    notice: Notice {
                        binding: b,
                        serial: notice.serial,
                        operation: notice.operation,
                        kind: NoticeKind::Failed {
                            stage: a22x_ims_runtime::Stage::Worker,
                            error: Error::Stale,
                        },
                    },
                });
                continue;
            }
            if matches!(&notice.kind, NoticeKind::Voice(event) if !w.matches_voice(event, notice.serial))
            {
                continue;
            }
            let (route, registration_epoch) = match &notice.kind {
                NoticeKind::Receipt(receipt) => {
                    w.receipt(&mut out, *receipt);
                    (Route::Owner, current.or(w.registration))
                }
                // The cleanup plan of a closed epoch belongs to the line. Its
                // gates compare with the live epoch, which is none by then.
                NoticeKind::Action(value @ Output::Cp(_)) => (w.action(value, &mut out), current),
                NoticeKind::Action(value) => {
                    (w.action(value, &mut out), current.or(w.registration))
                }
                kind => w.public(kind, current),
            };
            if route == Route::Execute {
                if let Some(op) = notice.operation {
                    w.offered.push(op);
                }
            }
            let event = Event {
                worker_epoch: w.epoch,
                registration_epoch,
                route,
                notice,
            };
            out.events.push(event);
        }
        for w in self.workers.iter_mut().flatten() {
            w.offered
                .retain(|op| !out.completed.iter().any(|c| c.operation == *op));
            if let Some(epoch) = self.runtime.epoch(w.owner) {
                w.registration = Some(epoch);
            }
            if w.revoked
                || self.runtime.drained(w.owner)
                || self.runtime.uncertain(w.owner.slot).is_some() && !self.runtime.ready(w.owner)
            {
                w.retire(&mut out);
            }
        }
        self.doubts(&mut out);
        out
    }

    /// Consume an Execute event only after the external journal is reserved
    /// and C has verified the current Backend owner. Payloads never survive
    /// a failed recheck. The caller must report any unsent rejection.
    pub(crate) fn take_action(&mut self, b: Binding, event: Event) -> Result<Notice> {
        if self.failed {
            return Err(Error::Aborted);
        }
        let w = self.worker(b)?;
        let n = &event.notice;
        if w.owner != n.binding || w.epoch != event.worker_epoch || w.revoked {
            return Err(Error::Stale);
        }
        if event.route != Route::Execute || self.uncertain(b.slot).is_some() {
            return Err(Error::WrongState);
        }
        let (op, deadline) = match &n.kind {
            NoticeKind::Action(
                Output::Prepare {
                    key,
                    ticket,
                    deadline_ns,
                    ..
                }
                | Output::Protected {
                    key,
                    ticket,
                    deadline_ns,
                },
            ) if ticket.owner == b && w.prepare == Some((*ticket, *key)) => {
                (Operation::Dispatch(*key), Some(*deadline_ns))
            }
            NoticeKind::Action(Output::Send {
                key,
                deadline_ns,
                transmission,
                ..
            }) => {
                match transmission {
                    Transmission::Packet { epoch, .. } if Some(*epoch) == self.runtime.epoch(b) => {
                    }
                    Transmission::Registration { ticket, .. } if ticket.owner == b => (),
                    _ => return Err(Error::Stale),
                }
                (Operation::Dispatch(*key), Some(*deadline_ns))
            }
            NoticeKind::Action(Output::Cp(intent)) if intent.binding == b => {
                let key = Key {
                    binding: b,
                    serial: intent.token.serial,
                };
                let step = intent.token.step;
                if w.cp.last().is_none_or(|&(k, s, _)| (k, s) != (key, step)) {
                    return Err(Error::Stale);
                }
                (Operation::Cp { key, step }, None)
            }
            _ => return Err(Error::Stale),
        };
        if n.operation != Some(op)
            || !matches!(op, Operation::Dispatch(key) | Operation::Cp { key, .. } if key.binding == b && key.serial != 0)
        {
            return Err(Error::Stale);
        }
        if let Some(limit) = deadline {
            if event.registration_epoch != self.runtime.epoch(b) {
                return Err(Error::Stale);
            }
            if a22x_ims_runtime::clock()?.boot_ns >= limit {
                return Err(Error::Timeout);
            }
        }
        let w = self.workers[b.slot as usize].as_mut().ok_or(Error::Stale)?;
        let index = w
            .offered
            .iter()
            .position(|pending| *pending == op)
            .ok_or(Error::Stale)?;
        w.offered.swap_remove(index);
        Ok(event.notice)
    }

    fn doubts(&self, out: &mut Update) {
        for slot in Slot::ALL {
            out.uncertain.extend(self.runtime.uncertain_all(slot));
        }
    }

    pub(crate) fn uncertain(&self, slot: Slot) -> Option<Doubt> {
        self.runtime.uncertain(slot)
    }

    pub(crate) fn uncertain_all(&self, slot: Slot) -> impl Iterator<Item = Doubt> + '_ {
        self.runtime.uncertain_all(slot)
    }

    pub(crate) fn reconcile(&mut self, doubt: Doubt, outcome: Outcome) -> Result<()> {
        if self.failed {
            return Err(Error::Aborted);
        }
        let b = doubt.key.binding;
        if !self.runtime.uncertain_all(b.slot).any(|d| d == doubt) {
            return Err(Error::Stale);
        }
        self.runtime
            .reconcile(b, doubt.space, doubt.key.serial, outcome)
    }

    fn revoke(&mut self, i: usize) {
        if let Some(w) = &mut self.workers[i] {
            w.revoked = true;
            w.published = None;
            w.finish_dialog();
            w.ussi = None;
        }
    }

    pub(crate) fn interrupt(&mut self, b: Binding) -> Result<()> {
        #[cfg(not(feature = "service"))]
        if self.lab.retire(b) {
            return Ok(());
        }
        let i = b.slot as usize;
        if self.start[i] == Some(b) {
            self.start[i] = None;
            return Ok(());
        }
        self.runtime.interrupt(b)?;
        self.revoke(i);
        Ok(())
    }

    pub(crate) fn stop(&mut self, b: Binding) -> Result<()> {
        let i = b.slot as usize;
        if self.start[i] == Some(b) {
            self.start[i] = None;
            return Ok(());
        }
        self.runtime.stop(b)
    }

    pub(crate) fn shutdown(&mut self) -> Result<()> {
        self.start = [None; 2];
        self.runtime.shutdown()
    }

    pub(crate) fn all_drained(&self) -> bool {
        !self.failed && self.reaped() && self.workers.iter().flatten().all(|w| w.local.is_none())
    }

    pub(crate) fn deadline_ns(&self) -> Option<u64> {
        self.runtime.deadline_ns()
    }

    pub(crate) fn poll_fds(&self) -> [RawFd; 4] {
        self.runtime.poll_fds()
    }
}

#[cfg(test)]
#[path = "ims_adapter_event_tests.rs"]
mod event_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> NoticeKind {
        NoticeKind::Ussi(UssiEvent::Ready {
            cookie: 9,
            mode: ussd::Mode::Online,
        })
    }

    /// A plan can end without a report although every step of it is known:
    /// interrupted behind a queued step, or refused after its time was up.
    /// Only a true doubt may fence the line, and with it the service.
    #[test]
    fn a_known_refusal_without_a_report_is_no_doubt() {
        for slot in Slot::ALL {
            let owner = Binding {
                slot,
                generation: 7,
            };
            for uncertain in [false, true] {
                let mut w = Worker::new(owner, 5);
                let mut out = Update::default();
                for (step, wait) in [cp::Wait::Verdict { quick: true }, cp::Wait::Delay]
                    .into_iter()
                    .enumerate()
                {
                    let intent = cp::Intent {
                        outgoing_start: None,
                        closes: false,
                        binding: owner,
                        token: cp::Token {
                            serial: 9,
                            step: step as u8,
                        },
                        command: cp::Command::Status,
                        data: vec![2],
                        wait,
                        sound: None,
                    };
                    assert_eq!(w.action(&Output::Cp(intent), &mut out), Route::Execute);
                }
                let declined = Output::Declined(a22x_ims_runtime::service::dispatch::Failure {
                    key: Key {
                        binding: owner,
                        serial: 9,
                    },
                    source: a22x_ims_runtime::service::dispatch::Source::Control,
                    error: Error::Aborted,
                    uncertain,
                });
                assert_eq!(w.action(&declined, &mut out), Route::Owner);
                let results: Vec<_> = out.completed.iter().map(|c| c.result).collect();
                assert_eq!(
                    results,
                    if uncertain {
                        [ResultOf::Unknown; 2]
                    } else {
                        [cp::Verdict::Refused, cp::Verdict::Queued].map(ResultOf::Control)
                    }
                );
                assert!(w.cp.is_empty());
            }
        }
    }

    #[test]
    fn the_journal_gets_only_known_call_ends() {
        for known in ["remote", "declined", "busy", "unanswered", "unavailable"] {
            assert_eq!(incoming_end(known), known);
        }
        for text in ["", "Remote", "failed sip:+380@example", "busy now"] {
            assert_eq!(incoming_end(text), "other");
            let ended = client::CallEvent::Ended(text.into());
            assert_eq!(outgoing_end(&ended), ("ended", "other"));
        }
        for (cause, seen) in [
            ("remote", "remote"),
            ("failed:setup", "failed:setup"),
            ("failed:503", "failed:503"),
            ("failed:+380441234567", "other"),
            ("failed:380441234567", "other"),
        ] {
            let ended = client::CallEvent::Ended(cause.into());
            assert_eq!(outgoing_end(&ended), ("ended", seen));
        }
    }
    #[test]
    fn public_registration_and_waiting_group_keep_their_own_epochs() {
        use client::{LegKey, LegState};
        for slot in Slot::ALL {
            let owner = Binding {
                slot,
                generation: 7,
            };
            let mut w = Worker::new(owner, 5);
            let published = NoticeKind::Publish(EventKind::Registered);
            let ussi = if slot == Slot::One {
                Route::Ussi
            } else {
                Route::Owner
            };
            assert!(!w.readiness(true, Some(1), true, true, true).registered);
            assert_eq!(w.public(&ready(), Some(1)), (Route::Owner, None));
            assert_eq!(w.public(&published, Some(1)), (Route::Voice, Some(1)));
            assert_eq!(w.public(&ready(), Some(1)), (ussi, Some(1)));
            let first = w.readiness(true, Some(1), true, true, true);
            assert!(first.registered && first.voice && first.multi);
            assert_eq!(first.ussi, slot == Slot::One);
            let incoming = NoticeKind::Voice(EventKind::Incoming(None));
            assert_eq!(w.public(&incoming, Some(1)), (Route::Voice, Some(1)));
            let leg = NoticeKind::Voice(EventKind::Leg {
                key: LegKey {
                    position: 2,
                    serial: 51,
                },
                state: LegState::Waiting,
                detail: None,
            });
            assert_eq!(w.public(&leg, Some(1)), (Route::Voice, Some(1)));
            // The final dispatcher snapshot for this drain already shows 3.
            assert!(!w.readiness(true, Some(3), true, true, true).registered);
            assert_eq!(w.public(&ready(), Some(3)), (Route::Owner, Some(1)));
            let lost = NoticeKind::Ussi(UssiEvent::Error {
                token: 22,
                reason: ussd::Reason::Lost,
            });
            assert_eq!(w.public(&lost, Some(3)), (ussi, Some(1)));
            let withdraw = NoticeKind::Withdraw(EventKind::Unregistered(client::Reason::Stopped));
            assert_eq!(w.public(&withdraw, Some(3)), (Route::Withdraw, Some(1)));
            assert_eq!(w.public(&ready(), Some(3)), (Route::Owner, None));
            assert_eq!(w.public(&published, Some(3)), (Route::Voice, Some(3)));
            assert!(!w.readiness(true, Some(3), true, true, true).ussi);
            assert_eq!(w.public(&ready(), Some(3)), (ussi, Some(3)));
            let done = NoticeKind::Voice(EventKind::MultiDone);
            assert_eq!(w.public(&done, Some(3)), (Route::Voice, Some(1)));
            assert_eq!(w.dialog_epoch, None);
            assert_eq!(w.public(&incoming, Some(3)), (Route::Voice, Some(3)));
            assert_eq!(w.public(&withdraw, None), (Route::Withdraw, Some(3)));
            let ended = NoticeKind::Voice(EventKind::Ended("remote".into()));
            assert_eq!(w.public(&ended, None), (Route::Voice, Some(3)));
            assert_eq!((w.ussi, w.dialog_epoch, w.published), (None, None, None));
        }
    }

    #[test]
    fn a_late_waiting_leg_cannot_open_an_object_on_the_next_registration() {
        for slot in Slot::ALL {
            let binding = Binding {
                slot,
                generation: 7,
            };
            let mut w = Worker::new(binding, 5);
            w.public(&NoticeKind::Publish(EventKind::Registered), Some(1));
            w.public(&NoticeKind::Voice(EventKind::Incoming(None)), Some(1));
            let event = |w: &mut Worker, kind: EventKind, current| {
                let kind = NoticeKind::Voice(kind);
                let (route, registration_epoch) = w.public(&kind, current);
                Event {
                    worker_epoch: w.epoch,
                    registration_epoch,
                    route,
                    notice: Notice {
                        binding,
                        serial: None,
                        operation: None,
                        kind,
                    },
                }
            };
            let waiting = || EventKind::Leg {
                key: client::LegKey {
                    position: 2,
                    serial: 51,
                },
                state: client::LegState::Waiting,
                detail: None,
            };
            let first = event(&mut w, waiting(), Some(1));
            let current = w.readiness(true, Some(1), true, true, true);
            assert_eq!(first.check_arrival(false, Some(1), current), Ok(()));
            assert_eq!(
                first.check_arrival(false, Some(1), Readiness::default()),
                Err(Error::Stale)
            );
            w.public(
                &NoticeKind::Withdraw(EventKind::Unregistered(client::Reason::Stopped)),
                Some(3),
            );
            w.public(&NoticeKind::Publish(EventKind::Registered), Some(3));
            let later = w.readiness(true, Some(3), true, true, true);
            let late = event(&mut w, waiting(), Some(3));
            assert_eq!(late.registration_epoch, Some(1));
            assert_eq!(late.check_arrival(false, Some(3), later), Err(Error::Stale));
            assert_eq!(late.check_arrival(true, Some(3), later), Ok(()));
            let done = event(&mut w, EventKind::MultiDone, Some(3));
            assert_eq!(done.registration_epoch, Some(1));
            assert_eq!(done.check_arrival(true, None, Readiness::default()), Ok(()));
            let incoming = event(&mut w, EventKind::Incoming(None), Some(3));
            assert_eq!(incoming.check_arrival(false, Some(3), later), Ok(()));
            let offline = w.readiness(true, Some(3), true, false, true);
            assert_eq!(
                incoming.check_arrival(false, Some(3), offline),
                Err(Error::Stale)
            );
        }
    }

    #[test]
    fn revoked_worker_cannot_reopen_or_interfere_with_the_other_slot() {
        for slot in Slot::ALL {
            let owner = Binding {
                slot,
                generation: 4,
            };
            let peer = Binding {
                slot: if slot == Slot::One {
                    Slot::Two
                } else {
                    Slot::One
                },
                generation: 9,
            };
            let mut controller = Controller::new(0);
            for (binding, serial) in [(owner, 1), (peer, 2)] {
                let mut w = Worker::new(binding, serial);
                w.published = Some(5);
                w.dialog_epoch = Some(5);
                controller.workers[binding.slot as usize] = Some(w);
            }
            controller.revoke(slot as usize);
            let notice = |binding, kind| Notice {
                binding,
                serial: None,
                operation: None,
                kind,
            };
            let events = controller.route(vec![
                notice(owner, NoticeKind::Publish(EventKind::Registered)),
                notice(owner, ready()),
                notice(owner, NoticeKind::Voice(EventKind::Incoming(None))),
                notice(peer, NoticeKind::Voice(EventKind::Active)),
                notice(owner, NoticeKind::Voice(EventKind::MultiDone)),
                notice(peer, NoticeKind::Voice(EventKind::Ended("remote".into()))),
            ]);
            assert_eq!(events.events.len(), 2);
            assert!(events.events.iter().all(|e| e.notice.binding == peer
                && e.worker_epoch == 2
                && e.registration_epoch == Some(5)
                && e.route == Route::Voice));
            assert!(matches!(
                events.events[0].notice.kind,
                NoticeKind::Voice(EventKind::Active)
            ));
            assert!(matches!(
                events.events[1].notice.kind,
                NoticeKind::Voice(EventKind::Ended(_))
            ));
            assert!(events.completed.is_empty() && events.uncertain.is_empty());
            assert_eq!(controller.worker(owner).unwrap().published, None);
            assert_eq!(controller.worker(peer).unwrap().published, Some(5));
            assert_eq!(controller.worker(peer).unwrap().dialog_epoch, None);
        }
    }

    fn terminal(binding: Binding) -> Vec<Notice> {
        [
            EventKind::Unregistered(client::Reason::Stopped),
            EventKind::Fault(client::Fault::ChannelClosed),
            EventKind::Exited {
                code: Some(0),
                signal: None,
                planned: true,
            },
        ]
        .map(|event| Notice {
            binding,
            serial: None,
            operation: None,
            kind: NoticeKind::Withdraw(event),
        })
        .into()
    }

    #[test]
    fn terminal_route_requires_an_explicit_revocation_of_the_same_worker() {
        for slot in Slot::ALL {
            let old = Binding {
                slot,
                generation: 1,
            };
            let next = Binding {
                slot,
                generation: 2,
            };
            let mut c = Controller::new(0);
            let i = slot as usize;
            c.workers[i] = Some(Worker::new(old, 1));
            let regular = c.route(terminal(old));
            assert_eq!(regular.events.len(), 3);
            assert!(regular.events.iter().all(|e| e.route == Route::Withdraw));
            c.revoke(i);
            let revoked = c.route(terminal(old));
            assert_eq!(revoked.events.len(), 3);
            for e in revoked.events {
                assert_eq!(
                    (e.route, e.worker_epoch, e.notice.binding),
                    (Route::Owner, 1, old)
                );
                assert!(matches!(e.notice.kind, NoticeKind::Withdraw(_)));
            }
            let mut successor = Worker::new(next, 2);
            successor.registration = Some(3);
            successor.ussi = Some(3);
            c.workers[i] = Some(successor);
            let late = c.route(terminal(old));
            assert!(late.events.is_empty() && late.completed.is_empty());
            let w = c.worker(next).unwrap();
            assert_eq!((w.epoch, w.registration, w.ussi), (2, Some(3), Some(3)));
            assert!(!w.revoked);
        }
    }

    fn public_notice(binding: Binding, kind: NoticeKind) -> Notice {
        Notice {
            binding,
            serial: None,
            operation: None,
            kind,
        }
    }

    #[test]
    fn wait_is_bound_to_the_first_checked_result_not_a_late_notification() {
        for slot in Slot::ALL {
            let b = Binding {
                slot,
                generation: 3,
            };
            let i = slot as usize;
            let next = Binding { generation: 4, ..b };
            let mut c = Controller::new(0);
            c.workers[i] = Some(Worker::new(b, 5));
            let exit = |code, signal| {
                public_notice(
                    b,
                    NoticeKind::Withdraw(EventKind::Exited {
                        code,
                        signal,
                        planned: false,
                    }),
                )
            };
            for mut n in [
                exit(None, None),
                exit(Some(1), Some(1)),
                exit(Some(256), None),
                exit(Some(-1), None),
                exit(None, Some(0)),
                exit(None, Some(65)),
                exit(Some(0), None),
            ] {
                if matches!(
                    n.kind,
                    NoticeKind::Withdraw(EventKind::Exited { code: Some(0), .. })
                ) {
                    n.serial = Some(5);
                }
                let bad = c.route(vec![n]);
                assert!(matches!(
                    bad.events[0].notice.kind,
                    NoticeKind::Failed { .. }
                ));
                assert_eq!(c.wait_status(b, 5), None);
                assert!(!c.reaped());
            }
            c.revoke(i);
            let batch = c.route(vec![exit(None, Some(15))]);
            assert_eq!(batch.events[0].route, Route::Owner);
            assert_eq!(c.wait_status(b, 5), Some((-15, false)));
            assert_eq!(c.wait_status(next, 5), None);
            assert_eq!(c.wait_status(b, 6), None);
            let late = c.route(vec![exit(Some(0), None)]);
            assert!(matches!(
                late.events[0].notice.kind,
                NoticeKind::Failed { .. }
            ));
            assert_eq!(c.wait_status(b, 5), Some((-15, false)));
        }
    }

    #[test]
    fn group_holds_the_voice_route_through_registration_loss_until_multi_done() {
        for slot in Slot::ALL {
            let b = Binding {
                slot,
                generation: 3,
            };
            let i = slot as usize;
            let mut c = Controller::new(0);
            let mut w = Worker::new(b, 5);
            w.public(&NoticeKind::Publish(EventKind::Ready), None);
            w.public(&NoticeKind::Publish(EventKind::Registered), Some(7));
            c.workers[i] = Some(w);
            assert!(!c.voice_busy());
            let leg = |state| {
                NoticeKind::Voice(EventKind::Leg {
                    key: client::LegKey {
                        position: 1,
                        serial: 11,
                    },
                    state,
                    detail: None,
                })
            };
            for kind in [
                NoticeKind::Voice(EventKind::Incoming(None)),
                NoticeKind::Voice(EventKind::Active),
                leg(client::LegState::Active),
                NoticeKind::Withdraw(EventKind::Unregistered(client::Reason::Stopped)),
                leg(client::LegState::Ended),
            ] {
                let batch = c.route(vec![public_notice(b, kind)]);
                assert_eq!(batch.events[0].registration_epoch, Some(7));
                assert!(c.voice_busy());
            }
            let done = c.route(vec![public_notice(
                b,
                NoticeKind::Voice(EventKind::MultiDone),
            )]);
            assert_eq!(done.events[0].registration_epoch, Some(7));
            assert!(!c.voice_busy());
        }
    }

    #[test]
    fn last_status_then_fault_then_wait_only_retires_the_original_view_once() {
        for slot in Slot::ALL {
            let b = Binding {
                slot,
                generation: 3,
            };
            let i = slot as usize;
            let mut c = Controller::new(0);
            c.workers[i] = Some(Worker::new(b, 5));
            let start = c.route(vec![public_notice(
                b,
                NoticeKind::Publish(EventKind::Ready),
            )]);
            assert_eq!(start.events[0].route, Route::Voice);
            let w = c.workers[i].as_mut().unwrap();
            w.dialog_epoch = Some(7);
            w.offered.push(Operation::Dispatch(Key {
                binding: b,
                serial: 1,
            }));
            let mut notices = vec![public_notice(
                b,
                NoticeKind::Voice(EventKind::Ended("busy".into())),
            )];
            notices.extend(terminal(b).into_iter().skip(1));
            let batch = c.route(notices);
            assert_eq!(batch.events.len(), 3);
            let last = &batch.events[0];
            assert_eq!(
                (last.route, last.registration_epoch),
                (Route::Voice, Some(7))
            );
            assert!(
                matches!(&last.notice.kind, NoticeKind::Voice(EventKind::Ended(s)) if s == "busy")
            );
            let fault = &batch.events[1];
            let exit = &batch.events[2];
            assert_eq!(c.claim_loss(fault), Ok(true));
            assert!(c.worker(b).unwrap().offered.is_empty());
            assert_eq!(c.claim_loss(exit), Ok(false));
            assert_eq!(c.claim_loss(fault), Ok(false));
            let after = c.route(terminal(b));
            assert!(after.events.iter().all(|e| e.route == Route::Owner));
            assert!(c
                .route(vec![public_notice(
                    b,
                    NoticeKind::Publish(EventKind::Ready)
                )])
                .events
                .is_empty());

            let next = Binding { generation: 4, ..b };
            c.workers[i] = Some(Worker::new(next, 5));
            let _ = c.route(vec![public_notice(
                next,
                NoticeKind::Publish(EventKind::Ready),
            )]);
            assert_eq!(c.claim_loss(fault), Err(Error::Stale));
            let clean = c.route(terminal(next).into_iter().skip(2).collect());
            assert_eq!(c.claim_loss(&clean.events[0]), Ok(true));
        }
    }

    #[test]
    fn a_startup_loss_or_stale_worker_epoch_never_claims_another_consumer() {
        let mut c = Controller::new(0);
        for slot in Slot::ALL {
            let b = Binding {
                slot,
                generation: 3,
            };
            c.workers[slot as usize] = Some(Worker::new(b, 1));
        }
        for slot in Slot::ALL {
            let b = Binding {
                slot,
                generation: 3,
            };
            let old = c.route(terminal(b));
            assert_eq!(c.claim_loss(&old.events[1]), Ok(false));
            assert_eq!(c.claim_loss(&old.events[2]), Ok(false));
            c.workers[slot as usize] = Some(Worker::new(b, 2));
            let _ = c.route(vec![public_notice(
                b,
                NoticeKind::Publish(EventKind::Ready),
            )]);
            assert_eq!(c.claim_loss(&old.events[1]), Err(Error::Stale));
            let mut live = c.route(terminal(b));
            assert_eq!(c.claim_loss(&live.events[0]), Err(Error::Protocol));
            live.events[1].notice.serial = Some(1);
            assert_eq!(c.claim_loss(&live.events[1]), Err(Error::Protocol));
            assert_eq!(c.claim_loss(&live.events[2]), Ok(true));
        }
    }
}
