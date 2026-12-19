// SPDX-License-Identifier: GPL-2.0-or-later
use crate::{
    ADAPTER, Bus, Digest, FIXTURES, Host, Intent, MANAGER, Mark, Owner, Profile, Result, Seal,
    Transcript, generation, require,
};

/// Independently verified component metadata from the target manifest.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Versions<'a> {
    pub userspace: &'a str,
    pub manager: Option<&'a str>,
    pub adapter: Option<&'a str>,
}

impl Versions<'_> {
    pub(crate) fn verify(self, intent: &Intent<'_>, out: &mut Transcript) -> Result<Option<bool>> {
        let printable = |s: &str| {
            s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                && s.len() <= 63
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-' | b'~'))
        };
        require(
            printable(self.userspace)
                && self.adapter.is_none_or(printable)
                && self.manager.is_some() == intent.target.manager()
                && self.adapter.is_some() == intent.target.adapter(),
            "component-version",
        )?;
        if intent.target == Profile::Pair
            || self.manager == Some("0.1.9")
            || intent.mm == Some(MANAGER)
        {
            require(
                FIXTURES
                    && self.userspace == "0.2.1+rust.13"
                    && self.manager == Some("0.1.9")
                    && intent.mm == Some(MANAGER)
                    && self.adapter.is_none_or(|v| v == "0.1.6")
                    && intent.ofono.is_none_or(|p| p == ADAPTER),
                "unreviewed-pair",
            )?;
        }
        let inbox = match self.manager {
            None => None,
            Some("0.1.0" | "0.1.1") => Some(false),
            Some("0.1.2" | "0.1.3" | "0.1.4" | "0.1.5" | "0.1.8" | "0.1.9") => Some(true),
            _ => return Err("unknown-mm-version"),
        };
        out.field(self.userspace);
        out.field(self.manager.unwrap_or_default());
        out.field(self.adapter.unwrap_or_default());
        Ok(inbox)
    }
}

/// Checked independently at retirement, not inferred from absence of a PID.
/// The monotonic retirement ordinal is local to the same captured transition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Retired<'a> {
    pub receipt: &'a str,
    pub bus_id: &'a str,
    pub owner: Owner<'a>,
    pub ordinal: u64,
    pub status: Seal,
    pub pending: Option<u32>,
    pub uncertain: Option<u32>,
    pub clean_exit: bool,
    pub restarts: u32,
}
impl Retired<'_> {
    fn verify(self, bus: Bus<'_>, receipt: &str, out: &mut Transcript) -> Result<()> {
        require(
            self.receipt == receipt && self.bus_id == bus.id && self.ordinal != 0,
            "wrong-retirement",
        )?;
        require(
            self.pending == Some(0)
                && self.uncertain == Some(0)
                && self.clean_exit
                && self.restarts == 0,
            "retirement-incomplete",
        )?;
        self.status.verify(out, "retirement-unproven")?;
        bus.service(self.owner, self.owner.pid, out)?;
        out.number(self.ordinal);
        Ok(())
    }
}

/// This proof concerns the *running* receipt. If a pair was in use, the
/// adapter must have retired before MM, with both authorities now gone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Retirement<'a> {
    pub manager: Option<Retired<'a>>,
    pub adapter: Option<Retired<'a>>,
    pub run_ns: Option<[u64; 2]>,
    pub generations: Option<[u64; 2]>,
}

impl Retirement<'_> {
    fn verify(self, request: &Intent<'_>, bus: Bus<'_>, out: &mut Transcript) -> Result<()> {
        let mm = request.running.manager();
        let adapter = request.running.adapter();
        require(
            mm == self.manager.is_some()
                && adapter == self.adapter.is_some()
                && mm == self.run_ns.is_some()
                && (mm || adapter) == self.generations.is_some(),
            "missing-retirement",
        )?;
        if let Some(adapter) = self.adapter {
            adapter.verify(bus, request.running_receipt, out)?;
        }
        if let Some(mm) = self.manager {
            mm.verify(bus, request.running_receipt, out)?;
            if let Some(adapter) = self.adapter {
                require(
                    adapter.ordinal < mm.ordinal
                        && adapter.owner.name != mm.owner.name
                        && adapter.owner.pid != mm.owner.pid,
                    "wrong-retirement-order",
                )?;
            }
        }
        if let Some(values) = self.run_ns {
            out.number(generation(values)?);
        }
        if let Some(values) = self.generations {
            for g in values {
                require(g != 0, "missing-line-generation")?;
                out.number(g);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Snapshot<'a> {
    /// Measured from the verified running and candidate images during this
    /// phase. Blindly copying the selector's requested intent is insufficient.
    pub observed: Intent<'a>,
    pub versions: Versions<'a>,
    pub host: Host<'a>,
    pub attempts: Option<u8>,
    pub retired: Retirement<'a>,
}

/// Review or publish a *future boot preference*. The current, independently
/// identified Python manager may still be serving this boot. This result may
/// never stand in for the stopped owner checks at the point of handover.
pub fn evaluate(request: &Intent<'_>, snapshot: Snapshot<'_>) -> Result<Digest> {
    decide(request, snapshot, Boundary::NextBoot)
}

/// Check the actual transfer boundary. Both names must now be free and
/// both providers stopped, including any previously running Python manager.
/// The returned digest has a separate domain from a next-boot preference.
pub fn handover(request: &Intent<'_>, snapshot: Snapshot<'_>) -> Result<Digest> {
    decide(request, snapshot, Boundary::Handover)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Boundary {
    NextBoot,
    Handover,
}

fn decide(request: &Intent<'_>, snapshot: Snapshot<'_>, boundary: Boundary) -> Result<Digest> {
    require(*request == snapshot.observed, "stale-admission")?;
    let mut out = Transcript::new(match boundary {
        Boundary::NextBoot => "a22x-next-boot-admission-v1",
        Boundary::Handover => "a22x-stopped-handover-v1",
    });
    request.bind(&mut out)?;
    let inbox = snapshot.versions.verify(request, &mut out)?;
    let attempts = snapshot
        .attempts
        .filter(|v| *v <= 2)
        .ok_or("attempt-limit-or-unknown")?;
    out.field([attempts]);
    let h = snapshot.host;
    h.verify(&mut out, inbox, false)?;
    h.guards.check(Mark::Absent, Mark::Absent)?;
    require(h.adapter.unit.stopped(), "ofono-still-running")?;
    let mm = h.manager.unit;
    if boundary == Boundary::NextBoot && !request.running.manager() && mm.active == "active" {
        require(h.ofono_owner == crate::Name::Free, "occupied-org.ofono")?;
        let crate::Name::Taken(owner) = h.mm_owner else {
            return Err("unconfirmed-python-mm");
        };
        require(mm.control_pid == 0, "mm-transition-pending")?;
        h.bus.service(owner, mm.main_pid, &mut out)?;
        require(
            snapshot
                .retired
                .adapter
                .is_none_or(|old| old.owner.name != owner.name && old.owner.pid != owner.pid),
            "shared-process",
        )?;
    } else {
        h.free()?;
        require(mm.stopped(), "mm-still-running")?;
    }
    out.field(h.manager.unit.active);
    out.field(h.adapter.unit.active);
    out.field(h.adapter.python.active);
    snapshot.retired.verify(request, h.bus, &mut out)?;
    out.end()
}

/// Thin adapter for the selector's Admission trait. Every check evaluates
/// a newly collected snapshot. Callers compare all three returned digests.
pub struct Admission<F>(pub F);

impl<F> Admission<F> {
    pub fn check<'a>(&self, intent: &Intent<'_>) -> Result<Digest>
    where
        F: Fn(&Intent<'_>) -> Result<Snapshot<'a>>,
    {
        evaluate(intent, (self.0)(intent)?)
    }
}
