//! The modem may publish the first data interface well after SIM and voice.
//! A missing interface is an observation, never a request to create a PDN.
use super::{bearer, links, Error, Operation, Result};
#[cfg(all(feature = "service", not(feature = "guest")))]
use super::{stale, Admission, Binding, Connection, Controller, Work};

pub(super) struct LinkSlot<T>(pub(super) Result<Option<T>>);

impl<T> LinkSlot<T> {
    pub(super) fn ready(&self) -> bool {
        matches!(self.0, Ok(Some(_)))
    }

    pub(super) fn admit(&self, req: bearer::Request) -> Result<()> {
        if self.0.is_err() {
            return Err(Error::Aborted);
        }
        if !self.ready()
            && matches!(
                req,
                bearer::Request::SimpleConnect(_) | bearer::Request::BearerConnect
            )
        {
            return Err(Error::WrongState);
        }
        Ok(())
    }

    pub(super) fn current(&mut self) -> Result<Option<&mut T>> {
        self.0
            .as_mut()
            .map(Option::as_mut)
            .map_err(|_| Error::Aborted)
    }

    pub(super) fn active(&mut self) -> Result<&mut T> {
        self.current()?.ok_or(Error::Stale)
    }

    // Missing nodes may defer admission. Once descriptor transfer starts,
    // an error is terminal, even when the last step fails.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn attach<F>(
        &mut self,
        owners: [Option<Binding>; 2],
        probe: impl FnOnce() -> Result<Option<(F, T)>>,
        mut bind: impl FnMut(&mut T, Binding) -> Result<()>,
        commit: impl FnOnce(F) -> Result<()>,
    ) -> Result<bool> {
        if self.current()?.is_some() {
            return Ok(false);
        }
        self.0 = Err(Error::Aborted);
        let Some((fd, mut link)) = probe()? else {
            self.0 = Ok(None);
            return Ok(false);
        };
        for (i, owner) in owners.into_iter().enumerate() {
            if let Some(owner) = owner {
                if owner.slot as usize != i || owner.generation == 0 {
                    return Err(Error::Stale);
                }
                bind(&mut link, owner)?;
            }
        }
        commit(fd)?;
        self.0 = Ok(Some(link));
        Ok(true)
    }
}

impl LinkSlot<links::Link> {
    pub(super) fn uncertain(&self) -> Option<Operation> {
        self.0.as_ref().ok()?.as_ref()?.uncertain()
    }

    pub(super) fn deadline_ns(&self) -> Option<u64> {
        self.0.as_ref().ok()?.as_ref()?.deadline_ns()
    }

    #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
    pub(super) fn running(&self) -> Option<&'static [&'static str]> {
        self.0.as_ref().ok()?.as_ref()?.running()
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
impl Controller {
    pub(super) fn attach_first_link(
        &mut self,
        work: &mut Work,
        policy: &Admission,
        bus: &Connection,
    ) -> Result<()> {
        if self.link.ready()
            || !self.idle_except(None)
            || self.files.uncertain().is_some()
            || self.service.wwan_pending()
            || self.service.reply_serial().is_some()
        {
            return Ok(());
        }
        let owners = self.bindings;
        let attached = self.link.attach(
            owners,
            || policy.profile.data_link().map_err(stale),
            links::Link::bind,
            |fd| {
                policy.current(bus).map_err(stale)?;
                // This mirrors initial binding, with no radio handoff. A
                // card change can still invalidate the next observation.
                // Controller::verify checks each card before any effect.
                work.io()?.ready()?;
                self.files.replace_interface(Some(fd)).map_err(stale)
            },
        )?;
        if attached {
            self.sample = None;
            self.request_confirm = None;
            self.resample = true;
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "service", not(feature = "guest")))]
#[path = "data_link_tests.rs"]
mod tests;
