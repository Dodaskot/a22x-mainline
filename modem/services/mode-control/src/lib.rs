// SPDX-License-Identifier: GPL-2.0-or-later
//! One explicit, bounded DDS preference change owned by the active modem service.
//! The caller owns its exclusive serial, policy, journal and transport. All results
//! come from independent n086 receipts, never from successful writes.
#![forbid(unsafe_code)]
use a22x_network_core::{
    dds::{
        executor::{
            cap_initial, execute, execute_selected, limit_selected, release_previous,
            Authorization, Owner, Preference, Proof, Report, Scope, SetFailure,
        },
        Change, Mode, Step, Stop, LTE, NR,
    },
    Binding, Slot,
};
use a22x_radio_core::modes::{
    n086::{AuthorizedSet, Boundary, Kind, Phase, Record, Sample, Witness, FRESH_NS},
    Modes,
};
pub mod packet;
mod peer;
pub use peer::serve;

/// One freshly validated pair. The owner checks that no other operation can
/// claim the authority or the command endpoint between authorization and send.
#[derive(Clone)]
pub struct Snapshot {
    pub scope: Scope,
    pub witness: [Witness; 2],
    pub raw: [Vec<u8>; 2],
}

impl Snapshot {
    fn parse(&self) -> Option<[Record; 2]> {
        let r = [
            Record::parse(&self.raw[0]).ok()?,
            Record::parse(&self.raw[1]).ok()?,
        ];
        for (i, row) in r.iter().enumerate() {
            let w = self.witness[i];
            if w.owner != self.scope.cards[i]
                || w.owner.slot as usize != i
                || w.owner.slot != row.slot
                || self.scope.boot != w.run_ns
                || (w.run_ns, w.card_epoch, w.card_event)
                    != (row.run_ns, row.card_epoch, row.card_event)
                || row.faults != 0
                || row.active_ns > self.scope.now_ns
                || row.received_ns > self.scope.now_ns
                || row.sent_ns > self.scope.now_ns
            {
                return None;
            }
        }
        Some(r)
    }

    /// Preflight for the owner before spending a per-switch claim. A
    /// previous SET, including an expired ACK, is never a starting point.
    /// The plan repeats this check on its own first fresh observation.
    pub fn can_start(&self, deadline: u64) -> bool {
        self.start_rows(deadline).is_some()
    }

    /// Strict subset of can_start. A GET, even an expired one, means the
    /// initial mode pass no longer owns these records.
    pub fn clean_boot(&self, deadline: u64) -> bool {
        self.scope
            .selected
            .is_some_and(|s| self.scope.first_lane(s))
            && self.start_rows(deadline).is_some_and(empty_pair)
    }

    fn start_rows(&self, deadline: u64) -> Option<[Record; 2]> {
        let scope = self.scope;
        if scope.now_ns >= deadline
            || scope.now_ns == 0
            || scope.foreign_pending
            || scope.authorization == Authorization::Denied
        {
            return None;
        }
        scope.selected?;
        let rows = self.parse()?;
        for row in rows {
            usable_boundary(row, scope.now_ns)?;
            if row.id > 0 && row.seq == u8::MAX {
                return None;
            }
        }
        Some(rows)
    }

    fn sample(&self, i: usize) -> Sample<'_> {
        Sample {
            witness: self.witness[i],
            line: &self.raw[i],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Get,
    LowerToLte,
    AllowNr,
}

/// Single-use submission. It cannot represent a dial, text message or arbitrary command.
#[derive(Debug)]
pub struct Submit {
    pub line: Slot,
    pub action: Action,
    pub previous_ids: [u64; 2],
    pub serial: u64,
    pub ordinal: u8,
}

pub trait Port {
    /// Passive observations only. A transient read may be waited out within
    /// the deadline, never by repeating an operation.
    fn read(&mut self, until: u64) -> Option<Snapshot>;
    /// Consume the intent once. Absence of proof stops the entire operation.
    fn send(&mut self, intent: Submit, until: u64) -> Option<()>;
    /// Passive timer. Any source discontinuity terminates the current plan.
    fn delay(&mut self, until: u64) -> Option<()>;
}

fn empty_pair(rows: [Record; 2]) -> bool {
    rows.iter()
        .all(|r| r.kind == Kind::None && r.phase == Phase::None && r.id == 0)
}

struct Session<'a, P> {
    initial_cap: bool,
    port: &'a mut P,
    base: Snapshot,
    rows: [Record; 2],
    modes: [Modes; 2],
    pending: [Option<u64>; 2],
    seen: [[bool; 255]; 2],
    ordinal: u8,
    // At most one terminal, read-only inspection after a confirmed NR write.
    // A changed generation never inherits the previous authority to change modes.
    renewed: Option<Snapshot>,
    inspect_ack: Option<Slot>,
}

fn proof(binding: Binding, row: Record, mode: Mode) -> Proof {
    Proof {
        binding,
        run_ns: row.run_ns,
        id: row.id,
        sent_ns: row.sent_ns,
        received_ns: row.received_ns,
        mode,
    }
}

fn usable_boundary(row: Record, now: u64) -> Option<Boundary> {
    match (row.phase, row.kind) {
        (Phase::None, Kind::None) if row.id == 0 => Some(Boundary::InitialOrGet),
        (Phase::Reply, Kind::Get)
            if row.id > 0
                && row.sent_ns > 0
                && row.sent_ns <= row.active_ns
                && row.active_ns < row.received_ns
                && row.received_ns <= now
                && now - row.sent_ns <= FRESH_NS =>
        {
            Some(Boundary::InitialOrGet)
        }
        (Phase::Expired, Kind::Get)
            if row.id > 0
                && row.sent_ns > 0
                && row.sent_ns <= row.active_ns
                && row.active_ns < row.received_ns
                && row.received_ns <= now
                && now - row.sent_ns > FRESH_NS =>
        {
            Some(Boundary::AuthorizedExpiredGet)
        }
        _ => None,
    }
}

impl<P: Port> Session<'_, P> {
    fn renewed_ack(&self, cut: &Snapshot, rows: [Record; 2], sent: bool) -> Option<()> {
        let mut scope = self.base.scope;
        let i = scope.selected? as usize;
        let other = 1 - i;
        if !matches!(self.ordinal, 3 | 6)
            || scope.authorization != Authorization::Apply
            || self.pending[other].is_some()
            || self.rows[other] != rows[other]
            || rows[other].kind != Kind::Get
            || rows[other].phase != Phase::Reply
            || rows[other].value != Some(11)
            || rows[other].sent_ns == 0
            || cut.scope.now_ns.checked_sub(rows[other].sent_ns)? > FRESH_NS
        {
            return None;
        }
        // Only a single generation change on the selected slot. Owner, run,
        // insertion witnesses, lane, serial, preference and peer must all match.
        scope.authorization = Authorization::Inspect;
        scope.cards[i].generation = scope.cards[i].generation.checked_add(1)?;
        scope.now_ns = cut.scope.now_ns;
        let mut witness = self.base.witness;
        witness[i].owner = scope.cards[i];
        if cut.scope != scope || cut.witness != witness {
            return None;
        }
        let ack = rows[i];
        if ack.kind != Kind::Set
            || ack.phase != Phase::Reply
            || ack.requested != 75
            || ack.value != Some(0x8000)
            || ack.sent_ns == 0
            || ack.sent_ns > ack.active_ns
            || ack.active_ns >= ack.received_ns
            || ack.sent_ns <= rows[other].received_ns
            || scope.now_ns.checked_sub(ack.sent_ns)? > FRESH_NS
        {
            return None;
        }
        if self.pending[i] == Some(scope.serial) {
            return (ack == self.rows[i]).then_some(());
        }
        let old = self.rows[i];
        (sent
            && self.pending[i].is_none()
            && old.kind == Kind::Get
            && old.phase == Phase::Reply
            && old.value == Some(11)
            && old.id.checked_add(1)? == ack.id
            && ack.sent_ns >= self.base.scope.now_ns
            && ack.sent_ns > old.received_ns
            && !*self.seen[i].get(usize::from(ack.seq))?)
        .then_some(())
    }

    fn observation(
        &mut self,
        until: u64,
        nr_sent: bool,
        started: Option<(u64, u8)>,
        last: u64,
    ) -> Option<(Snapshot, [Record; 2])> {
        if self.renewed.is_some() {
            return None;
        }
        let cut = self.port.read(until)?;
        let mut baseline = self.base.scope;
        if cut.scope.now_ns < baseline.now_ns.max(last)
            || cut.scope.now_ns >= until
            || cut.scope.foreign_pending
        {
            return None;
        }
        baseline.now_ns = cut.scope.now_ns;
        let rows = cut.parse()?;
        if baseline != cut.scope || cut.witness != self.base.witness {
            self.renewed_ack(&cut, rows, nr_sent)?;
            let ack = rows[baseline.selected? as usize];
            if started.is_some_and(|s| s != (ack.sent_ns, ack.seq)) {
                return None;
            }
            self.renewed = Some(cut);
            return None;
        }
        Some((cut, rows))
    }

    fn single(&mut self, b: Binding, action: Action, until: u64) -> Option<(Snapshot, Record)> {
        let i = b.slot as usize;
        let prev = self.rows[i];
        let now = self.base.scope.now_ns;
        let next = prev.id.checked_add(1).filter(|v| *v != u64::MAX)?;
        self.ordinal = self.ordinal.checked_add(1)?;
        if self.ordinal > 8 || now >= until || self.base.scope.cards[i] != b {
            return None;
        }
        let (kind, requested) = match action {
            Action::Get => (Kind::Get, 0),
            Action::LowerToLte => (Kind::Set, 11),
            Action::AllowNr => (Kind::Set, 75),
        };
        let request = Submit {
            line: b.slot,
            action,
            previous_ids: self.rows.map(|r| r.id),
            serial: self.base.scope.serial,
            ordinal: self.ordinal,
        };
        self.port.send(request, until)?;
        let mut started = None;
        let mut last_time = now;
        // Independent iteration bound also protects a broken owner clock.
        for _ in 0..384 {
            let (after, rows) =
                self.observation(until, action == Action::AllowNr, started, last_time)?;
            if after.scope.now_ns < last_time || rows[1 - i] != self.rows[1 - i] {
                return None;
            }
            last_time = after.scope.now_ns;
            let row = rows[i];
            if row != prev {
                if row.id != next
                    || row.kind != kind
                    || row.requested != requested
                    || row.sent_ns < now
                    || row.sent_ns <= prev.received_ns
                    || self.seen[i].get(usize::from(row.seq)).copied() != Some(false)
                {
                    return None;
                }
                let identity = (row.sent_ns, row.seq);
                if started.is_some_and(|earlier| earlier != identity) {
                    return None;
                }
                started = Some(identity);
                match row.phase {
                    Phase::Reply => {
                        self.seen[i][usize::from(row.seq)] = true;
                        self.rows = rows;
                        return Some((after, row));
                    }
                    Phase::Wait | Phase::Unconfirmed => (),
                    _ => return None,
                }
            } else if started.is_some() {
                return None;
            }
            self.port.delay(until)?;
        }
        None
    }
}

impl<P: Port> Owner for Session<'_, P> {
    fn snapshot(&mut self, until: u64) -> Option<Scope> {
        let (new, rows) = self.observation(until, false, None, self.base.scope.now_ns)?;
        if rows != self.rows {
            return None;
        }
        self.base = new;
        Some(self.base.scope)
    }

    fn get(&mut self, b: Binding, until: u64) -> Option<Proof> {
        let i = b.slot as usize;
        let pending = self.pending[i].take();
        let inspecting = self.inspect_ack == Some(b.slot);
        let boundary = if pending.is_none() && !inspecting {
            usable_boundary(self.rows[i], self.base.scope.now_ns)?
        } else {
            Boundary::VerifySet
        };
        let (cut, row) = self.single(b, Action::Get, until)?;
        let now = cut.scope.now_ns;
        let before = self.base.sample(i);
        let after = cut.sample(i);
        let receipt = if let Some(serial) = pending {
            self.modes[i]
                .verify_set_n086(serial, before, after, now)
                .ok()?
                .after
        } else {
            let observed = self.modes[i]
                .observe_n086(before, after, now, boundary)
                .result
                .ok()?;
            if inspecting {
                if observed.set_matches != Some(true) {
                    return None;
                }
                self.inspect_ack = None;
            }
            self.modes[i].get_receipt_n086(b, now)?
        };
        if row != receipt.record {
            return None;
        }
        self.base = cut;
        Some(proof(b, row, receipt.pair))
    }

    fn set(&mut self, c: Change, until: u64) -> Result<Proof, SetFailure> {
        let b = c.binding;
        let i = b.slot as usize;
        let scope = self.base.scope;
        let before = self.modes[i]
            .get_receipt_n086(b, scope.now_ns)
            .ok_or(SetFailure::Unknown)?;
        let selected = scope.selected.ok_or(SetFailure::Unknown)?;
        let (action, expected, requested, peer) = match (c.from, c.to) {
            (NR, LTE) if selected != b.slot && c.step == Step::LowerPrevious => {
                (Action::LowerToLte, 75, 11, LTE)
            }
            (NR, LTE)
                if ((selected == b.slot && c.step == Step::LimitSelected)
                    || (selected != b.slot
                        && c.step == Step::ReleasePrevious
                        && (scope.lane.switches > 0 || self.initial_cap)))
                    && matches!(
                        scope.preference, Preference::Known { common: None, per_slot }
                            if per_slot[selected as usize] == Some(LTE)
                            && matches!(per_slot[1 - selected as usize], Some(LTE | NR))
                    ) =>
            {
                (Action::LowerToLte, 75, 11, LTE)
            }
            (LTE, NR) if selected == b.slot && c.step == Step::RaiseTarget => {
                (Action::AllowNr, 11, 75, LTE)
            }
            _ => return Err(SetFailure::Unknown),
        };
        if scope.authorization != Authorization::Apply
            || self.pending != [None; 2]
            || before.record != self.rows[i]
            || before.pair != c.from
            || self.modes[1 - i].confirmed_at(scope.cards[1 - i], scope.now_ns) != Some(peer)
        {
            return Err(SetFailure::Unknown);
        }
        let permit = AuthorizedSet {
            witness: before.witness,
            serial: scope.serial,
            base_id: before.record.id,
            expected,
            requested,
            approved_ns: scope.now_ns,
        };
        let (cut, row) = self.single(b, action, until).ok_or(SetFailure::Unknown)?;
        let ack = self.modes[i]
            .observe_set_n086(permit, cut.sample(i), cut.scope.now_ns)
            .map_err(|_| SetFailure::Unknown)?;
        self.pending[i] = Some(ack.serial);
        self.base = cut;
        Ok(proof(b, row, c.to))
    }
}

/// A terminal result describes this transaction only. An owner that loses
/// continuity cannot silently create another attempt for the same serial.
pub fn run(port: &mut impl Port, deadline: u64) -> Option<Report> {
    run_policy(port, deadline, Policy::Transfer)
}

/// Scoped to the native MM owner, whose handoff gate validates either
/// the five-step initial activation or the eight-step transfer.
pub fn run_selected(port: &mut impl Port, deadline: u64) -> Option<Report> {
    run_policy(port, deadline, Policy::Follow)
}

/// A separate entry point for an explicit LTE request on the current data line.
/// The normal DDS preference never grants a downgrade on its own.
pub fn run_limit(port: &mut impl Port, deadline: u64) -> Option<Report> {
    run_policy(port, deadline, Policy::Limit)
}

/// The current LTE line may retire NR on the previous line after a switch.
pub fn run_release(port: &mut impl Port, deadline: u64) -> Option<Report> {
    run_policy(port, deadline, Policy::Release)
}

/// The saved LTE ceiling belongs to a single clean pair at startup.
/// No previous GET or SET may be inherited by this plan.
pub fn run_boot_cap(port: &mut impl Port, deadline: u64) -> Option<Report> {
    run_policy(port, deadline, Policy::BootCap)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Policy {
    Transfer,
    Follow,
    Limit,
    Release,
    BootCap,
}

fn run_policy(port: &mut impl Port, deadline: u64, policy: Policy) -> Option<Report> {
    let base = port.read(deadline)?;
    let scope = base.scope;
    let rows = base.start_rows(deadline)?;
    let selected = scope.selected?;
    let initial_cap = policy == Policy::BootCap;
    if initial_cap && (!scope.first_lane(selected) || !empty_pair(rows)) {
        return None;
    }
    let mut seen = [[false; 255]; 2];
    for (i, row) in rows.iter().enumerate() {
        if row.id > 0 {
            *seen[i].get_mut(usize::from(row.seq))? = true;
        }
    }
    let modes = [
        Modes::new(scope.cards[0]).ok()?,
        Modes::new(scope.cards[1]).ok()?,
    ];
    let mut owner = Session {
        initial_cap,
        port,
        base,
        rows,
        modes,
        pending: [None; 2],
        seen,
        ordinal: 0,
        renewed: None,
        inspect_ack: None,
    };
    let report = match policy {
        Policy::Follow => execute_selected(&mut owner, selected, deadline),
        Policy::Transfer => execute(&mut owner, selected, deadline),
        Policy::Limit => limit_selected(&mut owner, selected, deadline),
        Policy::Release => release_previous(&mut owner, selected, deadline),
        Policy::BootCap => cap_initial(&mut owner, selected, deadline),
    };
    if let Some(new) = owner.renewed.take() {
        // The previous attempt ends here. A fresh owner may only inspect
        // both slots; neither its old proof nor the ACK supplies CurrentModes.
        let cards = new.scope.cards;
        let i = selected as usize;
        let rows = new.parse()?;
        *owner.seen[i].get_mut(usize::from(rows[i].seq))? = true;
        owner.modes = [Modes::new(cards[0]).ok()?, Modes::new(cards[1]).ok()?];
        owner.base = new;
        owner.rows = rows;
        owner.pending = [None; 2];
        owner.inspect_ack = Some(selected);
        let raised_at = owner.ordinal;
        if matches!(policy, Policy::Limit | Policy::Release | Policy::BootCap)
            || !(raised_at == 6 || (policy == Policy::Follow && raised_at == 3))
        {
            return None;
        }
        let read = execute(&mut owner, selected, deadline);
        let now = owner.base.scope.now_ns;
        if owner.ordinal != raised_at + 2
            || read.stop != Stop::AlreadyCorrect
            || owner.inspect_ack.is_some()
            || read.verified[i] != Some(NR)
            || read.verified[1 - i] != Some(LTE)
            || read.verified != cards.map(|b| owner.modes[b.slot as usize].confirmed_at(b, now))
        {
            return None;
        }
        return Some(read);
    }
    if (matches!(report.stop, Stop::Complete | Stop::AlreadyCorrect)
        || (matches!(policy, Policy::Limit | Policy::Release | Policy::BootCap)
            && report.stop == Stop::BothLte))
        && (owner.pending != [None; 2]
            || report.verified
                != scope
                    .cards
                    .map(|b| owner.modes[b.slot as usize].confirmed_at(b, owner.base.scope.now_ns)))
    {
        return None;
    }
    Some(report)
}
