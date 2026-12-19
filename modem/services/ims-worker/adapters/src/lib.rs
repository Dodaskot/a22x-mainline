//! In-process integration for a supervisor that owns the transport.
//! No descriptor access, credentials, network dispatch or mutable globals.
#![forbid(unsafe_code)]
pub use a22x_ims_core as sip;
pub use a22x_ims_multi as multi;
pub use a22x_ims_reg_event as reg_event;
pub use a22x_ims_ussi as ussi;
pub use a22x_ims_volte_call as outgoing;
pub use a22x_ims_volte_in::{self as incoming_sdp, incoming};
pub use a22x_ims_worker as worker;
pub use ims_call_out as cp;
pub use ims_dialplan::DialPlan;
pub mod voice;

use ims_reginfo::{uri_key, UriKey};
use std::net::Ipv6Addr;
use worker::{
    marker::Store,
    registration::{Action, Grant, Kind, Loss, ResultOf, Ticket},
    service::{Intent, Service},
    Binding, Clock, Error,
};
const MS: u64 = 1_000_000;

pub fn control_plan(action: &Action, wall_ms: u64) -> Result<Option<cp::Plan>, cp::Error> {
    let request = match action {
        Action::ApplicationStart => cp::Registration::ApplicationStart,
        Action::ClearRegistered => cp::Registration::SetRegistered(false),
        Action::Confirm { .. } => cp::Registration::SetRegistered(true),
        Action::Close { stopped, .. } => cp::Registration::ApplicationStop { stopped: *stopped },
        _ => return Ok(None),
    };
    cp::ims_state(request, wall_ms).map(Some)
}

/// The CP queue has a separate serial space, including start/clear plans.
/// Supply the serial assigned to this ticket when submitting the plan.
pub fn confirmation(
    owner: Binding,
    ticket: Ticket,
    plan_serial: u64,
    report: &cp::Report,
) -> Result<ResultOf, Error> {
    if ticket.owner != owner
        || ticket.kind != Kind::Confirm
        || plan_serial == 0
        || report.results().any(|r| r.token.serial != plan_serial)
    {
        return Err(Error::Stale);
    }
    let response = report
        .results()
        .find(|r| r.command == cp::Command::Registration);
    Ok(match response.map(|r| r.verdict) {
        Some(cp::Verdict::Accepted) if report.failure.is_none() => ResultOf::Confirmed,
        Some(cp::Verdict::Refused) => ResultOf::Refused,
        _ => ResultOf::Unknown,
    })
}

/// A returned Step::Challenge is for the pre-existing transport owner.
/// Only credential-free registration metadata is supplied here.
pub struct Engines {
    owner: Binding,
    epoch: u64,
    open: bool,
    registrar: sip::Registration<Binding>,
    exchange: Option<Ticket>,
    subscription: reg_event::RegistrationEvents,
    own: Option<UriKey>,
    ussi: ussi::Dialogs,
    ussi_epoch: Option<u64>,
}

pub struct Response<'a> {
    pub path: u64,
    pub message: &'a str,
    pub peer: Ipv6Addr,
    pub contact: &'a str,
    pub desired: Option<u32>,
}

impl Engines {
    pub fn new(owner: Binding) -> Result<Self, Error> {
        if owner.generation == 0 {
            return Err(Error::InvalidArgs);
        }
        Ok(Self {
            owner,
            epoch: 0,
            open: false,
            registrar: sip::Registration::new(owner),
            exchange: None,
            subscription: reg_event::RegistrationEvents::new(owner),
            own: None,
            ussi: ussi::Dialogs::default(),
            ussi_epoch: None,
        })
    }

    fn check(&self, id: Ticket) -> Result<(), Error> {
        if self.exchange != Some(id) || id.owner != self.owner {
            return Err(Error::Stale);
        }
        Ok(())
    }

    pub fn begin(
        &mut self,
        action: &Action,
        now_ns: u64,
        paths: &[u64],
        metadata: &str,
    ) -> Result<sip::Step, Error> {
        let Action::Exchange {
            ticket,
            requested,
            deadline_ns,
            ..
        } = *action
        else {
            return Err(Error::WrongState);
        };
        if ticket.owner != self.owner || self.exchange.is_some() || now_ns >= deadline_ns {
            return Err(Error::Stale);
        }
        if sip::header(metadata, "Expires").parse::<u32>().ok() != Some(requested) {
            return Err(Error::Protocol);
        }
        let step = match (ticket.kind, paths) {
            (Kind::Initial, _) if ticket.serial > self.epoch => {
                self.registrar
                    .begin_fresh(self.owner, ticket.serial, now_ns, paths, metadata)
            }
            (Kind::Refresh, [path]) => self.registrar.begin(
                self.owner,
                ticket.serial,
                now_ns,
                sip::Kind::Refresh,
                *path,
                metadata,
            ),
            (Kind::Withdraw, [path]) => self.registrar.begin(
                self.owner,
                ticket.serial,
                now_ns,
                sip::Kind::Withdrawal,
                *path,
                metadata,
            ),
            _ => return Err(Error::InvalidArgs),
        }
        .map_err(|_| Error::Protocol)?;
        if ticket.kind == Kind::Initial {
            self.epoch = ticket.serial;
            self.open = true;
            self.own = None;
            self.subscription = reg_event::RegistrationEvents::new(self.owner);
        }
        self.exchange = Some(ticket);
        Ok(step)
    }

    pub fn protected(
        &mut self,
        id: Ticket,
        now_ns: u64,
        path: u64,
        metadata: &str,
    ) -> Result<sip::Step, Error> {
        self.check(id)?;
        self.registrar
            .protected(self.owner, id.serial, now_ns, path, metadata)
            .map_err(|_| Error::Protocol)
    }

    pub fn cancel(&mut self, id: Ticket) -> Result<(), Error> {
        self.check(id)?;
        self.registrar
            .interrupt(self.owner)
            .map_err(|_| Error::Stale)?;
        self.exchange = None;
        Ok(())
    }

    pub fn deadline_ns(&self, include_subscription: bool) -> Option<u64> {
        let sub = self
            .subscription
            .deadline_ns()
            .filter(|_| include_subscription);
        [
            self.registrar.deadline_ns(),
            sub,
            self.ussi.deadline_ms().map(|t| t.saturating_mul(MS)),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Drive retransmission timers only for a known completed send. After
    /// unknown delivery use cancel and complete the ticket with Unknown.
    pub fn exchange_tick(&mut self, id: Ticket, now_ns: u64) -> Result<sip::Step, Error> {
        self.check(id)?;
        let step = self
            .registrar
            .tick(self.owner, id.serial, now_ns)
            .map_err(|_| Error::Protocol)?;
        if step == sip::Step::Timeout {
            self.exchange = None;
        }
        Ok(step)
    }

    /// Consumers feed a returned result to Service::complete exactly once.
    pub fn observe(
        &mut self,
        id: Ticket,
        now_ns: u64,
        r: Response<'_>,
    ) -> Result<(sip::Step, Option<ResultOf>), Error> {
        self.check(id)?;
        let step = self
            .registrar
            .observe(self.owner, id.serial, now_ns, r.path, r.message)
            .map_err(|_| Error::Protocol)?;
        let result = match step {
            sip::Step::Accepted { lifetime: 0, .. } if id.kind == Kind::Withdraw => {
                Some(ResultOf::Withdrawn)
            }
            sip::Step::Accepted { lifetime, .. } if lifetime > 0 && id.kind != Kind::Withdraw => {
                self.own = sip::sole_registration_aor(r.message).and_then(uri_key);
                let subscribe = if id.kind == Kind::Initial {
                    // A broken optional dialog must not fail the voice grant.
                    self.subscription
                        .install(r.message, r.contact, r.desired)
                        .unwrap_or(false)
                } else {
                    self.subscription.refresh(r.message);
                    sip::registration_aor(r.message).is_some()
                };
                Some(ResultOf::Granted(Grant {
                    lifetime,
                    peer: r.peer,
                    sole_aor: subscribe && self.own.is_some(),
                    subscribe,
                }))
            }
            sip::Step::Rejected(_) => Some(ResultOf::Refused),
            sip::Step::Timeout | sip::Step::Accepted { .. } => Some(ResultOf::Unknown),
            _ => None,
        };
        if result.is_some() {
            self.exchange = None;
        }
        Ok((step, result))
    }

    /// Dispatch this on Action::Subscribe, before submitting Confirm. An
    /// unavailable default identity must not disable voice registration.
    pub fn subscription_tick(
        &mut self,
        epoch: u64,
        now_ns: u64,
        io: &mut impl reg_event::Transport,
    ) -> Result<bool, Error> {
        if !self.open || epoch == 0 || epoch != self.epoch {
            return Err(Error::Stale);
        }
        self.subscription.tick(now_ns, io)
    }

    /// Keep a final NOTIFY answerable until the registration flow closes.
    pub fn retire_subscription(&mut self, epoch: u64) -> Result<(), Error> {
        if !self.open || epoch == 0 || epoch != self.epoch {
            return Err(Error::Stale);
        }
        self.subscription.retire();
        Ok(())
    }

    pub fn registration_packet<S: Store>(
        &mut self,
        service: &mut Service<S>,
        clock: Clock,
        packet: &str,
        io: &mut impl reg_event::Transport,
        out: &mut Vec<Intent>,
    ) -> Result<bool, Error> {
        if service.registration().owner() != self.owner
            || service.registration().epoch() != self.epoch
        {
            return Err(Error::Stale);
        }
        let (handled, removal) =
            self.subscription_packet(self.owner, self.epoch, clock.boot_ns, packet, io)?;
        if let Some((event, matches)) = removal {
            if service.registration().online()
                || service
                    .registration()
                    .pending()
                    .is_some_and(|p| p.kind == Kind::Confirm)
            {
                service.removed(self.owner, self.epoch, clock, event, matches, out)?;
            }
        }
        Ok(handled)
    }

    /// The process client sends the optional removal back as a typed
    /// observation. No duplicate in-process Service is needed for this path.
    pub fn subscription_packet(
        &mut self,
        owner: Binding,
        epoch: u64,
        now_ns: u64,
        packet: &str,
        io: &mut impl reg_event::Transport,
    ) -> Result<(bool, Option<(Loss, bool)>), Error> {
        if owner != self.owner || epoch != self.epoch {
            return Err(Error::Stale);
        }
        let result = self.subscription.handle(now_ns, packet, io)?;
        let loss = match result {
            reg_event::Handled::Accepted {
                loss: Some((event, matches)),
                ..
            } => match event {
                reg_event::BindingEvent::Deactivated => Some((Loss::Deactivated, matches)),
                reg_event::BindingEvent::Rejected => Some((Loss::Rejected, matches)),
                reg_event::BindingEvent::Unregistered => Some((Loss::Unregistered, matches)),
                _ => None,
            },
            _ => None,
        };
        Ok((result.consumed(), loss))
    }

    /// Independent timers let the process owner pause the registration
    /// retransmission clock until the transport acknowledges its write.
    pub fn exchange_deadline_ns(&self) -> Option<u64> {
        self.registrar.deadline_ns()
    }
    pub fn subscription_deadline_ns(&self) -> Option<u64> {
        self.subscription.deadline_ns()
    }
    pub fn ussi_deadline_ns(&self) -> Option<u64> {
        self.ussi.deadline_ms().map(|t| t.saturating_mul(MS))
    }

    pub fn rejected(&self, loss: Option<Loss>, identity: &str) -> bool {
        loss == Some(Loss::Rejected)
            && self
                .own
                .as_ref()
                .is_some_and(|own| uri_key(identity).as_ref() == Some(own))
    }

    pub fn registered(
        &mut self,
        epoch: u64,
        cookie: u64,
        mode: Option<ussi::wire::Mode>,
        io: &mut impl ussi::Transport,
    ) -> Result<(), Error> {
        if !self.open || epoch == 0 || epoch != self.epoch || self.ussi_epoch.is_some() {
            return Err(Error::Stale);
        }
        self.ussi_epoch = Some(epoch);
        self.ussi.registered(cookie, mode, io);
        Ok(())
    }

    pub fn ussi(
        &mut self,
        now_ns: u64,
        action: &Intent,
        io: &mut impl ussi::Transport,
    ) -> Result<(), Error> {
        match action {
            Intent::Ussi {
                epoch,
                usable,
                voice,
                commands,
            } if self.ussi_epoch == Some(*epoch) => {
                self.ussi
                    .control(now_ns / MS, *usable, *voice, commands, io);
            }
            Intent::ResetUssi { epoch, withdraw } if *epoch == self.epoch => {
                self.ussi.reset(*withdraw, io);
                self.ussi_epoch = None;
            }
            _ => return Err(Error::Stale),
        }
        Ok(())
    }

    pub fn ussi_packet(
        &mut self,
        epoch: u64,
        now_ns: u64,
        packet: &str,
        io: &mut impl ussi::Transport,
    ) -> bool {
        self.ussi_epoch == Some(epoch) && self.ussi.receive(now_ns / MS, packet, io)
    }
    pub fn expire(&mut self, now_ns: u64, io: &mut impl ussi::Transport) {
        self.ussi.expire(now_ns / MS, io);
    }

    /// Close only after the final NOTIFY drain or withdrawal. Retain the
    /// monotonically increasing epoch to reject old reports on the next PDN.
    pub fn close(&mut self, epoch: u64, io: &mut impl ussi::Transport) -> Result<(), Error> {
        if epoch != self.epoch {
            return Err(Error::Stale);
        }
        if let Some(ticket) = self.exchange {
            self.cancel(ticket)?;
        }
        self.open = false;
        self.registrar = sip::Registration::new(self.owner);
        self.ussi.reset(false, io);
        self.ussi_epoch = None;
        self.own = None;
        self.subscription.close();
        Ok(())
    }
}

pub mod packet;
