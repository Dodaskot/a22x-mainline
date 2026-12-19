//! Public progress of a positive refresh, driven by one synchronous reader.
//! Only opaque path IDs and public comparison projections enter the loop.
use crate::{matches_response, Error, Kind, Registration, Step};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RenewalFailure {
    Status(u16),
    Timeout,
    Owner,
    Delivery,
    Invalid(Error),
}
impl From<Error> for RenewalFailure {
    fn from(value: Error) -> Self {
        Self::Invalid(value)
    }
}

/// The owner retains all external material. Neither this type nor its
/// comparison text represents a sendable request.
pub struct Offer<'a> {
    pub path: u64,
    pub projection: &'a str,
}

pub trait RenewalPort<'a> {
    fn adopt(&mut self, path: u64);
    fn bindings(&mut self, local: usize, other: usize);
    fn now_ns(&self) -> u64;
    fn submit(&mut self, path: u64, projection: &str) -> Result<(), RenewalFailure>;
    fn begin_handoff(&mut self, response: &str) -> Result<(), RenewalFailure>;
    fn poll_handoff(&mut self) -> Result<Option<Offer<'a>>, RenewalFailure>;
    fn selected(&mut self, path: u64, projection: &str);
    fn accept(&mut self, path: u64, response: &str) -> Result<(), RenewalFailure>;
    fn retire(&mut self, old: u64, until_ns: u64);
}

pub struct Renewal<'a, B> {
    core: Registration<B>,
    owner: B,
    serial: u64,
    old: u64,
    old_until_ns: u64,
    active: Offer<'a>,
    handoff: bool,
    attempts: u8,
    result: Option<Result<String, RenewalFailure>>,
}

impl<'a, B: Copy + Eq> Renewal<'a, B> {
    pub fn start(
        owner: B,
        serial: u64,
        old: Offer<'a>,
        old_until_ns: u64,
        port: &mut impl RenewalPort<'a>,
    ) -> Result<Self, RenewalFailure> {
        let mut core = Registration::new(owner);
        let step = core.begin(
            owner,
            serial,
            port.now_ns(),
            Kind::Refresh,
            old.path,
            old.projection,
        )?;
        let mut this = Self {
            core,
            owner,
            serial,
            old: old.path,
            old_until_ns,
            active: old,
            handoff: false,
            attempts: 0,
            result: None,
        };
        this.transmit(step, port)?;
        Ok(this)
    }

    fn transmit(
        &mut self,
        step: Step,
        port: &mut impl RenewalPort<'a>,
    ) -> Result<(), RenewalFailure> {
        let Step::Send { path, attempt } = step else {
            return Err(Error::InvalidContext.into());
        };
        port.submit(path, self.active.projection)?;
        self.core.sent_at(self.owner, self.serial, port.now_ns())?;
        self.attempts = attempt;
        Ok(())
    }

    pub fn result(&self) -> Option<Result<&str, RenewalFailure>> {
        self.result.as_ref().map(|r| r.as_deref().map_err(|e| *e))
    }

    pub fn attempts(&self) -> u8 {
        self.attempts
    }

    pub fn path(&self) -> u64 {
        self.active.path
    }

    pub fn wait_ns(&self, now_ns: u64) -> u64 {
        if self.result.is_some() {
            0
        } else if self.handoff {
            50_000_000
        } else {
            self.core
                .deadline_ns()
                .unwrap_or(now_ns)
                .saturating_sub(now_ns)
        }
    }

    /// Step once. A failed submission or external result becomes terminal,
    /// even if more ticks arrive before the owner collects the result.
    pub fn tick(&mut self, owner: B, port: &mut impl RenewalPort<'a>) -> Result<(), Error> {
        if self.owner != owner {
            return Err(Error::Stale);
        }
        if self.result.is_none() {
            if let Err(failure) = self.progress(port) {
                self.result = Some(Err(failure));
            }
        }
        Ok(())
    }

    fn progress(&mut self, port: &mut impl RenewalPort<'a>) -> Result<(), RenewalFailure> {
        let step = if self.handoff {
            let Some(next) = port.poll_handoff()? else {
                return Ok(());
            };
            let step = self.core.protected(
                self.owner,
                self.serial,
                port.now_ns(),
                next.path,
                next.projection,
            )?;
            self.handoff = false;
            self.attempts = 0;
            self.active = next;
            port.selected(self.active.path, self.active.projection);
            step
        } else {
            self.core.tick(self.owner, self.serial, port.now_ns())?
        };
        match step {
            Step::Send { .. } => self.transmit(step, port),
            Step::Timeout => Err(RenewalFailure::Timeout),
            Step::Waiting => Ok(()),
            _ => Err(Error::InvalidContext.into()),
        }
    }

    /// Only a match against this leg is consumed. The shared reader handles
    /// unrelated tentative traffic and obsolete REGISTERs independently.
    pub fn consume(
        &mut self,
        owner: B,
        path: u64,
        response: &str,
        port: &mut impl RenewalPort<'a>,
    ) -> Result<bool, Error> {
        if self.owner != owner {
            return Err(Error::Stale);
        }
        if self.result.is_some() || !matches_response(self.active.projection, response) {
            return Ok(false);
        }
        let observed = self.core.observe_with(
            owner,
            self.serial,
            port.now_ns(),
            path,
            response,
            |local, other| port.bindings(local, other),
        );
        match observed {
            Ok(Step::Ignored) => {}
            Ok(Step::Challenge) => match port.begin_handoff(response) {
                Ok(()) => self.handoff = true,
                Err(failure) => self.result = Some(Err(failure)),
            },
            Ok(Step::Accepted { path, .. }) => {
                let accepted = if path != self.old {
                    port.accept(path, response).map(|()| {
                        port.adopt(path);
                        port.retire(self.old, self.old_until_ns);
                    })
                } else {
                    Ok(())
                };
                self.result = Some(accepted.map(|()| response.to_owned()));
            }
            Ok(Step::Rejected(code)) => self.result = Some(Err(RenewalFailure::Status(code))),
            Err(error) => self.result = Some(Err(error.into())),
            _ => return Err(Error::InvalidContext),
        }
        Ok(true)
    }
}
