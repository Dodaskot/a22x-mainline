use super::*;

/// A confirmed withdrawal immediately removes the public profile. Retain
/// only the resource IDs until the matching worker Close is consumed.
pub(super) struct Withdrawn {
    pub epoch: u64,
    paths: Vec<u64>,
}

impl Registration {
    pub(super) fn withdraw_paths(&mut self) -> Result<Withdrawn, Error> {
        let active = self.active.take().ok_or(Error::Stale)?;
        let mut paths: Vec<_> = active.retired.into_iter().map(|(id, _)| id).collect();
        paths.push(active.snapshot.path().id);
        // A challenged withdrawal replaces the old path before closing the
        // new one. An unchallenged withdrawal owns just the current path.
        if let Some(endpoint) = self.exchange.take().and_then(|x| x.endpoint) {
            paths.push(endpoint.path);
        }
        Ok(Withdrawn {
            epoch: active.snapshot.epoch(),
            paths,
        })
    }

    /// Final resource close after stop_refresh and subscription teardown.
    /// No resource is a no-op. A failing external close is never retried.
    pub fn close_ims(
        &mut self,
        owner: Binding,
        epoch: u64,
        mut close: impl FnMut(Binding, u64) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.check(owner, self.now)?;
        if self.exchange.is_some() || self.completion.is_some() {
            return Err(Error::InProgress);
        }
        let paths = if let Some(w) = &self.withdrawn {
            if w.epoch != epoch {
                return Err(Error::Stale);
            }
            self.withdrawn.take().ok_or(Error::Stale)?.paths
        } else if let Some(active) = &self.active {
            if active.snapshot.epoch() != epoch {
                return Err(Error::Stale);
            }
            if !active.retired.is_empty() {
                return Err(Error::InProgress);
            }
            let path = active.snapshot.path().id;
            self.close(owner, epoch)?;
            vec![path]
        } else {
            return Ok(());
        };
        for path in paths {
            if let Err(error) = close(owner, path) {
                self.interrupt(owner)?;
                return Err(error);
            }
        }
        Ok(())
    }
}
