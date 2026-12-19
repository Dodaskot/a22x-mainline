// SPDX-License-Identifier: GPL-2.0-or-later
//! One-way offline checks for the reviewed synthetic .9/.6 pair. A machine
//! begins with an independently checked cold launch. No next-boot digest can
//! be substituted here. All tokens are process-local and non-cloneable.
use crate::{
    ADAPTER, Bus, Digest, FIXTURES, FileId, Host, MANAGER, MANIFEST, Mark, Name, Owner, Result,
    Seal, Transcript, generation, require,
};

/// The immutable selected image, including a verified selection receipt,
/// both components and the exact markers for directory mode and contents.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Cold<'a> {
    /// Monotonic capture ordinal. Each call consumes two newer observations.
    pub ordinal: u64,
    pub host: Host<'a>,
    pub manifest: &'a str,
    pub manager: &'a str,
    pub adapter: &'a str,
    pub selected: Seal,
    pub mm_pid: u32,
    pub run_ns: [u64; 2],
}

impl Cold<'_> {
    fn identity(self) -> Result<Digest> {
        require(
            FIXTURES
                && self.manifest == MANIFEST
                && self.manager == MANAGER
                && self.adapter == ADAPTER,
            "unreviewed-pair",
        )?;
        let mut t = Transcript::new("a22x-cold-pair-v1");
        t.field(self.manifest);
        t.field(self.manager);
        t.field(self.adapter);
        self.selected.verify(&mut t, "wrong-pair-selection")?;
        let h = self.host;
        h.verify(&mut t, Some(true), true)?;
        require(
            self.mm_pid > 1
                && self.mm_pid != h.bus.daemon_pid
                && h.manager.unit.main_pid == self.mm_pid
                && h.manager.unit.control_pid == 0,
            "wrong-mm-pid",
        )?;
        t.number(self.mm_pid.into());
        t.number(generation(self.run_ns)?);
        t.end()
    }
    fn start(self) -> Result<Digest> {
        let id = self.identity()?;
        let h = self.host;
        h.free()?;
        h.guards.check(Mark::Absent, Mark::Absent)?;
        require(
            h.manager.unit.active == "activating" && h.adapter.unit.stopped(),
            "wrong-start-order",
        )?;
        Ok(id)
    }
}

/// Normalized numeric object identities from checked MM object paths.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Line {
    pub slot: u8,
    pub modem: u64,
    pub sim: u64,
    pub generation: u64,
    pub flags: u32,
    pub active: bool,
    pub ussd_state: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Kind {
    Call,
    Sms,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Child {
    pub kind: Kind,
    pub number: u64,
    pub slot: u8,
    pub generation: u64,
    pub pending: bool,
}

/// Independent inspection counters from the same MM responder. A collector
/// must supply None on error, including unreadable or dangling child objects.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Work {
    pub pending: u32,
    pub unbound_calls: u32,
    pub voice: u32,
    pub sms: u32,
    pub ussd: u32,
    pub uncertain: u32,
}

impl Work {
    pub const QUIET: Self = Self {
        pending: 0,
        unbound_calls: 0,
        voice: 0,
        sms: 0,
        ussd: 0,
        uncertain: 0,
    };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ActivationSeal {
    pub pid: u32,
    pub process: FileId,
    pub binary: FileId,
    pub size: u64,
    pub stamp: u64,
}

impl Bus<'_> {
    fn activation(self) -> ActivationSeal {
        ActivationSeal {
            pid: self.daemon_pid,
            process: self.daemon[0].process,
            binary: self.trusted_exe,
            size: self.exe_size,
            stamp: self.exe_stamp,
        }
    }
}

/// The canonical prepared/active record, decoded by a trusted collector.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Record<'a> {
    pub bus_id: &'a str,
    pub manager: Owner<'a>,
    pub client: u32,
    pub generations: [u64; 2],
    pub daemon: Option<ActivationSeal>,
}

/// Observations are collected with automatic activation disabled. A change of
/// name during a capture invalidates it even if the spelling later returns.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Observation<'a> {
    pub boot: Cold<'a>,
    pub client: u32,
    pub local_policy: Seal,
    pub sender: &'a str,
    pub mm_after: Name<'a>,
    pub ofono_after: Name<'a>,
    pub stable_names: bool,
    pub snapshot_version: u32,
    pub lines: [Line; 2],
    /// Checked unique MM children in ascending (kind, object number) order.
    pub children: &'a [Child],
    pub work: Option<Work>,
    pub record: Option<Record<'a>>,
    /// Connection credentials of the adapter candidate before publication,
    /// then credentials of the actual name owner.
    pub adapter: Option<Owner<'a>>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Stage {
    Prepare,
    Prepared,
    Claim,
    Published,
}

impl Observation<'_> {
    fn quiet(self, t: &mut Transcript) -> Result<()> {
        require(
            self.snapshot_version == 1
                && self.lines[0].modem != self.lines[1].modem
                && self.lines[0].sim != self.lines[1].sim,
            "wrong-line-shape",
        )?;
        for (index, line) in self.lines.iter().enumerate() {
            // Voice, SMS, USSD and release-after-answer. Bound USSD, busy
            // or uncertain SMS and unknown flags all block admission.
            require(
                usize::from(line.slot) == index + 1
                    && line.generation != 0
                    && line.active
                    && line.flags == (1 | 2 | 4 | 64)
                    && line.ussd_state == 1,
                "line-not-ready",
            )?;
            t.number(line.modem);
            t.number(line.sim);
            t.number(line.generation);
        }
        require(
            self.work == Some(Work::QUIET) && self.children.len() <= 4096,
            "pending-or-unknown",
        )?;
        let mut previous = None;
        for child in self.children {
            let key = (child.kind, child.number);
            require(
                previous.is_none_or(|p| p < key)
                    && !child.pending
                    && matches!(child.slot, 1 | 2)
                    && self.lines[usize::from(child.slot) - 1].generation == child.generation,
                "stale-child",
            )?;
            previous = Some(key);
        }
        Ok(())
    }

    fn verify(self, cold: Digest, stage: Stage) -> Result<Identity> {
        require(self.boot.identity()? == cold, "changed-cold-identity")?;
        let h = self.boot.host;
        require(
            self.stable_names && h.mm_owner == self.mm_after && h.ofono_owner == self.ofono_after,
            "unstable-bus-owner",
        )?;
        let Name::Taken(mm) = h.mm_owner else {
            return Err("missing-mm-owner");
        };
        require(
            self.sender == mm.name && h.manager.unit.active == "active",
            "wrong-mm-responder",
        )?;
        let mut t = Transcript::new("a22x-mm-authority-v1");
        h.bus.service(mm, self.boot.mm_pid, &mut t)?;
        require(
            self.client != 0 && self.client != u32::MAX,
            "invalid-client",
        )?;
        self.local_policy.verify(&mut t, "unknown-client-policy")?;
        t.number(self.client.into());
        self.quiet(&mut t)?;
        let manager = t.end()?;
        let (prepared, active) = match stage {
            Stage::Prepare => (Mark::Absent, Mark::Absent),
            Stage::Prepared => (Mark::Present, Mark::Absent),
            Stage::Claim | Stage::Published => (Mark::Absent, Mark::Present),
        };
        h.guards.check(prepared, active)?;
        let expected = (stage != Stage::Prepare).then(|| Record {
            bus_id: h.bus.id,
            manager: mm,
            client: self.client,
            generations: self.lines.map(|l| l.generation),
            daemon: (h.stock.manager_activatable == Some(true)).then(|| h.bus.activation()),
        });
        require(self.record == expected, "wrong-guard-record")?;
        let unit = h.adapter.unit;
        let adapter = if stage == Stage::Prepare {
            require(
                unit.stopped() && h.ofono_owner == Name::Free && self.adapter.is_none(),
                "adapter-not-idle",
            )?;
            None
        } else {
            let guest = self.adapter.ok_or("missing-adapter")?;
            let mut proof = Transcript::new("a22x-adapter-authority-v1");
            h.bus.service(guest, unit.main_pid, &mut proof)?;
            require(
                guest.name != mm.name && guest.pid != mm.pid,
                "shared-process",
            )?;
            if stage == Stage::Published {
                require(
                    unit.active == "active"
                        && unit.control_pid == 0
                        && h.ofono_owner == Name::Taken(guest),
                    "wrong-ofono-owner",
                )?;
            } else {
                require(
                    unit.active == "activating" && h.ofono_owner == Name::Free,
                    "early-ofono-owner",
                )?;
            }
            Some(proof.end()?)
        };
        Ok(Identity { manager, adapter })
    }
}

#[derive(Eq, PartialEq)]
struct Identity {
    manager: Digest,
    adapter: Option<Digest>,
}

struct Track {
    cold: Digest,
    last: u64,
    current: Option<Identity>,
}

impl Track {
    fn observe(&mut self, rows: [&Observation<'_>; 2], stage: Stage) -> Result<()> {
        let [first, last] = rows;
        require(
            self.last < first.boot.ordinal && first.boot.ordinal < last.boot.ordinal,
            "stale-observation",
        )?;
        let observed = first.verify(self.cold, stage)?;
        let second = last.verify(self.cold, stage)?;
        require(
            observed == second && first.lines == last.lines && first.children == last.children,
            "changed-snapshot",
        )?;
        if let Some(old) = &self.current {
            require(
                old.manager == observed.manager
                    && (old.adapter.is_none() || old.adapter == observed.adapter),
                "changed-authority",
            )?;
        }
        self.current = Some(observed);
        self.last = last.boot.ordinal;
        Ok(())
    }
}

pub struct ReadOnly(Track);
pub struct Prepared(Track);
pub struct Starting(Track);
pub struct Claim(Track);
pub struct Published(Option<Track>);

/// Only MM may be starting at this point, and the SMS writer must be skipped.
pub fn check_start(rows: [&Cold<'_>; 2]) -> Result<ReadOnly> {
    let [a, b] = rows;
    require(a.ordinal > 0 && a.ordinal < b.ordinal, "stale-observation")?;
    let cold = a.start()?;
    require(cold == b.start()?, "changed-cold-identity")?;
    Ok(ReadOnly(Track {
        cold,
        last: b.ordinal,
        current: None,
    }))
}

impl ReadOnly {
    pub fn prepare(mut self, rows: [&Observation<'_>; 2]) -> Result<Prepared> {
        self.0.observe(rows, Stage::Prepare)?;
        Ok(Prepared(self.0))
    }
}
impl Prepared {
    pub fn starting(mut self, rows: [&Observation<'_>; 2]) -> Result<Starting> {
        self.0.observe(rows, Stage::Prepared)?;
        Ok(Starting(self.0))
    }
}
impl Starting {
    /// The active record must already be durable before the name is taken.
    pub fn before_claim(mut self, rows: [&Observation<'_>; 2]) -> Result<Claim> {
        self.0.observe(rows, Stage::Claim)?;
        Ok(Claim(self.0))
    }
}
impl Claim {
    pub fn published(mut self, rows: [&Observation<'_>; 2]) -> Result<Published> {
        self.0.observe(rows, Stage::Published)?;
        Ok(Published(Some(self.0)))
    }
}
impl Published {
    /// Recheck before each decision. A failure permanently consumes the
    /// previous evidence. No owner may inherit another owner's admission.
    pub fn revalidate(&mut self, rows: [&Observation<'_>; 2]) -> Result<()> {
        let mut track = self.0.take().ok_or("revoked")?;
        track.observe(rows, Stage::Published)?;
        self.0 = Some(track);
        Ok(())
    }
    /// Lost name, failed capture or unknown dispatch result, even if a
    /// replacement owner subsequently presents otherwise identical facts.
    pub fn revoke(&mut self) {
        self.0 = None;
    }
}
