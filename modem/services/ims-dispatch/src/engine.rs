use super::*;
use worker::service::Intent;

pub(super) struct Bridge<'a, P> {
    pub ledger: &'a mut Ledger,
    pub epoch: u64,
    pub now: u64,
    pub online: bool,
    pub port: &'a mut P,
    pub out: &'a mut Vec<Output>,
}
impl<P: Ports> Bridge<'_, P> {
    pub(super) fn attempt(
        &mut self,
        source: Source,
        answer: bool,
        packet: &str,
    ) -> Result<(), Error> {
        if !self.ledger.unknown.is_empty() {
            return Err(Error::Aborted);
        }
        let key = self.ledger.key()?;
        let outcome = self.port.inline(key, source, answer, packet);
        self.out.push(Output::InlineReceipt {
            key,
            source,
            outcome,
        });
        match outcome {
            Outcome::Confirmed => Ok(()),
            Outcome::Rejected => {
                self.ledger
                    .fail(key, source, Error::Rejected, false, self.out);
                Err(Error::Rejected)
            }
            Outcome::Unknown => {
                self.ledger
                    .fail(key, source, Error::Aborted, true, self.out);
                Err(Error::Aborted)
            }
        }
    }
}
impl<P: Ports> reg_event::Transport for Bridge<'_, P> {
    fn binding(&self) -> Binding {
        self.ledger.binding
    }
    fn endpoint(&self) -> reg_event::Endpoint<'_> {
        self.port
            .endpoint(self.ledger.binding, self.epoch)
            .unwrap_or(reg_event::Endpoint {
                me: "",
                ps: 0,
                routes: &[],
                server: "",
            })
    }
    fn entropy(&mut self, bytes: &mut [u8]) -> Result<(), Error> {
        self.port
            .entropy(self.ledger.binding, bytes)
            .map_err(|_| Error::Aborted)
    }
    fn send(&mut self, text: &str) -> Result<(), Error> {
        self.attempt(Source::Subscription, false, text)
    }
    fn answer(&mut self, text: &str) -> Result<(), Error> {
        self.attempt(Source::Subscription, true, text)
    }
}
impl<P: Ports> ussi::Transport for Bridge<'_, P> {
    fn now_ms(&self) -> Option<u64> {
        Some(self.now / 1_000_000)
    }
    fn usable(&self) -> bool {
        self.online && self.ledger.unknown.is_empty() && self.registration().is_some()
    }
    fn registration(&self) -> Option<ussi::Registration<'_>> {
        self.port.registration(self.ledger.binding, self.epoch)
    }
    fn random(&mut self, dest: &mut [u8]) -> Result<(), ussi::Error> {
        self.port
            .entropy(self.ledger.binding, dest)
            .map_err(|_| ussi::Error::Unavailable)
    }
    fn send(&mut self, text: &str) -> Result<(), ussi::Error> {
        self.attempt(Source::Ussi, false, text)
            .map_err(|_| ussi::Error::Unavailable)
    }
    fn answer(&mut self, text: &str) -> Result<(), ussi::Error> {
        self.attempt(Source::Ussi, true, text)
            .map_err(|_| ussi::Error::Unavailable)
    }
    fn event(&mut self, event: ussi::wire::Event) {
        self.out.push(Output::Observe {
            binding: self.ledger.binding,
            value: Feedback::Ussi {
                epoch: self.epoch,
                event,
            },
        })
    }
}
impl Dispatcher {
    fn with_bridge<P: Ports, T>(
        &mut self,
        port: &mut P,
        out: &mut Vec<Output>,
        f: impl FnOnce(&mut Engines, &mut Bridge<'_, P>) -> T,
    ) -> T {
        let mut bridge = Bridge {
            ledger: &mut self.ledger,
            epoch: self.epoch,
            now: self.now,
            online: self.online,
            port,
            out,
        };
        f(&mut self.engines, &mut bridge)
    }

    pub(super) fn worker(
        &mut self,
        event: Event,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        self.verify(event.binding)?;
        if self.exited {
            return Err(Error::Stale);
        }
        if !self.ready
            && !matches!(
                event.kind,
                EventKind::Ready | EventKind::Fault(_) | EventKind::Exited { .. }
            )
        {
            return Err(Error::WrongState);
        }
        match event.kind {
            EventKind::Ready => {
                if self.ready {
                    return Err(Error::Stale);
                }
                self.ready = true;
                out.push(Output::Publish(event));
                // In front of the registration and of every call.
                if let Some(plan) = self.cp.settle() {
                    self.enqueue(ControlJob::Settle, plan, out, ports)?
                }
            }
            EventKind::Registration(action) => self.registration(action, ports, out)?,
            EventKind::Voice { dialog, action } => self.voice(dialog, action, ports, out)?,
            EventKind::Permit { dialog } => self.permit(dialog, true, ports, out)?,
            EventKind::Deny { dialog } => self.permit(dialog, false, ports, out)?,
            EventKind::Decline { epoch, code } => self.decline_incoming(epoch, code, out)?,
            EventKind::UssiBatch {
                epoch,
                usable,
                voice,
                commands,
                serials,
            } => {
                if self.epoch() != Some(epoch) || !self.online {
                    return Err(Error::Stale);
                }
                if commands.is_empty()
                    || commands.len() != serials.len()
                    || event.serial != serials.last().copied()
                    || serials.windows(2).any(|s| s[1] <= s[0])
                    || serials[0] == 0
                {
                    return Err(Error::Protocol);
                }
                if serials[0] <= self.last_ussi {
                    return Err(Error::Stale);
                }
                self.last_ussi = *serials.last().ok_or(Error::Protocol)?;
                let intent = Intent::Ussi {
                    epoch,
                    usable,
                    voice,
                    commands,
                };
                self.with_bridge(ports, out, |eng, b| eng.ussi(b.now, &intent, b))?;
            }
            EventKind::ResetUssi { epoch, withdraw } => {
                if self.epoch() != Some(epoch) {
                    return Err(Error::Stale);
                }
                if !self.engine_open {
                    return Ok(());
                }
                let intent = Intent::ResetUssi { epoch, withdraw };
                self.with_bridge(ports, out, |eng, b| eng.ussi(b.now, &intent, b))?;
            }
            EventKind::Fault(_) | EventKind::Exited { planned: false, .. } => {
                out.push(Output::Publish(event));
                self.interrupt(self.owner)?;
            }
            EventKind::Exited { .. } => {
                self.exited = true;
                self.forget(|job| !matches!(job, ControlJob::Voice { .. }));
                self.online = false;
                self.ready = false;
                out.push(Output::Publish(event));
            }
            _ => out.push(Output::Publish(event)),
        }
        Ok(())
    }

    fn registration(
        &mut self,
        mut action: Action,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        match &mut action {
            Action::Exchange { .. } => return self.exchange(action, out),
            Action::ApplicationStart | Action::ClearRegistered => {}
            Action::Confirm {
                ticket,
                deadline_ns,
            } => {
                self.verify(ticket.owner)?;
                if self.epoch == 0
                    || ticket.kind != Kind::Confirm
                    || ticket.serial <= self.last_ticket
                    || self.now >= *deadline_ns
                    || self.online
                    || self.loss.is_some()
                    || !self.granted
                {
                    return Err(Error::Stale);
                }
                self.last_ticket = ticket.serial;
            }
            Action::CancelExchange { ticket } => return self.cancel(*ticket, out),
            Action::Subscribe { epoch } => {
                if self.epoch() != Some(*epoch)
                    || self.subscription
                    || !self.granted
                    || self.loss.is_some()
                {
                    return Err(Error::Stale);
                }
                self.subscription = true;
                return if self.subscription_available {
                    self.subscription_tick(ports, out)
                } else {
                    Ok(())
                };
            }
            Action::Registered { epoch } => {
                if self.epoch() != Some(*epoch)
                    || self.online
                    || self.loss.is_some()
                    || !self.confirmed
                {
                    return Err(Error::Stale);
                }
                self.online = true;
                self.loss = None;
                let (cookie, mode) = ports
                    .ussi_policy(self.owner, *epoch)
                    .map_or((0, None), |(n, m)| (n, Some(m)));
                return self.with_bridge(ports, out, |eng, b| {
                    eng.registered(b.epoch, cookie, mode, b)
                });
            }
            Action::Unregistered { epoch, reason } => {
                if self.cleanup_epoch() != *epoch {
                    return Err(Error::Stale);
                }
                if self.engine_open {
                    self.engines.retire_subscription(*epoch)?;
                }
                self.sms_close(out);
                self.online = false;
                self.granted = false;
                self.confirmed = false;
                self.subscription = false;
                if let client::Reason::Removed(event) = reason {
                    self.loss = Some(*event);
                }
                return Ok(());
            }
            Action::Close { epoch, stopped } => {
                if self.cleanup_epoch() != *epoch {
                    return Err(Error::Stale);
                }
                if let Some(exchange) = self.exchange.as_ref() {
                    self.cancel(exchange.ticket, out)?
                }
                self.sms_close(out);
                self.online = false;
                self.subscription = false;
                if *epoch != 0 && self.engine_open {
                    self.with_bridge(ports, out, |eng, b| eng.close(b.epoch, b))?;
                }
                self.epoch = 0;
                self.forget(|job| {
                    matches!(job, ControlJob::Opening { .. } | ControlJob::Confirm { .. })
                });
                self.engine_open = false;
                self.setup_failed = false;
                self.granted = false;
                self.confirmed = false;
                // EOF can arrive while a removed binding is draining its final
                // NOTIFY. Close still ends that epoch, but only a normal
                // withdrawal on stop needs the extra CP idle status.
                *stopped &= self.loss.is_none();
                self.loss = None;
                self.calls.close(self.owner)?;
            }
            Action::Lease(lease) => {
                out.push(Output::Lease {
                    binding: self.owner,
                    lease: *lease,
                });
                return Ok(());
            }
            Action::MarkerFault => {
                let key = self.ledger.key()?;
                self.ledger
                    .fail(key, Source::Worker, Error::Aborted, false, out);
                return Ok(());
            }
        }
        let job = match action {
            Action::Confirm {
                ticket,
                deadline_ns,
            } => ControlJob::Confirm {
                ticket,
                deadline_ns,
            },
            Action::ApplicationStart | Action::ClearRegistered => {
                ControlJob::Opening { issued: false }
            }
            _ => ControlJob::Closing,
        };
        match adapters::control_plan(&action, self.wall) {
            Ok(Some(plan)) => self.enqueue(job, plan, out, ports),
            _ => self.job_failed(job, Error::InvalidArgs, out, ports),
        }
    }

    fn subscription_tick(
        &mut self,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        let before = out.len();
        let result = if ports.endpoint(self.owner, self.epoch).is_none() {
            Err(Error::Unsupported)
        } else {
            self.with_bridge(ports, out, |eng, b| {
                eng.subscription_tick(b.epoch, b.now, b)
            })
        };
        // A declared refusal is terminal for this SUBSCRIBE. The lower
        // engine's local retry policy must not turn it into another write.
        if out[before..].iter().any(|o| {
            matches!(
                o,
                Output::InlineReceipt {
                    outcome: Outcome::Rejected | Outcome::Unknown,
                    ..
                }
            )
        }) {
            self.subscription = false;
            return Ok(());
        }
        if !matches!(result, Ok(true)) {
            self.subscription = false;
            if self.uncertain().is_none() {
                let key = self.ledger.key()?;
                self.ledger.fail(
                    key,
                    Source::Subscription,
                    result.err().unwrap_or(Error::Unsupported),
                    false,
                    out,
                )
            }
        }
        Ok(())
    }
    pub(super) fn packet(
        &mut self,
        epoch: u64,
        text: &str,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        if self.epoch() != Some(epoch) || !self.engine_open {
            return Err(Error::Stale);
        }
        if text.is_empty() || text.len() > sip::MAX_HEADER.saturating_mul(2) || text.contains('\0')
        {
            return Err(Error::Protocol);
        }
        if ports.endpoint(self.owner, epoch).is_some() {
            let (handled, loss) = self.with_bridge(ports, out, |eng, b| {
                eng.subscription_packet(b.ledger.binding, epoch, b.now, text, b)
            })?;
            // A NOTIFY can race withdrawal or arrive while an earlier loss
            // drains. Answer it above, but only a live grant can be removed.
            // The grant is already live while CP confirmation is pending.
            if let Some((event, matches)) = loss.filter(|_| self.granted && self.loss.is_none()) {
                if matches {
                    self.loss = Some(event);
                    self.online = false;
                    self.subscription = false;
                }
                self.feedback(
                    Feedback::Removed {
                        epoch,
                        event,
                        matches,
                    },
                    out,
                );
            }
            if handled || self.uncertain().is_some() {
                return Ok(());
            }
        }
        if self.sms_packet(text, ports, out) || self.uncertain().is_some() {
            return Ok(());
        }
        if self.with_bridge(ports, out, |eng, b| eng.ussi_packet(epoch, b.now, text, b))
            || self.uncertain().is_some()
        {
            return Ok(());
        }
        self.voice_packet(text, ports, out)
    }
    pub(super) fn tick(
        &mut self,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> Result<(), Error> {
        self.expire_operations(ports, out)?;
        if self.uncertain().is_some() {
            return Ok(());
        }
        self.run_again(ports, out)?;
        if self.cp.deadline_ns().is_some_and(|t| t <= self.now) {
            self.control(None, ports, out)?;
        }
        if self.uncertain().is_some() {
            return Ok(());
        }
        if self
            .subscription_deadline_ns()
            .is_some_and(|t| t <= self.now)
        {
            self.subscription_tick(ports, out)?;
        }
        if self.uncertain().is_some() {
            return Ok(());
        }
        if self
            .engines
            .ussi_deadline_ns()
            .is_some_and(|t| t <= self.now)
        {
            self.with_bridge(ports, out, |eng, b| eng.expire(b.now, b));
        }
        if self.uncertain().is_none() && self.engine_open {
            self.sms_tick(ports, out);
        }
        if self.uncertain().is_none() {
            self.voice_tick(ports, out)?;
        }
        Ok(())
    }
}
