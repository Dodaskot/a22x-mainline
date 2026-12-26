//! One bounded, synchronous DDS mode attempt on a caller-owned port.
//! No bus, device, timer, command encoding, persistence or retries here.
use super::{
    Change, Cut, Decision, Event, Mode, Pair, Request, Step, Stop, Transfer, BOTH_LTE, LTE, NR,
};
use crate::{data_owner, Binding, Lane, Outcome, Slot};

const FRESH_NS: u64 = 5_000_000_000;
const EMPTY: Pair = [None; 2];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Authorization {
    Denied,
    Inspect,
    Apply,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Preference {
    Unknown,
    /// None means verified absence, including for the shared DDS preference.
    Known {
        common: Option<Mode>,
        per_slot: Pair,
    },
}

/// A fresh, coherent owner observation. Only now_ns may change during a plan.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Scope {
    pub boot: u64,
    pub owner: u64,
    pub serial: u64,
    pub cards: [Binding; 2],
    pub selected: Option<Slot>,
    pub lane: Lane,
    pub previous_down: Option<Binding>,
    pub foreign_pending: bool,
    pub preference: Preference,
    pub authorization: Authorization,
    pub now_ns: u64,
}

/// Projection of an independently validated receipt. On SET, mode names
/// the acknowledged request. Only the subsequent GET proves the mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Proof {
    pub binding: Binding,
    pub run_ns: u64,
    pub id: u64,
    pub sent_ns: u64,
    pub received_ns: u64,
    pub mode: Mode,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetFailure {
    /// Definitive terminal refusal with no applied change.
    Rejected,
    Unknown,
}

/// Reserve one unique serial before entry and retain uncertainty across
/// calls. Enforce all exclusive BOOTTIME deadlines and recheck the grant
/// under the same serialization immediately before each operation.
/// Verify the continuous source, witnesses, fault counters, request and ACK
/// correlation in the owner. Never reissue a call to repair missing proof.
pub trait Owner {
    fn snapshot(&mut self, deadline_ns: u64) -> Option<Scope>;
    fn get(&mut self, binding: Binding, deadline_ns: u64) -> Option<Proof>;
    fn set(&mut self, change: Change, deadline_ns: u64) -> Result<Proof, SetFailure>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Recovery {
    None,
    /// The first change was verified and the second definitively rejected.
    Manual,
    /// No further change until independent owner reconciliation.
    Reconcile,
}

#[must_use]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Report {
    pub stop: Stop,
    pub original: Pair,
    pub verified: Pair,
    pub recovery: Recovery,
}

fn no_change(stop: Stop) -> Report {
    Report {
        stop,
        original: EMPTY,
        verified: EMPTY,
        recovery: Recovery::None,
    }
}

fn known(mode: Mode) -> bool {
    matches!(mode, (2, 0) | (6, 0) | LTE | NR)
}

impl Scope {
    /// The primary lane starts first. A saved selection of SIM2 retires
    /// that attachment once before the paired mode owner can start.
    pub fn first_lane(self, target: Slot) -> bool {
        self.selected == Some(target)
            && self.lane.slot == target
            && self.lane.switches == if target == Slot::One { 0 } else { 1 }
    }

    pub(super) fn cut(self, target: Slot, deadline_ns: u64) -> Result<Cut, Stop> {
        if self.boot == u64::MAX
            || self.serial == u64::MAX
            || self.selected != Some(target)
            || data_owner(Some(self.lane), self.selected) != Some(target)
            || self.lane.fail != 0
        {
            return Err(Stop::Conflict);
        }
        let Preference::Known { common, per_slot } = self.preference else {
            return Err(Stop::Policy);
        };
        if self.authorization == Authorization::Denied
            || !common
                .into_iter()
                .chain(per_slot.into_iter().flatten())
                .all(known)
        {
            return Err(Stop::Policy);
        }
        let mut allow_nr = [false; 2];
        allow_nr[target as usize] = self.authorization == Authorization::Apply
            && common.or(per_slot[target as usize]) == Some(NR);
        let cut = Cut {
            request: Request {
                boot: self.boot,
                owner: self.owner,
                serial: self.serial,
                cards: self.cards,
                target,
                preference: per_slot,
                allow_nr,
                deadline_ns,
            },
            previous_down: self.previous_down,
            foreign_pending: self.foreign_pending,
            // Policy events count complete pairs and terminal SET receipts.
            // Source continuity and per-slot ids are checked independently.
            sequence: 1,
            now_ns: self.now_ns,
        };
        if cut.valid() {
            Ok(cut)
        } else {
            Err(Stop::Conflict)
        }
    }
}

struct Attempt<'a, O> {
    owner: &'a mut O,
    scope: Scope,
    cut: Cut,
    last: [Option<Proof>; 2],
}

impl<O: Owner> Attempt<'_, O> {
    fn deadline(&self) -> u64 {
        // The entire pair must still be fresh at its point of use.
        let mut until = self
            .cut
            .request
            .deadline_ns
            .min(self.cut.now_ns.saturating_add(FRESH_NS + 1));
        for record in self.last.iter().flatten() {
            until = until.min(record.sent_ns.saturating_add(FRESH_NS + 1));
        }
        until
    }

    fn check(&mut self, deadline: u64) -> Option<()> {
        let next = self.owner.snapshot(deadline)?;
        if next.now_ns < self.cut.now_ns
            || next.now_ns >= deadline
            || next
                != (Scope {
                    now_ns: next.now_ns,
                    ..self.scope
                })
        {
            return None;
        }
        self.cut.now_ns = next.now_ns;
        Some(())
    }

    fn accept(&mut self, p: Proof, binding: Binding, started: u64) -> Option<()> {
        let i = binding.slot as usize;
        if p.binding != binding
            || p.run_ns != self.scope.boot
            || p.id == 0
            || p.id == u64::MAX
            || p.sent_ns == 0
            || p.sent_ns < started
            || p.sent_ns >= p.received_ns
            || p.received_ns > self.cut.now_ns
            || self.cut.now_ns - p.sent_ns > FRESH_NS
            || !known(p.mode)
            || self.last[i].is_some_and(|last| last.id + 1 != p.id)
            || self
                .last
                .iter()
                .flatten()
                .any(|last| last.received_ns >= p.sent_ns)
        {
            return None;
        }
        self.last[i] = Some(p);
        Some(())
    }

    fn pair(&mut self) -> Option<Pair> {
        let mut observed = EMPTY;
        let r = self.cut.request;
        for i in [r.old(), r.target as usize] {
            let deadline = self.deadline();
            self.check(deadline)?;
            let started = self.cut.now_ns;
            let proof = self.owner.get(r.cards[i], deadline)?;
            self.check(deadline)?;
            self.accept(proof, r.cards[i], started)?;
            observed[i] = Some(proof.mode);
        }
        Some(observed)
    }

    fn apply(&mut self, change: Change) -> Option<Outcome> {
        let deadline = self.deadline();
        self.check(deadline)?;
        let started = self.cut.now_ns;
        let result = self.owner.set(change, deadline);
        if self.check(deadline).is_none() {
            return Some(Outcome::Unknown);
        }
        Some(match result {
            Ok(p) if p.mode == change.to && self.accept(p, change.binding, started).is_some() => {
                Outcome::Confirmed
            }
            Err(SetFailure::Rejected) => Outcome::Rejected,
            _ => Outcome::Unknown,
        })
    }

    fn next(&mut self) -> Cut {
        self.cut.sequence += 1;
        self.cut
    }

    fn run(mut self, policy: Policy) -> Report {
        let Some(original) = self.pair() else {
            return no_change(Stop::Unconfirmed);
        };
        let (mut transfer, mut decision) = match policy {
            Policy::Transfer => Transfer::begin(self.cut, original),
            Policy::Follow => Transfer::begin_selected(self.cut, original),
            Policy::Limit => Transfer::begin_limit(self.cut, original, Step::LimitSelected),
            Policy::Release => Transfer::begin_limit(self.cut, original, Step::ReleasePrevious),
            Policy::BootCap => {
                // Both GETs belong to this transaction. begin_limit accepts
                // only one NR and one LTE, or a no-op on two LTE replies.
                let lower = if original[self.cut.request.target as usize] == Some(NR) {
                    Step::LimitSelected
                } else {
                    Step::ReleasePrevious
                };
                Transfer::begin_limit(self.cut, original, lower)
            }
        };
        let mut verified = original;
        // Only lower and raise are executable. A rollback is a separate decision.
        for index in 0..2 {
            let Decision::Change(change) = decision else {
                break;
            };
            let outcome = match self.apply(change) {
                Some(outcome) => outcome,
                // No SET has left the owner. The earlier pair is historical.
                None if index == 0 => {
                    return Report {
                        original,
                        ..no_change(Stop::Conflict)
                    }
                }
                None => Outcome::Unknown,
            };
            decision = transfer.observe(self.next(), Event::Completed(change, outcome));
            let Decision::Readback(token) = decision else {
                break;
            };
            let Some(pair) = self.pair() else {
                decision = transfer.interrupt();
                break;
            };
            decision = transfer.observe(self.next(), Event::Readback(token, pair));
            verified = pair;
        }
        let stop = match decision {
            Decision::Stop(reason) => reason,
            _ => Stop::Uncertain,
        };
        let recovery = match stop {
            Stop::TargetRejected if original != BOTH_LTE && verified == BOTH_LTE => {
                Recovery::Manual
            }
            Stop::Uncertain => {
                verified = EMPTY;
                Recovery::Reconcile
            }
            _ => Recovery::None,
        };
        Report {
            stop,
            original,
            verified,
            recovery,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Policy {
    Transfer,
    Follow,
    Limit,
    Release,
    BootCap,
}

pub fn execute(owner: &mut impl Owner, target: Slot, deadline_ns: u64) -> Report {
    execute_policy(owner, target, deadline_ns, Policy::Transfer)
}

/// Honor an explicit 5G preference even when the previous slot is
/// already restricted to LTE. Inspection never authorizes a SET.
pub fn execute_selected(owner: &mut impl Owner, target: Slot, deadline_ns: u64) -> Report {
    execute_policy(owner, target, deadline_ns, Policy::Follow)
}

/// One explicit LTE selection for the confirmed data line. On a
/// successful change two new GETs must prove LTE on both lines.
pub fn limit_selected(owner: &mut impl Owner, target: Slot, deadline_ns: u64) -> Report {
    execute_policy(owner, target, deadline_ns, Policy::Limit)
}

/// After DDS moved to a confirmed LTE line, retire NR from the old line.
/// Boot and manual choices have independent policies.
pub fn release_previous(owner: &mut impl Owner, target: Slot, deadline_ns: u64) -> Report {
    execute_policy(owner, target, deadline_ns, Policy::Release)
}

/// One clean initial attachment with an explicit LTE preference. The
/// receipt owner must prove both records are still empty before calling.
pub fn cap_initial(owner: &mut impl Owner, target: Slot, deadline_ns: u64) -> Report {
    execute_policy(owner, target, deadline_ns, Policy::BootCap)
}

fn execute_policy(
    owner: &mut impl Owner,
    target: Slot,
    deadline_ns: u64,
    policy: Policy,
) -> Report {
    let Some(scope) = owner.snapshot(deadline_ns) else {
        return no_change(Stop::Conflict);
    };
    let cut = match scope.cut(target, deadline_ns) {
        Ok(cut) => cut,
        Err(reason) => return no_change(reason),
    };
    if policy == Policy::Release && scope.lane.switches == 0 {
        return no_change(Stop::Policy);
    }
    if policy == Policy::BootCap && !scope.first_lane(target) {
        return no_change(Stop::Conflict);
    }
    if matches!(policy, Policy::Limit | Policy::Release | Policy::BootCap)
        && (scope.authorization != Authorization::Apply
            || !matches!(scope.preference, Preference::Known { common: None, .. })
            || cut.request.preference[target as usize] != Some(LTE)
            || !matches!(cut.request.preference[1 - target as usize], Some(LTE | NR)))
    {
        return no_change(Stop::Policy);
    }
    Attempt {
        owner,
        scope,
        cut,
        last: [None; 2],
    }
    .run(policy)
}
