//! Registration service state for the lifetime of one protected flow.
//! The worker grants the first tick separately, before CP confirmation.
use crate::{Binding, BindingEvent, Direction, Error, Subscription, Transport};
use a22x_ims_core::{registration_aor, sole_registration_aor};

/// A handler fault consumes this packet. Only an answered, authoritative
/// notification can produce a removal. The boolean denotes an exact AOR match.
#[derive(Debug, Eq, PartialEq)]
pub enum Handled {
    Unrelated,
    Failed(Error),
    Accepted {
        changed: Option<Direction>,
        loss: Option<(BindingEvent, bool)>,
    },
}

impl Handled {
    pub fn consumed(&self) -> bool {
        !matches!(self, Self::Unrelated)
    }
}

/// A timer fault drops the subscription while its callback still belongs to
/// the flow. Closing the flow detaches both, without another transmission.
pub struct RegistrationEvents {
    owner: Binding,
    sub: Option<Subscription>,
    handler: bool,
    matches: bool,
    retired: bool,
}

impl RegistrationEvents {
    pub fn new(owner: Binding) -> Self {
        Self {
            owner,
            sub: None,
            handler: false,
            matches: false,
            retired: false,
        }
    }

    /// Stage the initial REGISTER result. No candidate may replace the old
    /// callback until both the default identity and the contact are valid.
    /// The caller performs the first tick immediately on its Subscribe action.
    pub fn install(
        &mut self,
        response: &str,
        contact: &str,
        desired: Option<u32>,
    ) -> Result<bool, Error> {
        if self.retired || (self.handler && self.sub.is_none()) {
            return Err(Error::WrongState);
        }
        let Some(aor) = registration_aor(response) else {
            return Ok(false);
        };
        let candidate = Subscription::new(self.owner, aor, contact, desired)?;
        self.sub = Some(candidate);
        self.handler = true;
        self.refresh(response);
        Ok(true)
    }

    /// A REGISTER refresh can change which identity has removal authority.
    /// It does not create another dialog or restart a stopped timer.
    pub fn refresh(&mut self, response: &str) {
        self.matches = sole_registration_aor(response)
            .zip(self.sub.as_ref())
            .is_some_and(|(own, sub)| sub.matches_aor(own));
    }

    pub fn handler_installed(&self) -> bool {
        self.handler
    }

    pub fn direction(&self) -> Option<Direction> {
        self.sub.as_ref().map(Subscription::direction)
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.sub
            .as_ref()
            .filter(|_| !self.retired)
            .and_then(Subscription::deadline_ns)
    }

    pub fn tick(&mut self, now_ns: u64, io: &mut impl Transport) -> Result<bool, Error> {
        let Some(sub) = &mut self.sub else {
            return Ok(false);
        };
        // A stale caller cannot invalidate the owner's current subscription.
        sub.check(self.owner, now_ns, io)?;
        if self.retired {
            return Ok(false);
        }
        if let Err(error) = sub.tick_checked(now_ns, io) {
            self.sub = None;
            self.matches = false;
            return Err(error);
        }
        Ok(true)
    }

    pub fn handle(
        &mut self,
        now_ns: u64,
        packet: &str,
        io: &mut impl Transport,
    ) -> Result<Handled, Error> {
        let Some(sub) = &mut self.sub else {
            return Ok(Handled::Unrelated);
        };
        sub.check(self.owner, now_ns, io)?;
        let previous = sub.direction();
        match sub.handle_checked(now_ns, packet, io) {
            Ok(false) => return Ok(Handled::Unrelated),
            Err(error) => {
                if matches!(
                    error,
                    Error::Timeout | Error::Stale | Error::Aborted | Error::Rejected
                ) {
                    // Unknown and refused writes are terminal for this flow.
                    self.sub = None;
                    self.matches = false;
                }
                return Ok(Handled::Failed(error));
            }
            Ok(true) => {}
        }
        let changed = (sub.direction() != previous).then(|| sub.direction());
        let loss = sub
            .take_loss_event()
            .filter(|_| !self.retired)
            .map(|event| (event, self.matches));
        if loss.is_some() && self.matches {
            self.retire();
        }
        Ok(Handled::Accepted { changed, loss })
    }

    /// While withdrawing, keep answering final NOTIFYs and their duplicates.
    pub fn retire(&mut self) {
        self.retired = true;
    }

    /// The registration owner has finished withdrawal and will close its flow.
    /// This differs from a standalone Subscription::close with Expires: 0.
    pub fn close(&mut self) {
        self.retire();
        self.sub = None;
        self.handler = false;
        self.matches = false;
    }
}
