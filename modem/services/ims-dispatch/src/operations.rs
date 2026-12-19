use super::*;

#[derive(Clone, Copy)]
pub(super) enum ControlJob {
    Lifecycle,
    Confirm { ticket: Ticket, deadline_ns: u64 },
    Voice { dialog: u64, serial: u64 },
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
                self.epoch = ticket.serial;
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
        if self
            .jobs
            .values()
            .any(|j| matches!(j, ControlJob::Lifecycle))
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
        let outcome = if timed_out && p.sent() {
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
        let key = self.ledger.key()?;
        if let Err(error) = self.cp.enqueue(self.owner, key.serial, self.now, plan) {
            return self.job_failed(job, error, out, ports);
        }
        self.jobs.insert(key.serial, job);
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
            ControlJob::Lifecycle => self.setup_failed = true,
            ControlJob::Confirm { ticket, .. } => self.feedback(
                Feedback::Complete {
                    ticket,
                    result: ResultOf::Refused,
                },
                out,
            ),
            ControlJob::Voice { dialog, serial } => {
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
            let (serial, report, error, unknown) = match update {
                control::Output::Submit(i) => {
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
            let accepted = report.as_ref().is_some_and(|r| r.failure.is_none());
            if let Some(error) = error {
                self.ledger.fail(key, Source::Control, error, unknown, out)
            }
            match job {
                ControlJob::Lifecycle => {
                    if !accepted {
                        self.setup_failed = true
                    }
                }
                ControlJob::Confirm {
                    ticket,
                    deadline_ns,
                } => {
                    let result = if let Some(r) = &report {
                        adapters::confirmation(self.owner, ticket, serial, r)?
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
                ControlJob::Voice { dialog, serial } if !unknown => {
                    let outcome = if accepted {
                        Outcome::Confirmed
                    } else {
                        Outcome::Rejected
                    };
                    self.voice_complete(dialog, serial, outcome, ports, out)?;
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
