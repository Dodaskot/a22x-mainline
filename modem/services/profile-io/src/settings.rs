// SPDX-License-Identifier: MIT
//! Execute only profile-policy's read operations on an owner-supplied bus.
//! General network setup and modification stay in the separate NM client.
use super::{codec, Error, Result};
use a22x_profile_policy::{
    Decision, DevicePolicy, Effect, Operation, ReadSettings, Reply, Source, Ticket, DBUS, NM,
    SETTINGS,
};
use dbus::{blocking::Connection, channel::Sender, Message, MessageType};

const DAEMON_PATH: &str = "/org/freedesktop/DBus";
const DIRECTORY: &str = "org.freedesktop.NetworkManager.Settings";
const PROFILE: &str = "org.freedesktop.NetworkManager.Settings.Connection";

impl super::Files {
    /// Drive one read-only callback after the service has observed both
    /// lines. A completed decision still belongs to the original selection:
    /// losing the exact HOME marker before consumption revokes it as well.
    pub fn advance_settings(
        &mut self,
        bus: &Connection,
        now: super::Clocks,
        service: &super::Service,
        sample: super::Observation,
        ready: Option<super::Ready<'static>>,
    ) -> Result<Option<super::Ready<'static>>> {
        self.advance_settings_with(now, service, sample, ready, |r| {
            r.step(bus, now.boottime_ns)
        })
    }

    pub(crate) fn advance_settings_with(
        &mut self,
        now: super::Clocks,
        service: &super::Service,
        sample: super::Observation,
        ready: Option<super::Ready<'static>>,
        step: impl FnOnce(&mut Read) -> Option<Decision>,
    ) -> Result<Option<super::Ready<'static>>> {
        let ticket = match (&self.settings, &ready) {
            (None, None) => return Ok(None),
            (Some((t, _)), None) => *t,
            (None, Some(done)) => done.ticket,
            (Some(_), Some(_)) => return Err(Error::Protocol),
        };
        if service.binding() != Some(ticket.binding())
            || service.pending() != Some(ticket)
            || !matches!(ticket.effect(), super::Effect::ReadSettings { .. })
        {
            return Err(Error::Stale);
        }
        let gate = sample.guard(ticket.card(), now, service.registration(), true);
        let current = gate == a22x_profile_service::Gate::Open
            && sample.evidence.legacy.device_present
            && sample.evidence.legacy.attach_exists == Some(false)
            && self.check(ticket.binding(), now) == Ok(ticket.card())
            && self
                .check_pair(ticket)
                .is_ok_and(|home| service.home() == Some(home));
        if !current {
            #[cfg(not(test))]
            eprintln!(
                "a22x-modemd: SIM2 profile settings withdrawn ({gate:?} device={} attach={:?})",
                sample.evidence.legacy.device_present, sample.evidence.legacy.attach_exists
            );
            // Spend this reader without sending another request or accepting
            // a previously granted decision under a different selection.
            if self.settings.is_some() {
                self.cancel(ticket)?;
            }
            return Ok(Some(super::Ready {
                ticket,
                result: super::Completion::Failed,
            }));
        }
        Ok(ready.or_else(|| self.settings_step(step)))
    }
}

struct Pending {
    id: u32,
    sender: Box<str>,
    ticket: Ticket,
}

pub struct Read {
    op: Operation,
    clock: u64,
    policy: ReadSettings<codec::Stamp>,
    pending: Option<Pending>,
    // The owner retains this connection in place for the whole operation.
    // A name alone is not unique across two independent buses.
    connection: Option<usize>,
    bus: Option<Box<str>>,
    owner: Option<Box<str>>,
}

fn request(effect: Effect<'_>) -> Result<Message> {
    let bad = |_| Error::Protocol;
    let mut m = match effect {
        Effect::GetNameOwner => Message::new_method_call(DBUS, DAEMON_PATH, DBUS, "GetNameOwner")
            .map_err(bad)?
            .append1(NM),
        Effect::ListConnections { owner } => {
            Message::new_method_call(owner, SETTINGS, DIRECTORY, "ListConnections").map_err(bad)?
        }
        Effect::GetSettings { owner, path } => {
            Message::new_method_call(owner, path, PROFILE, "GetSettings").map_err(bad)?
        }
    };
    m.set_auto_start(false);
    Ok(m)
}

impl Read {
    /// Unpinned Python reader, retained for compatibility comparisons.
    pub fn new(op: Operation, now: u64, ctx: DevicePolicy<'_>) -> Result<Self> {
        Self::with_policy(op, now, ctx, ReadSettings::start)
    }

    /// Admit only the explicit device and interface for this operation's slot.
    pub fn new_pinned(op: Operation, now: u64, ctx: DevicePolicy<'_>) -> Result<Self> {
        Self::with_policy(op, now, ctx, ReadSettings::start_pinned)
    }

    /// The same connections, asked for the attach profile of the card.
    pub fn new_attach(op: Operation, now: u64, ctx: DevicePolicy<'_>) -> Result<Self> {
        Self::with_policy(op, now, ctx, ReadSettings::start_attach)
    }

    /// The factory selects a policy implementation before any I/O. Pass a
    /// compatible ReadSettings constructor for the binding's slot.
    pub fn with_policy<'a>(
        op: Operation,
        now: u64,
        ctx: DevicePolicy<'a>,
        factory: impl FnOnce(Operation, u64, DevicePolicy<'a>) -> Result<ReadSettings<codec::Stamp>>,
    ) -> Result<Self> {
        if ctx.device.len() > 1024 {
            return Err(Error::TooMany);
        }
        let policy = factory(op, now, ctx)?;
        if policy.effect().map(|call| call.ticket.operation()) != Some(op) {
            return Err(Error::Stale);
        }
        Ok(Self {
            op,
            clock: now,
            policy,
            pending: None,
            connection: None,
            bus: None,
            owner: None,
        })
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.policy.deadline_ns()
    }

    /// Ask the owner for a turn immediately, while retaining the actual
    /// timeout for poll(). Only the owner may admit the next call.
    pub fn needs_step(&self) -> bool {
        self.pending.is_none() && self.deadline_ns().is_some()
    }

    /// Cancellation is silent. Every completion also releases the pending
    /// call and both bus identities before returning to the owner.
    pub fn close(&mut self) {
        self.policy.close();
        self.pending = None;
        self.connection = None;
        self.bus = None;
        self.owner = None;
    }

    pub fn expire(&mut self, now: u64) -> Option<Decision> {
        self.policy.deadline_ns()?;
        if now < self.clock {
            return Some(self.fail(Error::Stale));
        }
        self.clock = now;
        let decision = self.policy.expire(now)?;
        self.close();
        Some(decision)
    }

    fn fail(&mut self, error: Error) -> Decision {
        self.close();
        Decision {
            op: self.op,
            result: Err(error),
        }
    }

    pub fn step(&mut self, conn: &Connection, now: u64) -> Option<Decision> {
        self.policy.deadline_ns()?;
        let Some(bus) = conn.channel().unique_name() else {
            return Some(self.fail(Error::Stale));
        };
        self.step_with(std::ptr::from_ref(conn).addr(), bus, now, |message| {
            conn.send(message).map_err(|_| Error::Rejected)
        })
    }

    pub(crate) fn step_with(
        &mut self,
        identity: usize,
        bus: &str,
        now: u64,
        send: impl FnOnce(Message) -> Result<u32>,
    ) -> Option<Decision> {
        self.policy.deadline_ns()?;
        if let Some(done) = self.expire(now) {
            return Some(done);
        }
        if !bus.starts_with(':')
            || self.bus.as_deref().is_some_and(|id| id != bus)
            || self.connection.is_some_and(|id| id != identity)
        {
            return Some(self.fail(Error::Stale));
        }
        if self.pending.is_some() {
            return None;
        }
        let call = self.policy.effect()?;
        let msg = match request(call.effect) {
            Ok(msg) => msg,
            Err(e) => return Some(self.fail(e)),
        };
        let sender: Box<str> = msg
            .destination()
            .expect("fixed call destination")
            .to_string()
            .into_boxed_str();
        let id = match send(msg) {
            Ok(id) if id != 0 => id,
            _ => return Some(self.fail(Error::Rejected)),
        };
        self.connection = Some(identity);
        self.bus.get_or_insert_with(|| bus.into());
        self.pending = Some(Pending {
            id,
            sender,
            ticket: call.ticket,
        });
        None
    }

    /// Validate the callback's actual connection as well as the message
    /// envelope, even when a replacement bus used the same unique name.
    pub fn dispatch_on(&mut self, conn: &Connection, now: u64, msg: &Message) -> Option<Decision> {
        self.policy.deadline_ns()?;
        self.dispatch_from(
            std::ptr::from_ref(conn).addr(),
            conn.channel().unique_name(),
            now,
            msg,
        )
    }

    pub(crate) fn dispatch_from(
        &mut self,
        identity: usize,
        name: Option<&str>,
        now: u64,
        msg: &Message,
    ) -> Option<Decision> {
        self.policy.deadline_ns()?;
        if self.bus.is_some() && (self.connection != Some(identity) || self.bus.as_deref() != name)
        {
            return Some(self.fail(Error::Stale));
        }
        self.dispatch(now, msg)
    }

    /// For callers which already verify the same registered connection.
    /// An unrelated message cannot consume the expected return or postpone
    /// the operation's timeout.
    pub fn dispatch(&mut self, now: u64, msg: &Message) -> Option<Decision> {
        self.policy.deadline_ns()?;
        if let Some(done) = self.expire(now) {
            return Some(done);
        }
        let bus = self.bus.as_deref()?;
        let sender = msg.sender()?;
        if msg.msg_type() == MessageType::Signal {
            let replaced = &*sender == DBUS
                && msg.path().as_deref() == Some(DAEMON_PATH)
                && msg.interface().as_deref() == Some(DBUS)
                && msg.member().as_deref() == Some("NameOwnerChanged")
                && msg.get1::<&str>() == Some(NM);
            let changed = self.owner.as_deref() == Some(&*sender)
                && matches!(msg.interface().as_deref(), Some(DIRECTORY | PROFILE));
            return (replaced || changed).then(|| self.fail(Error::Stale));
        }
        let flight = self.pending.as_ref()?;
        let failed = msg.msg_type() == MessageType::Error;
        if !(failed || msg.msg_type() == MessageType::MethodReturn)
            || msg.destination().as_deref() != Some(bus)
            || msg.get_reply_serial() != Some(flight.id)
            || (&*sender != flight.sender.as_ref() && !(failed && &*sender == DBUS))
        {
            return None;
        }
        let ticket = self.pending.take()?.ticket;
        if failed {
            return Some(self.fail(Error::Rejected));
        }
        match self.decode(ticket, now, &sender, msg) {
            Ok(None) => None,
            Ok(Some(decision)) => {
                self.close();
                Some(decision)
            }
            Err(error) => Some(self.fail(error)),
        }
    }

    fn decode(
        &mut self,
        ticket: Ticket,
        now: u64,
        sender: &str,
        msg: &Message,
    ) -> Result<Option<Decision>> {
        let call = self.policy.effect().ok_or(Error::Stale)?;
        let source = Source::SameBus(sender);
        let paths;
        let refs;
        let row;
        let reply = match call.effect {
            Effect::GetNameOwner => {
                let name = codec::owner(msg)?;
                self.owner.get_or_insert_with(|| name.into());
                Reply::Owner(name)
            }
            Effect::ListConnections { .. } => {
                paths = codec::paths(msg)?;
                refs = paths.iter().map(|p| &**p).collect::<Vec<&str>>();
                Reply::Paths(&refs)
            }
            Effect::GetSettings { .. } => {
                let stamp;
                (row, stamp) = codec::settings(msg)?;
                Reply::Settings {
                    profile: &row,
                    stamp,
                }
            }
        };
        self.policy.advance(ticket, now, source, reply)
    }
}
