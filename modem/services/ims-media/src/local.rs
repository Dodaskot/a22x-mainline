use crate::{
    cp,
    multi::{Config, Delivery},
    Binding, Completion, Error, Group, Port, Route, Ticket,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Scope {
    pub binding: Binding,
    pub epoch: u64,
    /// Zero only before the owner assigns a dialog.
    pub dialog: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Packet(Route),
    Media,
}

/// Private callback serial, distinct from the dispatcher's leg serial.
/// The owner journals the entire key before accepting the action.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Key {
    pub scope: Scope,
    pub serial: u64,
    pub action: Action,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Failure {
    pub error: Error,
    pub uncertain: bool,
}

pub struct Receipt<T> {
    pub key: Key,
    pub value: T,
}

/// A single nonblocking owner. reserve must allocate a strictly increasing
/// serial across packet and media callbacks. An error there means the action
/// was never submitted. A plan uses the same serial for all its CP tokens.
/// Return only final evidence. A queued or incomplete submission requires
/// Delivery::Unknown or Failure with uncertain=true. Never log private data.
pub trait Events {
    fn owner(&self) -> Scope;
    fn now_ns(&self) -> u64;
    fn random(&mut self) -> u64;
    fn reserve(&mut self, scope: Scope, action: Action) -> Result<u64, Error>;
    fn packet(&mut self, key: Key, message: &str) -> Receipt<Delivery>;
    fn media(&mut self, key: Key, plan: cp::Plan) -> Receipt<Result<cp::Report, Failure>>;
    fn binding_loss(&self) -> bool;
    fn dialog_rejected(&self, identity: &str) -> bool;
    fn queued_cancel(&mut self, invite: &str) -> Option<String>;
}

/// Adapt the owner's typed events to the existing strict plan validator.
/// Construct one per dialog. A lost SIP receipt prevents further packets,
/// while the already-owned media still needs its single release.
pub struct Local<'a> {
    events: &'a mut dyn Events,
    scope: Scope,
    last: u64,
    pending: Option<Key>,
    signal_unknown: bool,
    media_unknown: bool,
}

impl<'a> Local<'a> {
    pub fn new(binding: Binding, epoch: u64, events: &'a mut dyn Events) -> Result<Self, Error> {
        let scope = events.owner();
        if binding.generation == 0 || epoch == 0 || scope.binding != binding || scope.epoch != epoch
        {
            return Err(Error::Stale);
        }
        Ok(Self {
            events,
            scope,
            last: 0,
            pending: None,
            signal_unknown: false,
            media_unknown: false,
        })
    }

    /// Build the group with the same epoch as its event owner. A zero
    /// dialog permits the dispatcher to assign the dialog at handoff.
    pub fn attach<'b>(
        &'b mut self,
        path: Config,
        profile: &'b cp::Profile,
    ) -> Result<Group<'b>, Error> {
        let Scope {
            binding,
            epoch,
            dialog,
        } = self.current().ok_or(Error::Stale)?;
        if dialog == 0 {
            Group::pending(binding, epoch, path, profile, self)
        } else {
            Group::new(binding, epoch, dialog, path, profile, self)
        }
    }

    fn current(&self) -> Option<Scope> {
        let scope = self.events.owner();
        (scope.binding == self.scope.binding
            && scope.epoch == self.scope.epoch
            && (self.scope.dialog == 0 || self.scope.dialog == scope.dialog))
            .then_some(scope)
    }

    fn key(&mut self, action: Action) -> Result<Key, Error> {
        let scope = self
            .current()
            .filter(|s| s.dialog != 0)
            .ok_or(Error::Stale)?;
        if self.pending.is_some() {
            return Err(Error::InProgress);
        }
        self.scope = scope;
        let serial = self.events.reserve(scope, action)?;
        if serial <= self.last || self.current() != Some(scope) {
            return Err(Error::Stale);
        }
        self.last = serial;
        Ok(Key {
            scope,
            serial,
            action,
        })
    }
}

impl Port for Local<'_> {
    fn owner(&self) -> (Binding, u64) {
        let dialog = self.current().map_or(0, |s| s.dialog);
        (self.scope.binding, dialog)
    }

    fn now_ns(&self) -> u64 {
        self.events.now_ns()
    }

    fn random(&mut self) -> u64 {
        self.events.random()
    }

    fn packet(&mut self, route: Route, message: &str) -> Delivery {
        if self.signal_unknown {
            return Delivery::Unknown;
        }
        let key = match self.key(Action::Packet(route)) {
            Ok(key) => key,
            Err(Error::Stale) => {
                self.signal_unknown = true;
                return Delivery::Unknown;
            }
            Err(_) => return Delivery::Refused,
        };
        let reply = self.events.packet(key, message);
        if reply.key != key || self.current() != Some(key.scope) || reply.value == Delivery::Unknown
        {
            self.signal_unknown = true;
            return Delivery::Unknown;
        }
        reply.value
    }

    fn reserve(&mut self) -> Result<u64, Error> {
        if self.media_unknown {
            return Err(Error::WrongState);
        }
        let key = self.key(Action::Media)?;
        self.pending = Some(key);
        Ok(key.serial)
    }

    fn submit(&mut self, ticket: Ticket, plan: cp::Plan) -> Completion {
        let stale = Completion::Failed {
            ticket,
            error: Error::Stale,
            uncertain: true,
        };
        let Some(key) = self.pending.take() else {
            return stale;
        };
        if ticket.binding != key.scope.binding
            || ticket.dialog != key.scope.dialog
            || ticket.serial != key.serial
            || self.current() != Some(key.scope)
        {
            self.media_unknown = true;
            return stale;
        }
        let reply = self.events.media(key, plan);
        if reply.key != key || self.current() != Some(key.scope) {
            self.media_unknown = true;
            return stale;
        }
        match reply.value {
            Ok(report) => {
                self.media_unknown = report.results().any(|r| {
                    matches!(
                        r.verdict,
                        cp::Verdict::Timeout | cp::Verdict::Interrupted | cp::Verdict::SendUnknown
                    )
                });
                Completion::Complete { ticket, report }
            }
            Err(Failure { error, uncertain }) => {
                self.media_unknown =
                    uncertain || matches!(error, Error::Timeout | Error::InProgress);
                Completion::Failed {
                    ticket,
                    error,
                    uncertain: self.media_unknown,
                }
            }
        }
    }

    fn binding_loss(&self) -> bool {
        self.current().is_none() || self.events.binding_loss()
    }

    fn dialog_rejected(&self, identity: &str) -> bool {
        self.current().is_some() && self.events.dialog_rejected(identity)
    }

    fn queued_cancel(&mut self, invite: &str) -> Option<String> {
        let scope = self.current()?;
        let packet = self.events.queued_cancel(invite)?;
        (self.current() == Some(scope)).then_some(packet)
    }
}
