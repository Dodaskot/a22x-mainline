//! Public status FIFO at shutdown. Only objects already present before the
//! drain can end. A new Incoming, Waiting, Ready or fallback cannot grant
//! ownership to a later line in a batch that was revoked by EOF.
use super::*;

#[derive(Clone, Copy, Default)]
pub(crate) struct Finals {
    single: Option<Call>,
    group: bool,
    legs: [Option<LegKey>; 2],
    multi: Option<(u64, Option<LegKey>)>,
    ussi: Option<(u64, u64)>,
}

impl State {
    pub(crate) fn finals(&self) -> Finals {
        if self.broken {
            return Finals::default();
        }
        if self.stopped {
            return self.retiring;
        }
        Finals {
            single: self.call.filter(|_| !self.group),
            group: self.group,
            legs: self.legs,
            multi: self
                .multi_request
                .map(|(serial, target)| (serial, target.map(|p| p.0))),
            ussi: self
                .ussi
                .filter(|d| d.state != DialogState::Invalid)
                .map(|d| (d.token, d.serial)),
        }
    }
}

impl Finals {
    pub(crate) fn pending(self) -> bool {
        self.single.is_some() || self.group || self.ussi.is_some()
    }

    pub(crate) fn unregister(&mut self) {
        self.ussi = None;
    }

    /// Outer None is an unrelated status. Inner None is an unsolicited
    /// terminal status without a pipe write, e.g. a remote incoming release.
    pub(crate) fn take(&mut self, kind: &EventKind) -> Option<Option<u64>> {
        match kind {
            EventKind::Ended(_)
            | EventKind::Outgoing {
                event: CallEvent::Ended(_),
                ..
            } => {
                let call = self.single?;
                let dial = match kind {
                    EventKind::Outgoing { dial, .. } => Some(*dial),
                    _ => None,
                };
                if call.dial != dial {
                    return None;
                }
                self.single = None;
                Some(call.control.map(|c| c.0).or(dial))
            }
            EventKind::Leg {
                key,
                state: LegState::Ended,
                ..
            } if self.group => {
                let leg = self.legs.iter_mut().find(|k| **k == Some(*key))?;
                *leg = None;
                let serial = if self.multi.is_some_and(|(_, k)| k == Some(*key)) {
                    self.multi.take().map(|(serial, _)| serial)
                } else {
                    None
                };
                Some(serial)
            }
            EventKind::MultiDone if self.group => {
                self.group = false;
                Some(self.multi.take().map(|(serial, _)| serial))
            }
            EventKind::Ussi(UssiEvent::Result { token, .. } | UssiEvent::Error { token, .. }) => {
                let (_, serial) = self.ussi.filter(|(t, _)| t == token)?;
                self.ussi = None;
                Some(Some(serial))
            }
            _ => None,
        }
    }
}
