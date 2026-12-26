use super::*;
use cp::{Command, Verdict, Wait};

const ACK_NS: u64 = 1_500_000_000;
const NOTIFY_NS: u64 = 50_000_000;

/// The journal key includes the step. The two consecutive Channel steps of
/// a media start have the same command but distinct keys.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Step {
    pub key: Key,
    pub step: u8,
}

impl Step {
    pub fn operation(self) -> Operation {
        Operation::Cp {
            key: self.key,
            step: self.step,
        }
    }

    pub fn token(self) -> cp::Token {
        cp::Token {
            serial: self.key.serial,
            step: self.step,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Reservation {
    pub step: Step,
    pub command: Command,
    pub deadline_ns: u64,
}

/// Transfer exactly once to the separately authorized owner.
#[must_use]
pub struct Submission {
    pub step: Step,
    pub intent: cp::Intent,
    pub deadline_ns: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Registration {
    Start,
    Confirm,
    Release,
}

pub struct Completion {
    pub key: Key,
    pub report: cp::Report,
    /// Only a response to the registration operation supplies this value.
    pub registration: Option<(Registration, Verdict)>,
}

#[must_use]
pub enum Effect {
    Reserve(Reservation),
    Receipt(Completion),
    /// Pass all other notices on to their owners in their original order.
    Forward(Notice),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Timer {
    /// Ask the owner for newer records. Each record returns through record().
    Read { step: Step, after_seq: u64 },
    /// The existing Service owns the deadline. Pump its regular event loop.
    Pump(Binding),
}

#[derive(Clone, Copy)]
enum Expected {
    Unsent,
    Queued(u64),
    Waiting,
    Offered,
    SendFailed,
}

impl Expected {
    fn ready(self, now: u64) -> bool {
        match self {
            Self::Queued(t) => now >= t,
            Self::Offered | Self::SendFailed => true,
            _ => false,
        }
    }

    fn accepts(self, result: Verdict, now: u64) -> bool {
        match self {
            Self::Queued(t) => now >= t && result == Verdict::Queued,
            Self::Offered => matches!(result, Verdict::Accepted | Verdict::Refused),
            Self::SendFailed => result == Verdict::SendFailed,
            _ => false,
        }
    }
}

/// Retain only command types and the expected class of each receipt.
/// Raw records, peer addresses and call-list strings never enter history.
pub(super) struct History {
    pub key: Key,
    steps: [Option<(Command, Expected)>; cp::MAX_STEPS],
    last: u8,
    registration: Option<Registration>,
}

impl History {
    fn new(key: Key) -> Self {
        Self {
            key,
            steps: [None; cp::MAX_STEPS],
            last: 0,
            registration: None,
        }
    }

    fn step(&self) -> Step {
        Step {
            key: self.key,
            step: self.last,
        }
    }

    fn expected(&self) -> Expected {
        self.steps[self.last as usize].expect("issued step").1
    }

    fn set(&mut self, value: Expected) {
        self.steps[self.last as usize]
            .as_mut()
            .expect("issued step")
            .1 = value;
    }

    fn verify(
        &self,
        report: &cp::Report,
        now: u64,
    ) -> Result<Option<(Registration, Verdict)>, Error> {
        let mut registration = None;
        for (i, (&expected, &actual)) in self.steps.iter().zip(&report.receipts).enumerate() {
            match (expected, actual) {
                (Some((command, expected)), Some(receipt))
                    if receipt.token.serial == self.key.serial
                        && receipt.token.step as usize == i
                        && command == receipt.command
                        && expected.accepts(receipt.verdict, now) =>
                {
                    if command == Command::Registration {
                        registration = self.registration.map(|kind| (kind, receipt.verdict));
                    }
                }
                (None, None) => {}
                _ => return Err(Error::Protocol),
            }
        }
        if let Some(failed) = report.failure {
            if !report.results().any(|r| *r == failed)
                || matches!(failed.verdict, Verdict::Accepted | Verdict::Queued)
            {
                return Err(Error::Protocol);
            }
        }
        if report.failure.is_none() && report.results().any(|r| r.verdict == Verdict::SendFailed) {
            return Err(Error::Protocol);
        }
        Ok(registration)
    }
}

enum Phase {
    Reserved(cp::Intent),
    Issued {
        before_seq: u64,
        wait: Wait,
    },
    Verdict {
        after_seq: u64,
        wait: Wait,
        poll: u32,
        read_at: u64,
    },
    Delay,
    Forwarded,
}

pub(super) struct Flight {
    history: History,
    phase: Phase,
    deadline_ns: u64,
    pump_issued: bool,
}

impl Flight {
    fn next_timer(&self) -> Option<u64> {
        if self.pump_issued {
            return None;
        }
        match self.phase {
            Phase::Forwarded => None,
            Phase::Verdict { read_at, .. } => Some(read_at.min(self.deadline_ns)),
            _ => Some(self.deadline_ns),
        }
    }
}

impl Control {
    /// Consume service notices in emission order, using the service turn's
    /// boottime for issued actions. No call back into Service occurs here.
    pub fn accept(&mut self, now_ns: u64, notice: Notice) -> Result<Effect, Error> {
        self.clock(now_ns)?;
        self.check(notice.binding)?;
        let effect = match notice.kind {
            NoticeKind::Action(Output::Cp(intent)) => {
                let step = Step {
                    key: Key {
                        binding: intent.binding,
                        serial: intent.token.serial,
                    },
                    step: intent.token.step,
                };
                if notice.operation != Some(step.operation()) || notice.serial.is_some() {
                    return Err(Error::Stale);
                }
                Effect::Reserve(self.reserve(step, now_ns, intent)?)
            }
            NoticeKind::Action(Output::ControlReceipt { key, report }) => {
                if notice.operation != Some(Operation::Dispatch(key)) || notice.serial.is_some() {
                    return Err(Error::Stale);
                }
                Effect::Receipt(self.finish(key, report, now_ns)?)
            }
            _ => {
                self.observe(&notice)?;
                Effect::Forward(notice)
            }
        };
        self.now_ns = now_ns;
        Ok(effect)
    }

    fn reserve(&mut self, step: Step, now: u64, intent: cp::Intent) -> Result<Reservation, Error> {
        self.check(step.key.binding)?;
        if self.revoked || self.blocked.is_some() {
            return Err(Error::WrongState);
        }
        if step.key.serial == 0 || step.step as usize >= cp::MAX_STEPS {
            return Err(Error::Protocol);
        }
        let deadline_ns = now
            .checked_add(dispatch::control::SEND_TIMEOUT_NS)
            .ok_or(Error::Timeout)?;
        let command = intent.command;
        let signal = if command == Command::Registration {
            // The common CP layer owns the payloads. Its three lifecycle
            // forms distinguish application start, positive state and release.
            match (intent.token.step, intent.data.last()) {
                (0, Some(0x20)) => Some(Registration::Start),
                (0, Some(2)) => Some(Registration::Release),
                (2, Some(0)) => Some(Registration::Confirm),
                _ => return Err(Error::Protocol),
            }
        } else {
            None
        };
        let mut history = if let Some(f) = &self.flight {
            if f.history.key != step.key || step.step != f.history.last + 1 {
                return Err(Error::Stale);
            }
            if !f.history.expected().ready(now) {
                return Err(Error::InProgress);
            }
            self.flight.take().expect("current flight").history
        } else {
            if step.step != 0 || step.key.serial <= self.last_serial {
                return Err(Error::Stale);
            }
            self.last_serial = step.key.serial;
            History::new(step.key)
        };
        if signal.is_some() {
            history.registration = signal;
        }
        if signal.is_some() || command == Command::Network {
            self.confirmed = false;
        }
        // Only incoming_prepare uses a quick CallInfo verdict. Its ringing
        // list is the only immediate CallList. Both precede the public event.
        // A regular CallInfo can instead be an outgoing or media operation.
        if matches!(
            (command, intent.wait),
            (Command::CallInfo, Wait::Verdict { quick: true })
                | (Command::CallList, Wait::Immediate)
        ) {
            self.gate.preparing();
        }
        history.last = step.step;
        history.steps[step.step as usize] = Some((command, Expected::Unsent));
        self.flight = Some(Flight {
            history,
            phase: Phase::Reserved(intent),
            deadline_ns,
            pump_issued: false,
        });
        Ok(Reservation {
            step,
            command,
            deadline_ns,
        })
    }

    fn current(&mut self, step: Step, now_ns: u64) -> Result<&mut Flight, Error> {
        self.clock(now_ns)?;
        let f = self
            .flight
            .as_mut()
            .filter(|f| f.history.step() == step)
            .ok_or(Error::Stale)?;
        if now_ns >= f.deadline_ns {
            return Err(Error::Timeout);
        }
        Ok(f)
    }

    /// The owner has reserved this exact step in its journal. Snapshot the
    /// sequence watermark and wall time immediately before dispatch.
    pub fn authorize(
        &mut self,
        step: Step,
        now_ns: u64,
        wall_ms: u64,
        before_seq: u64,
    ) -> Result<Submission, Error> {
        let f = self.current(step, now_ns)?;
        let Phase::Reserved(intent) = &mut f.phase else {
            return Err(Error::WrongState);
        };
        intent.stamp(wall_ms).map_err(|_| Error::InvalidArgs)?;
        let next = Phase::Issued {
            before_seq,
            wait: intent.wait,
        };
        let Phase::Reserved(intent) = std::mem::replace(&mut f.phase, next) else {
            unreachable!()
        };
        let deadline_ns = f.deadline_ns;
        self.now_ns = now_ns;
        Ok(Submission {
            step,
            intent,
            deadline_ns,
        })
    }

    /// A positive disposition acknowledges only the external queue. The CP
    /// verdict still travels through the existing dispatcher. A declined
    /// reservation can be rejected without exposing the underlying intent.
    pub fn submitted(
        &mut self,
        step: Step,
        now_ns: u64,
        outcome: Outcome,
    ) -> Result<Input<'static>, Error> {
        let f = self.current(step, now_ns)?;
        let token = step.token();
        let event = match (&f.phase, outcome) {
            (Phase::Reserved(_) | Phase::Issued { .. }, Outcome::Rejected) => {
                f.history.set(Expected::SendFailed);
                f.phase = Phase::Forwarded;
                cp::Event::SendFailed(token)
            }
            (Phase::Issued { .. }, Outcome::Unknown) => {
                f.phase = Phase::Forwarded;
                self.blocked = Some(step);
                cp::Event::SendUnknown(token)
            }
            (&Phase::Issued { before_seq, wait }, Outcome::Confirmed) => {
                match wait {
                    Wait::Immediate => {
                        f.history.set(Expected::Queued(now_ns));
                        f.phase = Phase::Forwarded;
                    }
                    Wait::Delay => {
                        f.deadline_ns = now_ns.saturating_add(NOTIFY_NS);
                        f.history.set(Expected::Queued(f.deadline_ns));
                        f.phase = Phase::Delay;
                    }
                    Wait::Verdict { .. } => {
                        f.deadline_ns = now_ns.saturating_add(ACK_NS);
                        f.history.set(Expected::Waiting);
                        f.phase = Phase::Verdict {
                            after_seq: before_seq,
                            wait,
                            poll: 0,
                            read_at: now_ns,
                        };
                    }
                }
                cp::Event::Sent { token, before_seq }
            }
            _ => return Err(Error::WrongState),
        };
        self.now_ns = now_ns;
        Ok(Input::Cp(event))
    }

    /// Forward one observed line without retaining it. Only cp::State
    /// decides whether the record matches the lane, command and sequence.
    pub fn record<'a>(
        &mut self,
        step: Step,
        now_ns: u64,
        line: &'a str,
    ) -> Result<Input<'a>, Error> {
        let f = self.current(step, now_ns)?;
        if !matches!(f.phase, Phase::Verdict { .. }) {
            return Err(Error::WrongState);
        }
        f.history.set(Expected::Offered);
        self.now_ns = now_ns;
        Ok(Input::Cp(cp::Event::Record {
            token: step.token(),
            line,
        }))
    }

    /// Combine with the service's own deadline using the earlier instant.
    pub fn deadline_ns(&self) -> Option<u64> {
        self.flight.as_ref()?.next_timer()
    }

    pub fn timer(&mut self, now_ns: u64) -> Result<Option<Timer>, Error> {
        self.clock(now_ns)?;
        self.now_ns = now_ns;
        let Some(f) = &mut self.flight else {
            return Ok(None);
        };
        if !f.next_timer().is_some_and(|at| now_ns >= at) {
            return Ok(None);
        }
        if now_ns >= f.deadline_ns {
            f.pump_issued = true;
            return Ok(Some(Timer::Pump(self.owner)));
        }
        let Phase::Verdict {
            after_seq,
            wait,
            poll,
            read_at,
        } = &mut f.phase
        else {
            return Err(Error::Protocol);
        };
        *read_at = now_ns.saturating_add(wait.poll_delay_ns(*poll).ok_or(Error::Protocol)?);
        *poll = poll.saturating_add(1);
        Ok(Some(Timer::Read {
            step: f.history.step(),
            after_seq: *after_seq,
        }))
    }

    fn finish(&mut self, key: Key, report: cp::Report, now_ns: u64) -> Result<Completion, Error> {
        self.check(key.binding)?;
        let history = self
            .flight
            .as_ref()
            .map(|f| &f.history)
            .or(self.retired.as_ref())
            .filter(|h| h.key == key)
            .ok_or(Error::Stale)?;
        let registration = history.verify(&report, now_ns)?;
        if let Some((kind, verdict)) = registration {
            self.confirmed = !self.revoked
                && kind == Registration::Confirm
                && verdict == Verdict::Accepted
                && report.failure.is_none();
        }
        self.flight = None;
        self.retired = None;
        Ok(Completion {
            key,
            report,
            registration,
        })
    }

    pub(super) fn declined(&mut self, key: Key, uncertain: bool) -> Result<(), Error> {
        if self.flight.as_ref().is_some_and(|f| f.history.key == key) {
            let history = self.flight.take().expect("matching key").history;
            if uncertain {
                self.blocked = Some(history.step());
                // A failed registration delivery can also carry a final
                // report in the same service batch. Preserve its metadata.
                self.retired = Some(history);
            }
        } else if uncertain && self.blocked.is_none_or(|step| step.key != key) {
            // Service::interrupt may report an already withdrawn reservation
            // as uncertain even though no external submission was issued.
            let retired = self
                .retired
                .as_ref()
                .filter(|h| h.key == key)
                .ok_or(Error::Stale)?;
            self.blocked = Some(retired.step());
        }
        Ok(())
    }

    /// Revoke this generation. The owner interrupts Service separately and
    /// retains all durable journal entries, including unrelated dispatches.
    pub fn interrupt(&mut self, binding: Binding) -> Result<(), Error> {
        self.stop(binding)?;
        self.revoked = true;
        self.confirmed = false;
        if let Some(f) = self.flight.take() {
            if matches!(f.phase, Phase::Issued { .. } | Phase::Verdict { .. })
                || matches!(f.history.expected(), Expected::Waiting | Expected::Offered)
            {
                self.blocked = Some(f.history.step());
            }
            self.retired = Some(f.history);
        }
        Ok(())
    }

    /// If revocation left an outstanding radio lease, release it once.
    pub fn take_release(&mut self) -> Option<client::Lease> {
        if self.revoked {
            self.lease.take().map(|_| client::Lease::Release)
        } else {
            None
        }
    }

    /// Call after the service and journal have resolved the same plan.
    /// No subsequent effect or reactivation of a revoked generation occurs.
    pub fn reconcile(&mut self, step: Step, outcome: Outcome) -> Result<(), Error> {
        if self.blocked != Some(step) {
            return Err(Error::Stale);
        }
        if outcome == Outcome::Unknown {
            return Err(Error::InvalidArgs);
        }
        if self.flight.is_some() {
            return Err(Error::InProgress);
        }
        self.blocked = None;
        self.retired = None;
        Ok(())
    }
}
