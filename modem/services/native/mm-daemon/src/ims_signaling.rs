//! One registration and its already admitted channels per worker epoch.
//! The scheduler has journaled the exact action before handoff. No work is
//! performed until input rechecks the owner and consumes the reservation.
use super::{
    ims_adapter::{ResultOf, Route},
    ims_scheduler::{Action, Dispatch, Feed, Handoff, Record},
    Binding, Error, Result,
};
use a22x_ims_channel_native::{
    registration::{self, EndpointFields, Initial, Leg},
    ExchangeState, Input, Key, Kind, Native, Outcome, Output, Registration, Source, Submission,
    Ticket, Transmission,
};
use a22x_ims_runtime::{NoticeKind, Operation};

/// Read this from the current MM line and worker every turn. None means
/// that authority is absent, suspended or no longer independently known.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct Scope {
    pub(crate) binding: Binding,
    pub(crate) worker_epoch: u64,
    pub(crate) registration_epoch: u64,
}

impl From<&Native> for Scope {
    fn from(native: &Native) -> Self {
        Self {
            binding: native.binding(),
            worker_epoch: native.worker_epoch(),
            registration_epoch: native.epoch(),
        }
    }
}

/// An existing path keeps its original reader. Only the first submission
/// on an admitted path can bring a new, already connected descriptor.
pub(crate) struct Datagram<'a> {
    pub(crate) bytes: &'a [u8],
    pub(crate) channel: Option<std::os::fd::OwnedFd>,
}

/// Short, local lookups only. The caller retains all source values and
/// authorizes the exact submission. No callback may transmit a record.
/// A matching projection from Begin/Protected is never a sendable record.
pub(crate) trait Values {
    fn prepare(&mut self, output: &Output) -> Result<(Leg, Option<Initial<'_>>)>;
    fn protected(
        &mut self,
        handoff: registration::Handoff,
    ) -> Result<(u64, Leg, EndpointFields<'_>)>;
    fn record(&mut self, submission: &Submission) -> Result<Datagram<'_>>;
}

#[derive(Clone, Copy)]
struct Job {
    action: Action,
    key: Key,
    ticket: Ticket,
    deadline: u64,
}

impl Job {
    fn check(d: &Dispatch, scope: Scope) -> Option<Self> {
        let action = d.action;
        let s = action.stamp;
        let NoticeKind::Action(output) = &d.notice.kind else {
            return None;
        };
        let (key, ticket, deadline) = match *output {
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
            } => (key, ticket, deadline_ns),
            Output::Send {
                key,
                source: Source::Registration,
                transmission: Transmission::Registration { ticket, .. },
                deadline_ns,
            } => (key, ticket, deadline_ns),
            _ => return None,
        };
        let epoch_ok = match ticket.kind {
            Kind::Initial => ticket.serial == scope.registration_epoch,
            Kind::Refresh | Kind::Withdraw => ticket.serial > scope.registration_epoch,
            Kind::Confirm => false,
        };
        (epoch_ok
            && s.route == Route::Execute
            && s.binding == scope.binding
            && s.worker_epoch == scope.worker_epoch
            && s.registration_epoch == Some(scope.registration_epoch)
            && s.serial.is_none()
            && s.operation == Some(Operation::Dispatch(key))
            && d.notice.binding == s.binding
            && d.notice.operation == s.operation
            && d.notice.serial == s.serial
            && key.binding == s.binding
            && key.serial > 0
            && ticket.owner == s.binding
            && action.mm_serial > s.worker_epoch
            && action.deadline_ns == Some(deadline))
        .then_some(Self {
            action,
            key,
            ticket,
            deadline,
        })
    }

    fn result(self, outcome: Outcome) -> Feed<'static> {
        Feed::Result {
            action: self.action,
            input: Input::Delivery {
                key: self.key,
                outcome,
            },
        }
    }
}

pub(crate) struct Signaling {
    scope: Scope,
    reg: Registration,
    native: Native,
    pending: Option<Dispatch>,
    last: Option<Job>,
    now_ns: u64,
    failed_through: u64,
    uncertain: Option<Key>,
}

impl Signaling {
    pub(crate) fn new(native: Native) -> Result<Self> {
        Self::with_registration(Registration::new(native.binding())?, native)
    }

    pub(crate) fn with_registration(reg: Registration, native: Native) -> Result<Self> {
        let scope = Scope::from(&native);
        if reg.binding() != scope.binding
            || reg
                .epoch()
                .is_some_and(|epoch| epoch != scope.registration_epoch)
            || reg
                .ticket()
                .is_some_and(|t| t.kind == Kind::Initial && t.serial != scope.registration_epoch)
            || matches!(
                reg.state(),
                ExchangeState::Delivery(..) | ExchangeState::Stopped
            )
            || reg.uncertain().is_some()
            || native.uncertain().is_some()
        {
            return Err(Error::Stale);
        }
        Ok(Self {
            scope,
            reg,
            native,
            pending: None,
            last: None,
            now_ns: 0,
            failed_through: 0,
            uncertain: None,
        })
    }

    pub(crate) fn scope(&self) -> Scope {
        self.scope
    }
    pub(crate) fn pending(&self) -> bool {
        self.pending.is_some()
    }

    /// A definitive failed initial reservation can be dropped only after
    /// the dispatcher has accounted for it. Never retire an ambiguous send.
    pub(crate) fn refused_initial(&self) -> bool {
        !self.pending()
            && self.uncertain().is_none()
            && self.last.is_some_and(|job| {
                job.ticket.kind == Kind::Initial && self.failed_through >= job.ticket.serial
            })
            && self.reg.epoch().is_none()
            && self.reg.ticket().is_none()
    }

    /// Nothing of this registration is under way at the registrar. It may
    /// still hold an accepted profile, whose owner decides about its end.
    pub(crate) fn settled(&self) -> bool {
        !self.pending() && self.uncertain().is_none() && self.reg.ticket().is_none()
    }

    pub(crate) fn deadline_ns(&self) -> Option<u64> {
        if self.pending() {
            Some(0)
        } else {
            self.reg.deadline_ns()
        }
    }
    pub(crate) fn uncertain(&self) -> Option<Key> {
        self.uncertain
            .or(self.native.uncertain())
            .or(self.reg.uncertain())
    }
    pub(crate) fn parts(&self) -> (&Registration, &Native) {
        (&self.reg, &self.native)
    }
    /// Borrow the sole reader for interests, channel admission and
    /// ims_response_reserved. Drain pending input before reading a response.
    pub(crate) fn parts_mut(&mut self) -> (&mut Registration, &mut Native) {
        (&mut self.reg, &mut self.native)
    }

    pub(crate) fn accepts(dispatch: &Dispatch) -> bool {
        matches!(
            dispatch.notice.kind,
            NoticeKind::Action(
                Output::Prepare { .. }
                    | Output::Protected { .. }
                    | Output::Send {
                        source: Source::Registration,
                        transmission: Transmission::Registration { .. },
                        ..
                    }
            )
        )
    }

    fn current(&self, scope: Option<Scope>, now_ns: u64, job: Job) -> bool {
        scope == Some(self.scope)
            && Scope::from(&self.native) == self.scope
            && self.reg.binding() == self.scope.binding
            && self.reg.epoch()
                == (job.ticket.kind != Kind::Initial).then_some(self.scope.registration_epoch)
            && self.failed_through < job.ticket.serial
            && !self.reg.stopped()
            && self.uncertain().is_none()
            && now_ns >= self.now_ns
            && now_ns < job.deadline
    }

    pub(crate) fn handoff(
        &mut self,
        dispatch: Dispatch,
        current: Option<Scope>,
        now_ns: u64,
    ) -> Handoff {
        let Some(job) = Job::check(&dispatch, self.scope) else {
            return Handoff::Rejected;
        };
        if self.uncertain() == Some(job.key) {
            return Handoff::Unknown;
        }
        if self.pending()
            || self.last.is_some_and(|prev| {
                job.key.serial <= prev.key.serial || job.action.mm_serial <= prev.action.mm_serial
            })
        {
            return Handoff::Rejected;
        }
        // Consume even a rejected reservation. A late owner cannot replay it.
        self.last = Some(job);
        if !self.current(current, now_ns, job) {
            self.refuse(job, now_ns);
            return Handoff::Rejected;
        }
        self.now_ns = now_ns;
        self.pending = Some(dispatch);
        Handoff::Submitted
    }

    fn fence(&mut self, key: Key) {
        self.uncertain.get_or_insert(key);
        let _ = self.reg.interrupt(self.scope.binding);
    }

    // A dispatch can fail before Registration::submit records its key.
    // Cancel by its exact ticket in that case, never by slot alone.
    fn refuse(&mut self, job: Job, now_ns: u64) {
        self.failed_through = self.failed_through.max(job.ticket.serial);
        if self.reg.ticket() == Some(job.ticket) {
            let cancel = Output::Cancel {
                binding: self.scope.binding,
                ticket: job.ticket,
            };
            if self.reg.cancel(&cancel, now_ns).is_err() {
                let _ = self.reg.interrupt(self.scope.binding);
            }
        }
    }

    /// The caller orders scheduler records before the next input. A terminal
    /// record can overtake a pending dispatch if a turn ran out of budget.
    pub(crate) fn observe(&mut self, record: &Record, now_ns: u64) {
        let Some(job) = self.last else { return };
        match record {
            Record::Unknown(a) if *a == job.action => self.fence(job.key),
            Record::Complete(c)
                if c.worker_epoch == self.scope.worker_epoch
                    && c.serial.is_none()
                    && c.operation == Operation::Dispatch(job.key) =>
            {
                match c.result {
                    ResultOf::Unknown | ResultOf::Delivery(Outcome::Unknown) => self.fence(job.key),
                    ResultOf::Failed(_) | ResultOf::Delivery(Outcome::Rejected) => {
                        self.refuse(job, now_ns);
                    }
                    _ if self.pending() => self.refuse(job, now_ns),
                    _ => return,
                }
            }
            Record::Notice(e)
                if e.worker_epoch == self.scope.worker_epoch
                    && e.registration_epoch == Some(self.scope.registration_epoch)
                    && e.notice.binding == self.scope.binding =>
            {
                let NoticeKind::Action(output) = &e.notice.kind else {
                    return;
                };
                match output {
                    Output::Cancel { binding, ticket }
                        if *binding == self.scope.binding && *ticket == job.ticket => {}
                    Output::Declined(f) if f.key == job.key && f.source == Source::Registration => {
                        if f.uncertain {
                            self.fence(job.key);
                        }
                    }
                    // The next step of the same exchange, which never came
                    // here: the queue had refused it. Without its end no
                    // later exchange could begin, not even a withdrawal.
                    Output::Declined(f)
                        if f.source == Source::Registration
                            && !f.uncertain
                            && f.key.binding == job.key.binding
                            && f.key.serial > job.key.serial
                            && self.reg.ticket() == Some(job.ticket) => {}
                    _ => return,
                }
                if self.reg.ticket() == Some(job.ticket) {
                    let _ = self.reg.cancel(output, now_ns);
                }
                self.refuse(job, now_ns);
            }
            _ => return,
        }
        self.pending = None;
    }

    pub(crate) fn input(
        &mut self,
        current: Option<Scope>,
        now_ns: u64,
        values: &mut impl Values,
    ) -> Result<Option<Feed<'_>>> {
        self.consume(current, now_ns, values, super::boottime)
    }

    fn consume(
        &mut self,
        current: Option<Scope>,
        now_ns: u64,
        values: &mut impl Values,
        clock: impl FnOnce() -> Result<u64>,
    ) -> Result<Option<Feed<'_>>> {
        let Some(dispatch) = self.pending.take() else {
            return Ok(None);
        };
        let job = self.last.ok_or(Error::Protocol)?;
        if !self.current(current, now_ns, job) {
            if self.uncertain() == Some(job.key) {
                self.fence(job.key);
                return Ok(Some(job.result(Outcome::Unknown)));
            }
            // Only this function writes, and it has not: a send that is
            // past its deadline here (the phone slept, or the loop was held)
            // is known to be unsent. The dispatcher accepts a late refusal.
            self.refuse(job, now_ns);
            return Ok(Some(job.result(Outcome::Rejected)));
        }
        self.now_ns = now_ns;
        let NoticeKind::Action(output) = dispatch.notice.kind else {
            return Err(Error::Protocol);
        };
        let fresh = || clock().and_then(|t| (t >= now_ns).then_some(t).ok_or(Error::Stale));
        let reg = &mut self.reg;
        let native = &mut self.native;
        if reg
            .advance_with_release(self.scope.binding, now_ns, |id| native.retire(id))
            .is_err()
        {
            self.failed_through = self.failed_through.max(job.ticket.serial);
            return Ok(Some(job.result(Outcome::Rejected)));
        }
        let result = match output {
            Output::Prepare { .. } if reg.state() == ExchangeState::Idle => values
                .prepare(&output)
                .and_then(|(leg, initial)| reg.prepare(&output, fresh()?, leg, initial)),
            Output::Protected { .. } => reg
                .handoff()
                .filter(|h| {
                    h.ticket == job.ticket && h.key == job.key && h.deadline_ns == job.deadline
                })
                .ok_or(Error::Stale)
                .and_then(|h| values.protected(h))
                .and_then(|(id, leg, fields)| reg.protected(&output, fresh()?, id, leg, fields)),
            Output::Send { .. } => Self::send(reg, native, &output, now_ns, job, values, fresh),
            _ => Err(Error::WrongState),
        };
        let input = match result {
            Ok(input) => input,
            Err(_) => {
                self.failed_through = self.failed_through.max(job.ticket.serial);
                return Ok(Some(job.result(Outcome::Rejected)));
            }
        };
        if let Input::Delivery { key, outcome } = &input {
            if *outcome != Outcome::Confirmed {
                self.failed_through = self.failed_through.max(job.ticket.serial);
            }
            if *outcome == Outcome::Unknown {
                self.uncertain = Some(*key);
            }
        }
        Ok(Some(Feed::Result {
            action: job.action,
            input,
        }))
    }

    fn send(
        reg: &mut Registration,
        native: &mut Native,
        output: &Output,
        now_ns: u64,
        job: Job,
        values: &mut impl Values,
        clock: impl FnOnce() -> Result<u64>,
    ) -> Result<Input<'static>> {
        let sub = reg.submit(output, now_ns)?;
        let record = values.record(&sub).and_then(|record| {
            if record.bytes.is_empty() || record.bytes.len() > 65_507 {
                return Err(Error::InvalidArgs);
            }
            if let Some(fd) = record.channel {
                native.attach(a22x_ims_channel_native::Route::datagram(sub.path.id), fd)?;
            }
            Ok(record.bytes)
        });
        let at = clock();
        let fallback = at.unwrap_or(now_ns);
        if let (Ok(record), Ok(at)) = (record, at) {
            // The one native attempt owns the submission, including the
            // deadline check and its own precise Delivery or uncertainty.
            if let Ok(input) =
                native.send_submission(reg, at, job.action.stamp.worker_epoch, sub, record)
            {
                return Ok(input);
            }
        }
        // No callback submits bytes. Native returns Err before a write,
        // and returns an explicit Unknown after an ambiguous write.
        let outcome = if native.uncertain().is_some() || reg.uncertain().is_some() {
            Outcome::Unknown
        } else {
            Outcome::Rejected
        };
        Ok(reg
            .delivery(job.key, fallback, outcome)
            .unwrap_or_else(|_| {
                let _ = reg.interrupt(job.key.binding);
                Input::Delivery {
                    key: job.key,
                    outcome: Outcome::Unknown,
                }
            }))
    }
}

#[cfg(test)]
#[path = "../tests/ims_signaling/mod.rs"]
mod tests;

#[cfg(test)]
pub(crate) use tests::{fixture_dispatch, fixture_line, session as fixture_session};
