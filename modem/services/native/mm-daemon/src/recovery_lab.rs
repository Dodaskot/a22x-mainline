//! Private fixture qualification on the MM owner's existing bus.
//! A confirmed Watch may admit one activation after an involuntary
//! primary PDN loss. Service and guest do not include this adapter.
use super::{
    clock, recovery, Admission, Connection, Controller, Error, Lines, Operation, Result, Slot,
    View, Work,
};
use crate::source::Source;
use a22x_network_core::Mode;
use a22x_telephony::backend::Backend;

pub(crate) struct Watch<'a> {
    pub core: &'a Backend,
    pub policy: &'a Admission,
    pub bus: &'a Connection,
    pub source: &'a Source,
    pub lines: Lines,
    pub views: [Option<View>; 2],
    pub idle: bool,
}

impl Controller {
    /// The caller still verifies admission and each live binding before
    /// writing the data marker. The marker may itself currently be off.
    #[allow(dead_code)]
    pub(crate) fn enable_idle(&self) -> bool {
        self.sample.is_some_and(|s| s.radio_on)
            && !self.resample
            && self.request_confirm.is_none()
            && self.staged.is_none()
            && self.live.is_none()
            && self.directed.is_none()
            && self.service.pending().is_none()
            && self.service.reply_serial().is_none()
            && self.service.uncertain().is_none()
            && self.recovery.pending().is_none()
            && self.recovery.uncertain().is_none()
            && self.link.uncertain().is_none()
            && self.files.uncertain().is_none()
            && self.profiles.idle()
            && Slot::ALL
                .into_iter()
                .all(|slot| !self.service.bearer().connected(slot))
    }

    pub(crate) fn watch(&mut self, work: &mut Work, w: Watch<'_>) -> Result<()> {
        let revision = self.recovery.publication(w.views[0])?;
        let Some(view) = w.views[0] else {
            self.watched = None;
            self.recovery.foreground();
            return self.reconcile_recovery(work);
        };
        let pending = self.recovery.pending();
        let now = clock()?.boot_ns;
        let mode = if view.config.connected() && view.state == 11 {
            if pending.is_none() && self.watched == Some(view.owner) {
                return Ok(());
            }
            Mode::Watch
        } else {
            self.watched = None;
            if view.state != 8
                || view.config.connected()
                || pending.is_none() && !self.recovery.resumable(now)
            {
                self.recovery.foreground();
                return self.reconcile_recovery(work);
            }
            // No activation while the PDN is absent. Only the original
            // primary-down notification can arm this finite wait.
            if pending.is_none()
                && self.sample.is_some_and(|s| {
                    s.selected == Some(Slot::One)
                        && s.radio_on
                        && s.mobile_enabled
                        && s.lane
                            .is_some_and(|l| l.slot == Slot::One && l.want == 0 && l.fail == 0)
                        && (s.status.pdn != Some(5) || s.session.is_none())
                })
            {
                return Ok(());
            }
            Mode::Up
        };
        if !self.exclusive(work, &w) || pending.is_some_and(|p| p.binding != view.owner) {
            self.recovery.foreground();
            return self.reconcile_recovery(work);
        }
        if pending.is_none() || self.recovery.ready().is_some() {
            let op = if let Some(op) = pending {
                op
            } else {
                if mode == Mode::Watch {
                    self.watched = Some(view.owner);
                }
                Operation {
                    binding: view.owner,
                    serial: work.next_serial()?,
                }
            };
            if self.read_watch(work, &w, op, revision, mode).is_err() {
                self.recovery.foreground();
                self.reconcile_recovery(work)?;
                // A failed journal write or settlement must stop this owner.
                work.io()?.ready()?;
                println!("WATCH_REFUSED");
                return Ok(());
            }
        }
        if self.recovery.needs_files() {
            let checked = self
                .mode_snapshot(true)
                .map_err(|_| Error::Stale)
                .and_then(|files| self.recovery.refresh_files(files, w.views));
            if checked.is_err() {
                self.recovery.foreground();
                return self.reconcile_recovery(work);
            }
        }
        if self.recovery.pending().is_some()
            && self
                .recovery
                .step(w.bus, &w.bus.unique_name(), clock()?.boot_ns)
                .is_err()
        {
            self.recovery.foreground();
        }
        self.reconcile_recovery(work)
    }

    fn exclusive(&self, work: &mut Work, w: &Watch<'_>) -> bool {
        w.idle
            && work.adapter_fixture()
            && self.staged.is_none()
            && self.live.is_none()
            && self.directed.is_none()
            && self.request_confirm.is_none()
            && self.service.pending().is_none()
            && self.service.reply_serial().is_none()
            && self.service.uncertain().is_none()
            && self.link.uncertain().is_none()
            && self.files.uncertain().is_none()
            && self.profiles.idle()
            && work.profile_idle(w.core)
            && work.io().is_ok_and(|io| io.ready().is_ok())
    }

    /// Re-read both physical witnesses and the HOME-derived APN at each
    /// boundary. No inferred slots, APN strings or mutable settings escape.
    fn local<'a>(
        &mut self,
        work: &mut Work,
        w: &'a Watch<'_>,
        op: Operation,
        revision: u64,
    ) -> Result<recovery::Evidence<'a>> {
        let views =
            Slot::ALL.map(|s| self.view(w.core.line(s).owner, w.lines[s as usize]?.state()));
        if !self.exclusive(work, w)
            || views != w.views
            || views[0].is_none_or(|v| v.owner != op.binding)
            || w.source.mode_witnesses(w.lines).is_none()
        {
            return Err(Error::Stale);
        }
        w.policy.verify_writer(w.bus).map_err(|_| Error::Aborted)?;
        for binding in self.bindings {
            work.io()?.confirm_line(binding.ok_or(Error::Stale)?)?;
        }
        if self
            .profiles
            .checked_apn(op.binding, w.source, work)
            .is_none()
        {
            return Err(Error::WrongState);
        }
        let f = self.mode_snapshot(true).map_err(|_| Error::Stale)?;
        if f.status.state != Some(2) || f.owner != Some(Slot::One) {
            return Err(Error::WrongState);
        }
        let gates = recovery::Gates {
            revision,
            run_ns: w.source.epoch().ok_or(Error::Stale)?,
            cards: w.source.recovery_cards().ok_or(Error::Stale)?,
            owns_name: true, // verified above on the existing connection
            allowed: work.adapter_fixture(),
            session: f.session.is_some() && f.status.pdn == Some(5),
            internet_held: self.service.bearer().connected(Slot::Two),
            mms_busy: !work.mms_idle(),
            idle: w.idle,
        };
        recovery::evidence(f, w.lines, w.core, views, gates)
    }

    fn read_watch(
        &mut self,
        work: &mut Work,
        w: &Watch<'_>,
        op: Operation,
        revision: u64,
        mode: Mode,
    ) -> Result<()> {
        let observed = self.local(work, w, op, revision)?;
        let now = clock()?.boot_ns;
        if self.recovery.ready().is_none() {
            return self.recovery.automatic(op, now, mode, observed);
        }
        let Some(intent) = self.recovery.confirm(now, observed)? else {
            if mode != Mode::Watch {
                return Err(Error::Protocol);
            }
            println!("WATCH_CONFIRMED");
            return Ok(());
        };
        if mode != Mode::Up || intent.operation() != op || self.recovery.attempt.is_some() {
            return Err(Error::Protocol);
        }
        let attempt = work.io()?.reserve_op(
            op.binding,
            op.serial,
            0,
            crate::transport::OpKind::RecoveryLab,
        )?;
        let result = self.local(work, w, op, revision).and_then(|next| {
            self.recovery
                .apply(w.bus, &w.bus.unique_name(), clock()?.boot_ns, next, intent)
        });
        if let Err(e) = result {
            // apply() returned before dispatch. The policy cannot grant a retry.
            work.io()?.settle(attempt)?;
            return Err(e);
        }
        self.recovery.attempt = Some((op, attempt));
        Ok(())
    }
}
