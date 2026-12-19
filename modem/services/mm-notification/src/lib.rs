//! Single MM owner for notification admission. CB uses the existing watcher.
//! SMS/MMS expose metadata for the existing Messaging.Added/Deleted sender.
//! No second helper, signal sender, message history or transport lives here.
#![forbid(unsafe_code)]
mod broadcast;

pub use a22x_cb_watcher::{Completion, Config, Key, Outcome, Update, Watcher};
pub use a22x_inbox_service::{Backend, Binding, Error, Id, Inbox, Slot, Update as InboxUpdate};
pub use a22x_mms_service::{Action, Service as MmsService};
pub use a22x_telephony::backend::Change;
use a22x_telephony::backend::{Direction, SmsState, State, MAX_OBJECTS};
use std::collections::{BTreeMap, VecDeque};

type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Sms,
    Mms,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// Messaging.Added on this object's original modem, received=true.
    Added,
    /// Messaging.Deleted on the same modem.
    Deleted,
}

/// Consume immediately at MM's existing signal site. Holds no content,
/// number, timestamp, network identifier or file name.
#[must_use]
pub struct Message {
    pub owner: Binding,
    pub id: Id,
    pub kind: Kind,
    pub event: Event,
}

#[derive(PartialEq, Eq)]
enum Phase {
    Fresh,
    Announced,
    Withdrawn,
    Suppressed,
}

struct Entry {
    owner: Binding,
    mms: Option<a22x_mms_service::Intent>,
    phase: Phase,
}

#[derive(Default)]
pub struct Controller {
    cb: Option<Watcher>,
    primary: Option<Binding>,
    permits: VecDeque<Key>,
    discarding: bool,
    desktop: bool,
    retired: [u64; 2],
    now: u64,
    messages: BTreeMap<Id, Entry>,
}

pub type Port = Controller;

fn active(service: &MmsService, owner: Binding, now_ns: u64) -> Result<a22x_mms_service::Intent> {
    let context = service.state().context().ok_or(Error::WrongState)?;
    if owner.slot != Slot::One
        || context.request.binding() != owner
        || service.state().intent() != Some(context.request)
        || now_ns >= context.expires_at_ns
    {
        return Err(Error::Stale);
    }
    Ok(context.request)
}

impl Controller {
    /// Start with desktop delivery explicitly disabled. No CB source or
    /// program is opened implicitly when a watcher is absent.
    pub fn new(cb: Option<Watcher>) -> Self {
        Self {
            cb,
            ..Self::default()
        }
    }

    pub fn set_desktop(&mut self, available: bool) {
        self.desktop = available;
        if !available {
            self.discard_cb();
            self.messages.retain(|_, entry| {
                if entry.phase == Phase::Withdrawn {
                    return false;
                }
                entry.phase = Phase::Suppressed;
                true
            });
        }
    }

    fn clock(&mut self, now_ns: u64) -> Result<()> {
        if now_ns < self.now {
            return Err(Error::Stale);
        }
        self.now = now_ns;
        Ok(())
    }

    fn current(&self, backend: &Backend, owner: Binding) -> bool {
        let line = backend.line(owner.slot);
        line.owner == owner
            && line.state.unlocked()
            && owner.generation > self.retired[owner.slot as usize]
    }

    fn admitted(&self, backend: &Backend, inbox: &Inbox, id: Id) -> Result<Binding> {
        let object = backend.object(id)?;
        if object.direction != Direction::Incoming
            || object.state != State::Sms(SmsState::Received)
            || !self.current(backend, object.owner)
            || !inbox.owns(id)
            || inbox.pending(id)
        {
            return Err(Error::Stale);
        }
        Ok(object.owner)
    }

    fn remember(&mut self, id: Id, owner: Binding, mms: Option<a22x_mms_service::Intent>) {
        self.messages.entry(id).or_insert(Entry {
            owner,
            mms,
            phase: if self.desktop {
                Phase::Fresh
            } else {
                Phase::Suppressed
            },
        });
    }

    /// Borrow an accepted Inbox::poll[_with] or withdraw_mms update before
    /// the MM owner drains the corresponding backend changes. Never seed this
    /// table by walking the spool or enumerating existing objects.
    pub fn observe(
        &mut self,
        backend: &Backend,
        inbox: &Inbox,
        update: &InboxUpdate,
    ) -> Result<()> {
        if update.added.len() > MAX_OBJECTS || update.removed.len() > MAX_OBJECTS {
            return Err(Error::TooMany);
        }
        // Validate the entire batch before making any new event eligible.
        let mut added = Vec::with_capacity(update.added.len());
        for &id in &update.added {
            if self.messages.contains_key(&id) {
                continue;
            }
            let owner = self.admitted(backend, inbox, id)?;
            if inbox.data(id).is_some() {
                // Binary objects require the collector's exact publication.
                return Err(Error::Protocol);
            }
            added.push((id, owner));
        }
        if update
            .removed
            .iter()
            .any(|&id| inbox.owns(id) || backend.object(id).is_ok())
        {
            return Err(Error::Protocol);
        }
        if self.messages.len() + added.len() > 2 * MAX_OBJECTS {
            return Err(Error::TooMany);
        }
        for &id in &update.removed {
            if let Some(entry) = self.messages.get_mut(&id) {
                if entry.phase == Phase::Announced || entry.phase == Phase::Withdrawn {
                    entry.phase = Phase::Withdrawn;
                } else {
                    self.messages.remove(&id);
                }
            }
        }
        for (id, owner) in added {
            self.remember(id, owner, None);
        }
        Ok(())
    }

    /// Consume the collector's authorized Publish action in place of separate
    /// calls to Inbox::publish_mms and Service::published. On any failure
    /// withdraw the collector and reconcile. Never reissue this action.
    pub fn publish_mms(
        &mut self,
        backend: &mut Backend,
        inbox: &mut Inbox,
        service: &mut MmsService,
        now_ns: u64,
        action: Action,
    ) -> Result<Id> {
        let Action::Publish { owner, files, data } = action else {
            return Err(Error::InvalidArgs);
        };
        self.clock(now_ns)?;
        if !self.current(backend, owner) {
            return Err(Error::Stale);
        }
        if self.messages.len() >= 2 * MAX_OBJECTS {
            return Err(Error::TooMany);
        }
        let intent = active(service, owner, now_ns)?;
        let id = inbox.publish_mms(backend, owner, &files, data)?;
        service.published(owner, &files)?;
        if self.admitted(backend, inbox, id)? != owner || inbox.data(id).is_none() {
            return Err(Error::Protocol);
        }
        self.remember(id, owner, Some(intent));
        Ok(id)
    }

    /// Call once at MM's pre-existing incoming signal site. The owner
    /// rechecks physical card witnesses and publication authority in verify.
    /// No approval can survive a failed send, lost client or verification.
    pub fn change(
        &mut self,
        backend: &Backend,
        inbox: &Inbox,
        mms: Option<&MmsService>,
        change: Change,
        now_ns: u64,
        verify: impl FnOnce(Binding) -> bool,
    ) -> Result<Option<Message>> {
        let (owner, id, event) = match change {
            Change::Added {
                owner,
                id,
                direction: Direction::Incoming,
                state: State::Sms(SmsState::Received),
            } => (owner, id, Event::Added),
            Change::Removed {
                owner,
                id,
                state: State::Sms(SmsState::Received),
            } => (owner, id, Event::Deleted),
            _ => return Ok(None),
        };
        let Some(entry) = self.messages.get(&id).filter(|v| v.owner == owner) else {
            return Ok(None);
        };
        let expected = match event {
            Event::Added => Phase::Fresh,
            Event::Deleted => Phase::Withdrawn,
        };
        if entry.phase != expected {
            return Ok(None);
        }
        let intent = entry.mms;
        // Consume before calling the external verifier or returning a grant.
        if event == Event::Deleted {
            self.messages.remove(&id);
        } else {
            self.messages.get_mut(&id).ok_or(Error::Stale)?.phase = Phase::Suppressed;
        }
        self.clock(now_ns)?;
        if !self.desktop || !self.current(backend, owner) {
            return Ok(None);
        }
        let valid = match event {
            Event::Deleted => !inbox.owns(id) && backend.object(id).is_err(),
            Event::Added => {
                self.admitted(backend, inbox, id) == Ok(owner)
                    && match intent {
                        None => inbox.data(id).is_none(),
                        Some(request) => {
                            inbox.data(id).is_some()
                                && mms.is_some_and(|s| active(s, owner, now_ns) == Ok(request))
                        }
                    }
            }
        };
        if !valid || !verify(owner) {
            return Ok(None);
        }
        if event == Event::Added {
            self.messages.get_mut(&id).ok_or(Error::Stale)?.phase = Phase::Announced;
        }
        Ok(Some(Message {
            owner,
            id,
            event,
            kind: if intent.is_some() {
                Kind::Mms
            } else {
                Kind::Sms
            },
        }))
    }

    /// Call before the old Inbox and backend line are withdrawn. Another
    /// SIM's announcements and children are independent.
    pub fn interrupt(&mut self, owner: Binding) -> Result<()> {
        let previous = &mut self.retired[owner.slot as usize];
        if owner.generation <= *previous {
            return Err(Error::Stale);
        }
        *previous = owner.generation;
        self.messages.retain(|_, entry| entry.owner != owner);
        if self.primary == Some(owner) {
            self.primary = None;
            self.permits.clear();
            self.discarding = false;
            self.cb
                .as_mut()
                .ok_or(Error::WrongState)?
                .interrupt(owner)?;
        }
        Ok(())
    }
}
