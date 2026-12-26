//! A single directed probe at startup or a new acquisition. A newer
//! notification, owner loss or either card changing revokes deferred work.
use super::*;

/// One local marker decision, never an NM write or a permission grant.
/// The MM owner consumes this before attempting any external action.
pub struct WwanChange {
    event: nm::WwanEvent,
    cards: [Option<Binding>; 2],
    until: u64,
}

impl WwanChange {
    pub fn event(&self) -> &nm::WwanEvent {
        &self.event
    }
}

#[derive(Default)]
pub(super) struct Monitor {
    pub(super) active: bool,
    query: bool,
    pending: Option<WwanChange>,
}

impl Monitor {
    pub(super) fn requested(&self) -> bool {
        self.query
    }

    pub(super) fn started(&mut self) {
        self.query = false;
    }

    pub(super) fn rebind(&mut self) {
        self.pending = None;
        self.query = self.active;
    }

    pub(super) fn lost(&mut self) {
        self.pending = None;
        self.query = false;
    }

    pub(super) fn deadline(&self) -> Option<u64> {
        self.pending.as_ref().map(|p| p.until)
    }

    pub(super) fn expire(&mut self, now: u64) {
        if self.deadline().is_some_and(|deadline| now >= deadline) {
            // The owner was busy for the whole time. The two switches still
            // differ and no further signal will come: ask once more, or the
            // end of the flight mode is lost and data stays off for good.
            self.pending = None;
            self.query = self.active;
        }
    }
}

impl Service {
    /// Inspect a dequeued signal without consuming it. Dispatch it once on
    /// the registered connection before a timer-driven data/radio turn.
    pub fn before_poll(&self, conn: &Connection, message: &Message) -> bool {
        self.monitor.active && self.nm.before_poll(conn, message)
    }

    /// Use only with Watch installed on this MM connection. Passive
    /// consumers keep Service::default() and do not initiate an extra read.
    pub fn monitored() -> Self {
        Self {
            monitor: Monitor {
                active: true,
                query: true,
                pending: None,
            },
            ..Self::default()
        }
    }

    pub(super) fn checking_wwan(&self) -> bool {
        self.monitor.requested()
            || self.wwan_pending()
            || self.flight.is_some_and(|flight| {
                matches!(flight.stage, Stage::Read(t) | Stage::Queue(t) if t.work == Work::Wwan)
            })
    }

    pub(super) fn record_wwan(&mut self, enabled: bool, out: &mut Update) {
        self.wwan = Some(enabled);
        out.wwan_enabled = Some(enabled);
        self.monitor.lost();
        if !self.monitor.active {
            return;
        }
        let Some(snapshot) = self.current.as_ref() else {
            // A signal before the first sample cannot be applied to a
            // future card. Require a new read once sampling is possible.
            self.monitor.rebind();
            return;
        };
        if self.cards[0].is_none() || snapshot.files.mobile_enabled == enabled {
            return;
        }
        if let Some(event) = self.wwan_event().filter(|e| e.enabled() == enabled) {
            self.monitor.pending = Some(WwanChange {
                event,
                cards: self.cards,
                until: self.now.saturating_add(3 * SEC),
            });
        }
    }

    pub fn wwan_pending(&self) -> bool {
        self.monitor.pending.is_some()
    }

    pub fn take_wwan(&mut self, now_ns: u64) -> Result<Option<WwanChange>, Error> {
        self.clock(now_ns)?;
        let change = self.monitor.pending.take();
        Ok(change.filter(|p| {
            self.current
                .as_ref()
                .is_some_and(|s| s.files.mobile_enabled != p.event.enabled())
                && self.matches_wwan(p, now_ns)
        }))
    }

    fn matches_wwan(&self, change: &WwanChange, now_ns: u64) -> bool {
        now_ns >= self.now
            && now_ns < change.until
            && self.cards == change.cards
            && self.wwan == Some(change.event.enabled())
            && self.wwan_event().as_ref() == Some(&change.event)
            && self.uncertain().is_none()
            && self.pending().is_none()
    }

    /// Last check by the single MM writer, including a bounded directed
    /// GetNameOwner. A retained bool alone must never authorize the marker.
    pub fn confirms_wwan(&self, conn: &Connection, change: &WwanChange, now_ns: u64) -> bool {
        self.matches_wwan(change, now_ns) && self.nm.confirms_wwan(conn, &change.event)
    }
}
