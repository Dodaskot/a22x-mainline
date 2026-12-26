//! R1 can only retire or resume the one profile witnessed while SIM1's published
//! Internet bearer was active. This module has no access to the private
//! adapter, radio writer, lane switch, or APN mutation API.
use super::{
    evidence, files, Binding, Controller, Error, Evidence, Gates, Mode, Operation, Result, Scope,
    Slot, Stage, View,
};
use crate::{
    data::Controller as Data,
    engine::Work,
    profiles::Context,
    transport::{Attempt, HomeClaim},
};
use a22x_n084_io::clock;
use a22x_profile_service::Home;
use dbus::{blocking::Connection, Message, MessageType};
use std::time::Duration;

type Views = [Option<View>; 2];
const LOST_WINDOW: u64 = 60_000_000_000;
const WATCH_INTERVAL: u64 = 2_000_000_000;
const WATCH_LIMIT: u8 = 3;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Seal {
    scope: Scope,
    switches: u64,
    home: Home,
    template: u32,
}

impl Seal {
    fn current(self, sample: files::Snapshot) -> bool {
        sample.status.stamps_ms[0] == Some(u64::from((self.scope.run_ns / 1_000_000) as u32))
            && sample
                .lane
                .is_some_and(|lane| lane.switches == self.switches)
    }
}

// The n086 restart is autonomous. A missing PDN alone never permits an
// operation. A release must name the stale NM activation seen during Watch.
struct Release {
    op: Operation,
    confirmed: bool,
    close_seen: bool,
}

struct Loss {
    proof: Option<super::ProfileProof>,
    release: Option<Release>,
    cards: Box<str>,
    last: files::Snapshot,
    revision: u64,
    until: u64,
}

impl Loss {
    fn advance(&mut self, next: files::Snapshot) -> bool {
        let Some(pdn) = next.status.pdn else {
            return false;
        };
        if next.now_ns < self.last.now_ns
            || next.monotonic_ms < self.last.monotonic_ms
            || next.now_ns >= self.until
            || next.lane != self.last.lane
            || next.status.stamps_ms[0] != self.last.status.stamps_ms[0]
            || !primary(next, pdn == 5)
            || self.last.status.pdn.is_none_or(|old| pdn < old)
            || (next.now_ns == self.last.now_ns && next != self.last)
            || (self.last.status.pdn == Some(5)
                && next != self.last
                && !same_files(self.last, next))
        {
            return false;
        }
        self.last = next;
        true
    }
}

#[derive(Default)]
pub(super) struct Flow {
    // Moved out at most once per MM data turn. Missing publication is denial.
    frame: Option<Views>,
    watched: Option<(Binding, u64)>,
    reads: u8,
    inactive: Option<Inactive>,
    seal: Option<Seal>,
    loss: Option<Loss>,
    // Same exclusive, inode-pinned, 32-byte zero-part marker as primary HOME.
    // The operation serial and the transport tag remain separate.
    claim: Option<HomeClaim>,
    pub(super) parked: Option<Message>,
}

// D18 _nm_remember may see an inactive connection before ACTIVATED.
// This only schedules a new read of the same version on the same owner.
// No entry here can authorize a write or survive invalidation.
struct Inactive {
    proof: super::ProfileProof,
    files: files::Snapshot,
    after_ns: u64,
}

impl Flow {
    pub(super) fn revoke(&mut self) {
        self.inactive = None;
        self.parked = None;
        self.seal = None;
        self.loss = None;
        // Only reconcile_recovery can settle a claim. A cancellation must
        // never turn a second observation into another attempt for this view.
    }

    fn accepts(&self, next: Seal) -> bool {
        self.seal == Some(next)
    }

    fn watch_due(&self, key: (Binding, u64), now: u64) -> bool {
        self.watched != Some(key)
            || self.reads < WATCH_LIMIT && self.inactive.as_ref().is_some_and(|p| now >= p.after_ns)
    }

    fn start_watch(
        &mut self,
        key: (Binding, u64),
        sample: files::Snapshot,
        now: u64,
    ) -> Result<Option<super::ProfileProof>> {
        if self.watched != Some(key) {
            self.watched = Some(key);
            self.inactive = None;
            self.reads = 1;
            return Ok(None);
        }
        if !self.watch_due(key, now) {
            return Err(Error::WrongState);
        }
        let prior = self.inactive.take().ok_or(Error::Stale)?;
        if !same_files(prior.files, sample) {
            return Err(Error::Stale);
        }
        self.reads += 1;
        Ok(Some(prior.proof))
    }

    // Called only for a complete, verified inactive profile. A failed
    // read, changed profile, timeout, lost owner or Up never comes here.
    pub(super) fn defer_watch(&mut self, f: &mut super::Flight, now: u64) -> bool {
        if f.mode != Mode::Watch
            || !matches!(f.stage, Stage::Reading)
            || self.watched != Some((f.op.binding, f.cut.revision))
            || !(1..WATCH_LIMIT).contains(&self.reads)
            || self.inactive.is_some()
            || self.loss.is_some()
            || self.claim.is_some()
            || self.seal.is_none_or(|s| s.scope != f.cut.scope)
        {
            return false;
        }
        let Some(proof) = f.proof.take() else {
            return false;
        };
        self.inactive = Some(Inactive {
            proof,
            files: f.cut.files,
            after_ns: now.saturating_add(WATCH_INTERVAL),
        });
        true
    }

    pub(super) fn restored(&self, revision: u64, now: u64) -> bool {
        self.loss.as_ref().is_some_and(|l| {
            l.proof.is_some()
                && l.revision == revision
                && now >= l.last.now_ns
                && now < l.until
                && primary(l.last, true)
        })
    }

    pub(super) fn may_release(&self, revision: u64, now: u64) -> bool {
        self.valid(now)
            && self.loss.as_ref().is_some_and(|l| {
                l.release.is_none()
                    && l.proof.is_some()
                    && l.revision == revision
                    && l.last.status.pdn == Some(0)
                    && primary(l.last, false)
            })
    }

    pub(super) fn start_release(
        &mut self,
        op: Operation,
        evidence: &Evidence<'_>,
        now: u64,
    ) -> Result<super::ProfileProof> {
        let cut = evidence.cut;
        if !self.may_release(cut.revision, now)
            || self
                .seal
                .is_none_or(|s| s.scope != cut.scope || !s.current(cut.files))
            || cut.primary.owner != op.binding
            || cut.primary.config.connected()
            || cut.primary.state != 8
            || evidence.gates.session
        {
            return Err(Error::Stale);
        }
        let l = self.loss.as_mut().ok_or(Error::Stale)?;
        let proof = l.proof.take().ok_or(Error::Stale)?;
        if evidence.gates.cards != l.cards.as_ref() || !same_files(l.last, cut.files) {
            return Err(Error::Stale);
        }
        l.release = Some(Release {
            op,
            confirmed: false,
            close_seen: false,
        });
        Ok(proof)
    }

    // The survey can find the link already inactive. Preserve only the
    // original identity for a later independent Up, never a second Down.
    pub(super) fn retire_release(&mut self, f: &mut super::Flight, confirmed: bool) {
        if let Some(l) = self.loss.as_mut() {
            if let Some(r) = l.release.as_mut().filter(|r| r.op == f.op) {
                r.confirmed = confirmed;
                l.proof = f.proof.take();
            }
        }
    }

    pub(super) fn consume_restored(
        &mut self,
        evidence: &Evidence<'_>,
        now: u64,
    ) -> Result<super::ProfileProof> {
        if !self.restored(evidence.cut.revision, now)
            || self
                .seal
                .is_none_or(|seal| seal.scope != evidence.cut.scope)
        {
            return Err(Error::Stale);
        }
        let l = self.loss.as_mut().ok_or(Error::Stale)?;
        let previous = l.proof.take().ok_or(Error::Stale)?;
        if evidence.gates.cards != l.cards.as_ref() || !same_files(l.last, evidence.cut.files) {
            return Err(Error::Stale);
        }
        Ok(previous)
    }

    fn valid(&self, now: u64) -> bool {
        self.loss
            .as_ref()
            .is_none_or(|l| now >= l.last.now_ns && now < l.until)
    }
}

/// A missing alias, even with no published bearer, is not loss of the PDN.
/// A changed lane, ambiguous setting, or registration loss is never a grant.
fn primary(files: files::Snapshot, session: bool) -> bool {
    files.explicit == Some(Slot::One)
        && files.selected == files.explicit
        && files.owner == files.explicit
        && files.owner == a22x_network_core::data_owner(files.lane, files.selected)
        && files.lane.is_some_and(|l| l.fail == 0)
        && files.mobile_enabled
        && files.radio_on
        && files.status.faults == [Some(0); 4]
        && files.status.state == Some(2)
        && matches!(files.status.registered, Some(8 | 12))
        && files
            .status
            .pdn
            .is_some_and(|pdn| pdn <= 5 && (pdn == 5) == session)
        && files.session.is_some() == session
        && files.session.is_none_or(|s| s.family().is_some())
}

fn same_files(last: files::Snapshot, next: files::Snapshot) -> bool {
    next.now_ns > last.now_ns && super::super::same_primary(last, next)
}

/// A successful owner response can have sat in libdbus while the NM name
/// moved. Verify the pinned unique destination again on the same connection.
fn same_nm(bus: &Connection, expected: &str) -> bool {
    const DBUS: &str = "org.freedesktop.DBus";
    expected.starts_with(':')
        && bus
            .with_proxy(DBUS, "/org/freedesktop/DBus", Duration::from_millis(100))
            .method_call::<(String,), _, _, _>(DBUS, "GetNameOwner", (super::nm::NM,))
            .is_ok_and(|(current,)| current == expected)
}

impl Controller {
    // nm::Client::apply starts with two asynchronous owner lookups. The
    // owner reply can advance to an activation or a final directed check
    // of the old active connection before deactivation. Park all matching
    // replies until the next live data turn. Signals are never postponed.
    pub(in crate::data) fn park_apply_reply(&mut self, msg: &Message) -> Result<bool> {
        if !matches!(
            msg.msg_type(),
            MessageType::MethodReturn | MessageType::Error
        ) || !self.awaiting(msg)
            || !self
                .flight
                .as_ref()
                .is_some_and(|f| matches!(f.stage, Stage::Applying))
        {
            return Ok(false);
        }
        if self.r1.parked.is_some() || self.r1.claim.is_none() {
            return Err(Error::Protocol);
        }
        self.r1.parked = Some(msg.duplicate().map_err(|_| Error::Aborted)?);
        Ok(true)
    }

    pub(in crate::data) fn settle_primary(
        &mut self,
        work: &mut Work,
        attempt: Attempt,
    ) -> Result<()> {
        let Some(claim) = self.r1.claim.take().filter(|c| c.attempt == attempt) else {
            work.io()?.data_unknown();
            return Err(Error::Aborted);
        };
        work.io()?.settle_home(claim)?;
        let released = self.r1.loss.as_ref().is_some_and(|l| {
            l.proof.is_some()
                && l.release.as_ref().is_some_and(|r| {
                    r.confirmed
                        && attempt.owner == r.op.binding
                        && attempt.matches_serial(r.op.serial)
                })
        });
        if !released {
            self.r1.revoke();
        }
        Ok(())
    }

    fn lost(&mut self, sample: Option<files::Snapshot>) {
        let Some((s, seal)) = sample.zip(self.r1.seal) else {
            self.foreground();
            return;
        };
        if self.pending().is_some()
            || self.r1.loss.is_some()
            || s.status.pdn != Some(0)
            || !primary(s, false)
            || !seal.current(s)
            || !self
                .grant
                .as_ref()
                .is_some_and(|g| g.revision == self.revision && !g.lost)
        {
            self.foreground();
            return;
        }
        let (Some(grant), Some(revision), Some(until)) = (
            self.grant.take(),
            self.revision.checked_add(1),
            s.now_ns.checked_add(LOST_WINDOW),
        ) else {
            self.foreground();
            return;
        };
        self.r1.loss = Some(Loss {
            proof: Some(grant.proof),
            release: None,
            cards: grant.cards,
            last: s,
            revision,
            until,
        });
    }

    fn next_mode(&self, view: View, now: u64) -> Result<Option<Mode>> {
        if let Some(f) = &self.flight {
            if f.cut.revision != self.revision || f.cut.primary != view {
                return Err(Error::Stale);
            }
            return Ok(Some(f.mode));
        }
        if view.config.connected() && view.state == 11 {
            return Ok(self
                .r1
                .watch_due((view.owner, self.revision), now)
                .then_some(Mode::Watch));
        }
        if !view.config.connected() && view.state == 8 && self.resumable(now) {
            return Ok(Some(Mode::Up));
        }
        if !view.config.connected()
            && view.state == 8
            && self.r1.may_release(self.revision, now)
            && self.saved.is_some()
        {
            return Ok(Some(Mode::Down));
        }
        Err(Error::WrongState)
    }

    // See D18 _nm_note_close. The decoder established the exact modem path,
    // Simple interface, member and single object-path argument. This is not
    // proof of release success. Only the original method return can be that.
    fn own_close(
        &mut self,
        owner: Binding,
        request: super::bearer::Request,
        sender: &str,
        now: u64,
    ) -> bool {
        let Some(loss) = &self.r1.loss else {
            return false;
        };
        let Some(release) = &loss.release else {
            return false;
        };
        let op = release.op;
        let issued = self.flight.as_ref().is_some_and(|f| {
            f.mode == Mode::Down
                && f.op == op
                && matches!(f.stage, Stage::Applying)
                && self.nm.release_dispatched(op)
                && self.attempt.is_some_and(|(active, attempt)| {
                    active == op
                        && attempt.owner == op.binding
                        && attempt.matches_serial(op.serial)
                        && self.r1.claim.is_some_and(|claim| claim.attempt == attempt)
                })
        });
        if owner != op.binding
            || owner.slot != Slot::One
            || self.bindings[0] != Some(owner)
            || request != super::bearer::Request::SimpleDisconnect(super::bearer::Target::All)
            || release.close_seen
            || !(issued || release.confirmed && self.flight.is_none() && loss.proof.is_some())
            || self.nm.owner() != Some(sender)
            || self.uncertain().is_some()
            || self.revision != loss.revision
            || !self.r1.valid(now)
            || loss.last.status.pdn != Some(0)
            || self
                .published
                .is_none_or(|v| v.owner != owner || v.config.connected())
        {
            return false;
        }
        if !self.note_close(super::net::Close {
            sender,
            connected: false,
            path: super::net::MODEMS[0],
            interface: crate::bus::SIMPLE,
            method: "Disconnect",
            argument: "/",
            revision: self.revision,
        }) {
            return false;
        }
        let Some(release) = self.r1.loss.as_mut().and_then(|l| l.release.as_mut()) else {
            return false;
        };
        release.close_seen = true;
        true
    }

    fn apply_owner(&self, bus: &Connection, op: Operation) -> bool {
        self.flight
            .as_ref()
            .filter(|f| f.op == op && f.mode != Mode::Watch && matches!(f.stage, Stage::Applying))
            .and_then(|f| f.proof.as_ref())
            .is_some_and(|proof| same_nm(bus, &proof.owner))
    }

    fn stop_release_read(&mut self) {
        let Some(f) = self.flight.as_mut().filter(|f| {
            f.mode == Mode::Down
                && matches!(
                    f.stage,
                    Stage::Inspect
                        | Stage::Choosing
                        | Stage::Queue
                        | Stage::Reading
                        | Stage::Ready(_)
                )
        }) else {
            return;
        };
        // Only the dedicated recovery reader is being cancelled. The MM
        // data service continues to monitor owner replacements and WWAN.
        // A directed action, including its owner preflight, cannot enter.
        let op = f.op;
        if self.nm.reset().is_some_and(
            |result| !matches!(result, super::nm::Completion::Failed { op: id, .. } if id == op),
        ) {
            self.foreground();
            return;
        }
        self.r1.retire_release(f, false);
        if self.failed(op, Error::Stale).is_err() {
            self.foreground();
        }
    }

    fn local_event(&mut self, u: &super::super::service::Update, sample: Option<files::Snapshot>) {
        if let Some(manager) = u.owner_changed {
            // D18 _nm_owner_changed clears _nm_seen as well as _nm_bound.
            // The public MM bearer may stay connected across a replacement
            // of NM, including release/reacquisition by the same sender.
            // A new watch still requires a current connected publication,
            // the new owner's WWAN evidence and an independent NM survey.
            self.foreground();
            self.r1.frame = None;
            if manager == super::nm::Manager::Network
                && self.uncertain().is_none()
                && self.r1.claim.is_none()
                && self.attempt.is_none()
                && self.update.is_none()
            {
                self.r1.watched = None;
                self.r1.reads = 0;
            }
        } else if u.forget_primary
            || u.settings_changed
            || u.wwan_enabled == Some(false)
            || !u.effects.is_empty()
        {
            self.foreground();
        } else if u.primary_down {
            self.lost(sample);
        } else if let Some(loss) = self.r1.loss.as_mut() {
            if sample.is_none_or(|s| !loss.advance(s)) {
                self.foreground();
            } else if loss.last.status.pdn != Some(0) {
                self.stop_release_read();
            }
        } else if let Some(seal) = self.r1.seal {
            if sample.is_none_or(|s| {
                !primary(s, s.status.pdn == Some(5))
                    || !seal.current(s)
                    || self.r1.inactive.as_ref().is_some_and(|prior| {
                        s.now_ns > prior.files.now_ns && !same_files(prior.files, s)
                    })
            }) {
                self.foreground();
            }
        }
    }
}

/// Both cards by their own records, or SIM1 with a slot next to it that is
/// known to have no usable card.
fn cards_known(ctx: &Context<'_>, pair: bool) -> bool {
    if pair {
        ctx.source.mode_witnesses(ctx.lines).is_some()
    } else {
        ctx.source.only_witness(Slot::One, ctx.lines).is_some()
    }
}

impl Data {
    pub(in crate::data) fn own_release_callback(
        &mut self,
        owner: Binding,
        request: super::bearer::Request,
        sender: &str,
        now: u64,
    ) -> bool {
        self.service.recovery_idle(owner, false)
            && self.sample.is_some_and(|s| {
                now.checked_sub(s.now_ns)
                    .is_some_and(|age| age < super::super::SAMPLE)
                    && self.recovery.r1.loss.as_ref().is_some_and(|l| s == l.last)
            })
            && self.recovery.own_close(owner, request, sender, now)
    }

    /// Only Manager can provide the committed views and the independent
    /// status of its requests, both SIM exports and mode inspection.
    pub(crate) fn recovery_frame(&mut self, views: Views, free: bool) {
        self.recovery.r1.frame = free.then_some(views);
    }

    pub(in crate::data) fn recovery_data_event(
        &mut self,
        work: &mut Work,
        u: &super::super::service::Update,
    ) -> Result<()> {
        self.recovery.local_event(u, self.sample);
        self.reconcile_recovery(work)
    }

    fn free(&self, work: &Work, ctx: &Context<'_>, owner: Binding, session: bool) -> bool {
        self.link.ready()
            && self.staged.is_none()
            && self.live.is_none()
            && self.directed.is_none()
            && self.request_confirm.is_none()
            && !self.resample
            && self.profiles.idle()
            && self.link.uncertain().is_none()
            && self.files.uncertain().is_none()
            && self.recovery.uncertain().is_none()
            && self.service.recovery_idle(owner, session)
            && ctx.primary_session == session
            && ctx.primary_exposed
            && ctx.policy.operational()
            && ctx.bus.channel().is_connected()
            && ctx.radio_on
            && !work.adapter_fixture()
            && work.profile_ready(ctx.core, &ctx.profile_turn).idle
            && work.completed.is_empty()
    }

    fn sample_recovery(
        &mut self,
        work: &mut Work,
        ctx: &Context<'_>,
        views: Views,
        owner: Binding,
    ) -> Result<files::Snapshot> {
        if !self.free(work, ctx, owner, ctx.primary_session)
            || !ctx.lines[0].is_some_and(|r| {
                r.packet == 2
                    && r.packet_code == Some(2)
                    && r.status == a22x_telephony::subscription::LineState::Home
            })
            || self.bindings != views.map(|v| v.map(|v| v.owner))
            || views[1].is_some_and(|v| v.config.connected())
            || views
                != Slot::ALL
                    .map(|s| self.view(ctx.core.line(s).owner, ctx.lines[s as usize]?.state()))
            || !cards_known(ctx, views[1].is_some())
        {
            return Err(Error::Stale);
        }
        let io = work.io()?;
        for b in self.bindings.into_iter().flatten() {
            io.confirm_line(b)?;
        }
        match self.recovery.r1.claim {
            Some(claim) => io.journal_home(claim)?,
            None => io.journal_idle()?,
        }
        let c = clock()?;
        let f = self
            .files
            .snapshot(c.boot_ns, c.monotonic_ns)
            .map_err(|_| Error::Stale)?;
        if !self.recovery.r1.valid(f.now_ns)
            || !primary(f, ctx.primary_session)
            || !ctx.primary_session && f.status.pdn != Some(0)
            || !same_files(self.sample.ok_or(Error::Stale)?, f)
        {
            return Err(Error::Stale);
        }
        Ok(f)
    }

    fn local_recovery<'a>(
        &mut self,
        work: &mut Work,
        ctx: &'a Context<'_>,
        views: Views,
        op: Operation,
    ) -> Result<(Evidence<'a>, Seal)> {
        let b = op.binding;
        if !ctx.policy.operational() || !ctx.switch_ready(work, b) {
            return Err(Error::Aborted);
        }
        ctx.policy
            .verify_writer(ctx.bus)
            .map_err(|_| Error::Aborted)?;
        let before = self.sample_recovery(work, ctx, views, b)?;
        let home = self.primary_home(b).ok_or(Error::Stale)?;
        let template = work.io()?.apn_control(b)?;
        let run_ns = ctx.source.epoch().ok_or(Error::Stale)?;
        if template.owner != b
            || template.run_ns != run_ns
            || !self
                .profile_apn(b, ctx.source, work)
                .is_some_and(|a| template.control.matches_apn(&a))
            || self.primary_home(b) != Some(home)
        {
            return Err(Error::Stale);
        }
        let after = self.sample_recovery(work, ctx, views, b)?;
        if !same_files(before, after) {
            return Err(Error::Stale);
        }
        let gates = Gates {
            revision: self.recovery.revision,
            run_ns,
            cards: ctx.source.recovery_cards().ok_or(Error::Stale)?,
            owns_name: true, // verified on the live MM bus above
            allowed: ctx.policy.operational(),
            session: ctx.primary_session,
            internet_held: self.service.primary_removed_ms().is_some(),
            mms_busy: !work.mms_idle(),
            idle: self.free(work, ctx, b, ctx.primary_session),
        };
        let observed = evidence(after, ctx.lines, ctx.core, views, gates)?;
        let seal = Seal {
            scope: observed.cut.scope,
            switches: after.lane.ok_or(Error::Stale)?.switches,
            home,
            template: template.revision,
        };
        Ok((observed, seal))
    }

    fn offer_directed(
        &mut self,
        work: &mut Work,
        ctx: &Context<'_>,
        views: Views,
        op: Operation,
        intent: super::nm::Intent,
    ) -> Result<()> {
        if intent.operation() != op
            || self.recovery.attempt.is_some()
            || self.recovery.r1.claim.is_some()
        {
            return Err(Error::Protocol);
        }
        let claim = work.io()?.reserve_home(op.binding, op.serial)?;
        self.recovery.r1.claim = Some(claim);
        // Applying only starts owner preflight. A failure returned here is
        // known to precede the directed call. Later failures use reset().
        let result = self
            .local_recovery(work, ctx, views, op)
            .and_then(|(e, seal)| {
                if !self.recovery.r1.accepts(seal) {
                    return Err(Error::Stale);
                }
                self.recovery
                    .apply(ctx.bus, &ctx.bus.unique_name(), clock()?.boot_ns, e, intent)
            });
        if result.is_err() {
            self.recovery.r1.claim = None;
            work.io()?.settle_home(claim)?;
            return result;
        }
        self.recovery.attempt = Some((op, claim.attempt));
        Ok(())
    }

    fn apply_reply(
        &mut self,
        work: &mut Work,
        ctx: &Context<'_>,
        views: Views,
        op: Operation,
        msg: Message,
    ) -> Result<()> {
        let (stored, attempt) = self.recovery.attempt.ok_or(Error::Stale)?;
        if stored != op
            || !attempt.matches_serial(op.serial)
            || self.recovery.r1.claim.is_none_or(|c| c.attempt != attempt)
            || !self.recovery.awaiting(&msg)
        {
            return Err(Error::Stale);
        }
        let (e, seal) = self.local_recovery(work, ctx, views, op)?;
        if !self.recovery.apply_owner(ctx.bus, op) {
            return Err(Error::Stale);
        }
        // The bus round trip above can outlive a permission. Check the
        // live lane and both cards after it, before dispatch can send.
        let current = self.sample_recovery(work, ctx, views, op.binding)?;
        let now = clock()?.boot_ns;
        if !same_files(e.cut.files, current)
            || !self.recovery.r1.accepts(seal)
            || !self.recovery.r1.valid(now)
            || !e.current(self.bindings, now)
        {
            return Err(Error::Stale);
        }
        self.recovery
            .flight
            .as_mut()
            .ok_or(Error::Stale)?
            .recheck(&e, self.recovery.now)?;
        self.recovery.dispatch(ctx.bus, now, &msg)
    }

    fn progress_recovery(
        &mut self,
        work: &mut Work,
        ctx: &Context<'_>,
        views: Views,
    ) -> Result<()> {
        let revision = self.recovery.publication(views[0])?;
        let view = views[0].ok_or(Error::Stale)?;
        let now = clock()?.boot_ns;
        let pending = self.recovery.pending();
        let owner = view.owner;
        let sample = self.sample.ok_or(Error::Stale)?;
        if !self.recovery.r1.valid(now) {
            return Err(Error::Stale);
        }
        if let Some(loss) = &self.recovery.r1.loss {
            if loss.revision != revision
                && !(view.config.connected() && revision.checked_add(1) == Some(loss.revision))
            {
                return Err(Error::Stale);
            }
        }
        if self.recovery.r1.loss.is_some() && pending.is_none() && primary(sample, false) {
            // While the modem is restarting, wait for a fresh PDN. A
            // release can only inspect the previous activation at PDN=0
            // after MM has published the actual withdrawal.
            if !self.resample
                && (!self.free(work, ctx, owner, false)
                    || self.primary_home(owner).is_none()
                    || work.io()?.journal_idle().is_err())
            {
                return Err(Error::Stale);
            }
            if self.resample
                || !self.recovery.r1.may_release(revision, now)
                || view.config.connected()
            {
                return Ok(());
            }
        }
        let Some(mode) = self.recovery.next_mode(view, now)? else {
            return Ok(());
        };
        let session = mode != Mode::Down;
        if !self.free(work, ctx, owner, session)
            || !primary(sample, session)
            || !session && sample.status.pdn != Some(0)
        {
            return Err(Error::InProgress);
        }
        let previous = if mode == Mode::Watch && pending.is_none() {
            if self.primary_home(owner).is_none() {
                return Err(Error::Stale);
            }
            // Spend the observation before local checks. A manual APN
            // mismatch cannot cause template reads on every poll.
            self.recovery
                .r1
                .start_watch((owner, revision), sample, now)?
        } else {
            None
        };
        let op = if let Some(op) = pending {
            if op.binding != owner {
                return Err(Error::Stale);
            }
            op
        } else {
            Operation {
                binding: owner,
                serial: work.next_serial()?,
            }
        };
        if let Some(msg) = self.recovery.r1.parked.take() {
            return self.apply_reply(work, ctx, views, op, msg);
        }
        if pending.is_none() {
            let (e, seal) = self.local_recovery(work, ctx, views, op)?;
            if mode == Mode::Watch && previous.is_none() {
                self.recovery.r1.seal = Some(seal);
            } else if !self.recovery.r1.accepts(seal) {
                return Err(Error::Stale);
            }
            self.recovery.automatic(op, clock()?.boot_ns, mode, e)?;
            if let Some(proof) = previous {
                // Choosing compares this binding before the second survey.
                self.recovery.flight.as_mut().ok_or(Error::Stale)?.proof = Some(proof);
            }
        } else if self.recovery.ready() == Some(op) {
            let (e, seal) = self.local_recovery(work, ctx, views, op)?;
            if !self.recovery.r1.accepts(seal) {
                return Err(Error::Stale);
            }
            match (mode, self.recovery.confirm(clock()?.boot_ns, e)?) {
                (Mode::Watch, None) => return Ok(()),
                (Mode::Up | Mode::Down, Some(intent)) => {
                    return self.offer_directed(work, ctx, views, op, intent)
                }
                _ => return Err(Error::Protocol),
            }
        } else {
            // Observe user-off and either card's withdrawal even during
            // settings enumeration. No mutable profile or fallback target.
            let f = self.sample_recovery(work, ctx, views, owner)?;
            if self.recovery.needs_files() {
                self.recovery.refresh_files(f, views)?;
            }
        }
        self.recovery
            .step(ctx.bus, &ctx.bus.unique_name(), clock()?.boot_ns)
    }

    pub(in crate::data) fn recover_primary(
        &mut self,
        work: &mut Work,
        ctx: &Context<'_>,
    ) -> Result<()> {
        let result = self
            .recovery
            .r1
            .frame
            .take()
            .ok_or(Error::Stale)
            .and_then(|views| self.progress_recovery(work, ctx, views));
        if result.is_err()
            && (self.recovery.r1.seal.is_some()
                || self.recovery.grant.is_some()
                || self.recovery.pending().is_some()
                || self.recovery.saved.is_some())
        {
            self.recovery.foreground();
        }
        self.reconcile_recovery(work)?;
        // Admission failure before an effect can abandon only this watch.
        // A faulted journal or unknown dispatch is terminal for the writer.
        work.io()?.ready()
    }
}

#[cfg(test)]
#[path = "recovery_r1_tests.rs"]
mod tests;
