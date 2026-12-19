//! Typed, in-memory D17 receipt verification. No ingress or authority is
//! created here. Only an independent producer may supply a complete cut.
//! Never construct these witnesses from a spool, message, or card snapshot.
#![forbid(unsafe_code)]

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    hash::{Hash, Hasher},
    ops::Deref,
    sync::Arc,
};

pub mod owner;
mod transfer;
pub use transfer::{materialize, Materialized, Message, StagedProperties, Transfer, Unit, Witness};

// Keep even alternate formatting and diagnostic failures independent of
// private record fields. Shared<T> deliberately remains non-printable.
impl std::fmt::Debug for Capture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<private capture>")
    }
}
impl std::fmt::Debug for Unit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<private incoming unit>")
    }
}
impl std::fmt::Debug for Transfer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<private incoming cut>")
    }
}

/// Equality means identity, including for two otherwise equal leases. Keep
/// witnesses immutable for their lifetime. The wrapper has no Debug output.
pub struct Shared<T>(Arc<T>);
impl<T> Shared<T> {
    pub fn new(value: T) -> Self {
        Self(Arc::new(value))
    }
}
impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}
impl<T> Deref for Shared<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}
impl<T> PartialEq for Shared<T> {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl<T> Eq for Shared<T> {}
impl<T> Hash for Shared<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.0).hash(state)
    }
}

pub type Token = Shared<()>;
pub type Leases = [Option<Shared<Lease>>; 2];
pub type Parts = Vec<Shared<Part>>;
pub type Group = (u32, u8, u8);
pub type Deliveries = [Vec<Vec<Token>>; 2];

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Lease {
    pub channel: u8,
    pub run_ns: u64,
    pub epoch: u64,
    pub boundary: u64,
    pub first: u64,
}
#[derive(Clone)]
pub struct Completed {
    pub lease: Shared<Lease>,
    pub ordinal: u64,
}
#[derive(Clone)]
pub struct Capture {
    pub source: Token,
    pub lease: Shared<Lease>,
    pub event: u64,
    pub revision: u64,
    pub rows: Vec<Shared<Completed>>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Origin {
    pub lease: Lease,
    pub count: u64,
    pub owner_epoch: u32,
}
#[derive(Clone)]
pub struct Arrival {
    pub token: Token,
    pub lease: Shared<Lease>,
    pub owner_epoch: u32,
    pub series: Token,
    pub equivalent: Token,
}
#[derive(Clone)]
pub struct Part {
    pub token: Token,
    pub lease: Shared<Lease>,
    pub owner_epoch: u32,
    pub sender: Token,
    pub group: Option<Group>,
    pub pid: u8,
    pub dcs: u8,
    pub has_ports: bool,
}
#[derive(Clone)]
pub struct Receipt {
    pub capture: Shared<Capture>,
    pub leases: Shared<Leases>,
    pub owner_epoch: u32,
    pub markers: [Option<Origin>; 2],
    pub arrivals: Vec<Shared<Arrival>>,
    pub decoded: Shared<Parts>,
    pub deliveries: Deliveries,
    pub mask: u8,
}

#[derive(Clone)]
pub struct Context {
    pub lease: Shared<Lease>,
    pub mask: u8,
    pub floor: u64,
    pub secondary_only: bool,
}

/// Calls at entry and exit check that the authority and source still expose
/// the exact same immutable objects. A missing witness fails the whole cut.
pub trait Source {
    fn receipt(&self) -> Option<Shared<Receipt>>;
    fn completed(&self) -> Option<Shared<Capture>>;
    fn owners(&self) -> Option<Shared<Leases>>;
    fn parts(&self) -> Option<Shared<Parts>>;
    fn baseline(&self) -> u64;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error;
type Result<T> = std::result::Result<T, Error>;
fn check(value: bool) -> Result<()> {
    value.then_some(()).ok_or(Error)
}
/// Reject the all-ones sentinel even for fields where zero is meaningful.
pub fn sms_uint(value: u64, low: u64) -> bool {
    low <= value && value != u64::MAX
}
fn uint(n: u64) -> bool {
    sms_uint(n, 1)
}

/// Only confirm can construct this witness. The previous cut cannot be
/// replaced with an unchecked caller-provided record.
pub struct Confirmed {
    receipt: Shared<Receipt>,
    floor: u64,
    secondary_only: bool,
}
impl Confirmed {
    pub fn receipt(&self) -> &Shared<Receipt> {
        &self.receipt
    }
}

/// One lane per physical lease, including after withdrawing the other lane.
fn lane(proof: &Receipt, arrival: &Arrival) -> Result<usize> {
    let i = usize::from(proof.leases[1].as_ref() == Some(&arrival.lease));
    check(proof.leases[i].as_ref() == Some(&arrival.lease) && proof.mask & (1 << i) != 0)?;
    Ok(i)
}

fn prefix(proof: &Receipt, old: &Receipt) -> Result<()> {
    check(
        proof.leases == old.leases
            && proof.owner_epoch == old.owner_epoch
            && proof.mask & old.mask == proof.mask
            && old.capture.revision.checked_add(1) == Some(proof.capture.revision),
    )?;
    let mut kept = 0;
    for (a, p) in old.arrivals.iter().zip(old.decoded.iter()) {
        if proof.mask & (1 << lane(old, a)?) != 0 {
            check(proof.arrivals.get(kept) == Some(a) && proof.decoded.get(kept) == Some(p))?;
            kept += 1;
        }
    }
    check(old.mask != proof.mask || proof.arrivals.len() > kept)
}

#[derive(Clone, Hash, PartialEq, Eq)]
enum Family {
    Single(Token),
    Multi(u32, u8),
}
type Key = (usize, Token, Family, u8, u8);
type Pieces = BTreeMap<u8, (Token, Token)>;

fn group(i: usize, a: &Arrival, p: &Part) -> Result<(Key, u8, u8)> {
    check(matches!(p.dcs, 0 | 8) && !p.has_ports)?;
    let (family, total, index) = match p.group {
        Some((reference, total, index)) => {
            check(matches!(reference,0..=255|0x10000..=0x1ffff) && (1..=total).contains(&index))?;
            (Family::Multi(reference, total), total, index)
        }
        None => (Family::Single(a.equivalent.clone()), 1, 1),
    };
    Ok(((i, p.sender.clone(), family, p.pid, p.dcs), total, index))
}
fn ordered(pieces: &Pieces, total: u8) -> Option<Vec<Token>> {
    (pieces.len() == usize::from(total))
        .then(|| pieces.values().map(|(_, token)| token.clone()).collect())
}

fn origin(lease: &Lease, owner_epoch: u32, floor: u64, count: u64) -> Result<Origin> {
    let count = floor.checked_add(count).filter(|n| uint(*n)).ok_or(Error)?;
    Ok(Origin {
        lease: *lease,
        owner_epoch,
        count,
    })
}

fn verify(ctx: &Context, proof: &Receipt) -> Result<()> {
    let mut series = HashMap::new();
    let mut membership = HashMap::new();
    let mut copies = HashMap::new();
    let mut seen = HashSet::new();
    let mut groups: HashMap<Key, Pieces> = HashMap::new();
    let mut counts = [0u64; 2];
    let mut done = Deliveries::default();
    for (a, p) in proof.arrivals.iter().zip(proof.decoded.iter()) {
        check(
            a.token == p.token
                && a.lease == p.lease
                && a.owner_epoch == proof.owner_epoch
                && p.owner_epoch == proof.owner_epoch
                && seen.insert(a.token.clone()),
        )?;
        let i = lane(proof, a)?;
        counts[i] += 1;
        let (key, total, index) = group(i, a, p)?;
        // One independent series per group and one position per exact copy.
        check(
            series
                .entry(key.clone())
                .or_insert_with(|| a.series.clone())
                == &a.series
                && membership
                    .entry(a.series.clone())
                    .or_insert_with(|| key.clone())
                    == &key
                && copies
                    .entry((i, a.equivalent.clone()))
                    .or_insert_with(|| (key.clone(), index))
                    == &(key.clone(), index),
        )?;
        let pieces = groups.entry(key).or_default();
        if let Some((copy, _)) = pieces.get(&index) {
            check(copy == &a.equivalent)?;
            continue;
        }
        pieces.insert(index, (a.equivalent.clone(), a.token.clone()));
        if let Some(tokens) = ordered(pieces, total) {
            check(done[i].len() < 16)?;
            done[i].push(tokens);
        }
    }
    for i in 0..2 {
        let marker = if counts[i] == 0 {
            None
        } else {
            Some(origin(
                proof.leases[i].as_ref().ok_or(Error)?,
                proof.owner_epoch,
                ctx.floor,
                counts[i],
            )?)
        };
        check(proof.markers[i] == marker && done[i] == proof.deliveries[i])?;
    }
    check(
        proof.capture.rows.len() == done[1].len()
            && proof
                .capture
                .rows
                .iter()
                .enumerate()
                .all(|(index, row)| row.lease == ctx.lease && row.ordinal == index as u64 + 1),
    )
}

pub fn confirm(
    ctx: &Context,
    source: &impl Source,
    batch: &Shared<Capture>,
    previous: Option<&Confirmed>,
) -> Result<Confirmed> {
    let proof = source.receipt().ok_or(Error)?;
    check(
        &proof.capture == batch
            && proof.owner_epoch != 0
            && proof.leases[1].as_ref() == Some(&ctx.lease)
            && source.owners().as_ref() == Some(&proof.leases)
            && proof.arrivals.len() == proof.decoded.len()
            && proof.arrivals.len() <= 2 * 16 * 255
            && source.parts().as_ref() == Some(&proof.decoded)
            && matches!(proof.mask, 1..=3),
    )?;
    if ctx.secondary_only {
        check(
            proof.mask == 2
                && proof.leases[0].is_none()
                && proof.deliveries[0].is_empty()
                && proof.markers[0].is_none()
                && source.baseline() == ctx.floor
                && ctx.floor <= 16
                && proof.arrivals.len() as u64 <= 16 - ctx.floor,
        )?;
    }
    for (i, channel) in [193, 195].into_iter().enumerate() {
        if i == 0 && ctx.secondary_only {
            continue;
        }
        let o = proof.leases[i].as_ref().ok_or(Error)?;
        check(
            o.channel == channel
                && o.run_ns == ctx.lease.run_ns
                && [o.run_ns, o.epoch, o.boundary, o.first]
                    .into_iter()
                    .all(uint)
                && o.epoch <= o.boundary
                && o.boundary <= o.first,
        )?;
    }
    if let Some(old) = previous {
        check(ctx.floor == old.floor && ctx.secondary_only == old.secondary_only)?;
        if proof != old.receipt {
            prefix(&proof, &old.receipt)?;
        }
    } else {
        check(
            proof.mask == ctx.mask
                && batch.revision == 1
                && proof.arrivals.is_empty()
                && batch.rows.is_empty(),
        )?;
    }
    if previous.is_none_or(|old| proof != old.receipt) {
        verify(ctx, &proof)?;
    }
    check(
        source.parts().as_ref() == Some(&proof.decoded)
            && source.owners().as_ref() == Some(&proof.leases)
            && source.receipt().as_ref() == Some(&proof)
            && source.completed().as_ref() == Some(batch),
    )?;
    Ok(Confirmed {
        receipt: proof,
        floor: ctx.floor,
        secondary_only: ctx.secondary_only,
    })
}
