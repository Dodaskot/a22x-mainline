//! Single MM owner for D18 SMS. Keep one Service and one Backend together.
//! The caller owns bus invocations, durable markers and the inbox worker.
//! This library never opens a file, transmits, retries or runs a clock.
#![forbid(unsafe_code)]

mod outgoing;
mod poll;
mod routing;
pub use routing::{preferred_sms_lane, sms_setting};
#[cfg(feature = "d18-records")]
pub mod records;
/// Explicitly enabled only for independently supplied D17 witnesses.
#[cfg(feature = "paired-receipts")]
pub use a22x_sms_receipt as receipt;
pub use poll::{Attachment, PairedSource, Poll};

use a22x_inbox_service::Inbox;
use a22x_sms_core::State;
pub use a22x_sms_core::{Completion, Event, Intent, Issued, Request, Step};
use a22x_telephony::{
    backend::{
        Backend, Direction, Id, Object, SmsOptions, SmsState, State as ObjectState, MAX_OBJECTS,
    },
    subscription::{Binding, Slot},
    Error,
};
pub use outgoing::{Dispatch, Journal, Marker, Reservation, Update};
use std::collections::BTreeMap;

type Result<T> = std::result::Result<T, Error>;

#[derive(Default, Clone, Copy)]
pub struct Gate {
    pub owns_bus_name: bool,
    pub present: bool,
    pub blocked: bool,
}

impl Gate {
    fn open(self) -> bool {
        self.owns_bus_name && self.present && !self.blocked
    }
}

/// Read the current gate again after disk work, immediately before issuance.
#[derive(Clone, Copy, Default)]
pub struct Context {
    pub gate: Gate,
    pub now_ns: u64,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Routing {
    #[default]
    Explicit,
    LegacySend,
    LegacyMirror,
}

/// Modem paths for List, Messages and Added/Deleted. The physical owner always
/// remains the original Binding, including for objects exported on both paths.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Targets {
    One,
    Two,
    Both,
}

impl Targets {
    pub fn contains(self, slot: Slot) -> bool {
        matches!(
            (self, slot),
            (Self::Both, _) | (Self::One, Slot::One) | (Self::Two, Slot::Two)
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Message {
    pub id: Id,
    pub owner: Binding,
    pub targets: Targets,
    pub received: bool,
    // A mirrored or aliased object can outlive the primary SIM that
    // exposed it. Never address a delayed signal to that SIM's successor.
    primary: Option<Binding>,
}

/// Only for the authorized publisher. Payloads borrow the native object and
/// inbox without another copy or a Debug representation.
pub struct View<'a> {
    pub object: &'a Object,
    pub state: SmsState,
    pub message: Message,
    pub timestamp: Option<&'a str>,
    pub data: Option<&'a [u8]>,
    pub pending_delete: bool,
}

impl View<'_> {
    /// ME storage is asserted only for an incoming object bound to a record.
    /// The backend alone has no knowledge of the archive owner.
    pub fn storage(&self) -> u32 {
        if self.message.received && self.state == SmsState::Received && self.timestamp.is_some() {
            2
        } else {
            0
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Call {
    /// Modem binding for Messaging methods, actual object binding for Sms.Send.
    pub owner: Binding,
    /// Increasing owner serial for each deferred invocation.
    pub serial: u64,
}

pub enum Method {
    List,
    Create {
        number: String,
        text: String,
        options: SmsOptions,
    },
    Send(Id),
    Delete(Id),
    Store,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Delete {
    pub call: Call,
    pub message: Message,
}

#[must_use]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Deleted {
    pub delete: Delete,
    pub result: Result<()>,
}

#[must_use]
#[derive(Debug, Eq, PartialEq)]
pub enum Admission {
    Listed(Vec<Id>),
    Created(Message),
    Deleted(Message),
    Sending(Intent),
    /// The caller must pass this to its current inbox owner and return the
    /// matched receipt (or a synchronous refusal) to Service::deleted.
    Archive(Delete),
}

/// The single writer always drains its batch before scanning the spool.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scan {
    Unavailable,
    Writer,
    Poll,
}

#[derive(Default)]
pub struct Service {
    routing: Routing,
    aliases: BTreeMap<Id, Binding>,
    archives: BTreeMap<Id, Delete>,
    last_serial: u64,
    queue: State,
    flight: outgoing::Flight,
}

fn current(core: &Backend, owner: Binding) -> bool {
    core.line(owner.slot).owner == owner
}

impl Service {
    pub fn new(routing: Routing) -> Self {
        Self {
            routing,
            ..Self::default()
        }
    }

    pub fn outbox(&self) -> &State {
        &self.queue
    }

    pub fn deadline_ns(&self, inbox: Option<&Inbox>) -> Option<u64> {
        self.queue
            .deadline_ns()
            .into_iter()
            .chain(inbox.and_then(Inbox::deadline_ns))
            .min()
    }

    fn message(&self, core: &Backend, object: &Object) -> Message {
        let alias = self.aliases.get(&object.id).copied();
        let targets = if object.owner.slot == Slot::One || alias.is_some() {
            Targets::One
        } else if self.routing == Routing::LegacyMirror {
            Targets::Both
        } else {
            Targets::Two
        };
        Message {
            id: object.id,
            owner: object.owner,
            targets,
            received: object.direction == Direction::Incoming,
            primary: targets
                .contains(Slot::One)
                .then(|| alias.unwrap_or(core.line(Slot::One).owner)),
        }
    }

    pub fn view<'a>(
        &self,
        core: &'a Backend,
        inbox: Option<&'a Inbox>,
        id: Id,
    ) -> Result<View<'a>> {
        let object = core.object(id)?;
        let state = self.queue.state(core, id)?;
        let owned = inbox.filter(|store| store.owns(id));
        Ok(View {
            object,
            state,
            message: self.message(core, object),
            timestamp: owned.and_then(|store| store.timestamp(id)),
            data: owned.and_then(|store| store.data(id)),
            pending_delete: self.archives.contains_key(&id)
                || owned.is_some_and(|store| store.pending(id)),
        })
    }

    /// The caller supplies only added IDs from Inbox::poll[_with]. Its existing
    /// decoder, MMS routing, repetition window and multipart assembly run once.
    pub fn received(&self, core: &Backend, inbox: &Inbox, id: Id) -> Result<Message> {
        let object = core.object(id)?;
        if !inbox.owns(id)
            || object.direction != Direction::Incoming
            || object.state != ObjectState::Sms(SmsState::Received)
            || !current(core, object.owner)
        {
            return Err(Error::Stale);
        }
        Ok(self.message(core, object))
    }

    pub fn list(&self, core: &Backend, slot: Slot) -> Vec<Id> {
        core.objects()
            .filter(|o| {
                matches!(o.state, ObjectState::Sms(_))
                    && self.message(core, o).visible_on(core, slot)
            })
            .map(|o| o.id)
            .collect()
    }

    pub fn prepare(
        &mut self,
        core: &mut Backend,
        inbox: Option<&Inbox>,
        call: Call,
        ctx: Context,
        method: Method,
    ) -> Result<Admission> {
        self.admit(core, inbox, call, ctx, method, |_| false)
    }

    fn admit(
        &mut self,
        core: &mut Backend,
        inbox: Option<&Inbox>,
        call: Call,
        ctx: Context,
        method: Method,
        owns_record: impl FnOnce(Message) -> bool,
    ) -> Result<Admission> {
        if !current(core, call.owner) {
            return Err(Error::Stale);
        }
        let slot = call.owner.slot;
        match method {
            Method::List => Ok(Admission::Listed(self.list(core, slot))),
            Method::Store => Err(Error::Unsupported),
            Method::Create {
                number,
                text,
                options,
            } => self
                .create_message(core, call.owner, number, text, options)
                .map(Admission::Created),
            Method::Send(id) => {
                self.check_send(core, call.owner, id, ctx.gate)?;
                // A different SIM may have a valid draft. Its admission
                // still cannot cross the shared transport's unresolved write.
                self.queue.require_resolved()?;
                if call.serial <= self.last_serial {
                    return Err(Error::Stale);
                }
                let intent = self
                    .queue
                    .prepare(core, call.owner, call.serial, ctx.now_ns, id)?;
                self.last_serial = call.serial;
                Ok(Admission::Sending(intent))
            }
            Method::Delete(id) => {
                let view = self.view(core, inbox, id)?;
                let message = view.message;
                if !message.targets.contains(slot) {
                    return Err(Error::InvalidArgs);
                }
                if !message.visible_on(core, slot) {
                    return Err(Error::Stale);
                }
                if view.pending_delete || view.state == SmsState::Sending {
                    return Err(Error::InProgress);
                }
                if message.received {
                    // A missing archive owner must never turn into a memory-only delete.
                    if !inbox.is_some_and(|store| store.owns(id)) && !owns_record(message) {
                        return Err(Error::Unsupported);
                    }
                    if call.serial <= self.last_serial {
                        return Err(Error::Stale);
                    }
                    if self.archives.len() >= MAX_OBJECTS {
                        return Err(Error::TooMany);
                    }
                    let delete = Delete { call, message };
                    self.archives.insert(id, delete);
                    self.last_serial = call.serial;
                    Ok(Admission::Archive(delete))
                } else {
                    self.queue.delete(core, message.owner, id)?;
                    self.aliases.remove(&id);
                    Ok(Admission::Deleted(message))
                }
            }
        }
    }

    /// Match an inbox receipt without taking its file IDs away from the MMS
    /// owner. The receiver supplies the disk serial it allocated at dispatch.
    pub fn archived(
        &mut self,
        core: &Backend,
        delete: Delete,
        disk_serial: u64,
        receipt: &a22x_inbox_service::Completion,
    ) -> Result<Deleted> {
        if disk_serial == 0
            || receipt.serial != disk_serial
            || receipt.owner != delete.message.owner
            || receipt.id != delete.message.id
        {
            return Err(Error::Stale);
        }
        self.deleted(core, delete, receipt.result)
    }

    /// The receiver maps its distinct disk serial back to this exact operation.
    /// Success requires completed removal in Backend. A stale completion replies
    /// to the old invocation only and must never signal a replacement card.
    pub fn deleted(
        &mut self,
        core: &Backend,
        delete: Delete,
        result: Result<()>,
    ) -> Result<Deleted> {
        let message = delete.message;
        if self.archives.get(&message.id) != Some(&delete) {
            return Err(Error::Stale);
        }
        let result = if !current(core, delete.call.owner) || !current(core, message.owner) {
            Err(Error::Stale)
        } else if result.is_ok() && core.object(message.id).is_ok() {
            return Err(Error::InProgress);
        } else {
            result
        };
        self.archives.remove(&message.id);
        Ok(Deleted { delete, result })
    }
}
