use super::*;

#[derive(Clone, Copy)]
pub(super) enum ControlJob {
    Opening {
        issued: bool,
    },
    Closing,
    /// Close the sound channel which the client before this one has left.
    Settle,
    Confirm {
        ticket: Ticket,
        deadline_ns: u64,
    },
    Voice {
        dialog: u64,
        serial: u64,
        /// The plan only tells the modem about the call.
        report: bool,
        /// The call need not wait for a second attempt of it. Its own later
        /// commands still do, so no audio can start in front of it.
        ahead: bool,
        /// The driver of the call has not heard of the end of this plan.
        open: bool,
    },
}
impl ControlJob {
    fn lifecycle(&self) -> bool {
        !matches!(self, Self::Voice { .. } | Self::Settle)
    }

    /// The last words of a call belong to the modem from here on, and still go
    /// out in their order. The call itself is over: as long as it waited, it
    /// would keep both cards from the next one, also from a call for help.
    fn let_go(&mut self, plan: &cp::Plan) -> Option<(u64, u64)> {
        let Self::Voice {
            dialog,
            serial,
            open,
            ..
        } = *self
        else {
            return None;
        };
        if plan.opens() {
            return None;
        }
        *self = Self::Settle;
        open.then_some((dialog, serial))
    }
}
#[derive(Clone, Copy)]
pub(super) struct Exchange {
    pub ticket: Ticket,
    pub deadline: u64,
    pub watching: bool,
    queued: bool,
    session: client::Session,
    requested: u32,
    pub last: Key,
    started: bool,
}
impl Exchange {
    fn action(&self) -> Action {
        Action::Exchange {
            ticket: self.ticket,
            session: self.session,
            requested: self.requested,
            deadline_ns: self.deadline,
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Prepare,
    Protected,
    Register,
    Voice { dialog: u64, serial: u64 },
    Idle,
}
pub(super) struct Pending {
    pub deadline: u64,
    purpose: Purpose,
}
impl Pending {
    pub fn sent(&self) -> bool {
        !matches!(self.purpose, Purpose::Prepare | Purpose::Protected)
    }
}
/// Plans which wait after a step that never left MM: the interrupted one
/// from that step on, then in order all others of this line. The number is
/// that of the attempts for the step it stands at.
pub(super) struct Again {
    pub at: u64,
    plans: Vec<(ControlJob, cp::Plan, u8)>,
}
const AGAIN_LIMIT: u8 = 4;
/// A sample of the radio is good for 150 ms. A registration can wait for a
/// calm moment, a call has its peer waiting.
const AGAIN_NS: u64 = 300_000_000;
const AGAIN_CALL_NS: u64 = 100_000_000;
/// The start of a sound waits for the voice helper, which needs up to 1.6 s
/// and longer behind another call. It is asked for this often, 5 s in all.
const START_LIMIT: u8 = 50;
/// The modem keeps a sound channel until it is closed, and a call on top of
/// an old one can take the whole modem down. So its end is tried again at
/// once and without a limit, at most this often.
const CLOSE_NS: u64 = 20_000_000;
const CLOSE_STEPS: u8 = 5;
/// A client which has left tries it for some seconds. Then the next one of
/// the same card begins with it.
const CLOSE_LEFT: u8 = 10;
/// The call itself is over by then, whatever the modem still has of it. With
/// the pauses above this is the seventh attempt.
const CLOSE_CALL_NS: u64 = 1_200_000_000;
/// How long a call waits for the end of the sound of the last one.
const CLOSE_WAIT_NS: u64 = 2_000_000_000;

/// The owner refused the failing step before any write, and each step in
/// front of it has an answer of its own. A step which may have been written
/// without one (timeout, unknown, interrupted) leaves the plan in doubt.
fn unsent(report: &cp::Report) -> bool {
    use cp::Verdict::{Accepted, Queued, Refused, SendFailed};
    report.failure.is_some_and(|f| f.verdict == SendFailed)
        && report
            .results()
            .all(|r| matches!(r.verdict, Queued | Accepted | Refused | SendFailed))
}

impl Dispatcher {
    fn reserve(&mut self, purpose: Purpose, limit: u64) -> Result<(Key, u64), Error> {
        if self.waiting.len() >= MAX_WAITING {
            return Err(Error::TooMany);
        }
        if self.now >= limit {
            return Err(Error::Timeout);
        }
        let deadline = self.now.saturating_add(IO_TIMEOUT).min(limit);
        let key = self.ledger.key()?;
        self.waiting
            .insert(key.serial, Pending { deadline, purpose });
        Ok((key, deadline))
    }
    fn pending(&self, key: Key, kind: Purpose) -> Result<(), Error> {
        self.verify(key.binding)?;
        let p = self
            .waiting
            .get(&key.serial)
            .filter(|p| p.purpose == kind)
            .ok_or(Error::Stale)?;
        if p.deadline <= self.now {
            return Err(Error::Timeout);
        }
        Ok(())
    }
    fn issued_opening(&self) -> bool {
        self.jobs
            .values()
            .any(|j| matches!(j, ControlJob::Opening { issued: true, .. }))
    }

    // Worker cleanup still belongs to the exact reserved Initial ticket,
    // even before the dispatcher may activate that registration.
    pub(super) fn cleanup_epoch(&self) -> u64 {
        self.exchange
            .filter(|x| x.ticket.kind == Kind::Initial && x.queued)
            .map_or(self.epoch, |x| x.ticket.serial)
    }

    pub(super) fn exchange(&mut self, action: Action, out: &mut Vec<Output>) -> Result<(), Error> {
        let Action::Exchange {
            ticket,
            session,
            requested,
            deadline_ns,
        } = action
        else {
            return Err(Error::Protocol);
        };
        self.verify(ticket.owner)?;
        if self.exchange.is_some() || ticket.serial <= self.last_ticket || deadline_ns <= self.now {
            return Err(Error::Stale);
        }
        match ticket.kind {
            Kind::Initial
                if self.epoch == 0 && ticket.serial > self.last_epoch && requested == 7200 =>
            {
                // ApplicationStart or ClearRegistered can reach MM before
                // Initial, including a new Initial after a definite refusal.
                // Reserve its ticket and original deadline now. Only an
                // already issued opening plan defers the new epoch. Never
                // carry the previous session's closing plan across it.
                if !self.issued_opening() {
                    self.epoch = ticket.serial;
                }
                self.last_epoch = ticket.serial;
                self.loss = None;
                self.granted = false;
                self.confirmed = false;
            }
            Kind::Refresh if self.online && requested == 7200 => {}
            Kind::Withdraw if requested == 0 => {}
            _ => return Err(Error::WrongState),
        }
        self.last_ticket = ticket.serial;
        self.exchange = Some(Exchange {
            ticket,
            session,
            requested,
            deadline: deadline_ns,
            watching: false,
            queued: true,
            last: Key {
                binding: self.owner,
                serial: 0,
            },
            started: false,
        });
        self.release_exchange(out)
    }
    fn release_exchange(&mut self, out: &mut Vec<Output>) -> Result<(), Error> {
        let Some(mut x) = self.exchange.filter(|x| x.queued) else {
            return Ok(());
        };
        // Neither the end of the last epoch nor the opening of this one is
        // complete while it waits for its next attempt.
        if self
            .again
            .as_ref()
            .is_some_and(|a| a.plans.iter().any(|(job, ..)| job.lifecycle()))
        {
            return Ok(());
        }
        if self.epoch == 0 && x.ticket.kind == Kind::Initial {
            if self.issued_opening() {
                return Ok(());
            }
            self.epoch = x.ticket.serial;
        }
        if self
            .jobs
            .values()
            .any(|j| matches!(j, ControlJob::Opening { .. } | ControlJob::Closing))
        {
            return Ok(());
        }
        if self.setup_failed && x.ticket.kind != Kind::Withdraw {
            return self.fail_exchange(Error::Rejected, false, out);
        }
        let (key, deadline_ns) = match self.reserve(Purpose::Prepare, x.deadline) {
            Ok(v) => v,
            Err(e) => return self.fail_exchange(e, false, out),
        };
        x.last = key;
        x.queued = false;
        self.exchange = Some(x);
        out.push(Output::Prepare {
            key,
            ticket: x.ticket,
            session: x.session,
            requested: x.requested,
            deadline_ns,
        });
        Ok(())
    }
    fn end_exchange(&mut self, result: ResultOf, out: &mut Vec<Output>) -> Result<(), Error> {
        self.epoch = self.cleanup_epoch();
        let x = self.exchange.take().ok_or(Error::Stale)?;
        self.waiting.remove(&x.last.serial);
        if x.started {
            let _ = self.engines.cancel(x.ticket);
        }
        if let ResultOf::Granted(_) = result {
            self.granted = true;
        }
        if self.now < x.deadline {
            self.feedback(
                Feedback::Complete {
                    ticket: x.ticket,
                    result,
                },
                out,
            );
        }
        Ok(())
    }
    fn fail_exchange(
        &mut self,
        error: Error,
        uncertain: bool,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        let x = self.exchange.ok_or(Error::Stale)?;
        let key = if x.last.serial == 0 {
            self.ledger.key()?
        } else {
            x.last
        };
        self.ledger
            .fail(key, Source::Registration, error, uncertain, out);
        self.end_exchange(
            if uncertain {
                ResultOf::Unknown
            } else {
                ResultOf::Refused
            },
            out,
        )
    }
    fn register_send(&mut self, step: sip::Step, out: &mut Vec<Output>) -> Result<(), Error> {
        let sip::Step::Send { path, attempt } = step else {
            return self.fail_exchange(Error::Protocol, false, out);
        };
        let mut x = self.exchange.ok_or(Error::Stale)?;
        x.started = true;
        if x.ticket.kind == Kind::Initial {
            self.engine_open = true;
        }
        self.exchange = Some(x);
        let (key, deadline_ns) = match self.reserve(Purpose::Register, x.deadline) {
            Ok(v) => v,
            Err(e) => return self.fail_exchange(e, false, out),
        };
        x.last = key;
        x.watching = false;
        self.exchange = Some(x);
        out.push(Output::Send {
            key,
            deadline_ns,
            source: Source::Registration,
            transmission: Transmission::Registration {
                ticket: x.ticket,
                path,
                attempt,
            },
        });
        Ok(())
    }
    pub(super) fn begin(
        &mut self,
        key: Key,
        paths: &[u64],
        metadata: &str,
        _ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        self.pending(key, Purpose::Prepare)?;
        let x = self
            .exchange
            .filter(|x| x.last == key)
            .ok_or(Error::Stale)?;
        self.waiting.remove(&key.serial);
        match self.engines.begin(&x.action(), self.now, paths, metadata) {
            Ok(step) => self.register_send(step, out),
            Err(error) => self.fail_exchange(error, false, out),
        }
    }
    pub(super) fn protected(
        &mut self,
        key: Key,
        path: u64,
        metadata: &str,
        _ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        self.pending(key, Purpose::Protected)?;
        let x = self
            .exchange
            .filter(|x| x.last == key)
            .ok_or(Error::Stale)?;
        self.waiting.remove(&key.serial);
        match self.engines.protected(x.ticket, self.now, path, metadata) {
            Ok(step) => self.register_send(step, out),
            Err(error) => self.fail_exchange(error, false, out),
        }
    }
    pub(super) fn cancel(&mut self, ticket: Ticket, out: &mut Vec<Output>) -> Result<(), Error> {
        self.verify(ticket.owner)?;
        if ticket.serial == 0
            || ticket.serial != self.last_ticket
            || ticket.serial <= self.cancelled
        {
            return Err(Error::Stale);
        }
        self.cancelled = ticket.serial;
        if ticket.kind == Kind::Confirm {
            self.forget(|job| matches!(job, ControlJob::Confirm { .. }));
            if self
                .jobs
                .values()
                .any(|j| matches!(j,ControlJob::Confirm{ticket:t,..} if *t==ticket))
            {
                self.cp.interrupt(self.owner)?;
                if let Some((binding, serial)) = self.cp.uncertain() {
                    self.ledger.fail(
                        Key { binding, serial },
                        Source::Control,
                        Error::Aborted,
                        true,
                        out,
                    );
                }
            }
        } else if let Some(x) = self.exchange.filter(|x| x.ticket == ticket) {
            self.epoch = self.cleanup_epoch();
            self.exchange = None;
            if self
                .waiting
                .remove(&x.last.serial)
                .is_some_and(|p| p.sent())
            {
                self.ledger
                    .fail(x.last, Source::Registration, Error::Aborted, true, out);
            }
            if x.started {
                self.engines.cancel(ticket)?;
            }
        }
        out.push(Output::Cancel {
            binding: self.owner,
            ticket,
        });
        Ok(())
    }
    pub(super) fn response(
        &mut self,
        ticket: Ticket,
        response: Response<'_>,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        let x = self
            .exchange
            .filter(|x| x.ticket == ticket && x.watching)
            .ok_or(Error::Stale)?;
        if self.now >= x.deadline {
            return self.fail_exchange(Error::Timeout, true, out);
        }
        if !x.session.contains(response.peer) {
            return Err(Error::Stale);
        }
        let packet = response.message;
        let (step, result) = match self.engines.observe(ticket, self.now, response) {
            Ok(v) => v,
            Err(error) => return self.fail_exchange(error, true, out),
        };
        if let Some(result) = result {
            if matches!(result, ResultOf::Unknown) {
                self.ledger
                    .fail(x.last, Source::Registration, Error::Aborted, true, out);
            }
            return self.end_exchange(result, out);
        }
        match step {
            sip::Step::Challenge => {
                let (key, deadline_ns) = match self.reserve(Purpose::Protected, x.deadline) {
                    Ok(v) => v,
                    Err(e) => return self.fail_exchange(e, false, out),
                };
                self.exchange = Some(Exchange {
                    last: key,
                    watching: false,
                    ..x
                });
                out.push(Output::Protected {
                    key,
                    ticket,
                    deadline_ns,
                });
                Ok(())
            }
            sip::Step::Unrelated => self.packet(self.epoch, packet, ports, out),
            sip::Step::Ignored | sip::Step::Waiting => Ok(()),
            _ => self.fail_exchange(Error::Protocol, true, out),
        }
    }

    pub(super) fn packet_send(
        &mut self,
        voice: Option<(u64, u64)>,
        answer: bool,
        text: String,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        let (purpose, source) = match voice {
            Some((dialog, serial)) => (Purpose::Voice { dialog, serial }, Source::Voice(dialog)),
            None => (Purpose::Idle, Source::Idle),
        };
        let limit = voice
            .and_then(|(dialog, _)| self.calls.release_deadline(dialog))
            .unwrap_or(u64::MAX);
        let (key, deadline_ns) = self.reserve(purpose, limit)?;
        out.push(Output::Send {
            key,
            source,
            deadline_ns,
            transmission: Transmission::Packet {
                epoch: self.epoch,
                answer,
                text,
            },
        });
        Ok(())
    }
    pub(super) fn delivery(
        &mut self,
        key: Key,
        outcome: Outcome,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        self.verify(key.binding)?;
        let p = self.waiting.get(&key.serial).ok_or(Error::Stale)?;
        if !p.sent() && outcome == Outcome::Confirmed {
            return Err(Error::WrongState);
        }
        let timed_out = p.deadline <= self.now;
        // A late answer of a handed-out transmission is ambiguous, except a
        // refusal: Rejected proves that the owner never entered the write
        // (it arrives late after a suspend or a held owner loop).
        let outcome = if timed_out && p.sent() && outcome != Outcome::Rejected {
            Outcome::Unknown
        } else {
            outcome
        };
        let p = self.waiting.remove(&key.serial).ok_or(Error::Stale)?;
        let uncertain = outcome == Outcome::Unknown;
        let error = if timed_out {
            Error::Timeout
        } else if uncertain {
            Error::Aborted
        } else {
            Error::Rejected
        };
        match p.purpose {
            Purpose::Prepare | Purpose::Protected | Purpose::Register => {
                let x = self
                    .exchange
                    .as_mut()
                    .filter(|x| x.last == key)
                    .ok_or(Error::Stale)?;
                if outcome == Outcome::Confirmed {
                    x.watching = true;
                    Ok(())
                } else if outcome == Outcome::Rejected && x.ticket.kind == Kind::Refresh {
                    // This step never left the phone, and the network has
                    // refused nothing. The registration goes on.
                    self.ledger
                        .fail(key, Source::Registration, error, false, out);
                    self.end_exchange(ResultOf::Later, out)
                } else {
                    self.fail_exchange(error, uncertain, out)
                }
            }
            Purpose::Voice { dialog, serial } => {
                if outcome != Outcome::Confirmed {
                    self.ledger
                        .fail(key, Source::Voice(dialog), error, uncertain, out)
                }
                match outcome {
                    Outcome::Unknown => Ok(()),
                    Outcome::Rejected => self.refused_packet(dialog, serial, ports, out),
                    Outcome::Confirmed => self.voice_complete(dialog, serial, outcome, ports, out),
                }
            }
            Purpose::Idle => {
                if outcome != Outcome::Confirmed {
                    self.ledger.fail(key, Source::Idle, error, uncertain, out)
                }
                Ok(())
            }
        }
    }
    pub(super) fn enqueue(
        &mut self,
        job: ControlJob,
        plan: cp::Plan,
        out: &mut Vec<Output>,
        ports: &mut impl Ports,
    ) -> Result<(), Error> {
        if plan.opens() && self.unclosed(CLOSE_WAIT_NS) {
            return self.job_failed(job, Error::Timeout, out, ports);
        }
        if plan.closes() {
            self.hurry();
        }
        // Nothing overtakes a plan which waits.
        let settles = self.settles();
        if let Some(again) = self.again.as_mut() {
            if again.plans.len() >= control::MAX_QUEUED {
                return self.job_failed(job, Error::TooMany, out, ports);
            }
            let mut job = job;
            let over = if settles { job.let_go(&plan) } else { None };
            again.plans.push((job, plan, 0));
            if let Some((dialog, serial)) = over {
                self.voice_complete(dialog, serial, Outcome::Confirmed, ports, out)?;
            }
            return Ok(());
        }
        self.start(job, plan, 0, out, ports)
    }
    fn start(
        &mut self,
        job: ControlJob,
        plan: cp::Plan,
        tried: u8,
        out: &mut Vec<Output>,
        ports: &mut impl Ports,
    ) -> Result<(), Error> {
        let key = self.ledger.key()?;
        if let Err(error) = self.cp.enqueue(self.owner, key.serial, self.now, plan) {
            return self.job_failed(job, error, out, ports);
        }
        self.jobs.insert(key.serial, job);
        if tried > 0 {
            self.tried.insert(key.serial, tried);
        }
        Ok(())
    }
    pub(super) fn job_failed(
        &mut self,
        job: ControlJob,
        error: Error,
        out: &mut Vec<Output>,
        ports: &mut impl Ports,
    ) -> Result<(), Error> {
        let key = self.ledger.key()?;
        self.ledger.fail(key, Source::Control, error, false, out);
        match job {
            ControlJob::Opening { .. } => self.setup_failed = true,
            // The next opening sets the whole state again.
            ControlJob::Closing | ControlJob::Settle => {}
            ControlJob::Confirm { ticket, .. } => self.feedback(
                Feedback::Complete {
                    ticket,
                    result: ResultOf::Refused,
                },
                out,
            ),
            ControlJob::Voice { open: false, .. } => {}
            ControlJob::Voice { dialog, serial, .. } => {
                self.voice_complete(dialog, serial, Outcome::Rejected, ports, out)?
            }
        }
        Ok(())
    }
    pub(super) fn control(
        &mut self,
        event: Option<cp::Event<'_>>,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        // An acknowledgement can win the event-loop race with the timer.
        // Cut off CP before consuming a late verdict or issuing the next step.
        let event = if self
            .jobs
            .values()
            .any(|j| matches!(j,ControlJob::Confirm{deadline_ns,..} if *deadline_ns<=self.now))
        {
            self.cp.interrupt(self.owner)?;
            None
        } else {
            event
        };
        for update in self.cp.step(self.owner, self.now, self.wall, event)? {
            let (serial, mut report, error, unknown) = match update {
                control::Output::Submit(i) => {
                    if let Some(ControlJob::Opening { issued }) = self.jobs.get_mut(&i.token.serial)
                    {
                        *issued = true;
                    }
                    out.push(Output::Cp(i));
                    continue;
                }
                control::Output::Complete { serial, report } => (serial, Some(report), None, false),
                control::Output::Failed {
                    serial,
                    error,
                    uncertain,
                } => (serial, None, Some(error), uncertain),
            };
            let key = Key {
                binding: self.owner,
                serial,
            };
            let job = self.jobs.remove(&serial).ok_or(Error::Stale)?;
            let tried = self.tried.remove(&serial).unwrap_or_default();
            let accepted = report.as_ref().is_some_and(|r| r.failure.is_none());
            if let Some(error) = error {
                self.ledger.fail(key, Source::Control, error, unknown, out)
            }
            if report
                .as_ref()
                .is_some_and(|r| self.postpone(job, tried, r))
            {
                if let Some(report) = report {
                    out.push(Output::ControlReceipt { key, report });
                }
                if let ControlJob::Voice {
                    dialog,
                    serial,
                    ahead: true,
                    open: true,
                    ..
                } = job
                {
                    self.voice_complete(dialog, serial, Outcome::Confirmed, ports, out)?;
                }
                for (dialog, serial) in std::mem::take(&mut self.let_go) {
                    self.voice_complete(dialog, serial, Outcome::Confirmed, ports, out)?;
                }
                continue;
            }
            match job {
                ControlJob::Opening { .. } => {
                    if !accepted {
                        self.setup_failed = true
                    }
                }
                ControlJob::Closing | ControlJob::Settle => {}
                ControlJob::Confirm {
                    ticket,
                    deadline_ns,
                    ..
                } => {
                    let result = if let Some(r) = &report {
                        match adapters::confirmation(self.owner, ticket, serial, r)? {
                            // Known, and out of attempts.
                            ResultOf::Unknown if unsent(r) => ResultOf::Refused,
                            result => result,
                        }
                    } else if unknown {
                        ResultOf::Unknown
                    } else {
                        ResultOf::Refused
                    };
                    self.confirmed =
                        matches!(result, ResultOf::Confirmed) && self.now < deadline_ns;
                    if matches!(result, ResultOf::Unknown) && !unknown {
                        self.ledger
                            .fail(key, Source::Control, Error::Aborted, true, out);
                    }
                    if self.now < deadline_ns {
                        self.feedback(Feedback::Complete { ticket, result }, out)
                    }
                }
                ControlJob::Voice {
                    dialog,
                    serial,
                    report: describes,
                    open,
                    ..
                } if !unknown => {
                    // The modem does not know a state of the call. Say so
                    // and go on: neither the peer nor the registration has
                    // failed.
                    let untold = describes && !accepted && report.as_ref().is_none_or(unsent);
                    // The report comes first. A refusal without one leaves
                    // the owner in doubt about every step it was given.
                    if let Some(report) = report.take_if(|_| untold) {
                        out.push(Output::ControlReceipt { key, report });
                        self.ledger
                            .fail(key, Source::Control, Error::Rejected, false, out);
                    }
                    let outcome = if accepted || untold {
                        Outcome::Confirmed
                    } else {
                        Outcome::Rejected
                    };
                    if open {
                        self.voice_complete(dialog, serial, outcome, ports, out)?;
                    }
                }
                _ => {}
            }
            if let Some(report) = report {
                out.push(Output::ControlReceipt { key, report });
            }
            if self.uncertain().is_some() {
                break;
            }
        }
        if self.uncertain().is_none() {
            self.release_exchange(out)?
        }
        Ok(())
    }

    /// Drop waiting plans, none of which has reached the modem any further.
    pub(super) fn forget(&mut self, over: impl Fn(&ControlJob) -> bool) {
        if let Some(again) = self.again.as_mut() {
            again.plans.retain(|(job, ..)| !over(job));
        }
        self.again.take_if(|a| a.plans.is_empty());
    }

    /// Keep a plan whose next step was refused before any write. The steps
    /// in front of it are answered and are not sent a second time.
    fn postpone(&mut self, job: ControlJob, tried: u8, report: &cp::Report) -> bool {
        let rest = self.cp.take_unsent();
        let (Some(plan), Some(failed)) = (rest, report.failure.filter(|_| unsent(report))) else {
            if !self.cp.channel().owed(false) {
                self.unclosed = None;
            }
            return false;
        };
        let closes = plan.closes();
        // An answered step is progress: the count is for this step alone.
        let tried = if failed.token.step > 0 { 0 } else { tried };
        let start = !closes && failed.command == cp::Command::Media;
        let (pause, limit) = match job {
            // Closed meanwhile: the opening is over and must not come back.
            ControlJob::Opening { .. }
                if self.jobs.values().any(|j| matches!(j, ControlJob::Closing)) =>
            {
                return false
            }
            ControlJob::Opening { .. } => {
                (AGAIN_NS, self.exchange.map_or(u64::MAX, |x| x.deadline))
            }
            ControlJob::Confirm { deadline_ns, .. } => (AGAIN_NS, deadline_ns),
            ControlJob::Closing => (AGAIN_NS, u64::MAX),
            ControlJob::Voice { .. } | ControlJob::Settle if closes => (CLOSE_NS, u64::MAX),
            ControlJob::Voice { .. } | ControlJob::Settle => (AGAIN_CALL_NS, u64::MAX),
        };
        let at = self.now.saturating_add(match (closes, start) {
            (true, _) => pause << tried.min(CLOSE_STEPS),
            (_, true) => pause,
            _ => pause << tried.min(8),
        });
        let over = if closes {
            self.exited && tried >= CLOSE_LEFT
        } else {
            self.exited || tried >= if start { START_LIMIT } else { AGAIN_LIMIT }
        };
        if over || at >= limit {
            return false;
        }
        if closes {
            self.unclosed.get_or_insert(self.now);
        }
        let job = match job {
            ControlJob::Opening { .. } => ControlJob::Opening { issued: false },
            ControlJob::Voice {
                dialog,
                serial,
                report,
                ahead,
                open,
            } => ControlJob::Voice {
                dialog,
                serial,
                report,
                ahead,
                open: open && !ahead,
            },
            job => job,
        };
        let mut plans = vec![(job, plan, tried.saturating_add(1))];
        for (serial, plan) in self.cp.withdraw() {
            let tried = self.tried.remove(&serial).unwrap_or_default();
            if let Some(job) = self.jobs.remove(&serial) {
                plans.push((job, plan, tried));
            }
        }
        if closes && self.unclosed(CLOSE_CALL_NS) {
            for (job, plan, _) in &mut plans {
                self.let_go.extend(job.let_go(plan));
            }
        }
        self.again = Some(Again { at, plans });
        true
    }

    /// The call is over. The sound it still waits for gets one last chance
    /// at once, and its end does not stand behind it for seconds.
    pub(super) fn hurry(&mut self) {
        let now = self.now;
        if let Some(again) = self.again.as_mut() {
            if let Some((_, _, tried)) = again.plans.first_mut().filter(|(_, p, _)| p.opens()) {
                *tried = START_LIMIT;
                again.at = now;
            }
        }
    }

    /// The end of a sound waits, and no call waits for it any more.
    fn settles(&self) -> bool {
        self.again
            .as_ref()
            .and_then(|a| a.plans.first())
            .is_some_and(|(job, ..)| matches!(job, ControlJob::Settle))
    }

    /// The end of a sound waits for so long already.
    fn unclosed(&self, limit: u64) -> bool {
        self.unclosed
            .is_some_and(|since| self.now.saturating_sub(since) >= limit)
    }

    /// The waiting plans, each with a new serial and in the same order.
    pub(super) fn run_again(
        &mut self,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        let Some(again) = self.again.take_if(|a| a.at <= self.now) else {
            return Ok(());
        };
        for (job, plan, tried) in again.plans {
            if plan.opens() && self.unclosed(CLOSE_WAIT_NS) {
                self.job_failed(job, Error::Timeout, out, ports)?;
                continue;
            }
            match job {
                ControlJob::Confirm { deadline_ns, .. }
                    if deadline_ns <= self.now || !self.granted || self.loss.is_some() =>
                {
                    self.job_failed(job, Error::Stale, out, ports)?
                }
                _ => self.start(job, plan, tried, out, ports)?,
            }
        }
        Ok(())
    }

    pub(super) fn expire_operations(
        &mut self,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        if self
            .jobs
            .values()
            .any(|j| matches!(j,ControlJob::Confirm{deadline_ns,..} if *deadline_ns<=self.now))
        {
            self.control(None, ports, out)?;
        }
        if self.uncertain().is_some() {
            return Ok(());
        }
        // Select the earliest deadline first. Once an outcome is ambiguous
        // the revocation path fences any other outstanding transmissions.
        if let Some(serial) = self
            .waiting
            .iter()
            .filter(|(_, p)| p.deadline <= self.now)
            .min_by_key(|(_, p)| p.deadline)
            .map(|(n, _)| *n)
        {
            let sent = self.waiting[&serial].sent();
            return self.delivery(
                Key {
                    binding: self.owner,
                    serial,
                },
                if sent {
                    Outcome::Unknown
                } else {
                    Outcome::Rejected
                },
                ports,
                out,
            );
        }
        let Some(x) = self.exchange else {
            return Ok(());
        };
        if self.now >= x.deadline {
            return self.fail_exchange(Error::Timeout, x.watching, out);
        }
        if x.watching
            && self
                .engines
                .exchange_deadline_ns()
                .is_some_and(|t| t <= self.now)
        {
            // Only a positively acknowledged previous transport attempt can
            // reach the protocol's own SIP timer. A refusal terminates it.
            match self.engines.exchange_tick(x.ticket, self.now) {
                Ok(step @ sip::Step::Send { .. }) => self.register_send(step, out)?,
                Ok(sip::Step::Waiting) => {}
                Ok(sip::Step::Timeout) => self.fail_exchange(Error::Timeout, true, out)?,
                _ => self.fail_exchange(Error::Protocol, true, out)?,
            }
        }
        Ok(())
    }
}
