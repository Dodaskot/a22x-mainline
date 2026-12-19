// SPDX-License-Identifier: GPL-2.0-or-later
//! 5G belongs to the SIM which carries the data, the other one stays on LTE.
//! One change per modem run and lane switch, in D18's fixed order. Only fresh
//! n086 receipts prove a mode, never a successful write. The two receipts form
//! one proof. A change in either owner, lane or receipt withdraws both values.
#[path = "mode_plan.rs"]
mod plan;
#[cfg(test)]
#[path = "modes_tests.rs"]
mod tests;

use crate::{
    admission::Admission,
    data,
    engine::Work,
    nodes::Node,
    source::{Lines, Source},
    transport::Output,
};
use a22x_data_files::Session;
use a22x_mode_control::{packet, Action, Snapshot, Submit};
use a22x_n084_io::{clock, Delivery, Networks};
use a22x_network_core::dds::{
    executor::{Authorization, Recovery, Report},
    Stop,
};
use a22x_radio_core::modes::{
    n086::{Kind, Phase, Record, FRESH_NS},
    Pair,
};
use a22x_telephony::{backend::Backend, subscription::Slot};
use dbus::blocking::Connection;
use plan::{step, Plan, Request};
use std::time::Duration;

pub type Values = [Pair; 2];
const PROBE_INTERVAL: u64 = 150_000_000;
/// D18's limit for the whole change.
const APPLY_NS: u64 = 16_000_000_000;

pub struct Context<'a> {
    pub bus: &'a Connection,
    pub policy: &'a Admission,
    pub backend: &'a Backend,
    pub source: &'a Source,
    pub lines: Lines,
    pub data: &'a mut data::Controller,
}

/// The mode library validates the CP records. The owner additionally tracks
/// the primary event counter and data session on both sides of each request.
struct Capture {
    snapshot: Snapshot,
    rows: [Record; 2],
    primary_event: u32,
    session: Session,
}

impl Capture {
    fn same_owner(&self, new: &Self) -> bool {
        let mut scope = self.snapshot.scope;
        if scope.now_ns > new.snapshot.scope.now_ns {
            return false;
        }
        scope.now_ns = new.snapshot.scope.now_ns;
        scope == new.snapshot.scope
            && self.primary_event == new.primary_event
            && self.snapshot.witness == new.snapshot.witness
            && self.session == new.session
    }

    fn exact(&self, new: &Self) -> bool {
        self.same_owner(new) && self.snapshot.raw == new.snapshot.raw
    }

    fn retained(&self, new: &Self) -> bool {
        self.same_owner(new)
            && self.rows.iter().zip(new.rows).all(|(&old, row)| {
                // n086 can hide the value when the readback ages. Only that
                // precise transition of the previously verified reply is benign.
                old == row
                    || (new.snapshot.scope.now_ns.saturating_sub(old.sent_ns) > FRESH_NS
                        && row
                            == Record {
                                phase: Phase::Expired,
                                value: None,
                                ..old
                            })
            })
    }

    /// Exactly the next step of the fixed order. Only a granted change may
    /// pass the first two steps, and a renewed owner may only read.
    fn accepts(&self, intent: &Submit, writes: u8, policy: Policy) -> bool {
        let scope = self.snapshot.scope;
        let Some(selected) = scope.selected else {
            return false;
        };
        let (granted, last) = match policy {
            Policy::Read => (Authorization::Inspect, 2),
            Policy::Apply => (Authorization::Apply, 8),
            Policy::Settle => (Authorization::Inspect, 8),
        };
        scope.authorization == granted
            && (policy != Policy::Settle || writes >= 6)
            && intent.serial == scope.serial
            && intent.previous_ids == self.rows.map(|r| r.id)
            && writes < last
            && intent.ordinal == writes + 1
            && step(selected, intent.ordinal) == Some((intent.line, intent.action))
            && (policy == Policy::Apply || intent.action == Action::Get)
    }

    /// Giving 5G to the data SIM can register it anew. Its owner then has the
    /// next generation, while everything else is the same.
    fn renews(&self, new: &Self) -> bool {
        let old = &self.snapshot;
        let Some(i) = old.scope.selected.map(|s| s as usize) else {
            return false;
        };
        let mut scope = old.scope;
        scope.cards[i].generation += 1;
        scope.authorization = Authorization::Inspect;
        scope.now_ns = new.snapshot.scope.now_ns;
        let mut witness = old.witness;
        witness[i].owner = scope.cards[i];
        scope.now_ns >= old.scope.now_ns
            && scope == new.snapshot.scope
            && witness == new.snapshot.witness
            && self.primary_event == new.primary_event
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Policy {
    /// Only look at the pair which is already in place.
    Read,
    Apply,
    /// After the last write under a renewed owner.
    Settle,
}

impl Policy {
    fn grant(self) -> &'static str {
        if self == Self::Apply {
            "apply"
        } else {
            "read"
        }
    }
}

impl Context<'_> {
    fn sample(&mut self, work: &Work, serial: u64, idle: bool, policy: Policy) -> Option<Capture> {
        let run = self.source.epoch()?;
        let cards = Slot::ALL.map(|s| self.backend.line(s).owner);
        if cards
            .iter()
            .any(|b| work.flags(*b) & if idle { 63 } else { 7 } != 7)
            || (idle && !work.profile_idle(self.backend))
            || Slot::ALL
                .iter()
                .any(|&s| !self.backend.line(s).state.unlocked())
        {
            return None;
        }
        self.policy.profile.mode_preference().ok()?;
        let first = self.source.mode_witnesses(self.lines)?;
        let observed = self.data.mode_evidence(idle)?;
        let session = observed.session?;
        let lane = observed.lane?;
        let nodes = &self.source.nodes;
        let dual = nodes.read(Node::Dual).ok()?;
        let rows = [
            nodes.read(Node::ModeOne).ok()?,
            nodes.read(Node::ModeTwo).ok()?,
        ];
        if nodes.read(Node::Dual).ok()? != dual || self.source.mode_witnesses(self.lines)? != first
        {
            return None;
        }
        let now = clock().ok()?;
        let mut input = format!(
            "mode1 {} {serial} {run} {} 30 {} {} {} peer-down\nlane={} phase={} want={} step={} fail={} switches={}\n",
            std::process::id(), lane.slot.number(), policy.grant(), cards[0].generation, cards[1].generation,
            lane.slot as usize, lane.phase, lane.want,lane.step,lane.fail,lane.switches
        ).into_bytes();
        for part in [&dual, &rows[0], &rows[1]] {
            input.extend_from_slice(part);
        }
        let snapshot = packet::decode(&input, now.boot_ns, now.monotonic_ns)?;
        let secondary = snapshot.witness[1];
        if (secondary.run_ns, secondary.card_epoch, secondary.card_event)
            != (first.1.run_ns, first.1.epoch, first.1.card_event)
            || snapshot.scope.cards != cards
            || snapshot.scope.lane != lane
            || (snapshot.scope.authorization == Authorization::Apply) != (policy == Policy::Apply)
        {
            return None;
        }
        let parsed = [Record::parse(&rows[0]).ok()?, Record::parse(&rows[1]).ok()?];
        Some(Capture {
            snapshot,
            rows: parsed,
            primary_event: first.0,
            session,
        })
    }

    /// Recheck both the selected owner and the complete boundary after the
    /// durable reservation. No result path ever resubmits an intent.
    fn submit(
        &mut self,
        work: &mut Work,
        last: &Capture,
        intent: Submit,
        until: u64,
        policy: Policy,
    ) -> crate::Result<bool> {
        let cards = last.snapshot.scope.cards;
        let binding = cards[intent.line as usize];
        self.policy
            .current(self.bus)
            .map_err(|_| "mode authority")?;
        let io = work.io().map_err(|_| "mode transport")?;
        if cards.iter().any(|&b| io.confirm_line(b).is_err()) {
            return Ok(false);
        }
        let marker = io
            .reserve(binding, intent.serial, intent.ordinal)
            .map_err(|_| "mode journal")?;
        let current = self.sample(work, intent.serial, true, policy);
        let io = work.io().map_err(|_| "mode transport")?;
        let handed = if current
            .is_some_and(|new| new.snapshot.scope.now_ns < until && last.exact(&new))
            && cards.iter().all(|&b| io.confirm_line(b).is_ok())
        {
            let request = match intent.action {
                Action::Get => Output::ModeGet,
                Action::LowerToLte => Output::ModeSet(Networks::Upto4g),
                Action::AllowNr => Output::ModeSet(Networks::Upto5g),
            };
            match io.write(marker, request, until) {
                Ok(Delivery::Written) => true,
                Ok(Delivery::Unknown) => return Err("unconfirmed mode request".into()),
                Err(_) => false,
            }
        } else {
            false
        };
        // This records local handoff only. The per-lane claim survives
        // handoff, late replies, shutdown and subsequent process starts.
        io.settle(marker).map_err(|_| "mode journal completion")?;
        Ok(handed)
    }
}

struct Inspect {
    plan: Plan,
    deadline: u64,
    writes: u8,
    last: Capture,
    policy: Policy,
    /// The plan waits for a whole sample until this time.
    reading: Option<u64>,
}

struct Proof {
    policy: Policy,
    sample: Capture,
    values: Values,
}

impl Inspect {
    fn finish(self, report: Report, now: Capture) -> Option<Proof> {
        let [Some(a), Some(b)] = report.verified else {
            return None;
        };
        let (writes, stopped) = match (self.policy, report.stop) {
            (Policy::Apply, Stop::Complete) => (8, true),
            (Policy::Settle, Stop::AlreadyCorrect) => (8, true),
            (Policy::Settle, _) => (8, false),
            (_, stop) => (
                2,
                matches!(
                    stop,
                    Stop::AlreadyCorrect | Stop::BothLte | Stop::OtherModes | Stop::Policy
                ),
            ),
        };
        if self.writes != writes
            || !stopped
            || !self.last.exact(&now)
            || report.recovery != Recovery::None
            || now.snapshot.scope.now_ns >= self.deadline
            || now.rows.iter().any(|r| {
                r.kind != Kind::Get
                    || r.phase != Phase::Reply
                    || now.snapshot.scope.now_ns.saturating_sub(r.sent_ns) > FRESH_NS
            })
        {
            return None;
        }
        Some(Proof {
            policy: self.policy,
            sample: now,
            values: [a, b],
        })
    }
}

#[derive(Default)]
pub struct Controller {
    /// Last run and lane switch with a change, and with a later reading.
    applied: Option<(u64, u64)>,
    spent: Option<(u64, u64)>,
    inspect: Option<Inspect>,
    proved: Option<Proof>,
    chosen: Values,
    next: u64,
}

impl Controller {
    #[cfg(feature = "service")]
    pub(crate) fn idle(&self) -> bool {
        self.inspect.is_none()
    }

    pub fn values(&self) -> Values {
        self.proved
            .as_ref()
            .map_or(self.chosen, |proof| proof.values)
    }

    /// A choice of the user. As in D18 it shows at once. 5G for one SIM is
    /// left to the proven pair, which also has to lower the other SIM.
    #[cfg(feature = "service")]
    pub(crate) fn choose(&mut self, slot: Slot, mask: u32) {
        self.invalidate();
        self.chosen = [(0, 0); 2];
        if mask != 30 {
            self.chosen[slot as usize] = (mask, 0);
        }
        // A wider choice may need the pair again, and a narrower one ends it.
        self.applied = None;
        self.spent = None;
    }

    pub fn invalidate(&mut self) {
        self.inspect = None;
        self.proved = None;
    }

    pub fn wait(&self, upper: Duration) -> Duration {
        if self.inspect.is_some() {
            upper.min(Duration::from_millis(8))
        } else {
            upper
        }
    }

    pub fn poll(&mut self, mut ctx: Context<'_>, work: &mut Work) -> crate::Result<()> {
        let now = clock().map_err(|_| "mode clock")?.boot_ns;
        if let Some(mut pending) = self.inspect.take() {
            if now >= pending.deadline {
                return Ok(());
            }
            let serial = pending.last.snapshot.scope.serial;
            let request = match pending.reading.take() {
                Some(until) => Some(Request::Read(until)),
                None => pending.plan.next(),
            };
            match request {
                None => (),
                Some(Request::Read(until)) => {
                    // After the last write the SIM may be between two
                    // registrations. Wait for it, but never repeat a command.
                    let waiting = pending.policy == Policy::Apply && pending.writes > 2;
                    let mut cut = ctx.sample(work, serial, true, pending.policy);
                    if pending.policy == Policy::Apply
                        && pending.writes == 6
                        && !cut.as_ref().is_some_and(|c| pending.last.same_owner(c))
                    {
                        let renewed = ctx
                            .sample(work, serial, true, Policy::Settle)
                            .filter(|c| pending.last.renews(c));
                        if renewed.is_some() {
                            pending.policy = Policy::Settle;
                        }
                        cut = renewed;
                    }
                    let Some(cut) = cut else {
                        if waiting && now < until.min(pending.deadline) {
                            pending.reading = Some(until);
                            self.inspect = Some(pending);
                        }
                        return Ok(());
                    };
                    let renewed = pending.policy == Policy::Settle && pending.writes == 6;
                    if !(renewed || pending.last.same_owner(&cut))
                        || cut.snapshot.scope.now_ns >= until.min(pending.deadline)
                        || !pending.plan.sample(cut.snapshot.clone())
                    {
                        return Ok(());
                    }
                    pending.last = cut;
                }
                Some(Request::Send(intent, until)) => {
                    let policy = pending.policy;
                    if !pending.last.accepts(&intent, pending.writes, policy)
                        || !ctx.submit(
                            work,
                            &pending.last,
                            intent,
                            until.min(pending.deadline),
                            policy,
                        )?
                        || !pending.plan.submitted()
                    {
                        return Ok(());
                    }
                    pending.writes += 1;
                }
                Some(Request::End(report)) => {
                    if let Some(report) = report {
                        ctx.policy
                            .verify(ctx.bus)
                            .map_err(|_| "mode publication authority")?;
                        #[cfg(not(test))]
                        eprintln!(
                            "a22x-modemd: networks {:?} after {} steps",
                            report.stop, pending.writes
                        );
                        self.proved = ctx
                            .sample(work, serial, true, pending.policy)
                            .and_then(|cut| pending.finish(report, cut));
                    }
                    return Ok(());
                }
            }
            self.inspect = Some(pending);
            return Ok(());
        }
        if now < self.next {
            return Ok(());
        }
        self.next = now.saturating_add(PROBE_INTERVAL);
        if let Some(proof) = &self.proved {
            let serial = proof.sample.snapshot.scope.serial;
            if !ctx
                .sample(work, serial, false, proof.policy)
                .is_some_and(|sample| proof.sample.retained(&sample))
            {
                self.invalidate();
            }
            return Ok(());
        }
        // The preliminary reading has no authority to write. Acquire one
        // global serial only when both records and the selection are ready.
        let Some(mut first) = ctx.sample(work, 1, true, Policy::Apply) else {
            return Ok(());
        };
        let scope = &mut first.snapshot.scope;
        let key = (scope.boot, scope.lane.switches);
        let done = |last: Option<(u64, u64)>| {
            last.is_some_and(|(run, switches)| run == key.0 && key.1 <= switches)
        };
        if done(self.applied) && done(self.spent) {
            return Ok(());
        }
        ctx.policy.current(ctx.bus).map_err(|_| "mode admission")?;
        let io = work.io().map_err(|_| "mode owner")?;
        if io.ready().is_err() || scope.cards.iter().any(|&b| io.confirm_line(b).is_err()) {
            return Ok(());
        }
        // One change first. Later only one more look at the result, also when
        // an earlier MM process made the change.
        let profile = &ctx.policy.profile;
        let policy = if !done(self.applied) {
            self.applied = Some(key);
            if profile.claim_mode_apply(key.0, key.1).is_err() {
                return Ok(());
            }
            Policy::Apply
        } else {
            self.spent = Some(key);
            if profile.claim_mode_read(key.0, key.1).is_err() {
                return Ok(());
            }
            scope.authorization = Authorization::Inspect;
            Policy::Read
        };
        scope.serial = work.next_serial().map_err(|_| "mode serial")?;
        let deadline = now.saturating_add(if policy == Policy::Apply {
            APPLY_NS
        } else {
            FRESH_NS
        });
        if let Some(plan) = Plan::spawn(deadline) {
            self.inspect = Some(Inspect {
                plan,
                deadline,
                writes: 0,
                last: first,
                policy,
                reading: None,
            });
        }
        Ok(())
    }
}
