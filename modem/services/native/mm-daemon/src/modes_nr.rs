// SPDX-License-Identifier: GPL-2.0-or-later
//! Observe the separate NR policy only after the two network modes have
//! been verified. This is diagnostic information, never a RAT, permission
//! for a SET, reason to repeat a GET, or an input to a network change.
use super::*;

#[cfg(test)]
#[path = "modes_nr_tests.rs"]
mod tests;

#[derive(Default)]
pub(super) struct Observer {
    tried: [Option<u64>; 2],
    pending: Option<Pending>,
}

struct Pending {
    base: [Record; 2],
    slot: Slot,
    start: u64,
    deadline: u64,
}

fn records(ctx: &Context<'_>) -> Option<[Record; 2]> {
    let read = |node| Record::parse(&ctx.source.nodes.read(node).ok()?).ok();
    Some([read(Node::NrConfigOne)?, read(Node::NrConfigTwo)?])
}

fn bound(a: Record, b: Record) -> bool {
    a.slot == b.slot
        && a.run_ns == b.run_ns
        && a.card_epoch == b.card_epoch
        && a.card_event == b.card_event
}

fn clean(slot: Slot, modes: [Record; 2], base: [Record; 2]) -> bool {
    Slot::ALL.into_iter().all(|s| {
        let i = s as usize;
        let r = base[i];
        r.slot == s
            && bound(r, modes[i])
            && r.faults == 0
            && match r.phase {
                // Parsing has already checked the complete empty record.
                Phase::None => r.id == 0,
                Phase::Reply | Phase::Expired => s != slot && r.kind == Kind::Get && r.id == 1,
                _ => false,
            }
    })
}

#[derive(Debug, PartialEq, Eq)]
enum State {
    Wait,
    Done(&'static str),
    Reject,
}

impl Pending {
    fn check(&self, pair: [Record; 2], now: u64) -> State {
        let i = self.slot as usize;
        let r = pair[i];
        if now < self.start
            || now > self.deadline
            || pair[1 - i] != self.base[1 - i]
            || !bound(r, self.base[i])
            || r.faults != 0
        {
            return State::Reject;
        }
        if r == self.base[i] {
            return State::Wait;
        }
        if r.id != 1
            || r.kind != Kind::Get
            || r.sent_ns < self.start
            || r.sent_ns > now
            || now - r.sent_ns > FRESH_NS
        {
            return State::Reject;
        }
        match r.phase {
            Phase::Wait | Phase::Unconfirmed => State::Wait,
            Phase::Reply
                if r.sent_ns <= r.active_ns
                    && r.active_ns < r.received_ns
                    && r.received_ns <= now =>
            {
                match r.value {
                    Some(0) => State::Done("SA+NSA"),
                    Some(1) => State::Done("NSA"),
                    Some(2) => State::Done("SA"),
                    _ => State::Reject,
                }
            }
            _ => State::Reject,
        }
    }
}

impl Observer {
    pub(super) fn cancel(&mut self) {
        self.pending = None;
    }

    pub(super) fn pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn poll(
        &mut self,
        ctx: &mut Context<'_>,
        work: &mut Work,
        proof: &Proof,
        now: u64,
    ) -> crate::Result<()> {
        let scope = proof.sample.snapshot.scope;
        let Some(slot) = scope.selected else {
            self.cancel();
            return Ok(());
        };
        let i = slot as usize;
        if let Some(sent) = self.pending.take() {
            if sent.slot == slot {
                // The caller has just validated both lines and the same
                // proof. Check the clock after reading both optional nodes.
                let state = records(ctx)
                    .zip(clock().ok())
                    .map_or(State::Reject, |(pair, time)| sent.check(pair, time.boot_ns));
                match state {
                    State::Wait => self.pending = Some(sent),
                    State::Done(policy) => {
                        eprintln!("a22x-modemd: NR policy SIM{} {policy}", slot.number());
                    }
                    State::Reject => {
                        eprintln!("a22x-modemd: NR policy SIM{} unconfirmed", slot.number());
                    }
                }
            }
            return Ok(());
        }
        if self.tried[i] == Some(scope.boot)
            || proof.values[i] != (30, 0)
            || proof.values[1 - i] != (14, 0)
            || scope.lane.slot != slot
            || !ctx.quiet(work)
            || !ctx.data.mode_connected(slot)
        {
            return Ok(());
        }
        let Some(first) = ctx.sample(work, scope.serial, true, proof.policy) else {
            return Ok(());
        };
        if first.workers.contains(&None) || !proof.sample.retained(&first) {
            return Ok(());
        }
        // Optional interfaces are pinned on admission. Missing or ambiguous
        // evidence is final for this process and run, including old kernels.
        self.tried[i] = Some(scope.boot);
        let Some(base) = records(ctx).filter(|pair| clean(slot, first.rows, *pair)) else {
            return Ok(());
        };
        ctx.policy.current(ctx.bus).map_err(|_| "NR authority")?;
        let io = work.io().map_err(|_| "NR transport")?;
        let cards = scope.cards;
        if io.ready().is_err()
            || io.journal_idle().is_err()
            || cards.iter().any(|&b| io.confirm_line(b).is_err())
            || ctx.policy.profile.claim_nr_read(slot, scope.boot).is_err()
        {
            return Ok(());
        }
        let serial = work.next_serial().map_err(|_| "NR serial")?;
        let io = work.io().map_err(|_| "NR transport")?;
        let marker = io.reserve(cards[i], serial, 1).map_err(|_| "NR journal")?;
        // Use the proof serial for comparisons. The journal always uses a
        // new serial for the one-shot handoff, never the existing proof.
        let until = now.saturating_add(PROBE_INTERVAL);
        let last = ctx.sample(work, scope.serial, true, proof.policy);
        let current = last.as_ref().is_some_and(|cut| {
            first.exact(cut)
                && cut.snapshot.scope.now_ns < until
                && ctx.data.mode_connected(slot)
                && records(ctx) == Some(base)
        });
        let io = work.io().map_err(|_| "NR transport")?;
        if current && cards.iter().all(|&b| io.confirm_line(b).is_ok()) {
            match io.write(marker, Output::NrConfigGet, until) {
                Ok(Delivery::Written) => {
                    self.pending = Some(Pending {
                        base,
                        slot,
                        start: now,
                        deadline: until.saturating_add(FRESH_NS),
                    });
                }
                Ok(Delivery::Unknown) => return Err("unconfirmed NR query".into()),
                Err(_) => (),
            }
        }
        io.settle(marker).map_err(|_| "NR journal completion")?;
        Ok(())
    }
}
