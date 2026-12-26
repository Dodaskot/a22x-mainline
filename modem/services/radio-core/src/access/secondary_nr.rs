//! Optional, read-only SIM2 indication. Each poll independently brackets
//! its record with two accepted sim2_v2 lines. No cached SCG or time-to-live.
use crate::{
    access::{secondary, Access, LTE, NR},
    Binding, Error,
};
use a22x_telephony::registration::{CardKey, Snapshot, Status, MAX_RECORD};

/// Require a byte-for-byte match after the version prefix, including all
/// domain events. The caller has already checked source ownership and run.
fn indication(
    sample: Snapshot,
    before: &[u8],
    nr: &[u8],
    after: &[u8],
    now_boot_ns: u64,
) -> Option<bool> {
    if before != after || nr.len() > MAX_RECORD || !nr.is_ascii() || now_boot_ns == u64::MAX {
        return None;
    }
    let ps = sample.ps()?;
    if sample.status() != Status::Ready
        || !ps.registered()
        || ps.act != 33
        || ps.event <= sample.key().card_event
    {
        return None;
    }
    let fields = after.strip_prefix(b"version=2 ")?.strip_suffix(b"\n")?;
    let tail = nr
        .strip_prefix(b"version=1 ")?
        .strip_prefix(fields)?
        .strip_prefix(b" observed_boot_ns=")?
        .strip_suffix(b"\n")?;
    let (observed, scg) = std::str::from_utf8(tail).ok()?.split_once(" scg=")?;
    if observed.is_empty()
        || observed.len() > 20
        || observed.starts_with('0')
        || !observed.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let observed = observed.parse::<u64>().ok()?;
    if !(sample.key().run_ns..=now_boot_ns).contains(&observed) {
        return None;
    }
    match scg {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    }
}

/// Parse the optional sim2_nr_v1 line between this poll's accepted SIM2
/// snapshots. None means unavailable, including an older kernel.
pub fn secondary_nr(
    before: &[u8],
    nr: Option<&[u8]>,
    after: &[u8],
    now_boot_ns: u64,
) -> Option<bool> {
    let line = nr?;
    let sample = Snapshot::parse(after).ok()?;
    indication(sample, before, line, after, now_boot_ns)
}

fn with_nr(base: u32, scg: Option<bool>) -> u32 {
    let base = base & !NR;
    if base & LTE != 0 && scg == Some(true) {
        base | NR
    } else {
        base
    }
}

/// Apply only to the independently projected SIM2 access mask, on **every**
/// poll, including an absent or failed optional read. Never introduce LTE.
pub fn secondary_technologies(
    base: u32,
    before: &[u8],
    nr: Option<&[u8]>,
    after: &[u8],
    now_boot_ns: u64,
) -> u32 {
    if base == NR && before == after && Snapshot::parse(after).is_ok_and(|s| s.standalone_nr()) {
        return NR;
    }
    with_nr(base, secondary_nr(before, nr, after, now_boot_ns))
}

/// Typed form for owners that also publish the per-binding MM properties.
/// A missing optional record never invalidates an accepted base snapshot.
pub fn secondary_with_nr(
    owner: Binding,
    confirmed: CardKey,
    available: bool,
    before: &[u8],
    nr: Option<&[u8]>,
    after: &[u8],
    now_boot_ns: u64,
) -> Result<Access, Error> {
    let sample = Snapshot::parse(after).map_err(|_| Error::Protocol)?;
    let mut access = secondary(owner, confirmed, sample, available)?;
    if access.technologies == NR && before != after {
        // Never convert a transition from LTE+SCG to an SA indicator.
        access.technologies = 0;
    } else if access.technologies & LTE != 0 {
        access.scg = nr.and_then(|line| indication(sample, before, line, after, now_boot_ns));
        access.technologies = with_nr(access.technologies, access.scg);
    }
    Ok(access)
}
