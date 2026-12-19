// SPDX-License-Identifier: MIT
//! The Python marker is the primary one-shot barrier. An additional receipt
//! binds a committed claim to its owner generation and action serial. A
//! missing companion must never turn a present marker into an absent one.
use super::sys::{self, Dir, Stamp};
use super::{Binding, CardKey, Effect, Error, Lookup, Outcome, Pair, Result, Ticket};
use a22x_profile_service::MarkerMetadata;
use std::ffi::{CStr, CString};
use std::io::{self, Write};
use std::os::unix::fs::FileExt;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Lookup,
    Pair,
    Attach,
}
impl Kind {
    fn label(self) -> &'static str {
        match self {
            Self::Lookup => "lookup",
            Self::Pair => "pair",
            Self::Attach => "attach",
        }
    }
}

struct Paths {
    marker: CString,
    owner: CString,
}

impl Paths {
    fn new(key: CardKey, kind: Kind) -> Self {
        let base = format!(
            "a22x-secondary-{}-{}-{}-{}",
            kind.label(),
            key.run_ns,
            key.epoch,
            key.card_event
        );
        // Only static labels and decimal integers, never subscriber data.
        Self {
            owner: CString::new(format!("{base}.owner-v1")).unwrap(),
            marker: CString::new(base).unwrap(),
        }
    }

    fn present(&self, dir: &Dir) -> Result<bool> {
        Ok(dir.entry(&self.marker)?.is_some() || dir.entry(&self.owner)?.is_some())
    }
}

fn record(key: CardKey, generation: u64, serial: u64) -> [u8; 40] {
    let mut bytes = [0; 40];
    for (out, n) in bytes.as_chunks_mut::<8>().0.iter_mut().zip([
        key.run_ns,
        key.epoch,
        key.card_event,
        generation,
        serial,
    ]) {
        *out = n.to_le_bytes();
    }
    bytes
}

fn read<const N: usize>(dir: &Dir, name: &CStr) -> Result<([u8; N], Stamp)> {
    let before = dir.entry(name)?.ok_or(Error::NotFound)?;
    before.check(dir.owner(), 0o600, N as u64)?;
    if before.size != N as u64 {
        return Err(Error::Protocol);
    }
    let file = dir.read(name, before)?;
    let mut buf = [0; N];
    file.read_exact_at(&mut buf, 0)
        .map_err(|_| Error::Rejected)?;
    let mut eof = [0];
    if file
        .read_at(&mut eof, N as u64)
        .map_err(|_| Error::Rejected)?
        != 0
        || Stamp::file(&file)? != before
        || dir.entry(name)? != Some(before)
    {
        return Err(Error::Stale);
    }
    sys::close(file)?;
    Ok((buf, before))
}

fn owner(dir: &Dir, path: &Paths, binding: Binding, key: CardKey) -> Result<Option<u64>> {
    if dir.entry(&path.owner)?.is_none() {
        return Ok(None);
    }
    let (buf, _) = read::<40>(dir, &path.owner)?;
    let serial = u64::from_le_bytes(buf[32..].try_into().unwrap());
    if serial == 0 || buf != record(key, binding.generation, serial) {
        return Err(Error::Stale);
    }
    Ok(Some(serial))
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct Identity([Option<Stamp>; 4]);

pub(crate) fn identity(dir: &Dir, key: CardKey) -> Result<Identity> {
    let a = Paths::new(key, Kind::Lookup);
    let b = Paths::new(key, Kind::Pair);
    Ok(Identity([
        dir.entry(&a.marker)?,
        dir.entry(&a.owner)?,
        dir.entry(&b.marker)?,
        dir.entry(&b.owner)?,
    ]))
}

pub(crate) fn lookup(dir: &Dir, binding: Binding, key: CardKey) -> Result<Lookup> {
    lookup_pinned(dir, binding, key, None)
}

/// Compare the retained identity with the very same stamps that bracket
/// readback. A separate preflight check could miss a same-byte replacement.
pub(crate) fn lookup_pinned(
    dir: &Dir,
    binding: Binding,
    key: CardKey,
    expected: Option<Identity>,
) -> Result<Lookup> {
    let lookup = Paths::new(key, Kind::Lookup);
    let paired = Paths::new(key, Kind::Pair);
    let original = identity(dir, key)?;
    if expected.is_some_and(|pinned| pinned != original) {
        return Err(Error::Stale);
    }
    if original.0.iter().all(Option::is_none) {
        return Ok(Lookup::Absent);
    }
    let restore = || -> Result<Pair> {
        let (_, mark) = read::<0>(dir, &lookup.marker)?;
        let start = owner(dir, &lookup, binding, key)?;
        let (bytes, pair) = read::<32>(dir, &paired.marker)?;
        let end = owner(dir, &paired, binding, key)?;
        // Legacy Python produced neither owner receipt. Never mix formats.
        if !matches!((start, end), (None, None))
            && !matches!((start,end),(Some(a),Some(b)) if a < b)
        {
            return Err(Error::Stale);
        }
        if original.0[0] != Some(mark)
            || original.0[2] != Some(pair)
            || identity(dir, key)? != original
        {
            return Err(Error::Stale);
        }
        Pair::decode(
            &bytes,
            MarkerMetadata {
                // read() has checked both IDs against the configured root owner.
                uid: 0,
                regular: true,
                links: pair.links,
                mode: pair.mode & 0o7777,
            },
        )
    };
    Ok(restore().map_or(Lookup::Unpaired, Lookup::Existing))
}

/// Drop a finished home lookup whose reply has left the kernel's short
/// ring, so that a restarted owner can read the home network again. The
/// lookup only reads. The attach marker, which guards a write, stays.
pub(crate) fn forget(dir: &Dir, key: CardKey) -> Result<()> {
    for kind in [Kind::Pair, Kind::Lookup] {
        let path = Paths::new(key, kind);
        for name in [&path.owner, &path.marker] {
            dir.remove(name).map_err(|_| Error::Aborted)?;
        }
    }
    Ok(())
}

pub(crate) fn attached(dir: &Dir, key: CardKey) -> Result<bool> {
    Paths::new(key, Kind::Attach).present(dir)
}

/// Never retry a file write. A failed, short or unconfirmed write consumes
/// its name and leaves a barrier for the next process.
fn commit(dir: &Dir, name: &CStr, data: &[u8]) -> Outcome {
    let mut file = match dir.create(name) {
        Ok(f) => f,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::AlreadyExists | io::ErrorKind::PermissionDenied
            ) =>
        {
            return Outcome::Rejected
        }
        Err(_) => return Outcome::Unknown,
    };
    let persist = || -> Result<()> {
        if !data.is_empty() && file.write(data).map_err(|_| Error::Rejected)? != data.len() {
            return Err(Error::Rejected);
        }
        let stamp = Stamp::file(&file)?;
        stamp.check(dir.owner(), 0o600, data.len() as u64)?;
        if stamp.size != data.len() as u64 || dir.entry(name)? != Some(stamp) {
            return Err(Error::Stale);
        }
        file.sync_all().map_err(|_| Error::Rejected)?;
        sys::close(file)?;
        dir.sync()?;
        if dir.entry(name)? != Some(stamp) {
            return Err(Error::Stale);
        }
        Ok(())
    };
    persist().map_or(Outcome::Unknown, |_| Outcome::Confirmed)
}

pub(crate) fn claim(dir: &Dir, ticket: Ticket) -> Result<Outcome> {
    reserve(
        dir,
        ticket.binding(),
        ticket.card(),
        ticket.serial(),
        ticket.effect(),
    )
}

pub(crate) fn reserve(
    dir: &Dir,
    binding: Binding,
    key: CardKey,
    serial: u64,
    effect: Effect,
) -> Result<Outcome> {
    let mut payload = None;
    let kind = match effect {
        Effect::ClaimLookup => {
            if !matches!(lookup(dir, binding, key)?, Lookup::Absent) {
                return Ok(Outcome::Rejected);
            }
            Kind::Lookup
        }
        Effect::ClaimPair(pair) => {
            let path = Paths::new(key, Kind::Lookup);
            read::<0>(dir, &path.marker)?;
            if !owner(dir, &path, binding, key)?.is_some_and(|s| s < serial) {
                return Ok(Outcome::Rejected);
            }
            payload = Some(pair.encode());
            Kind::Pair
        }
        Effect::ClaimAttach => {
            if !matches!(lookup(dir, binding, key)?, Lookup::Existing(_)) {
                return Ok(Outcome::Rejected);
            }
            Kind::Attach
        }
        _ => return Err(Error::InvalidArgs),
    };
    let path = Paths::new(key, kind);
    if path.present(dir)? {
        return Ok(Outcome::Rejected);
    }
    let data = payload.as_ref().map_or(&[][..], |v| v.as_slice());
    let result = commit(dir, &path.marker, data);
    if result != Outcome::Confirmed {
        return Ok(result);
    }
    let receipt = record(key, binding.generation, serial);
    Ok(
        if commit(dir, &path.owner, &receipt) == Outcome::Confirmed {
            Outcome::Confirmed
        } else {
            Outcome::Unknown
        },
    )
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct Witness {
    pub ticket: Ticket,
    marker: Stamp,
    owner: Stamp,
}

pub(crate) fn verified_claim(dir: &Dir, ticket: Ticket) -> Result<Witness> {
    let kind = match ticket.effect() {
        Effect::ClaimLookup => Kind::Lookup,
        Effect::ClaimAttach => Kind::Attach,
        _ => return Err(Error::InvalidArgs),
    };
    let path = Paths::new(ticket.card(), kind);
    let (_, marker) = read::<0>(dir, &path.marker)?;
    let (bytes, owner) = read::<40>(dir, &path.owner)?;
    if bytes != record(ticket.card(), ticket.binding().generation, ticket.serial())
        || dir.entry(&path.marker)? != Some(marker)
    {
        return Err(Error::Stale);
    }
    Ok(Witness {
        ticket,
        marker,
        owner,
    })
}
