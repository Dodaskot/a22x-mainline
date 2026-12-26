// SPDX-License-Identifier: MIT
//! Bound a home-network lookup to a pair of SIM observations. No direct file,
//! service or device operations. The owner persists authorization before submit.
#![forbid(unsafe_code)]
mod records;
mod resolve;
pub use a22x_profile_auto::{Card, Clocks, Cut, Home, Receipt, Slot, MAX_CLOCK_DRIFT_NS};
pub use a22x_profile_fs::{Node, Store};
pub use records::{
    reach, Reach,
    primary_registration, primary_serving_registration, ready_pair, ready_pair_follows,
    PrimaryRegistration,
};
pub use resolve::resolve;

const TIMEOUT: u64 = 4_500_000_000;
pub const PACKET_BYTES: usize = 168;

/// Return the immutable BOOTTIME deadline encoded by Inspection::begin_with.
/// The transport still validates the entire packet and checks time again
/// immediately before handing it to the original descriptor.
pub fn submission_deadline(packet: &[u8; PACKET_BYTES], now: u64) -> Option<u64> {
    let word = |i: usize| u64::from_le_bytes(packet[i * 8..(i + 1) * 8].try_into().unwrap());
    let issued = word(6);
    let until = word(7);
    (word(0) == 1
        && issued != 0
        && issued.checked_add(MAX_CLOCK_DRIFT_NS) == Some(until)
        && (issued..until).contains(&now))
    .then_some(until)
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Invalid,
    Unavailable,
    Stale,
    Expired,
    Unknown,
}
pub type Result<T> = std::result::Result<T, Error>;
fn need(b: bool) -> Result<()> {
    b.then_some(()).ok_or(Error::Invalid)
}

/// Connect the verified descriptor store to the owner's clock and guard.
/// The caller supplies a fresh directory handle for every root recheck.
pub struct Reader<'a, Root, Clock, Guard> {
    pub store: &'a mut Store,
    pub root: Root,
    pub clock: Clock,
    pub guard: Guard,
}

fn check_root(
    store: &mut Store,
    root: &mut impl FnMut() -> std::io::Result<std::fs::File>,
) -> Result<()> {
    if store.is_closed() {
        return Err(Error::Stale);
    }
    let Ok(file) = root() else {
        store.close();
        return Err(Error::Unavailable);
    };
    store.verify_root(&file).map_err(|_| Error::Stale)
}

impl<R, C, G> Source for Reader<'_, R, C, G>
where
    R: FnMut() -> std::io::Result<std::fs::File>,
    C: Fn() -> Clocks,
    G: Fn(&Cut) -> bool,
{
    fn confirm_root(&mut self) -> Result<()> {
        check_root(self.store, &mut self.root)
    }

    fn read(&mut self, node: Node, dst: &mut [u8]) -> Result<usize> {
        let check = |store: &mut Store| check_root(store, &mut self.root);
        verified_read(self.store, dst, Store::is_closed, check, |store, dst| {
            store.read(node, dst).map_err(|_| Error::Unavailable)
        })
    }

    fn clocks(&self) -> Clocks {
        (self.clock)()
    }
    fn current(&self, cut: &Cut) -> bool {
        (self.guard)(cut)
    }
}

// Keep bytes private until the same root is confirmed on both sides.
// Closing the store is terminal even when the path becomes readable again.
fn verified_read<S>(
    store: &mut S,
    dst: &mut [u8],
    closed: fn(&S) -> bool,
    mut verify: impl FnMut(&mut S) -> Result<()>,
    read: impl FnOnce(&mut S, &mut [u8]) -> Result<usize>,
) -> Result<usize> {
    let result = (|| {
        if closed(store) {
            return Err(Error::Stale);
        }
        verify(store)?;
        let n = read(store, dst)?;
        verify(store)?;
        Ok(n)
    })();
    if result.is_err() {
        dst.fill(0);
    }
    result
}

#[cfg(test)]
mod reader_tests;

/// The owner supplies bounded reads and fresh clock pairs. A read includes
/// its EOF check. The guard checks the current authorized profile ticket.
pub trait Source {
    /// File-backed sources must compare the original record directory with
    /// its live path. Memory-only sources have no pathname to refresh.
    fn confirm_root(&mut self) -> Result<()> {
        Ok(())
    }
    fn read(&mut self, node: Node, buf: &mut [u8]) -> Result<usize>;
    fn clocks(&self) -> Clocks;
    fn current(&self, cut: &Cut) -> bool;
}

fn fill<'a>(src: &mut impl Source, node: Node, dst: &'a mut [u8]) -> Result<&'a [u8]> {
    let n = src.read(node, dst)?;
    dst.get(..n).ok_or(Error::Invalid)
}

/// Only a successful, bracketed read can produce this authorization input.
/// The owner passes the cut to profile-auto and spends this value once.
pub struct Inspection {
    cut: Cut,
    slot: Slot,
    observed: Clocks,
}
impl Inspection {
    pub fn cut(&self) -> Cut {
        self.cut
    }

    /// Recover the existing result from a previously checked SIM2 marker.
    /// Pair is scoped to the second slot by profile-auto. This path can
    /// never submit a new request or authorize fallback to a different SIM.
    pub fn restore(
        self,
        src: &mut impl Source,
        pair: a22x_profile_auto::Pair,
        known: impl Fn(&str) -> bool,
    ) -> Result<Home> {
        if self.slot != Slot::Two || !pair.matches(self.cut) {
            return Err(Error::Stale);
        }
        // The marker and inspection can outlive a card. Recheck both
        // public records before consulting even the matched result.
        let fresh = inspect(src, self.slot)?;
        if fresh.cut != self.cut {
            return Err(Error::Stale);
        }
        let mut time = Timeline::new(self.observed);
        time.observe(fresh.observed)?;
        resolve_current(src, fresh, pair.event - 1, pair.event, known, &mut time)?
            .ok_or(Error::Stale)
    }

    pub fn begin(
        self,
        src: &mut impl Source,
        submit: impl FnOnce(&[u8; PACKET_BYTES]) -> Delivery,
    ) -> Result<Flight> {
        self.begin_with(src, || Ok(submit), |submit, packet| submit(packet))
    }

    /// Acquire a single request handle before checking the live guard and
    /// re-reading both cards. Admission failures drop the handle without
    /// submitting. Only the original handle may reach the one-shot sender.
    pub fn begin_with<P>(
        self,
        src: &mut impl Source,
        open: impl FnOnce() -> Result<P>,
        submit: impl FnOnce(P, &[u8; PACKET_BYTES]) -> Delivery,
    ) -> Result<Flight> {
        let time = Timeline::new(self.observed);
        self.begin_at(src, open, submit, time)
    }

    fn begin_at<P>(
        self,
        src: &mut impl Source,
        open: impl FnOnce() -> Result<P>,
        submit: impl FnOnce(P, &[u8; PACKET_BYTES]) -> Delivery,
        mut time: Timeline,
    ) -> Result<Flight> {
        let cut = self.cut;
        need(cut.head < u32::MAX - 1 && cut.receipts.iter().all(|r| r.phase != 2))?;
        time.observe(src.clocks())?;
        src.confirm_root()?;
        let handle = open()?;
        if !src.current(&cut) {
            return Err(Error::Stale);
        }
        let fresh = inspect(src, self.slot)?;
        if fresh.cut != cut {
            return Err(Error::Stale);
        }
        time.observe(fresh.observed)?;
        let now = src.clocks();
        time.observe(now)?;
        if now.boottime_ns < cut.run.max(cut.source) {
            return Err(Error::Expired);
        }
        let until = now
            .boottime_ns
            .checked_add(MAX_CLOCK_DRIFT_NS)
            .ok_or(Error::Expired)?;
        let mut words = [0_u64; 21];
        let channel = match self.slot {
            Slot::One => 193,
            Slot::Two => 195,
        };
        words[..9].copy_from_slice(&[
            1,
            channel,
            cut.run,
            cut.source,
            cut.control.into(),
            cut.head.into(),
            now.boottime_ns,
            until,
            cut.ps.into(),
        ]);
        for (i, word) in words[9..].as_chunks_mut::<6>().0.iter_mut().enumerate() {
            let card = cut.cards[i];
            need(cut.receipts[i].serial < u64::MAX - 1)?;
            word.copy_from_slice(&[
                card.epoch,
                card.boundary,
                card.card_event,
                card.card_ns,
                card.status.into(),
                cut.receipts[i].serial,
            ]);
        }
        let mut bytes = [0; PACKET_BYTES];
        for (n, part) in words
            .into_iter()
            .zip(bytes.as_chunks_mut::<8>().0.iter_mut())
        {
            part.copy_from_slice(&n.to_le_bytes());
        }
        if !src.current(&cut) {
            return Err(Error::Stale);
        }
        src.confirm_root()?;
        // The final live guards may block. Do not spend a packet
        // whose 100 ms interval expired while checking its owner.
        let before_write = src.clocks();
        time.observe(before_write)?;
        if before_write.boottime_ns >= until {
            return Err(Error::Expired);
        }
        match submit(handle, &bytes) {
            Delivery::NotAttempted => Err(Error::Unavailable),
            Delivery::Unknown => Err(Error::Unknown),
            Delivery::Written => Ok(Flight {
                origin: self,
                time,
                started: now.boottime_ns,
                seen_head: cut.head,
                seen_ps: cut.ps_event,
                pending: false,
            }),
        }
    }
}

/// Two complete observations preceding the one SIM2 request. This proof
/// cannot be constructed from raw counters or reused for a second send.
pub struct CheckedBegin {
    previous: Cut,
    current: Inspection,
    time: Timeline,
}

impl CheckedBegin {
    pub fn second(previous: Inspection, current: Inspection) -> Result<Self> {
        if previous.slot != Slot::Two
            || current.slot != Slot::Two
            || !previous.cut.same_secondary_start(current.cut)
        {
            return Err(Error::Stale);
        }
        let mut time = Timeline::new(previous.observed);
        time.observe(current.observed)?;
        Ok(Self {
            previous: previous.cut,
            current,
            time,
        })
    }

    pub fn cuts(&self) -> (Cut, Cut) {
        (self.previous, self.current.cut)
    }

    pub fn begin_with<P>(
        self,
        src: &mut impl Source,
        open: impl FnOnce() -> Result<P>,
        submit: impl FnOnce(P, &[u8; PACKET_BYTES]) -> Delivery,
    ) -> Result<Flight> {
        // The post-open read still requires exact equality. Its packet and
        // the resulting Flight both use the same, newer lower bound.
        self.current.begin_at(src, open, submit, self.time)
    }
}

pub fn inspect(src: &mut impl Source, slot: Slot) -> Result<Inspection> {
    inspect_named(src, slot).map_err(|(error, _)| error)
}

fn fill_named<'a>(
    src: &mut impl Source,
    node: Node,
    dst: &'a mut [u8],
) -> std::result::Result<&'a [u8], (Error, &'static str)> {
    let name = match node {
        Node::State => "state",
        Node::Head => "head",
        Node::Dual => "dual",
        Node::Home => "home",
        Node::Sec => "sec",
    };
    fill(src, node, dst).map_err(|error| (error, name))
}

/// The same, and which record did not fit. Its name only, never its content.
pub fn inspect_named(
    src: &mut impl Source,
    slot: Slot,
) -> std::result::Result<Inspection, (Error, &'static str)> {
    let mut state = [0; 8192];
    let mut head = [0; 128];
    let mut dual = [0; 1600];
    let mut home = [0; 512];
    let mut scratch = [0; 8192];
    let first = records::Slice {
        state: fill_named(src, Node::State, &mut state)?,
        head: fill_named(src, Node::Head, &mut head)?,
        dual: fill_named(src, Node::Dual, &mut dual)?,
        home: fill_named(src, Node::Home, &mut home)?,
    };
    for (node, raw, bound) in [
        (Node::Home, first.home, 512),
        (Node::Dual, first.dual, 1600),
        (Node::Head, first.head, 128),
    ] {
        if raw != fill_named(src, node, &mut scratch[..bound])? {
            return Err((Error::Stale, "moved"));
        }
    }
    let last = fill_named(src, Node::State, &mut scratch)?;
    let observed = src.clocks();
    let cut = records::parse(first, last, slot, observed).map_err(|e| (e, "content"))?;
    Ok(Inspection {
        cut,
        slot,
        observed,
    })
}

pub enum Delivery {
    /// The callback can prove no write was entered.
    NotAttempted,
    /// Exactly one complete packet was accepted. This is not a reply.
    Written,
    /// Includes interruption, short writes and any ambiguous return.
    Unknown,
}

fn offset(c: Clocks) -> i128 {
    i128::from(c.boottime_ns) - i128::from(c.monotonic_ns)
}
// A constant offset alone cannot detect either a rollback of both clocks
// or a failed clock sample represented by a zero pair.
struct Timeline {
    mark: i128,
    latest: Clocks,
}
impl Timeline {
    fn new(latest: Clocks) -> Self {
        Self {
            mark: offset(latest),
            latest,
        }
    }

    fn observe(&mut self, now: Clocks) -> Result<()> {
        if now.boottime_ns < self.latest.boottime_ns
            || now.monotonic_ns < self.latest.monotonic_ns
            || (offset(now) - self.mark).abs() >= i128::from(MAX_CLOCK_DRIFT_NS)
        {
            return Err(Error::Expired);
        }
        self.latest = now;
        Ok(())
    }
}

/// Not Clone or Copy. A timeout or failed observation consumes the flight
/// and never authorizes replay. The owner keeps its durable barrier until
/// independent reconciliation, including on loss of this process.
#[must_use]
pub struct Flight {
    origin: Inspection,
    time: Timeline,
    started: u64,
    seen_head: u32,
    seen_ps: u64,
    pending: bool,
}
#[must_use]
pub enum Poll {
    Waiting(Flight),
    Resolved {
        cut: Cut,
        home: Home,
    },
    /// The kernel took the packet and dropped it before any transmission.
    Unsent,
}
/// The kernel sends a lookup within 100 ms of its issue or drops it. Its
/// receipt gets a new serial before the transmission, never afterwards.
const SENT_BY: u64 = 1_500_000_000;

impl Flight {
    fn check_timeout(&self) -> Result<()> {
        let age = self.time.latest.boottime_ns.checked_sub(self.started);
        if !age.is_some_and(|elapsed| elapsed < TIMEOUT) {
            return Err(Error::Expired);
        }
        Ok(())
    }

    /// An event between the paired reads, or a record which the kernel was
    /// updating, says nothing about the answer. Only the deadline ends it.
    fn wait(mut self, src: &mut impl Source) -> Result<Poll> {
        self.time.observe(src.clocks())?;
        self.check_timeout()?;
        Ok(Poll::Waiting(self))
    }

    pub fn poll(self, src: &mut impl Source, known: impl Fn(&str) -> bool) -> Result<Poll> {
        self.poll_diagnosed(src, known).map_err(|(err, _)| err)
    }

    /// Identify the first failed comparison without exposing either observation.
    /// Like poll, this consumes the only outstanding request.
    pub fn poll_diagnosed(
        self,
        src: &mut impl Source,
        known: impl Fn(&str) -> bool,
    ) -> std::result::Result<Poll, (Error, &'static str)> {
        let mut stage = "poll: sample";
        self.poll_inner(src, known, &mut stage)
            .map_err(|err| (err, stage))
    }

    fn poll_inner(
        mut self,
        src: &mut impl Source,
        known: impl Fn(&str) -> bool,
        stage: &mut &'static str,
    ) -> Result<Poll> {
        let slot = self.origin.slot;
        let i = usize::from(slot.number() - 1);
        let v = self.origin.cut;
        let fresh = match inspect(src, slot) {
            Ok(fresh) => fresh,
            Err(Error::Stale | Error::Unavailable) => return self.wait(src),
            Err(error) => return Err(error),
        };
        let cut = fresh.cut;
        *stage = "poll: timeline";
        self.time.observe(fresh.observed)?;
        self.time.observe(src.clocks())?;
        self.check_timeout()?;
        // The answer is one row with the label of this lane, at the place which
        // this lane's own receipt names. The card, the registration and a
        // lookup of the other slot can not change what it says. On 23.12. a
        // card put into SIM1 cost SIM2 its lookup here, and with it the service.
        let mismatch = match () {
            _ if (v.run, v.source, v.control) != (cut.run, cut.source, cut.control) => "poll: run",
            _ if v.cards[i] != cut.cards[i] => "poll: cards",
            _ if matches!(v.ps, 2 | 6) && v.ps != cut.ps => "poll: registration",
            _ if cut.ps_event < self.seen_ps => "poll: registration rollback",
            _ if cut.head < self.seen_head => "poll: head rollback",
            _ if cut.head - v.head > 8 => "poll: window",
            _ => "",
        };
        if !mismatch.is_empty() {
            *stage = mismatch;
            return Err(Error::Stale);
        }
        let old = v.receipts[i];
        let r = cut.receipts[i];
        self.seen_head = cut.head;
        self.seen_ps = cut.ps_event;
        if r.serial == old.serial {
            // The head counts the events of both slots, so it may move on.
            if self.pending || r != old {
                *stage = "poll: unchanged serial";
                return Err(Error::Stale);
            }
            let age = self.time.latest.boottime_ns.saturating_sub(self.started);
            if age >= SENT_BY {
                return Ok(Poll::Unsent);
            }
            return Ok(Poll::Waiting(self));
        }
        *stage = "poll: answer serial";
        need(old.serial.checked_add(1) == Some(r.serial))?;
        *stage = "poll: answer phase";
        need(matches!(r.phase, 2 | 3))?;
        if r.phase == 2 {
            self.pending = true;
            return Ok(Poll::Waiting(self));
        }
        *stage = "poll: answer position";
        need(v.head < r.event && r.event <= cut.head)?;
        *stage = "poll: answer check";
        let Some(home) = resolve_current(src, fresh, v.head, r.event, known, &mut self.time)?
        else {
            return self.wait(src);
        };
        *stage = "poll: deadline";
        self.check_timeout()?;
        Ok(Poll::Resolved { cut, home })
    }
}

/// None asks the caller to compare again, also when the owner has not seen
/// the newest registration yet. The deadline of the request ends the wait.
fn resolve_current(
    src: &mut impl Source,
    fresh: Inspection,
    lower: u32,
    event: u32,
    known: impl Fn(&str) -> bool,
    time: &mut Timeline,
) -> Result<Option<Home>> {
    let Inspection { slot, cut, .. } = fresh;
    if !src.current(&cut) {
        return Ok(None);
    }
    struct Scratch([u8; 10999]);
    impl Drop for Scratch {
        fn drop(&mut self) {
            self.0.fill(0);
            std::hint::black_box(&self.0);
        }
    }
    let home = {
        let mut rows = Scratch([0; 10999]);
        let bytes = match fill(src, Node::Sec, &mut rows.0) {
            Err(Error::Unavailable) => return Ok(None),
            bytes => bytes?,
        };
        resolve(bytes, slot, lower, cut.head, event, known)?
    };
    let last = match inspect(src, slot) {
        Err(Error::Stale | Error::Unavailable) => return Ok(None),
        last => last?,
    };
    time.observe(last.observed)?;
    if last.cut != cut || !src.current(&cut) {
        return Ok(None);
    }
    time.observe(src.clocks())?;
    Ok(Some(home))
}
