// SPDX-License-Identifier: GPL-2.0-or-later
//! 5G belongs to the SIM which carries the data, the other one stays on LTE.
//! One change per modem run and lane switch, in D18's fixed order. Only fresh
//! n086 receipts prove a mode, never a successful write. The two receipts form
//! one proof. A change in either owner, lane or receipt withdraws both values.
#[cfg(feature = "service")]
#[path = "modes_nr.rs"]
mod nr;
#[path = "mode_plan.rs"]
mod plan;
#[cfg(test)]
#[path = "modes_tests.rs"]
mod tests;
#[cfg(feature = "service")]
#[path = "modes_timing.rs"]
mod timing;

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
    executor::{Authorization, Preference, Recovery, Report},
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
/// The four choices of the settings, the same for both SIMs.
pub const SUPPORTED: [Pair; 4] = [(2, 0), (6, 0), (14, 0), (30, 0)];

/// What the service sets on one SIM for the user's choice. In DSDS only the
/// SIM with the data may use 5G; the other one stays at most on LTE.
pub fn target(slot: Slot, data: Option<Slot>, choice: u32) -> u32 {
    if data == Some(slot) || choice != 30 {
        choice
    } else {
        14
    }
}
const PROBE_INTERVAL: u64 = 150_000_000;
/// D18's limit for the whole change.
const APPLY_NS: u64 = 16_000_000_000;

/// Worker and registration epochs in slot order. No client data leaves
/// the service. Card bindings are independently pinned in the DDS scope.
pub(crate) type Workers = [Option<(u64, u64)>; 2];

#[cfg(feature = "service")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Schedule {
    Quiet,
    Connect(a22x_telephony::subscription::Binding),
    /// No mode operation may start or leave the owner in this turn.
    SampleGap,
    Busy,
}

#[cfg(feature = "service")]
impl Schedule {
    /// A single inconsistent view from an otherwise idle data pass may
    /// overlap an NR transition. It can only suspend the terminal reads.
    pub(crate) fn with_data(
        self,
        deferred: u16,
        failure: Option<a22x_data_files::Error>,
        completed: bool,
    ) -> Self {
        match (deferred, self, failure, completed) {
            (0, _, _, _) => self,
            (1, Self::Quiet, Some(a22x_data_files::Error::Changed), false) => Self::SampleGap,
            _ => Self::Busy,
        }
    }

    pub(crate) fn observe(
        clear: bool,
        mut pending: impl Iterator<Item = u64>,
        before: Option<a22x_data_service::Operation>,
        completed: &[crate::api::Completion],
        activation: impl FnOnce() -> Option<a22x_data_service::Operation>,
    ) -> Self {
        if !clear {
            return Self::Busy;
        }
        let Some(serial) = pending.next() else {
            return Self::Quiet;
        };
        let Some(op) = before.filter(|op| op.serial == serial && pending.next().is_none()) else {
            return Self::Busy;
        };
        match (activation(), completed) {
            (Some(current), []) if current == op => Self::Connect(op.binding),
            // In the last turn the operation has gone, but its MM reply
            // remains pending until publish, immediately after mode polling.
            (None, [reply])
                if reply.serial == serial && reply.owner == op.binding && reply.result.is_ok() =>
            {
                Self::Connect(op.binding)
            }
            _ => Self::Busy,
        }
    }
}

pub struct Context<'a> {
    pub bus: &'a Connection,
    pub policy: &'a Admission,
    pub backend: &'a Backend,
    pub source: &'a Source,
    pub lines: Lines,
    pub data: &'a mut data::Controller,
    #[cfg(feature = "service")]
    pub schedule: Schedule,
    #[cfg(feature = "service")]
    pub steady: &'a dyn Fn(&Work, &data::Controller) -> Option<Workers>,
}

/// The mode library validates the CP records. The owner additionally tracks
/// the primary event counter and data session on both sides of each request.
struct Capture {
    snapshot: Snapshot,
    rows: [Record; 2],
    primary_event: u32,
    session: Session,
    workers: Workers,
}

impl Capture {
    fn same_owner(&self, new: &Self) -> bool {
        self.workers == new.workers && self.same_data(new)
    }

    fn same_data(&self, new: &Self) -> bool {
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
        // An existing receipt is independent of IMS. Its owner still
        // includes both cards, the data lane and the saved policy.
        self.same_data(new)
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

    /// Both current GET replies must prove LTE on this exact pair. The
    /// policy thread also checks their sequence, provenance and freshness.
    fn both_lte(&self) -> bool {
        self.fresh_pair([11; 2])
    }

    fn fresh_pair(&self, pair: [u16; 2]) -> bool {
        self.rows.iter().zip(pair).all(|(row, expected)| {
            row.kind == Kind::Get
                && row.phase == Phase::Reply
                && row.value == Some(expected)
                && row.id > 0
                && row.sent_ns > 0
                && row.sent_ns <= row.active_ns
                && row.active_ns < row.received_ns
                && row.received_ns <= self.snapshot.scope.now_ns
                && self.snapshot.scope.now_ns - row.sent_ns <= FRESH_NS
        })
    }

    /// The plan starts with independent reads of both lines. A selected
    /// target may be enabled directly only if the peer is already LTE.
    fn accepts(&self, intent: &Submit, writes: u8, policy: Policy, direct: bool) -> bool {
        let scope = self.snapshot.scope;
        let Some(selected) = scope.selected else {
            return false;
        };
        let entering = writes == 2 && intent.action == Action::AllowNr;
        let last = if direct || policy.capped() { 5 } else { 8 };
        let granted = match policy {
            Policy::Read | Policy::CappedRead => {
                !direct && writes < 2 && scope.authorization == Authorization::Inspect
            }
            Policy::Apply => scope.authorization == Authorization::Apply,
            Policy::Release | Policy::BootCap => {
                !direct
                    && match policy {
                        Policy::BootCap => {
                            scope.first_lane(selected)
                                && (writes > 0
                                    || self.rows.iter().all(|r| {
                                        r.kind == Kind::None && r.phase == Phase::None && r.id == 0
                                    }))
                        }
                        Policy::Release => scope.lane.switches > 0,
                        _ => true,
                    }
                    && scope.authorization == Authorization::Apply
                    && matches!(scope.preference,Preference::Known {common: None, per_slot}
                    if per_slot[selected as usize] == Some((14,0)) && matches!(per_slot[1 - selected as usize], Some((14 | 30, 0))))
            }
            Policy::Settle => writes >= last - 2 && scope.authorization == Authorization::Inspect,
        };
        let expected = if policy.capped() && writes == 2 {
            let mut initial = [11; 2];
            let lower = policy.lower(selected, self.rows[selected as usize].value == Some(11));
            initial[lower as usize] = 75;
            if !self.fresh_pair(initial) {
                return false;
            }
            Some((lower, Action::LowerToLte))
        } else if entering {
            if !self.both_lte() {
                return false;
            }
            Some((selected, Action::AllowNr))
        } else {
            step(selected, intent.ordinal)
        };
        granted
            && (!direct || writes >= 3)
            && intent.serial == scope.serial
            && intent.previous_ids == self.rows.map(|r| r.id)
            && writes < last
            && intent.ordinal == writes + 1
            && expected == Some((intent.line, intent.action))
            && (policy.writes() || intent.action == Action::Get)
    }

    /// Giving 5G to the data SIM can register it anew. Its owner then has the
    /// next generation, while everything else is the same.
    fn renews(&self, new: &Self) -> bool {
        let old = &self.snapshot;
        let Some(i) = old.scope.selected.map(|s| s as usize) else {
            return false;
        };
        let mut scope = old.scope;
        let Some(next) = scope.cards[i].generation.checked_add(1) else {
            return false;
        };
        scope.cards[i].generation = next;
        scope.authorization = Authorization::Inspect;
        scope.now_ns = new.snapshot.scope.now_ns;
        let mut witness = old.witness;
        witness[i].owner = scope.cards[i];
        self.workers[1 - i] == new.workers[1 - i]
            && scope.now_ns >= old.scope.now_ns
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
    /// A clean startup pair may have its only NR mode on either line.
    BootCap,
    /// A confirmed data switch to an LTE line, NR still on the old slot.
    Release,
    /// At most one independent inspection after the shared switch claim.
    CappedRead,
    /// After the last write under a renewed owner.
    Settle,
}

impl Policy {
    fn writes(self) -> bool {
        matches!(self, Self::Apply | Self::Release | Self::BootCap)
    }

    fn capped(self) -> bool {
        matches!(self, Self::Release | Self::BootCap | Self::CappedRead)
    }

    fn lower(self, selected: Slot, selected_lte: bool) -> Slot {
        if self == Self::Release || (self == Self::BootCap && selected_lte) {
            Slot::ALL[1 - selected as usize]
        } else {
            selected
        }
    }

    fn plan(self, deadline: u64) -> Option<Plan> {
        match self {
            Self::Release => Plan::spawn_release(deadline),
            Self::BootCap => Plan::spawn_boot_cap(deadline),
            _ => Plan::spawn(deadline),
        }
    }

    fn grant(self) -> &'static str {
        if self.writes() {
            "apply"
        } else {
            "read"
        }
    }
}

/// The common "30" policy follows DDS. Preserve a narrower per-slot
/// choice in the plan as well, so a change withdraws even an in-flight cut.
fn preference(data: Slot, saved: [u32; 2]) -> Option<Preference> {
    pair_preference(data, saved, Policy::Apply)
}

fn pair_preference(data: Slot, saved: [u32; 2], policy: Policy) -> Option<Preference> {
    let i = data as usize;
    let wanted = if policy.capped() { 14 } else { 30 };
    if saved[i] != wanted || !matches!(saved[1 - i], 14 | 30) {
        return None;
    }
    Some(if saved == [30; 2] {
        Preference::Known {
            common: Some((30, 0)),
            per_slot: [None; 2],
        }
    } else {
        Preference::Known {
            common: None,
            per_slot: saved.map(|m| Some((m, 0))),
        }
    })
}

#[cfg(feature = "service")]
fn foreground_free(work: &Work, core: &Backend, quiet: bool) -> bool {
    quiet && !work.help_rest && !work.ims_voice_pending(core) && work.profile_resting(core)
}

impl Context<'_> {
    fn quiet(&self, work: &Work) -> bool {
        #[cfg(feature = "service")]
        {
            foreground_free(work, self.backend, self.schedule == Schedule::Quiet)
        }
        #[cfg(not(feature = "service"))]
        work.profile_idle(self.backend)
    }

    fn workers(&self, work: &Work) -> Option<Workers> {
        #[cfg(feature = "service")]
        {
            let peers = (self.steady)(work, self.data)?;
            // No worker at all still requires the original full drain.
            (peers != [None; 2] || work.profile_idle(self.backend)).then_some(peers)
        }
        #[cfg(not(feature = "service"))]
        work.profile_idle(self.backend).then_some([None; 2])
    }

    fn sample(&mut self, work: &Work, serial: u64, idle: bool, policy: Policy) -> Option<Capture> {
        self.observe(work, serial, idle, policy, None).ok()
    }

    fn observe(
        &mut self,
        work: &Work,
        serial: u64,
        idle: bool,
        policy: Policy,
        readback: Option<&Capture>,
    ) -> Result<Capture, Miss> {
        let mut cut = self.scan(work, serial, idle, policy, readback)?;
        if idle {
            cut.workers = self.workers(work).ok_or(Miss::Steady)?;
        }
        Ok(cut)
    }

    /// The initial scan is passive. Only confirm IMS links and preferences
    /// after a legal boundary and an unused claim have been found.
    fn scan(
        &mut self,
        work: &Work,
        serial: u64,
        idle: bool,
        policy: Policy,
        readback: Option<&Capture>,
    ) -> Result<Capture, Miss> {
        let run = self.source.epoch().ok_or(Miss::Run)?;
        let cards = Slot::ALL.map(|s| self.backend.line(s).owner);
        if cards
            .iter()
            .any(|b| work.flags(*b) & if idle { 63 } else { 7 } != 7)
        {
            return Err(Miss::Flags);
        }
        if idle && !self.quiet(work) {
            return Err(Miss::Foreground);
        }
        if Slot::ALL
            .iter()
            .any(|&s| !self.backend.line(s).state.unlocked())
        {
            return Err(Miss::Locked);
        }
        let first = self
            .source
            .mode_cards(self.lines)
            .map_err(|e| Miss::card_read(e, Miss::Witness))?;
        let observed = self.data.mode_snapshot(idle).map_err(Miss::Data)?;
        let session = observed.session.ok_or(Miss::Session)?;
        let lane = observed.lane.ok_or(Miss::Lane)?;
        if matches!(policy, Policy::Release | Policy::CappedRead) && lane.switches == 0 {
            return Err(Miss::Preference);
        }
        let saved = self
            .policy
            .profile
            .pair_preference(lane.slot, if policy.capped() { 14 } else { 30 })
            .map_err(|_| Miss::Preference)?;
        let nodes = &self.source.nodes;
        let dual = nodes.mode_pair().map_err(Miss::dual_read)?;
        let rows = [
            nodes.read(Node::ModeOne).map_err(|_| Miss::ModeOne)?,
            nodes.read(Node::ModeTwo).map_err(|_| Miss::ModeTwo)?,
        ];
        let after = nodes.mode_pair().map_err(Miss::dual_read)?;
        let second = self
            .source
            .mode_cards(self.lines)
            .map_err(|e| Miss::card_read(e, Miss::CardChanged))?;
        if second != first {
            return Err(Miss::CardChanged);
        }
        let now = clock().map_err(|_| Miss::Clock)?;
        let moving = moving_registration(&dual, &after, run, now.monotonic_ns, readback.is_some())?;
        let mut input = format!(
            "mode1 {} {serial} {run} {} 30 {} {} {} peer-down\nlane={} phase={} want={} step={} fail={} switches={}\n",
            std::process::id(), lane.slot.number(), policy.grant(), cards[0].generation, cards[1].generation,
            lane.slot as usize, lane.phase, lane.want,lane.step,lane.fail,lane.switches
        ).into_bytes();
        for part in [&dual, &rows[0], &rows[1]] {
            input.extend_from_slice(part);
        }
        let mut snapshot =
            packet::decode(&input, now.boot_ns, now.monotonic_ns).ok_or(Miss::Packet)?;
        snapshot.scope.preference =
            pair_preference(lane.slot, saved, policy).ok_or(Miss::Preference)?;
        let secondary = snapshot.witness[1];
        if (secondary.run_ns, secondary.card_epoch, secondary.card_event)
            != (first.1.run_ns, first.1.epoch, first.1.card_event)
            || snapshot.scope.cards != cards
            || snapshot.scope.lane != lane
            || (snapshot.scope.authorization == Authorization::Apply) != policy.writes()
        {
            return Err(Miss::Scope);
        }
        let parsed = [
            Record::parse(&rows[0]).map_err(|_| Miss::ModeOne)?,
            Record::parse(&rows[1]).map_err(|_| Miss::ModeTwo)?,
        ];
        let cut = Capture {
            snapshot,
            rows: parsed,
            primary_event: first.0,
            session,
            workers: [None; 2],
        };
        if let Some(old) = readback {
            old.pin_readback(&cut, work)?;
            if moving {
                return Err(Miss::Registration);
            }
        }
        Ok(cut)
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
    ) -> crate::Result<DeliveryStatus> {
        let cards = last.snapshot.scope.cards;
        let binding = cards[intent.line as usize];
        self.policy
            .current(self.bus)
            .map_err(|_| "mode authority")?;
        let io = work.io().map_err(|_| "mode transport")?;
        if io.journal_idle().is_err() {
            return Ok(DeliveryStatus::Stopped("journal"));
        }
        if cards.iter().any(|&b| io.confirm_line(b).is_err()) {
            return Ok(DeliveryStatus::Stopped("preflight"));
        }
        let marker = io
            .reserve(binding, intent.serial, intent.ordinal)
            .map_err(|_| "mode journal")?;
        // Keep the reservation local. Only a read-only observation can
        // be repeated here, never a reserve, a write or a completion.
        let mut deferred = false;
        let current = reserved_sample(
            intent.action,
            last.snapshot.scope.now_ns,
            until,
            |again| {
                deferred |= again;
                if again && self.policy.current(self.bus).is_err() {
                    return Err(Miss::Scope);
                }
                self.observe(work, intent.serial, true, policy, None)
            },
            || clock().ok().map(|t| t.boot_ns),
            std::thread::sleep,
        );
        let missing = current.as_ref().err().copied();
        let io = work.io().map_err(|_| "mode transport")?;
        let handed = match current {
            Err(_) => DeliveryStatus::Stopped("resample"),
            Ok(new) if new.snapshot.scope.now_ns >= until => DeliveryStatus::Stopped("expiry"),
            Ok(new) if !last.same_owner(&new) => DeliveryStatus::Stopped("owner"),
            Ok(new) if !last.exact(&new) => DeliveryStatus::Stopped("receipt"),
            Ok(_) if cards.iter().any(|&b| io.confirm_line(b).is_err()) => {
                DeliveryStatus::Stopped("binding")
            }
            Ok(_) => {
                let request = match intent.action {
                    Action::Get => Output::ModeGet,
                    Action::LowerToLte => Output::ModeSet(Networks::Upto4g),
                    Action::AllowNr => Output::ModeSet(Networks::Upto5g),
                };
                match io.write(marker, request, until) {
                    Ok(Delivery::Written) => DeliveryStatus::Written,
                    Ok(Delivery::Unknown) => return Err("unconfirmed mode request".into()),
                    Err(_) => DeliveryStatus::Stopped("transport"),
                }
            }
        };
        // This records local handoff only. The per-lane claim survives
        // handoff, late replies, shutdown and subsequent process starts.
        io.settle(marker).map_err(|_| "mode journal completion")?;
        if let (Action::Get, Some(miss)) = (intent.action, missing) {
            eprintln!(
                "a22x-modemd: networks GET {} reserved sample {miss:?}",
                intent.ordinal
            );
        } else if deferred && matches!(handed, DeliveryStatus::Written) {
            eprintln!(
                "a22x-modemd: networks GET {} paired cut resumed",
                intent.ordinal
            );
        }
        Ok(handed)
    }
}

enum DeliveryStatus {
    Written,
    Stopped(&'static str),
}

/// Only passive reads and a single, as yet unreserved final GET can wait.
/// Submit has no Clone. Once taken for reserve it never returns here.
enum Waiting {
    Sample(u64),
    Readback(Submit, u64),
}

#[cfg(feature = "service")]
impl Waiting {
    fn until(&self) -> u64 {
        match self {
            Self::Sample(until) | Self::Readback(_, until) => *until,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Miss {
    Run,
    Flags,
    Foreground,
    Locked,
    Witness,
    WitnessBusy,
    Data(data::ModeGap),
    Session,
    Lane,
    Preference,
    DualRead,
    DualBusy,
    ModeOne,
    ModeTwo,
    DualChanged,
    CardChanged,
    Clock,
    Packet,
    Scope,
    Receipt,
    WorkerEpoch,
    Registration,
    Steady,
}

impl Miss {
    fn dual_read(error: a22x_telephony::Error) -> Self {
        if error == a22x_telephony::Error::InProgress {
            Self::DualBusy
        } else {
            Self::DualRead
        }
    }

    fn card_read(fault: crate::source::Fault, failure: Self) -> Self {
        match fault {
            crate::source::Fault::Unsettled => Self::WitnessBusy,
            _ => failure,
        }
    }

    fn gap(self) -> bool {
        // Only before reserving an unsent final GET. The next complete
        // scan still has to pin both workers, card generations and receipts.
        matches!(
            self,
            Self::Registration | Self::Steady | Self::WitnessBusy | Self::DualBusy
        )
    }
}

/// d17_view refuses to return a torn paired record while its writer
/// finishes a batch (D17Q_NS = 20 ms). An empty EAGAIN for that record
/// alone may defer this GET's observation. Rebuild the entire cut, both
/// witnesses and both workers. The caller still checks exact ownership,
/// receipts, both bindings and the original deadline before its one write.
fn reserved_sample<T>(
    action: Action,
    mut floor: u64,
    until: u64,
    mut observe: impl FnMut(bool) -> Result<T, Miss>,
    now: impl Fn() -> Option<u64>,
    pause: impl Fn(Duration),
) -> Result<T, Miss> {
    const CUT_NS: u64 = 20_000_000;
    let mut limit = None;
    let mut sample = observe(false);
    for ms in [1, 3, 6, 6] {
        if action != Action::Get || !matches!(sample, Err(Miss::DualBusy)) {
            break;
        }
        let at = now().filter(|t| *t >= floor).ok_or(Miss::Clock)?;
        let end = *limit.get_or_insert(until.min(at.saturating_add(CUT_NS)));
        let wake = at.checked_add(ms * 1_000_000).ok_or(Miss::Clock)?;
        if wake >= end {
            break;
        }
        pause(Duration::from_millis(ms));
        floor = now().filter(|t| *t >= at).ok_or(Miss::Clock)?;
        if floor >= end {
            break;
        }
        sample = observe(true);
    }
    sample
}

fn moving_registration(
    before: &[u8],
    after: &[u8],
    run: u64,
    mono: u64,
    readback: bool,
) -> Result<bool, Miss> {
    if before == after {
        return Ok(false);
    }
    if readback && a22x_profile_home::ready_pair_follows(before, after, run, mono).is_ok() {
        return Ok(true);
    }
    Err(Miss::DualChanged)
}

impl Capture {
    /// Check the previous positive ACK, the peer's LTE proof and their
    /// order. The plan has already checked the exact sequence and serial.
    fn raised_pair(&self, first: bool, now: u64) -> bool {
        let Some(i) = self.snapshot.scope.selected.map(|s| s as usize) else {
            return false;
        };
        let ack = self.rows[i];
        let peer = self.rows[1 - i];
        ack.kind == Kind::Set
            && ack.requested == 75
            && ack.value == Some(0x8000)
            && peer.kind == Kind::Get
            && peer.value == Some(11)
            && (if first {
                ack.sent_ns > peer.received_ns
            } else {
                peer.sent_ns > ack.received_ns
            })
            && self.rows.iter().all(|row| {
                row.phase == Phase::Reply
                    && row.faults == 0
                    && row.id > 0
                    && row.sent_ns > 0
                    && row.sent_ns <= row.active_ns
                    && row.active_ns < row.received_ns
                    && row.received_ns <= now
                    && now - row.sent_ns <= FRESH_NS
            })
    }

    #[cfg(feature = "service")]
    fn same_worker(&self, slot: Slot, live: Option<crate::engine::ims_work::Process>) -> bool {
        let i = slot as usize;
        match (self.workers[i], live) {
            (None, None) => true,
            (Some((worker, registration)), Some(p)) => {
                p.accepts(self.snapshot.scope.cards[i], worker)
                    && p.registered
                    && registration != 0
                    && p.registration == Some(registration)
            }
            _ => false,
        }
    }

    /// An incomplete sample may only keep a request inert. Check both
    /// process epochs even if network confirmation itself is missing.
    fn pin_readback(&self, cut: &Self, _work: &Work) -> Result<(), Miss> {
        if !self.same_data(cut) {
            return Err(Miss::Scope);
        }
        if self.snapshot.raw != cut.snapshot.raw {
            return Err(Miss::Receipt);
        }
        #[cfg(not(feature = "service"))]
        if self.workers != [None; 2] {
            return Err(Miss::WorkerEpoch);
        }
        #[cfg(feature = "service")]
        for slot in Slot::ALL {
            if !_work
                .ims_process_for(slot)
                .is_ok_and(|p| self.same_worker(slot, p))
            {
                return Err(Miss::WorkerEpoch);
            }
        }
        Ok(())
    }
}

struct Inspect {
    plan: Plan,
    deadline: u64,
    writes: u8,
    /// The third command raised the selected slot after two LTE reads.
    direct: bool,
    last: Capture,
    policy: Policy,
    reading: Option<Waiting>,
}

struct Proof {
    policy: Policy,
    sample: Capture,
    values: Values,
}

/// A stopped transfer is final for this claim. Retain the stage only,
/// never command bytes, card identifiers or registration material.
fn stopped(writes: u8, reason: &'static str) {
    #[cfg(not(test))]
    eprintln!("a22x-modemd: networks stopped {reason} after {writes} steps");
    #[cfg(test)]
    let _ = (writes, reason);
}

impl Inspect {
    fn request(&mut self) -> Option<Request> {
        match self.reading.take() {
            Some(Waiting::Sample(until)) => Some(Request::Read(until)),
            Some(Waiting::Readback(intent, until)) => Some(Request::Send(intent, until)),
            None => self.plan.next(),
        }
    }

    // Both initial GETs can overlap a short data or IMS update. Keep only
    // the plan's unanswered read, with its original deadline. A subsequent
    // full sample must still match both owners and pass every freshness
    // check. A new registration needs its own explicit renewal proof.
    fn keep_read(&mut self, now: u64, until: u64) -> bool {
        if self.policy == Policy::Settle || now >= until.min(self.deadline) {
            return false;
        }
        self.reading = Some(Waiting::Sample(until));
        true
    }

    fn before_reserve(
        &mut self,
        now: u64,
        intent: Submit,
        until: u64,
        observe: impl FnOnce(&Capture) -> Result<Capture, Miss>,
    ) -> Result<Option<Submit>, &'static str> {
        if !self
            .last
            .accepts(&intent, self.writes, self.policy, self.direct)
        {
            return Err("intent");
        }
        // Only the two GETs following this Apply's positive SET 75.
        // Settle already belongs to a different registration.
        if self.policy != Policy::Apply
            || intent.action != Action::Get
            || self.writes < if self.direct { 3 } else { 6 }
        {
            return Ok(Some(intent));
        }
        let limit = until.min(self.deadline);
        if now < self.last.snapshot.scope.now_ns
            || now >= limit
            || !self.last.raised_pair(self.raised(), now)
        {
            return Err("readback boundary");
        }
        match observe(&self.last) {
            Err(miss) if miss.gap() => {
                self.reading = Some(Waiting::Readback(intent, until));
                Ok(None)
            }
            Err(_) => Err("readback sample"),
            Ok(cut) if !self.last.exact(&cut) => Err("readback changed"),
            Ok(cut)
                if cut.snapshot.scope.now_ns < now
                    || cut.snapshot.scope.now_ns >= limit
                    || !cut.raised_pair(self.raised(), cut.snapshot.scope.now_ns) =>
            {
                Err("readback age")
            }
            Ok(_) => Ok(Some(intent)),
        }
    }

    fn raised(&self) -> bool {
        self.writes == if self.direct { 3 } else { 6 }
    }

    fn finish(self, report: Report, now: Capture) -> Option<Proof> {
        let [Some(a), Some(b)] = report.verified else {
            return None;
        };
        let final_count = if self.direct { 5 } else { 8 };
        if self.policy.capped() {
            let selected = now.snapshot.scope.selected?;
            let lte = [Some((14, 0)); 2];
            let mut initial = lte;
            let selected_lte = report.original[selected as usize] == Some((14, 0));
            initial[self.policy.lower(selected, selected_lte) as usize] = Some((30, 0));
            if self.direct
                || report.verified != lte
                || !now.both_lte()
                || !match report.stop {
                    Stop::Complete => {
                        self.policy.writes() && report.original == initial && self.writes == 5
                    }
                    Stop::BothLte => report.original == lte && self.writes == 2,
                    _ => false,
                }
            {
                return None;
            }
        }
        if self.direct && self.policy == Policy::Apply && report.original != [Some((14, 0)); 2] {
            return None;
        }
        let (writes, stopped) = match (self.policy, report.stop) {
            (Policy::Release | Policy::BootCap, Stop::Complete) => (5, true),
            (Policy::Apply, Stop::Complete) => (final_count, true),
            (Policy::Settle, Stop::AlreadyCorrect) => (final_count, true),
            (Policy::Settle, _) => (final_count, false),
            (_, stop) => (
                2,
                matches!(
                    stop,
                    Stop::AlreadyCorrect | Stop::BothLte | Stop::OtherModes | Stop::Policy
                ),
            ),
        };
        if [a, b] == [(30, 0); 2]
            || self.writes != writes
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

pub struct Controller {
    // At most the first observed DDS selection can use the startup cap.
    // A settings change or a lane change cannot create a new opportunity.
    startup_cap: [bool; 2],
    /// Last run and lane switch with a change, and with a later reading.
    applied: Option<(u64, u64)>,
    spent: Option<(u64, u64)>,
    inspect: Option<Inspect>,
    #[cfg(feature = "service")]
    timing: timing::Wait,
    /// One passive observation after Connect. This cannot spend a claim.
    #[cfg(feature = "service")]
    activated: Option<Capture>,
    #[cfg(feature = "service")]
    nr_read: nr::Observer,
    proved: Option<Proof>,
    chosen: Values,
    /// The user's choice per SIM, as saved. Never a reading of the modem.
    saved: [u32; 2],
    next: u64,
    /// One SIM is being changed by itself: read and send nothing.
    held: bool,
}

impl Default for Controller {
    fn default() -> Self {
        Self {
            startup_cap: [false; 2],
            applied: None,
            spent: None,
            inspect: None,
            #[cfg(feature = "service")]
            timing: timing::Wait::default(),
            #[cfg(feature = "service")]
            activated: None,
            #[cfg(feature = "service")]
            nr_read: nr::Observer::default(),
            proved: None,
            chosen: [(0, 0); 2],
            saved: [30; 2],
            next: 0,
            held: false,
        }
    }
}

impl Controller {
    /// A change of one SIM by itself is in the modem, or over.
    #[cfg(feature = "service")]
    pub(crate) fn hold(&mut self, on: bool) {
        self.held = on;
    }

    /// The commands so far of an order for both SIMs which is under way.
    #[cfg(feature = "service")]
    pub(crate) fn order(&self) -> Option<u8> {
        self.inspect.as_ref().map(|i| i.writes)
    }

    /// Both SIMs have been read and hold what they should.
    #[cfg(feature = "service")]
    pub(crate) fn proven(&self) -> bool {
        self.proved.is_some()
    }

    /// What was read for one SIM does not say what it holds after an order
    /// for both has begun, or after the data has moved.
    #[cfg(feature = "service")]
    pub(crate) fn forget(&mut self) {
        self.chosen = [(0, 0); 2];
    }

    #[cfg(feature = "service")]
    pub(crate) fn saved(&self) -> [u32; 2] {
        self.saved
    }

    /// Once the serial is claimed, a new background SIM file request
    /// would turn the scheduler busy and discard the mode plan. Passive
    /// samples and choices still awaiting admission must not block HOME.
    #[cfg(feature = "service")]
    pub(crate) fn reading_or_changing(&self) -> bool {
        self.inspect.is_some() || self.nr_read.pending()
    }

    #[cfg(feature = "service")]
    pub(crate) fn idle(&self) -> bool {
        self.inspect.is_none()
    }

    #[cfg(feature = "service")]
    pub(crate) fn resting(&self) -> bool {
        // A passive sample owns no commands. It still needs a second
        // observation before the 5 s readback interval can expire.
        self.idle() && self.activated.is_none() && !self.nr_read.pending()
    }

    pub fn values(&self) -> Values {
        self.proved
            .as_ref()
            .map_or(self.chosen, |proof| proof.values)
    }

    /// A choice of the user for one SIM, `sent` is what the modem got. As in
    /// D18 it shows at once. The other SIM keeps what it shows.
    #[cfg_attr(not(feature = "service"), allow(dead_code))]
    pub(crate) fn choose(&mut self, slot: Slot, choice: u32, sent: u32) {
        let shown = self.values();
        self.invalidate();
        self.chosen = shown;
        self.chosen[slot as usize] = (sent, 0);
        self.startup_cap = [false; 2];
        self.saved[slot as usize] = choice;
        // Settings do not mint new claims for the same lane.
    }

    /// After persisting the pair, use its DDS projection and let the one
    /// plan read the modem. A remembered SET cannot follow the old lane.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn follow_data(&mut self) {
        let current = self
            .inspect
            .as_ref()
            .map(|plan| &plan.last)
            .or_else(|| self.proved.as_ref().map(|proof| &proof.sample));
        self.chosen = [(0, 0); 2];
        if current.is_some_and(|cut| {
            let scope = cut.snapshot.scope;
            scope.selected.and_then(|slot| preference(slot, self.saved)) == Some(scope.preference)
        }) {
            return;
        }
        self.invalidate();
        self.next = 0;
    }

    pub(crate) fn startup(saved: [u32; 2]) -> Self {
        let mut controller = Self::default();
        controller.restore(saved);
        controller.startup_cap = [0, 1].map(|i| saved[i] == 14 && matches!(saved[1 - i], 14 | 30));
        controller
    }

    fn observe_selection(&mut self, selected: Option<Slot>) {
        if let Some(slot) = selected {
            self.startup_cap[1 - slot as usize] = false;
        }
    }

    /// A later preference never creates a fresh startup.
    pub(crate) fn restore(&mut self, saved: [u32; 2]) {
        self.startup_cap = [false; 2];
        self.saved = saved;
    }

    /// CurrentModes as published: the proven pair, else what the service
    /// set or is about to set for the saved choice of each SIM.
    pub fn shown(&self, data: Option<Slot>) -> Values {
        // A lane switch can reach the bus before the periodic proof check.
        let mut out = match &self.proved {
            Some(proof) if proof.sample.snapshot.scope.selected != data => [(0, 0); 2],
            _ => self.values(),
        };
        for slot in Slot::ALL {
            let i = slot as usize;
            if out[i] == (0, 0) || (self.proved.is_none() && self.saved[i] == 30 && out[i].0 >= 14)
            {
                out[i] = (target(slot, data, self.saved[i]), 0);
            }
        }
        out
    }

    pub fn invalidate(&mut self) {
        #[cfg(feature = "service")]
        {
            self.activated = None;
            self.nr_read.cancel();
            self.timing = timing::Wait::default();
        }
        if let Some(pending) = self.inspect.take() {
            stopped(pending.writes, "binding");
        }
        self.proved = None;
    }

    pub fn wait(&self, upper: Duration) -> Duration {
        #[cfg(feature = "service")]
        if self.activated.is_some() || self.nr_read.pending() {
            return upper.min(Duration::from_nanos(PROBE_INTERVAL));
        }
        if self.inspect.is_some() {
            upper.min(Duration::from_millis(8))
        } else {
            upper
        }
    }

    /// The data plane can expose a usable PDN while the old connection
    /// is still being retired. Starting the one-use transfer there lets
    /// the imminent Connect interrupt the first GET. After a lane switch
    /// wait for a real bearer and a second matching, quiet observation.
    /// There is no dependency on Connect during the initial attach.
    #[cfg(feature = "service")]
    fn after_activation(&mut self, cut: Capture, connected: bool) -> Option<Capture> {
        let previous = self.activated.take();
        // On startup a usable PDN can appear between two IMS setup turns.
        // Without any worker yet, demand an unchanged half-window of the
        // receipt lifetime. This is bounded even when IMS is disabled.
        // A registered peer or a manual request retains the normal path.
        let cold = self.applied.is_none() && cut.workers == [None; 2];
        let initial = cut.snapshot.scope.lane.switches == 0;
        if initial && !cold {
            return Some(cut);
        }
        if !initial && !connected {
            return None;
        }
        if let Some(last) = previous.filter(|last| last.exact(&cut)) {
            if let Some(elapsed) = cut
                .snapshot
                .scope
                .now_ns
                .checked_sub(last.snapshot.scope.now_ns)
                .filter(|&ns| ns <= FRESH_NS)
            {
                if elapsed > 0 && (!cold || elapsed >= FRESH_NS / 2) {
                    return Some(cut);
                }
                self.activated = Some(last);
                return None;
            }
        }
        self.activated = Some(cut);
        None
    }

    fn automatic(&self, selected: Option<Slot>) -> Policy {
        if selected.is_some_and(|s| self.startup_cap[s as usize]) {
            Policy::BootCap
        } else if selected.is_some_and(|s| self.saved[s as usize] == 14) {
            Policy::Release
        } else {
            Policy::Apply
        }
    }

    /// Neither a stale switch nor an inadmissible CP record may consume
    /// either claim. Recheck the same boundary in the plan after admission.
    fn candidate(&self, first: &Snapshot, now: u64) -> Option<(Policy, u64)> {
        let scope = first.scope;
        let key = (scope.boot, scope.lane.switches);
        let same_run = |last: Option<(u64, u64)>| last.filter(|last| last.0 == key.0);
        if same_run(self.spent).is_some_and(|last| key.1 <= last.1)
            || same_run(self.applied).is_some_and(|last| key.1 < last.1)
        {
            return None;
        }
        let mut initial = self.automatic(scope.selected);
        if initial == Policy::BootCap && !first.clean_boot(now.checked_add(APPLY_NS)?) {
            // Records with history can only use the ordinary post-DDS path.
            initial = Policy::Release;
        }
        if (initial == Policy::Release && key.1 == 0)
            || pair_preference(scope.selected?, self.saved, initial) != Some(scope.preference)
        {
            return None;
        }
        let (policy, limit) = if self.applied == Some(key) {
            (
                if initial == Policy::Release {
                    Policy::CappedRead
                } else {
                    Policy::Read
                },
                FRESH_NS,
            )
        } else {
            (initial, APPLY_NS)
        };
        let deadline = now.checked_add(limit)?;
        first.can_start(deadline).then_some((policy, deadline))
    }

    #[cfg(feature = "service")]
    fn interrupted(&mut self, schedule: Schedule, work: &Work, core: &Backend, now: u64) -> bool {
        let Some(pending) = &self.inspect else {
            return false;
        };
        if !work.ims_voice_pending(core) {
            if schedule == Schedule::Quiet && work.profile_resting(core) {
                return false;
            }
            // A quiet MM queue can still overlap an IMS profile turn.
            // Taking a Send here would spend the claim before submit's
            // second sample can possibly succeed. Leave it on the channel
            // with its original deadline. A Connect remains allowed only
            // before the first GET on the selected line.
            let scope = pending.last.snapshot.scope;
            let wait = match schedule {
                Schedule::Quiet => pending.policy != Policy::Settle,
                Schedule::SampleGap => pending.policy == Policy::Apply && pending.raised(),
                Schedule::Connect(owner) => {
                    pending.policy == Policy::Apply
                        && pending.writes == 0
                        && scope.selected == Some(owner.slot)
                        && scope.cards[owner.slot as usize] == owner
                }
                Schedule::Busy => false,
            };
            if wait
                && now < pending.deadline
                && pending
                    .reading
                    .as_ref()
                    .is_none_or(|held| now < held.until())
                && scope.cards.iter().all(|&b| {
                    let line = core.line(b.slot);
                    line.owner == b && line.state.unlocked()
                })
                && work.mode_wait_clear(core)
            {
                return true;
            }
        }
        let reason = match schedule {
            Schedule::SampleGap => "foreground data sample",
            Schedule::Busy => "foreground service",
            Schedule::Connect(_) => "foreground connect",
            _ if now >= pending.deadline => "foreground timeout",
            _ if work.ims_voice_pending(core) => "foreground voice",
            _ if !work.mode_wait_clear(core) => work.mode_block_reason(core),
            _ => "foreground changed",
        };
        stopped(pending.writes, reason);
        self.inspect = None;
        true
    }

    pub fn poll(&mut self, mut ctx: Context<'_>, work: &mut Work) -> crate::Result<()> {
        let now = clock().map_err(|_| "mode clock")?.boot_ns;
        #[cfg(feature = "service")]
        if self.interrupted(ctx.schedule, work, ctx.backend, now) {
            return Ok(());
        }
        if let Some(mut pending) = self.inspect.take() {
            if now >= pending.deadline {
                stopped(pending.writes, "deadline");
                return Ok(());
            }
            let serial = pending.last.snapshot.scope.serial;
            let waiting = pending.reading.is_some();
            match pending.request() {
                None => (),
                Some(Request::Read(until)) => {
                    let mut cut = ctx.sample(work, serial, true, pending.policy);
                    if pending.policy == Policy::Apply
                        && pending.raised()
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
                        if pending.keep_read(now, until) {
                            self.inspect = Some(pending);
                        } else {
                            stopped(pending.writes, "sample");
                        }
                        return Ok(());
                    };
                    let renewed = pending.policy == Policy::Settle && pending.raised();
                    if !(renewed || pending.last.same_owner(&cut)) {
                        let old = &pending.last;
                        let reason = if old.workers != cut.workers {
                            "workers"
                        } else if old.snapshot.scope.cards != cut.snapshot.scope.cards {
                            "cards"
                        } else if old.primary_event != cut.primary_event
                            || old.snapshot.witness != cut.snapshot.witness
                        {
                            "events"
                        } else if old.session != cut.session {
                            "session"
                        } else {
                            "scope"
                        };
                        stopped(pending.writes, reason);
                        return Ok(());
                    }
                    if cut.snapshot.scope.now_ns >= until.min(pending.deadline) {
                        stopped(pending.writes, "freshness");
                        return Ok(());
                    }
                    if !pending.plan.sample(cut.snapshot.clone()) {
                        stopped(pending.writes, "receiver");
                        return Ok(());
                    }
                    pending.last = cut;
                }
                Some(Request::Send(intent, until)) => {
                    let policy = pending.policy;
                    let ordinal = intent.ordinal;
                    let intent = match pending.before_reserve(now, intent, until, |previous| {
                        let cut = ctx.observe(work, serial, true, policy, Some(previous));
                        if let Err(miss) = &cut {
                            if !waiting || !miss.gap() {
                                eprintln!("a22x-modemd: networks GET {ordinal} before reserve sample {miss:?}");
                            }
                        }
                        cut
                    }) {
                        Ok(Some(intent)) => intent,
                        Ok(None) => {
                            self.inspect = Some(pending);
                            return Ok(());
                        }
                        Err(reason) => {
                            stopped(pending.writes, reason);
                            return Ok(());
                        }
                    };
                    let entering = pending.writes == 2 && intent.action == Action::AllowNr;
                    if let DeliveryStatus::Stopped(reason) = ctx.submit(
                        work,
                        &pending.last,
                        intent,
                        until.min(pending.deadline),
                        policy,
                    )? {
                        stopped(pending.writes, reason);
                        return Ok(());
                    }
                    if !pending.plan.submitted() {
                        stopped(pending.writes + 1, "submitted");
                        return Ok(());
                    }
                    pending.direct |= entering;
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
                    } else {
                        stopped(pending.writes, "plan");
                    }
                    return Ok(());
                }
            }
            self.inspect = Some(pending);
            return Ok(());
        }
        if self.held || now < self.next {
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
            } else {
                #[cfg(feature = "service")]
                self.nr_read.poll(&mut ctx, work, proof, now)?;
            }
            return Ok(());
        }
        #[cfg(feature = "service")]
        if ctx.data.borrowed() {
            return Ok(());
        }
        // The preliminary reading has no authority to write. Acquire one
        // global serial only when both records and the selection are ready.
        let selected = ctx.data.data_sim();
        self.observe_selection(selected);
        let initial = self.automatic(selected);
        #[cfg(feature = "service")]
        let connected_slot = ctx.data.data_sim().filter(|&s| ctx.data.mode_connected(s));
        let scan = ctx.scan(work, 1, true, initial, None);
        #[cfg(feature = "service")]
        if let Err(miss) = &scan {
            self.timing.observe(connected_slot, now, (*miss).into());
        }
        let next = scan.ok().and_then(|mut cut| {
            let (policy, deadline) = self.candidate(&cut.snapshot, now)?;
            let Some(workers) = ctx.workers(work) else {
                #[cfg(feature = "service")]
                self.timing
                    .observe(connected_slot, now, timing::Gate::Workers);
                return None;
            };
            cut.workers = workers;
            Some((cut, policy, deadline))
        });
        let Some((mut first, policy, deadline)) = next else {
            #[cfg(feature = "service")]
            {
                self.activated = None;
            }
            return Ok(());
        };
        #[cfg(feature = "service")]
        {
            let connected = ctx.data.mode_connected(first.snapshot.scope.lane.slot);
            first = match self.after_activation(first, connected) {
                Some(cut) => cut,
                None => {
                    self.timing
                        .observe(connected_slot, now, timing::Gate::Confirm);
                    return Ok(());
                }
            };
        }
        let scope = &mut first.snapshot.scope;
        let key = (scope.boot, scope.lane.switches);
        ctx.policy.current(ctx.bus).map_err(|_| "mode admission")?;
        let io = work.io().map_err(|_| "mode owner")?;
        if io.ready().is_err()
            || io.journal_idle().is_err()
            || scope.cards.iter().any(|&b| io.confirm_line(b).is_err())
        {
            #[cfg(feature = "service")]
            self.timing
                .observe(connected_slot, now, timing::Gate::Journal);
            return Ok(());
        }
        // One change first. Later only one more look at the result, also when
        // an earlier MM process made the change.
        let profile = &ctx.policy.profile;
        let Some(data) = scope.selected else {
            return Ok(());
        };
        self.startup_cap = [false; 2];
        if policy.writes() {
            self.applied = Some(key);
            let claim = if policy == Policy::BootCap {
                profile.claim_mode_boot_cap(data, key.0, key.1, self.saved)
            } else {
                profile.claim_mode_apply(data, key.0, key.1, self.saved)
            };
            if claim.is_err() {
                return Ok(());
            }
        } else {
            self.spent = Some(key);
            if profile
                .claim_mode_read(data, key.0, key.1, self.saved)
                .is_err()
            {
                return Ok(());
            }
            scope.authorization = Authorization::Inspect;
        }
        scope.serial = work.next_serial().map_err(|_| "mode serial")?;
        #[cfg(feature = "service")]
        self.timing.finish(data, now);
        if let Some(plan) = policy.plan(deadline) {
            self.chosen = [(0, 0); 2];
            self.inspect = Some(Inspect {
                plan,
                deadline,
                writes: 0,
                direct: false,
                last: first,
                policy,
                reading: None,
            });
        }
        Ok(())
    }
}
