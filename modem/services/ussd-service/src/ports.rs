use crate::{
    ims, n084, Action, Binding, Cleanup, Clock, Error, Event, Intent, Outcome, Result, State,
    Uncertain, Update, UssiCommand, WAIT_NS,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Cs { cut: Option<u32> },
    Ussi { epoch: u64 },
}

/// The MM operation number, the journalled IO tag, and the private IMS
/// pipe number are independent. None of these identifies a subscriber.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Attempt {
    pub owner: Binding,
    pub serial: u64,
    pub route: Route,
    pub io_serial: Option<u64>,
    pub pipe_serial: Option<u64>,
}

impl Attempt {
    pub fn identity(self) -> Uncertain {
        Uncertain {
            owner: self.owner,
            serial: self.serial,
        }
    }
    pub(crate) fn matches(self, owner: Binding, serial: u64) -> bool {
        self.owner == owner && self.serial == serial
    }
}

/// Bind an intent to its prepared operation and dialogue without storing
/// a copy of the user's dial string or response.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActionKey {
    Cs(u8),
    Start(u64, u64, u64),
    Reply(u64, u64, u64),
    Cancel(u64, u64),
    Noop,
}

impl ActionKey {
    pub fn of(action: &Action<'_>) -> Self {
        match action {
            Action::Cs(frame) => Self::Cs(frame[0]),
            Action::Ussi(UssiCommand::Start {
                cookie,
                token,
                deadline_ms,
                ..
            }) => Self::Start(*cookie, *token, *deadline_ms),
            Action::Ussi(UssiCommand::Reply {
                cookie,
                token,
                deadline_ms,
                ..
            }) => Self::Reply(*cookie, *token, *deadline_ms),
            Action::Ussi(UssiCommand::Cancel { cookie, token }) => Self::Cancel(*cookie, *token),
            Action::Noop => Self::Noop,
        }
    }

    pub fn dialog(self) -> Option<(u64, u64)> {
        match self {
            Self::Start(cookie, token, _)
            | Self::Reply(cookie, token, _)
            | Self::Cancel(cookie, token) => Some((cookie, token)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Pending {
    pub key: ActionKey,
    pub attempt: Attempt,
    pub issued: bool,
    pub cancel: bool,
    pub deadline_ns: u64,
}

/// Created by the MM owner only after durable reservation and a fresh
/// binding check. route contains the rechecked SEC head or IMS epoch.
pub struct Permit {
    pub owner: Binding,
    pub serial: u64,
    pub io_serial: u64,
    pub route: Route,
}

/// MM supplies these ports over its existing writer and existing IMS runtime.
/// Returning Err must mean that no write was entered. An uncertain transfer
/// is always a positive return carrying Delivery::Unknown.
pub trait Ports {
    fn n084(
        &mut self,
        attempt: Attempt,
        now: Clock,
        deadline_ns: u64,
        command: n084::Command<'_>,
    ) -> Result<n084::Delivery>;
    fn ims(
        &mut self,
        attempt: Attempt,
        now: Clock,
        deadline_ns: u64,
        command: ims::Command<'_>,
    ) -> Result<ims::Receipt>;
}

/// Written n084 frames still require the tagged MM transport receipt.
/// A direct writer can pass the tag immediately with Outcome::Confirmed.
/// An IMS pipe receipt never completes a Start or Reply by itself.
#[must_use]
pub enum Submission {
    Pending(Attempt),
    Resolved {
        attempt: Attempt,
        update: Update,
        fault: Option<Error>,
    },
}

/// Automatic cleanup has no second caller invocation. The original owner
/// and operation remain visible even when the pipe rejects the cleanup.
#[must_use]
pub struct CleanupReceipt {
    pub attempt: Attempt,
    pub outcome: Outcome,
    pub fault: Option<Error>,
}

fn pipe_result(
    pipe_floor: &mut u64,
    a: &mut Attempt,
    receipt: Result<ims::Receipt>,
) -> (Outcome, Option<Error>) {
    match receipt {
        Err(err) => (Outcome::Rejected, Some(err)),
        Ok(r)
            if r.key.binding == a.owner
                && r.serial == a.io_serial
                && r.key.serial > *pipe_floor =>
        {
            *pipe_floor = r.key.serial;
            a.pipe_serial = Some(r.key.serial);
            match r.delivery {
                ims::Delivery::Written => (Outcome::Confirmed, None),
                ims::Delivery::Unknown => (Outcome::Unknown, None),
            }
        }
        Ok(_) => (Outcome::Unknown, Some(Error::Protocol)),
    }
}

impl State {
    fn permit(&self, a: Attempt, permit: &Permit) -> Result<()> {
        self.require(permit.owner)?;
        if !a.matches(permit.owner, permit.serial)
            || a.route != permit.route
            || permit.io_serial <= self.next_io_floor
        {
            return Err(Error::Stale);
        }
        if let Route::Ussi { epoch } = a.route {
            if Some(epoch) != self.epoch {
                return Err(Error::Stale);
            }
        }
        if self.fence.is_some() {
            return Err(Error::InProgress);
        }
        Ok(())
    }

    /// Reject a prepared action before entering either transport. For
    /// instance, the MM journal may have rejected a reservation.
    pub fn reject_at(&mut self, owner: Binding, serial: u64, now: Clock) -> Result<Update> {
        if self.pending.is_some_and(|p| p.issued) {
            return Err(Error::InProgress);
        }
        self.observe_at(
            owner,
            now,
            Event::Dispatch {
                serial,
                outcome: Outcome::Rejected,
            },
        )
    }

    /// Consume an intent once. An authorization failure with the right
    /// original intent is returned as a typed pre-write rejection. The MM
    /// owner settles only its own journal marker after applying the update.
    pub fn submit_at(
        &mut self,
        intent: Intent<'_>,
        permit: Permit,
        now: Clock,
        ports: &mut impl Ports,
    ) -> Result<Submission> {
        let p = self
            .pending
            .filter(|p| p.attempt.matches(intent.owner, intent.serial))
            .ok_or(Error::Stale)?;
        if p.issued {
            return Err(Error::InProgress);
        }
        self.sample(now)?;
        let mut a = p.attempt;
        let compatible = p.key == ActionKey::of(&intent.action);
        let check = if !compatible || p.deadline_ns != intent.deadline_ns {
            Err(Error::Protocol)
        } else {
            self.permit(a, &permit)
                .and_then(|_| self.check_dispatch(a.owner, a.serial, now.boot_ns))
        };
        if let Err(fault) = check {
            let update = self.reject_at(a.owner, a.serial, now)?;
            return Ok(Submission::Resolved {
                attempt: a,
                update,
                fault: Some(fault),
            });
        }
        a.io_serial = Some(permit.io_serial);
        self.next_io_floor = permit.io_serial;
        let (outcome, fault) = match intent.action {
            Action::Cs(frame) => {
                match ports.n084(a, now, p.deadline_ns, n084::Command::Ussd(&frame)) {
                    Ok(n084::Delivery::Written) => {
                        self.pending.as_mut().expect("checked submission").attempt = a;
                        return Ok(Submission::Pending(a));
                    }
                    Ok(n084::Delivery::Unknown) => (Outcome::Unknown, None),
                    Err(err) => (Outcome::Rejected, Some(err)),
                }
            }
            Action::Ussi(value) => {
                let receipt = ports.ims(a, now, p.deadline_ns, ims::Command::Ussi(value));
                pipe_result(&mut self.pipe_floor, &mut a, receipt)
            }
            Action::Noop => unreachable!(),
        };
        self.pending.as_mut().expect("checked submission").attempt = a;
        let update = self.apply(
            a.owner,
            now,
            Event::Dispatch {
                serial: a.serial,
                outcome,
            },
        )?;
        Ok(Submission::Resolved {
            attempt: a,
            update,
            fault,
        })
    }

    /// Only the exact pending attempt can consume the asynchronous receipt.
    pub fn receipt_at(
        &mut self,
        owner: Binding,
        io_serial: u64,
        now: Clock,
        outcome: Outcome,
    ) -> Result<Update> {
        let p = self
            .pending
            .filter(|p| {
                p.issued
                    && p.attempt.owner == owner
                    && p.attempt.io_serial == Some(io_serial)
                    && matches!(p.attempt.route, Route::Cs { .. })
            })
            .ok_or(Error::Stale)?;
        self.apply(
            owner,
            now,
            Event::Dispatch {
                serial: p.attempt.serial,
                outcome,
            },
        )
    }

    pub fn cleanup_due(&self) -> Option<Attempt> {
        self.cleanup
    }

    /// A timeout or invalid IMS response may call for exactly one terminal
    /// cancellation. A fresh IO serial is required even for the same MM
    /// request. Revocation or proven pre-write rejection consumes the action.
    pub fn cleanup_at(
        &mut self,
        cleanup: Cleanup,
        permit: Permit,
        now: Clock,
        ports: &mut impl Ports,
    ) -> Result<CleanupReceipt> {
        let mut a = self
            .cleanup
            .filter(|a| a.matches(cleanup.owner, cleanup.serial))
            .ok_or(Error::Stale)?;
        self.sample(now)?;
        self.cleanup = None;
        let dialog = self.dialog.take();
        a.io_serial = None;
        a.pipe_serial = None;
        let deadline = now.boot_ns.checked_add(WAIT_NS).ok_or(Error::Protocol)?;
        if !matches!(cleanup.command, UssiCommand::Cancel {cookie,token} if Some((cookie,token))==dialog)
        {
            return Err(Error::Protocol);
        }
        self.permit(a, &permit)?;
        a.io_serial = Some(permit.io_serial);
        self.next_io_floor = permit.io_serial;
        let receipt = ports.ims(a, now, deadline, ims::Command::Ussi(cleanup.command));
        let (outcome, fault) = pipe_result(&mut self.pipe_floor, &mut a, receipt);
        if outcome == Outcome::Unknown {
            self.fence = Some(a);
        }
        Ok(CleanupReceipt {
            attempt: a,
            outcome,
            fault,
        })
    }

    /// Proven withdrawal before automatic cleanup, including failed
    /// reservation. Neither this call nor a later tick emits a replacement.
    pub fn discard_cleanup(&mut self, owner: Binding, serial: u64) -> Result<()> {
        if !self.cleanup.is_some_and(|a| a.matches(owner, serial)) {
            return Err(Error::Stale);
        }
        self.cleanup = None;
        self.dialog = None;
        Ok(())
    }
}
