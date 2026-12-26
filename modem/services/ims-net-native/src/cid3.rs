// SPDX-License-Identifier: GPL-2.0-or-later
//! Optional primary-only evidence. This never selects a lease, changes a
//! modem session or makes an ambiguous dump usable. Only an observed
//! predecessor of the current committed CID can be retired.
use crate::{Binding, Identity, Lease, Match, Port, Route, Source, MAX_ROUTE_SECONDS};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Lifetime {
    run: u64,
    owner: u32,
    epoch: u64,
    card: u64,
    index: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Cycle {
    key: Lifetime,
    number: u32,
    closed: u32,
    act: u32,
    config: u32,
}

#[derive(Clone, Copy)]
pub(crate) struct Receipt {
    cycle: Cycle,
    now: u32,
}

impl Receipt {
    pub fn parse(raw: &[u8], index: u32) -> Option<Self> {
        let mut words = std::str::from_utf8(raw)
            .ok()?
            .strip_suffix('\n')?
            .split(' ');
        let mut next = |key| {
            let (field, value) = words.next()?.split_once('=')?;
            let n = value.parse::<u64>().ok()?;
            (field == key && value == n.to_string() && n != u64::MAX).then_some(n)
        };
        if next("version")? != 1
            || next("channel")? != 193
            || next("cid")? != 3
            || next("ifindex")? != u64::from(index)
            || index == 0
            || index > i32::MAX as u32
        {
            return None;
        }
        let key = Lifetime {
            index,
            run: next("run_ns")?,
            owner: next("owner")?.try_into().ok()?,
            epoch: next("epoch")?,
            card: next("card_event")?,
        };
        let number = next("opens")?;
        if key.run == 0
            || key.owner == 0
            || key.owner == u32::MAX
            || key.epoch == 0
            || key.epoch > key.card
            || number == 0
            || number >= u64::from(u32::MAX)
            || next("configs")? != number
            || next("published")? != number
            || next("losses")? != number - 1
        {
            return None;
        }
        let cycle = Cycle {
            key,
            number: number as u32,
            closed: next("closed_cs")?.try_into().ok()?,
            act: next("act_cs")?.try_into().ok()?,
            config: next("config_cs")?.try_into().ok()?,
        };
        let now = next("now_cs")?.try_into().ok()?;
        // Never order across wrap, even though the normal lease path can.
        (words.next().is_none()
            && (cycle.closed == 0) == (number == 1)
            && cycle.closed < cycle.act
            && cycle.act <= cycle.config
            && cycle.config <= now)
            .then_some(Self { cycle, now })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Address {
    pub source: Source,
    pub updated: u32,
}

#[derive(Default)]
pub(crate) struct Addresses {
    pub local: Option<Address>,
    pub global: [Option<Address>; 2],
}

#[derive(Clone, Copy)]
pub(crate) struct Snapshot {
    receipt: Receipt,
    local: Address,
    first: Address,
    second: Option<Address>,
}

impl Snapshot {
    pub fn new(before: Receipt, rows: Addresses, after: Receipt) -> Option<Self> {
        if before.cycle != after.cycle || before.now > after.now {
            return None;
        }
        let local = rows.local?;
        let first = rows.global[0]?;
        let second = rows.global[1];
        for a in [Some(local), Some(first), second].into_iter().flatten() {
            if a.source.created == 0
                || a.updated < a.source.created
                || a.updated > after.now
                || a.source.address.octets()[8..] != local.source.address.octets()[8..]
            {
                return None;
            }
        }
        Some(Self {
            receipt: after,
            local,
            first,
            second,
        })
    }
}

#[derive(Clone, Copy)]
struct Owned {
    before: Snapshot,
    routes: [Route; 2],
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Plan {
    cycle: Cycle,
    local: Address,
    old: Address,
    new: Address,
}

impl Plan {
    pub fn targets(&self, index: u32) -> bool {
        self.cycle.key.index == index
    }
    pub fn remove(&self) -> Source {
        self.old.source
    }
    pub fn remaining(&self) -> Source {
        self.new.source
    }
    pub fn readback(&self, port: &impl Port, owner: &Binding) -> bool {
        port.primary_snapshot(owner).is_some_and(|s| {
            s.receipt.cycle == self.cycle
                && s.local == self.local
                && s.first == self.new
                && s.second.is_none()
        })
    }
}

impl Owned {
    fn plan(&self, owner: &Binding, after: Snapshot) -> Option<Plan> {
        let c = after.receipt.cycle;
        let old = self.before.first;
        let prior = self.before.receipt;
        let (stale, new) = match (after.first, after.second?) {
            (a, b) if a.source == old.source => (a, b),
            (a, b) if b.source == old.source => (b, a),
            _ => return None,
        };
        if c.key != prior.cycle.key
            || c.number != prior.cycle.number + 1
            || self.routes[0].iface != owner.iface
            || self.before.local != after.local
            || prior.now >= c.closed
            || stale.updated < old.updated
            || stale.updated >= c.closed
            || self.routes.iter().any(|r| r.peer == new.source.address)
            || new.source.created <= c.act
            || (new.source.created.wrapping_sub(stale.source.created) as i32) <= 0
            || after.receipt.now - c.config > MAX_ROUTE_SECONDS * 100
            || new.source.address.octets()[..8] == stale.source.address.octets()[..8]
        {
            return None;
        }
        Some(Plan {
            cycle: c,
            local: after.local,
            old: stale,
            new,
        })
    }
}

#[derive(Default)]
pub(crate) struct History {
    last: Option<(Identity, Source)>,
    recheck: Option<([Route; 2], u8)>,
    owned: Option<Owned>,
    pending: Option<(Plan, u32)>,
}

impl History {
    pub fn interrupt(&mut self) {
        self.pending = None;
        self.recheck = None;
    }

    /// Arm only after both routes were confirmed by this live process.
    /// No extra polling and no adoption of another process's routes.
    pub fn ready(
        &mut self,
        port: &impl Port,
        owner: &Binding,
        lease: Lease,
        installed: [Option<Route>; 2],
    ) {
        self.pending = None;
        let retry = self.recheck.take();
        let key = (owner.iface, lease.source);
        let left = if self.last == Some(key) {
            let Some((routes, left)) = retry else {
                return;
            };
            if routes.map(Some) != installed {
                return;
            }
            left
        } else {
            self.last = Some(key);
            self.owned = None;
            2
        };
        let [Some(a), Some(b)] = installed else {
            return;
        };
        if a.peer == b.peer
            || lease.valid_s != u32::MAX
            || [a, b].iter().any(|r| (r.iface, r.source) != key)
        {
            return;
        }
        let result = port.primary_capture(owner);
        if ![a, b]
            .iter()
            .all(|r| matches!(port.route(*r), Ok(Match::Exact(_))))
            || !port.binding().is_ok_and(|v| v == *owner)
            || port.stopping()
        {
            return;
        }
        match result {
            // At most the next two ordinary Ready turns. No timer, action
            // retry or inheritance across owner, route or source changes.
            Err(crate::Fault::ReceiptPending) if left > 0 => {
                self.recheck = Some(([a, b], left - 1));
            }
            Ok(before)
                if before.second.is_none()
                    && before.first.source == lease.source
                    && before.first.source.created > before.receipt.cycle.act =>
            {
                self.owned = Some(Owned {
                    before,
                    routes: [a, b],
                });
            }
            _ => (),
        }
    }

    pub fn confirm(
        &mut self,
        port: &impl Port,
        owner: &Binding,
        source: Option<Source>,
    ) -> Option<Plan> {
        self.recheck = None;
        let pending = self.pending.take();
        let previous = self.owned?;
        if Some(previous.before.first.source) != source || previous.routes[0].iface != owner.iface {
            return None;
        }
        let snapshot = port.primary_snapshot(owner)?;
        let plan = previous.plan(owner, snapshot)?;
        let now = snapshot.receipt.now;
        let [Some(a), Some(b)] = owner.alias.as_ref()?.peers else {
            return None;
        };
        let missing = |route: Route| matches!(port.route(route), Ok(Match::Missing));
        if !previous.routes.into_iter().all(missing)
            || ![a, b].into_iter().all(|peer| {
                missing(Route {
                    iface: owner.iface,
                    peer,
                    source: plan.remaining(),
                })
            })
        {
            return None;
        }
        if !pending.is_some_and(|(p, at)| p == plan && at < now) {
            self.pending = Some((plan, now));
            return None;
        }
        // Third full dump immediately before the single targeted operation.
        let last = port.primary_snapshot(owner)?;
        if last.receipt.now < now || previous.plan(owner, last)? != plan {
            return None;
        }
        self.owned = None;
        Some(plan)
    }
}
