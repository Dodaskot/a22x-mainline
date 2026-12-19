// SPDX-License-Identifier: GPL-2.0-or-later
use super::{Pending, State};
use crate::{
    port::{POLL_NS, WINDOW_NS},
    Binding, CardKey, Error, Event, Failure, Note, Observation, Outcome, Port, Properties, Request,
    Slot, Snapshot, Status, Update,
};

/// An authoritative owner snapshot, not an incoming client's choice of slot.
#[derive(Clone, Copy)]
pub struct Context {
    pub binding: Binding,
    pub owner_epoch: u32,
    pub published: bool,
    pub radio_on: bool,
    pub current: Option<Observation>,
    pub confirmed_transition: bool,
}

/// The MM owner supplies a sanitized decision. Neither a credential nor an
/// operation that changes a setting is representable here.
#[derive(Clone, Copy)]
pub enum Verdict {
    Unauthorized,
    InvalidArgs,
    Expected(bool),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    WrongState,
    Unauthorized,
    InvalidArgs,
    Failed,
}

impl Refusal {
    pub const fn mm(self) -> &'static str {
        match self {
            Self::WrongState => "Core.WrongState",
            Self::Unauthorized => "Core.Unauthorized",
            Self::InvalidArgs => "Core.InvalidArgs",
            Self::Failed => "Core.Failed",
        }
    }
}

/// One selected card and one owner. Only this object consumes its state's
/// queries. A caller never gets a second, dispatchable copy of a sent query.
pub struct Monitor {
    state: State,
    selected: CardKey,
    next_read: Option<u64>,
    closed: bool,
}

/// Passive status only. No handle or dispatchable query can escape the owner.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct StatusView {
    pub ready: Option<CardKey>,
    pub inspected: bool,
    pub facility: Option<bool>,
    pub pending: bool,
    pub closed: bool,
    pub attempted: bool,
    pub lock_reference: bool,
    pub domains: bool,
}

/// Apply only these two values to the public view. Registration remains
/// separately controlled by the owner's Slot2Domains instance.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Decoration {
    pub enabled_facility_locks: u32,
    pub show_home: bool,
}

impl Monitor {
    pub fn new(binding: Binding, owner_epoch: u32, selected: CardKey) -> Result<Self, Error> {
        if binding.slot != Slot::Two
            || [selected.run_ns, selected.epoch, selected.card_event]
                .iter()
                .any(|&v| v == 0 || v == u64::MAX)
        {
            return Err(Error::InvalidArgs);
        }
        Ok(Self {
            state: State::new(binding, owner_epoch)?,
            selected,
            next_read: None,
            closed: false,
        })
    }

    pub fn properties(&self) -> Properties {
        self.state.properties()
    }

    pub fn status(&self) -> StatusView {
        let current = self.state.current;
        StatusView {
            ready: current
                .filter(|o| o.sample().status() == Status::Ready)
                .map(Observation::key),
            inspected: self.state.inspected,
            facility: self.state.facility,
            pending: self.state.pending.is_some(),
            closed: self.closed,
            attempted: self.state.attempted,
            lock_reference: self.state.carried
                || current.is_some_and(|o| o.sample().status() == Status::Pin),
            domains: self.state.domains,
        }
    }

    pub fn facility(&self) -> Option<bool> {
        self.state.facility()
    }

    pub fn may_project_home(&self, key: CardKey) -> bool {
        !self.closed && self.state.may_project_home(key)
    }

    pub fn decorate(
        &self,
        shown: Option<Snapshot>,
        profile: Option<CardKey>,
    ) -> Option<Decoration> {
        let current = self.state.current?.sample();
        if shown? != current {
            return None;
        }
        Some(Decoration {
            enabled_facility_locks: self.properties().enabled_facility_locks,
            show_home: profile.is_some_and(|key| self.may_project_home(key)),
        })
    }

    /// Only a still-published object with an actual view can be revised.
    pub fn refresh_mode(published: bool, previous: Option<Snapshot>) -> Option<Snapshot> {
        previous.filter(|_| published)
    }

    /// Current contact and same-card evidence. This does not authorize an action.
    pub fn alive(&self, ctx: Context, port: &mut impl Port) -> bool {
        self.fresh(ctx, port).is_some()
    }

    pub fn awaiting_acknowledgement(&self) -> bool {
        self.state.awaiting_acknowledgement()
    }

    pub fn wake_ns(&self) -> Option<u64> {
        self.state
            .deadline_ns()
            .map(|limit| self.next_read.unwrap_or(limit).min(limit))
    }

    pub fn withdraw(&mut self) -> Result<Update, Error> {
        self.closed = true;
        self.next_read = None;
        self.state.interrupt(self.state.binding)
    }

    fn same_owner(&self, ctx: Context) -> bool {
        ctx.binding == self.state.binding && ctx.owner_epoch == self.state.owner_epoch
    }

    fn fresh(&self, ctx: Context, port: &mut impl Port) -> Option<Observation> {
        if self.closed
            || !self.state.inspected
            || !self.same_owner(ctx)
            || !ctx.radio_on
            || !ctx.published
        {
            return None;
        }
        let last = self.state.current?;
        let current = ctx.current?;
        if current.key() != last.key() || !current.sample().follows(last.sample()) {
            return None;
        }
        port.crosscheck().filter(|fresh| {
            fresh.key() == last.key()
                && fresh.sample().status() == Status::Ready
                && fresh.sample().follows(current.sample())
        })
    }

    fn failure_note(update: &Update) -> Note {
        if update.reply.is_some() {
            Note::Unconfirmed
        } else {
            Note::Unavailable
        }
    }

    fn fail(&mut self, update: &mut Update, port: &mut impl Port) {
        self.closed = true;
        self.next_read = None;
        self.state.fail(Failure::Failed, update);
        port.note(Self::failure_note(update));
    }

    fn dispatch(&mut self, ctx: Context, port: &mut impl Port, update: &mut Update) {
        let Some(query) = update.query.take() else {
            return;
        };
        let Some(fresh) = self.fresh(ctx, port) else {
            self.fail(update, port);
            return;
        };
        // A new PS event can first appear after the preceding reply and
        // before this send. It permanently ends that display observation.
        if Some(fresh) != self.state.current {
            self.state.clear_domains(update);
        }
        let Ok(opened) = query.send(port) else {
            self.fail(update, port);
            return;
        };
        let after = port.boottime_ns();
        if !(opened..query.deadline_ns).contains(&after) {
            self.fail(update, port);
            return;
        }
        self.state.now_ns = after;
        self.next_read = Some(after.saturating_add(POLL_NS));
    }

    fn read(
        &mut self,
        ctx: Context,
        port: &mut impl Port,
        query: crate::Query,
        update: &mut Update,
    ) {
        let Some(before) = self.fresh(ctx, port) else {
            self.fail(update, port);
            return;
        };
        let Ok((read_at, result)) = query.receive(port, self.state.now_ns) else {
            self.fail(update, port);
            return;
        };
        // A change during the read invalidates the response. A newer event
        // on the same card may keep the facility but cannot join the domains.
        let Some(fresh) = self
            .fresh(ctx, port)
            .filter(|sample| sample.sample().follows(before.sample()))
        else {
            self.fail(update, port);
            return;
        };
        if Some(fresh) != self.state.current {
            self.state.clear_domains(update);
        }
        let now = port.boottime_ns();
        if !(read_at..query.deadline_ns).contains(&now) {
            self.fail(update, port);
            return;
        }
        let Some((observed_ns, reading)) = result else {
            self.state.now_ns = now;
            self.next_read = Some(now.saturating_add(POLL_NS));
            return;
        };
        self.next_read = None;
        let event = Event::Result {
            query,
            observed_ns,
            reading,
        };
        let Ok(mut next) = self.state.observe(ctx.binding, ctx.owner_epoch, now, event) else {
            self.fail(update, port);
            return;
        };
        if next.domain.is_none() {
            next.domain = update.domain;
        }
        if next.reply.is_some_and(|reply| reply.result.is_err())
            || (self.state.pending.is_none() && self.state.facility.is_none())
        {
            self.closed = true;
            port.note(Self::failure_note(&next));
        } else if next.refresh.is_some() {
            port.note(if next.reply.is_some() {
                Note::Verified
            } else {
                Note::Available
            });
        }
        *update = next;
        self.dispatch(ctx, port, update);
    }

    /// The first eligible observation consumes the inspection serial. Further
    /// polls only check the current issuance or observe ambient changes.
    pub fn poll(
        &mut self,
        ctx: Context,
        serial: u64,
        port: &mut impl Port,
    ) -> Result<Update, Error> {
        let now = port.boottime_ns();
        let pending = self.state.pending.is_some();
        if !self.same_owner(ctx)
            || !ctx.published
            || !ctx.radio_on
            || ctx.current.is_none()
            || now < self.state.now_ns
        {
            let update = self.withdraw()?;
            if pending {
                port.note(Self::failure_note(&update));
            }
            return Ok(update);
        }
        let current = ctx.current.ok_or(Error::WrongState)?;
        if self.state.current.is_none() && self.selected != current.key() {
            return Err(Error::Stale);
        }
        if !self.state.inspected && current.sample().status() == Status::Ready && !self.closed {
            if serial == 0 {
                return Err(Error::Stale);
            }
            now.checked_add(WINDOW_NS).ok_or(Error::Protocol)?;
        }
        let before = self.properties();
        let mut update = self.state.observe(
            ctx.binding,
            ctx.owner_epoch,
            now,
            Event::Secondary {
                observation: current,
                confirmed_transition: ctx.confirmed_transition,
            },
        )?;
        if self.state.retired || pending && self.state.pending.is_none() {
            if pending {
                port.note(Self::failure_note(&update));
            }
            self.closed = true;
            self.next_read = None;
            return Ok(update);
        }
        if self.closed || current.sample().status() != Status::Ready {
            return Ok(update);
        }
        if !self.state.inspected {
            if self.state.carried {
                port.note(Note::Ready);
            }
            update =
                self.state
                    .prepare(ctx.binding, ctx.owner_epoch, serial, now, Request::Inspect)?;
            self.dispatch(ctx, port, &mut update);
        } else if let Some(Pending::Read(query)) = self.state.pending {
            if self.next_read.is_some_and(|at| now >= at) {
                self.read(ctx, port, query, &mut update);
            }
        }
        Ok(self.state.changed(before, update))
    }

    /// Observe an already admitted MM invocation. The only possible request
    /// here is a read of the current facility value.
    pub fn confirm(
        &mut self,
        ctx: Context,
        serial: u64,
        decision: Verdict,
        port: &mut impl Port,
    ) -> Result<Update, Refusal> {
        if self.closed
            || !self.same_owner(ctx)
            || self.state.pending.is_some()
            || self.state.attempted
            || self.state.facility.is_none()
        {
            return Err(Refusal::WrongState);
        }
        if matches!(decision, Verdict::Unauthorized) {
            return Err(Refusal::Unauthorized);
        }
        if !self.alive(ctx, port) {
            return Err(Refusal::Failed);
        }
        let Verdict::Expected(expected) = decision else {
            return Err(Refusal::InvalidArgs);
        };
        let before = self.properties();
        let mut update = self
            .state
            .prepare(
                ctx.binding,
                ctx.owner_epoch,
                serial,
                port.boottime_ns(),
                Request::ConfirmFacility { expected },
            )
            .map_err(|_| Refusal::WrongState)?;
        self.dispatch(ctx, port, &mut update);
        Ok(self.state.changed(before, update))
    }

    /// A separately supplied result may begin an independent readback.
    /// No outcome can ask the port to perform a change.
    pub fn acknowledge(
        &mut self,
        ctx: Context,
        serial: u64,
        observed_ns: u64,
        outcome: Outcome,
        port: &mut impl Port,
    ) -> Result<Update, Error> {
        if !self.same_owner(ctx) {
            return Err(Error::Stale);
        }
        let before = self.properties();
        let mut update = self.state.observe(
            ctx.binding,
            ctx.owner_epoch,
            port.boottime_ns(),
            Event::Acknowledged {
                serial,
                observed_ns,
                outcome,
            },
        )?;
        if update.reply.is_some() {
            self.closed = true;
            port.note(Note::Unconfirmed);
        }
        self.dispatch(ctx, port, &mut update);
        Ok(self.state.changed(before, update))
    }
}
