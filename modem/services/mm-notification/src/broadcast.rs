//! No second CB reader, journal, process manager or sender.
use crate::{Backend, Binding, Completion, Controller, Error, Key, Result, Update, Watcher};

impl Controller {
    /// SIM1 only. The MM owner verifies the physical run and card counter.
    /// SMS and MMS take their generation from the committed backend objects.
    pub fn bind(
        &mut self,
        backend: &Backend,
        owner: Binding,
        run_ns: u64,
        card_event: u64,
        now_ns: u64,
    ) -> Result<()> {
        if !self.current(backend, owner) {
            return Err(Error::Stale);
        }
        self.clock(now_ns)?;
        self.cb
            .as_mut()
            .ok_or(Error::Unsupported)?
            .bind(owner, run_ns, card_event, now_ns)?;
        self.primary = Some(owner);
        Ok(())
    }

    pub(super) fn discard_cb(&mut self) {
        self.permits.clear();
        // The watcher holds durable one-shot reservations. Let its own
        // authorization deadline settle withheld keys without issuing them.
        self.discarding = self.busy();
    }

    /// The caller still drives the normal source cadence while desktop
    /// delivery is disabled. Observe and reserve without exposing any key.
    pub fn step(
        &mut self,
        backend: &Backend,
        owner: Binding,
        now_ns: u64,
        sec: Option<&[u8]>,
    ) -> Result<Update> {
        if self.primary != Some(owner) {
            return Err(Error::Stale);
        }
        if !self.current(backend, owner) {
            self.interrupt(owner)?;
            return Err(Error::Stale);
        }
        let mut completed = if self.discarding && self.desktop {
            self.poll(now_ns)?
        } else {
            self.clock(now_ns)?;
            Vec::new()
        };
        let watcher = self.cb.as_mut().ok_or(Error::Unsupported)?;
        if self.desktop && self.discarding && watcher.deadline_ns().is_some_and(|d| d > now_ns) {
            // Let old withheld approvals expire before accepting fresh rows.
            return Ok(Update {
                owner,
                completed,
                ready: Vec::new(),
                read_fault: false,
                missing: 0,
            });
        }
        let mut result = watcher.step(owner, now_ns, sec)?;
        completed.append(&mut result.completed);
        result.completed = completed;
        self.retire_cb(&result.completed);
        if !self.desktop || self.discarding {
            result.ready.clear();
            self.discard_cb();
        } else {
            self.permits.extend(result.ready.iter().copied());
        }
        Ok(result)
    }

    /// Recheck run, READY, card event and authority for this exact owner in
    /// verify. On a lost physical witness the owner also calls interrupt.
    pub fn apply(
        &mut self,
        backend: &Backend,
        key: Key,
        now_ns: u64,
        verify: impl FnOnce(Binding) -> bool,
    ) -> Result<Option<Completion>> {
        if self.permits.front() != Some(&key) {
            return Err(Error::Stale);
        }
        self.permits.pop_front();
        if self.primary != Some(key.owner) || !self.current(backend, key.owner) {
            if self.primary == Some(key.owner) {
                self.interrupt(key.owner)?;
            }
            return Err(Error::Stale);
        }
        if let Err(e) = self.clock(now_ns) {
            self.discard_cb();
            return Err(e);
        }
        if !self.desktop || !verify(key.owner) {
            self.discard_cb();
            return Err(Error::Rejected);
        }
        self.cb
            .as_mut()
            .ok_or(Error::Unsupported)?
            .apply(key, now_ns)
    }

    pub fn poll(&mut self, now_ns: u64) -> Result<Vec<Completion>> {
        self.clock(now_ns)?;
        let Some(watcher) = &mut self.cb else {
            return Ok(Vec::new());
        };
        let completed = watcher.poll(now_ns)?;
        self.retire_cb(&completed);
        Ok(completed)
    }

    fn retire_cb(&mut self, completed: &[Completion]) {
        self.permits
            .retain(|key| !completed.iter().any(|c| c.key == *key));
        if !self.busy() {
            self.discarding = false;
        }
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.cb.as_ref().and_then(Watcher::deadline_ns)
    }

    pub fn busy(&self) -> bool {
        self.cb.as_ref().is_some_and(Watcher::busy)
    }
}
