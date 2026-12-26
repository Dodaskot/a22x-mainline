//! A single connected reader is shared with the synchronous inline callback.
//! RefCell detects accidental re-entry. No descriptor is duplicated and no
//! borrow survives entry into the dispatcher.
use super::handoff::{Once, Source};
use super::{rt, Error, Lane, Process, Result, ACTIVE_NS};
use crate::engine::{
    ims_scheduler::{Action, Dispatch, Feed, Handoff, Record},
    ims_signaling::{Scope, Signaling},
};
use a22x_ims_channel_native::{self as channel, Native, Session};
use a22x_ims_live_ports as live;
use std::{cell::RefCell, rc::Rc};

pub(super) struct Active {
    pub(super) signal: Signaling,
    pub(super) session: Session,
    current: Option<Scope>,
    sampled_ns: u64,
    until: Option<u64>,
    registered: bool,
    packet: Option<(Action, rt::Input<'static>)>,
}

impl Active {
    fn scope(&self, now: u64) -> Option<Scope> {
        self.current.filter(|_| {
            now.checked_sub(self.sampled_ns)
                .is_some_and(|age| age < ACTIVE_NS)
                && self.signal.uncertain().is_none()
        })
    }
    fn checked(&self, now: u64, dispatch: &Dispatch) -> Option<Scope> {
        let scope = self.scope(now)?;
        if self.expired(now) {
            let ticket = match &dispatch.notice.kind {
                rt::NoticeKind::Action(
                    rt::Output::Prepare { ticket, .. }
                    | rt::Output::Protected { ticket, .. }
                    | rt::Output::Send {
                        transmission:
                            rt::service::dispatch::Transmission::Registration { ticket, .. },
                        ..
                    },
                ) => ticket,
                _ => return None,
            };
            if ticket.kind != channel::Kind::Withdraw {
                return None;
            }
        }
        let stamp = dispatch.action.stamp;
        (stamp.binding == scope.binding
            && stamp.worker_epoch == scope.worker_epoch
            && stamp.registration_epoch == Some(scope.registration_epoch)
            && dispatch.action.deadline_ns.is_some_and(|d| now < d))
        .then_some(scope)
    }
    fn expired(&self, now: u64) -> bool {
        self.until.is_some_and(|until| now >= until)
    }

    pub(super) fn available(&self, now: u64) -> bool {
        self.scope(now).is_some() && self.until.is_some_and(|until| now < until)
    }

    pub(super) fn accepts_inbound(&self, now: u64) -> bool {
        self.registered
            && self.available(now)
            && !self.pending()
            && !self
                .signal
                .parts()
                .0
                .ticket()
                .is_some_and(|t| t.kind == channel::Kind::Withdraw)
    }

    pub(super) fn live(&self, now: u64) -> Option<Scope> {
        self.scope(now).filter(|_| {
            !self.expired(now)
                || self
                    .signal
                    .parts()
                    .0
                    .ticket()
                    .is_some_and(|t| t.kind == channel::Kind::Withdraw)
        })
    }

    fn packet(&mut self, d: Dispatch, at: u64) -> Handoff {
        let Some(scope) = self.checked(at, &d).filter(|_| self.registered) else {
            return Handoff::Rejected;
        };
        if self.packet.is_some() || self.signal.pending() {
            return Handoff::Rejected;
        }
        let rt::NoticeKind::Action(output) = d.notice.kind else {
            return Handoff::Rejected;
        };
        let rt::Output::Send {
            key,
            transmission: rt::service::dispatch::Transmission::Packet { epoch, text, .. },
            ..
        } = &output
        else {
            return Handoff::Rejected;
        };
        if *epoch != scope.registration_epoch
            || key.binding != scope.binding
            || d.action.stamp.operation != Some(rt::Operation::Dispatch(*key))
        {
            return Handoff::Rejected;
        }
        let (reg, native) = self.signal.parts_mut();
        match native.send(reg, self.session, at, scope.worker_epoch, &output) {
            Ok(input) => {
                if let rt::Input::Delivery { outcome, .. } = &input {
                    crate::engine::ims_ingress::trace_dialog(scope.binding, text, Some(*outcome));
                }
                self.packet = Some((d.action, input));
                Handoff::Submitted
            }
            Err(_) if self.signal.uncertain().is_some() => Handoff::Unknown,
            Err(_) => Handoff::Rejected,
        }
    }

    fn inline(&mut self, value: channel::Inline<'_>, at: u64) -> rt::Outcome {
        // The first SUBSCRIBE of a grant precedes its CP confirmation, as in
        // ims.py. A refusal here would end reg-event for the whole epoch.
        let allowed = self.registered
            || value.source == channel::Source::Subscription
            || (value.source == channel::Source::Sms && value.answer);
        let Some(scope) = self.scope(at).filter(|_| allowed && self.available(at)) else {
            return rt::Outcome::Rejected;
        };
        if value.epoch != scope.registration_epoch
            || value.key.binding != scope.binding
            || self.packet.is_some()
            || self.signal.pending()
        {
            return rt::Outcome::Rejected;
        }
        let (reg, native) = self.signal.parts_mut();
        let text = value.packet;
        let outcome = native.inline(reg, self.session, at, scope.worker_epoch, value);
        crate::engine::ims_ingress::trace_dialog(scope.binding, text, Some(outcome));
        outcome
    }

    pub(super) fn pending(&self) -> bool {
        self.signal.pending() || self.packet.is_some()
    }

    fn close(&mut self) -> Result<()> {
        self.current = None;
        if self.pending() || self.signal.uncertain().is_some() {
            return Err(Error::Aborted);
        }
        let b = self.signal.scope().binding;
        let (reg, _) = self.signal.parts_mut();
        if !reg.stopped() {
            reg.interrupt(b)?;
        }
        Ok(())
    }
}

#[derive(Default, Clone)]
pub(in crate::service::ims_live) struct Wire(Rc<RefCell<Option<Active>>>);

impl live::Inline for Wire {
    fn submit(
        &mut self,
        key: rt::Key,
        epoch: u64,
        source: live::Source,
        answer: bool,
        packet: &str,
    ) -> rt::Outcome {
        let Ok(at) = super::super::now() else {
            return rt::Outcome::Rejected;
        };
        let Ok(mut slot) = self.0.try_borrow_mut() else {
            return rt::Outcome::Rejected;
        };
        let Some(active) = slot.as_mut() else {
            return rt::Outcome::Rejected;
        };
        active.inline(
            channel::Inline {
                key,
                epoch,
                source,
                answer,
                packet,
            },
            at,
        )
    }
}

#[derive(Default)]
pub(super) struct CopyOut {
    paths: Vec<u64>,
    metadata: String,
}

impl CopyOut {
    fn hold<'a>(&'a mut self, feed: Feed<'_>) -> Result<Feed<'a>> {
        let Feed::Result { action, input } = feed else {
            return Err(Error::Protocol);
        };
        let next = match input {
            rt::Input::Begin {
                key,
                paths,
                metadata,
            } => {
                self.paths.clear();
                self.paths.extend_from_slice(paths);
                self.metadata.clear();
                self.metadata.push_str(metadata);
                rt::Input::Begin {
                    key,
                    paths: &self.paths,
                    metadata: &self.metadata,
                }
            }
            rt::Input::Protected {
                key,
                path,
                metadata,
            } => {
                self.metadata.clear();
                self.metadata.push_str(metadata);
                rt::Input::Protected {
                    key,
                    path,
                    metadata: &self.metadata,
                }
            }
            rt::Input::Delivery { key, outcome } => rt::Input::Delivery { key, outcome },
            _ => return Err(Error::Protocol),
        };
        Ok(Feed::Result {
            action,
            input: next,
        })
    }
}

impl Wire {
    pub(super) fn with<T>(&self, f: impl FnOnce(&mut Active) -> Result<T>) -> Result<Option<T>> {
        let mut slot = self.0.try_borrow_mut().map_err(|_| Error::InProgress)?;
        slot.as_mut().map(f).transpose()
    }

    pub(super) fn idle(&self) -> bool {
        self.0.try_borrow().is_ok_and(|s| s.is_none())
    }

    // Withdrawal may occur inside a turn whose entry timestamp predates
    // a handoff. Revoking permission never advances or rewinds its clock.
    pub(super) fn suspend(&self) -> Result<()> {
        self.with(|a| {
            a.current = None;
            a.registered = false;
            if a.signal.uncertain().is_some() {
                return Err(Error::Aborted);
            }
            Ok(())
        })?;
        Ok(())
    }

    pub(super) fn deadline(&self) -> Option<u64> {
        let slot = self.0.try_borrow().ok()?;
        let active = slot.as_ref()?;
        if active.pending() {
            Some(0)
        } else {
            active.signal.deadline_ns()
        }
    }

    pub(super) fn update(
        &self,
        at: u64,
        current: Option<Process>,
        lane: Option<&mut Lane>,
    ) -> Result<()> {
        self.with(|a| {
            let scope = a.signal.scope();
            a.current = None;
            a.registered = false;
            if a.signal.uncertain().is_some() {
                return Err(Error::Aborted);
            }
            let Some((process, lane)) = current.zip(lane) else {
                return Ok(());
            };
            if !process.accepts(scope.binding, scope.worker_epoch)
                || process.registration != Some(scope.registration_epoch)
                || (lane.owner, lane.worker) != (scope.binding, scope.worker_epoch)
            {
                return Ok(());
            }
            let Some(session) = lane.network(at).and_then(|n| n.session) else {
                return Ok(());
            };
            let reg = a.signal.parts().0;
            if reg.stopped() {
                return Ok(());
            }
            if reg.epoch().is_some() {
                // Refresh uses the original ordered proxies. A changed
                // unused backup is harmless only after Registration has
                // verified the selected path against *both* sessions.
                match lane.line.continuation(scope.into(), reg, at) {
                    Ok(original) if original == a.session => {
                        a.until = Some(
                            reg.profile(scope.binding, scope.registration_epoch, session, at)?
                                .until_ns,
                        );
                        a.registered = process.registered;
                    }
                    // An expired lease can only close the same path. It
                    // cannot be used for a refresh, packet or publication.
                    Err(Error::Timeout) if a.expired(at) && session == a.session => {}
                    Err(Error::Aborted) => return Err(Error::Aborted),
                    _ => return Ok(()),
                }
            } else if process.registered || session != a.session || a.until.is_some() {
                return Ok(());
            }
            a.current = Some(scope);
            a.sampled_ns = lane.sampled_ns.ok_or(Error::Stale)?;
            Ok(())
        })?;
        Ok(())
    }

    pub(super) fn release(&self) -> Result<()> {
        let mut slot = self.0.try_borrow_mut().map_err(|_| Error::InProgress)?;
        if let Some(active) = slot.as_mut() {
            active.close()?;
        }
        *slot = None;
        Ok(())
    }

    /// Tell the other side of each call that it is over. Best effort, once.
    pub(super) fn farewell(&self, words: &[String], at: u64) {
        let _ = self.with(|active| {
            let session = active.session;
            let binding = active.signal.scope().binding;
            let (reg, native) = active.signal.parts_mut();
            for text in words {
                let sent = native.farewell(reg, session, at, text);
                crate::engine::ims_ingress::trace_dialog(binding, text, Some(sent));
            }
            Ok(())
        });
    }

    /// The worker has ended. No answer to its packets can be used any more.
    pub(super) fn abandon(&self) -> Result<()> {
        let mut slot = self.0.try_borrow_mut().map_err(|_| Error::InProgress)?;
        if let Some(active) = slot.as_mut() {
            let b = active.signal.scope().binding;
            let (reg, _) = active.signal.parts_mut();
            if !reg.stopped() {
                // Closes the paths. A doubt about a packet stays with them.
                let _ = reg.interrupt(b);
            }
        }
        *slot = None;
        Ok(())
    }

    pub(super) fn observe(&self, record: &Record, at: u64) -> Result<()> {
        self.with(|active| {
            active.signal.observe(record, at);
            if active.signal.uncertain().is_some() {
                return Err(Error::Aborted);
            }
            Ok(())
        })?;
        Ok(())
    }

    fn begin(
        &self,
        d: &Dispatch,
        current: Process,
        session: Session,
        sampled_ns: u64,
        at: u64,
    ) -> Result<()> {
        let rt::NoticeKind::Action(rt::Output::Prepare {
            ticket,
            session: observed,
            ..
        }) = &d.notice.kind
        else {
            return Err(Error::WrongState);
        };
        let s = d.action.stamp;
        if !current.accepts(s.binding, s.worker_epoch)
            || ticket.kind != channel::Kind::Initial
            || ticket.owner != s.binding
            || current.registered
            || current.registration != Some(ticket.serial)
            || s.registration_epoch != Some(ticket.serial)
            || *observed != session
            || d.action.deadline_ns.is_none_or(|d| at >= d)
        {
            return Err(Error::Stale);
        }
        let mut slot = self.0.try_borrow_mut().map_err(|_| Error::InProgress)?;
        if slot.is_some() {
            return Err(Error::InProgress);
        }
        let signal = Signaling::new(Native::new(s.binding, s.worker_epoch, ticket.serial)?)?;
        *slot = Some(Active {
            current: Some(signal.scope()),
            session,
            signal,
            sampled_ns,
            until: None,
            registered: false,
            packet: None,
        });
        Ok(())
    }

    /// A request of the registration is on its way through this line, which
    /// has no room for a packet beside it.
    pub(super) fn occupied(&self) -> bool {
        self.with(|active| Ok(active.signal.pending()))
            .is_ok_and(|pending| pending == Some(true))
    }

    pub(super) fn handoff(&self, d: Dispatch, process: Process, lane: &Lane, at: u64) -> Handoff {
        // CP setup can precede both the SIP session and registration.
        // A rejected CP reservation returns through ims_scheduler::negative.
        let Ok(d) = super::control::signaling(d, process, lane) else {
            return Handoff::Rejected;
        };
        let Some(session) = lane.network(at).and_then(|n| n.session) else {
            return Handoff::Rejected;
        };
        let Some(sampled_ns) = lane.sampled_ns else {
            return Handoff::Rejected;
        };
        // A refused initial offer has no registered paths. Its epoch is
        // never reused. Keep any uncertain or still outstanding owner. The
        // same worker only asks for a newer epoch after closing this one,
        // also if the bearer, the lease or the binding itself was lost.
        if let rt::NoticeKind::Action(rt::Output::Prepare { ticket, .. }) = &d.notice.kind {
            let replace = self.with(|active| {
                let old = active.signal.scope();
                Ok(ticket.kind == channel::Kind::Initial
                    && ticket.owner == old.binding
                    && ticket.serial > old.registration_epoch
                    && process.accepts(old.binding, old.worker_epoch)
                    && !process.registered
                    && process.registration == Some(ticket.serial)
                    && (active.signal.refused_initial() || active.signal.settled())
                    && !active.pending())
            });
            if matches!(replace, Ok(Some(true))) && self.release().is_err() {
                return Handoff::Rejected;
            }
        }
        if self.idle() && self.begin(&d, process, session, sampled_ns, at).is_err() {
            return Handoff::Rejected;
        }
        self.with(|active| {
            if active.sampled_ns != sampled_ns
                || active.packet.is_some()
                || (active.session != session && !active.available(at))
            {
                return Ok(Handoff::Rejected);
            }
            if !Signaling::accepts(&d) {
                return Ok(active.packet(d, at));
            }
            let current = active.checked(at, &d);
            if current.is_none() {
                return Ok(Handoff::Rejected);
            }
            Ok(active.signal.handoff(d, current, at))
        })
        .ok()
        .flatten()
        .unwrap_or(Handoff::Rejected)
    }

    pub(super) fn input<'a>(
        &self,
        at: u64,
        copy: &'a mut CopyOut,
        source: &mut Source,
        lane: Option<&mut Lane>,
    ) -> Result<Option<Feed<'a>>> {
        let mut slot = self.0.try_borrow_mut().map_err(|_| Error::InProgress)?;
        let Some(active) = slot.as_mut() else {
            return Ok(None);
        };
        if let Some((action, input)) = active.packet.take() {
            return Ok(Some(Feed::Result { action, input }));
        }
        if !active.signal.pending() {
            return Ok(None);
        }
        let lane =
            lane.filter(|l| l.sampled_ns == Some(active.sampled_ns) && l.network(at).is_some());
        let scope = active.scope(at).filter(|_| lane.is_some());
        let mut once = Once::new(
            scope,
            active.session,
            source,
            lane.map(|l| &mut l.line),
            active.sampled_ns.saturating_add(ACTIVE_NS),
            active.until,
        );
        let next = active.signal.input(scope, at, &mut once)?;
        next.map(|feed| copy.hold(feed)).transpose()
    }
}
