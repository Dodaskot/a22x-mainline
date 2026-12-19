//! Shared n084 SEC snapshots. The single MM reader owns all file handles.
//! Parsing this borrowed input advances no voice or cell-broadcast cursor.
use crate::{Binding, Changed, Clock, Error, Event, Result, Sec, Slot, State, Update};
use a22x_mm_core::events::{self, Kind, Row};

/// Independent, current floors for legacy CB and a pending CS operation.
/// The owner passes None for dedicated CB or an inactive CS consumer.
#[derive(Clone, Copy, Default)]
pub struct Floors {
    pub legacy_cb: Option<u32>,
    pub cs: Option<u32>,
}

/// The legacy CB owner may consume the validated full ring or just the
/// selected rows above the oldest live floor. Both borrow the same read.
#[derive(Clone, Copy)]
pub struct LegacyRows<'a> {
    pub snapshot: &'a str,
    pub selected: &'a str,
}

/// Optional consumers of the shared SEC queue. The caller first checks the
/// dedicated CB reader. With a dedicated reader, leave legacy_cb unset.
/// Returning false from cs_verdict retires the captured operation at once.
pub trait Consumers {
    fn legacy_cb(&mut self, rows: LegacyRows<'_>) -> Result<()>;
    fn cs_verdict(&mut self, sequence: u32, code: u16) -> bool;
}

/// Unknown ports occupy a sequence number but have no USSD destination.
/// The event only borrows a bounded decoding buffer for this callback.
pub struct QueuedRow<'a> {
    pub sequence: u32,
    pub stamp_ms: u32,
    pub event: Option<(Slot, Sec<'a>)>,
}

pub struct Snapshot<'a> {
    input: &'a [u8],
    rows: [Row; events::MAX_ROWS],
    count: usize,
}

impl<'a> Snapshot<'a> {
    /// Match MM's n084 ring rules. No partial tail, invalid interior row
    /// or unexplained extra row. A trailing token-identical duplicate is OK.
    pub fn parse(input: &'a [u8]) -> Result<Self> {
        let mut rows = [Row::default(); events::MAX_ROWS];
        let count =
            events::select(input, 0, Kind::Sec, true, &mut rows).map_err(|_| Error::Protocol)?;
        let mut end = 0;
        for row in &rows[..count] {
            if row.start as usize != end {
                return Err(Error::Protocol);
            }
            end += row.size as usize + 1;
        }
        if input[end..].iter().filter(|&&b| b == b'\n').count() > 1 {
            return Err(Error::Protocol);
        }
        let snapshot = Self { input, rows, count };
        if snapshot.head() == u32::MAX {
            return Err(Error::Stale);
        }
        Ok(snapshot)
    }

    pub fn head(&self) -> u32 {
        self.rows[..self.count].last().map_or(0, |r| r.sequence)
    }

    fn since(&self, seen: u32) -> Result<&[Row]> {
        if self.head() < seen {
            return Err(Error::Stale);
        }
        let rows = &self.rows[..self.count];
        let fresh = &rows[rows.partition_point(|r| r.sequence <= seen)..];
        if fresh.first().is_some_and(|r| r.sequence != seen + 1)
            || fresh.windows(2).any(|p| p[1].sequence != p[0].sequence + 1)
        {
            return Err(Error::Aborted);
        }
        Ok(fresh)
    }

    /// Dispatch legacy CB, then management verdicts, before USSD. A new
    /// USSD request may have fenced off rows that a previous CS operation
    /// still needs. Validate all three cursors before any callback.
    pub fn share(
        &self,
        seen: Option<u32>,
        floors: &mut Floors,
        consumers: &mut dyn Consumers,
    ) -> Result<()> {
        let head = self.head();
        let mut earliest = head;
        for floor in [seen, floors.legacy_cb, floors.cs].into_iter().flatten() {
            if floor > head {
                return Err(Error::Stale);
            }
            earliest = earliest.min(floor);
        }
        let selected = self.since(earliest)?;
        if floors.legacy_cb.is_some() {
            let end = selected
                .last()
                .map_or(0, |row| (row.start + row.size + 1) as usize);
            let start = selected.first().map_or(end, |row| row.start as usize);
            let snapshot = std::str::from_utf8(self.input).map_err(|_| Error::Protocol)?;
            consumers.legacy_cb(LegacyRows {
                snapshot,
                selected: &snapshot[start..end],
            })?;
            floors.legacy_cb = Some(head);
        }
        if let Some(floor) = floors.cs {
            let mut scratch = [0u8; 258];
            for row in selected.iter().filter(|row| row.sequence > floor) {
                floors.cs = Some(row.sequence);
                if let Some((Slot::One, Sec::Verdict([12, 7, 3, lo, hi, ..]))) =
                    self.event(row, &mut scratch)
                {
                    if !consumers.cs_verdict(row.sequence, u16::from_le_bytes([*lo, *hi])) {
                        floors.cs = None;
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    /// Visit each fresh row exactly once, in wire order, after validating
    /// continuity. This also serves owners that feed an existing MM queue.
    pub fn visit_since(
        &self,
        seen: u32,
        mut consume: impl FnMut(QueuedRow<'_>) -> Result<()>,
    ) -> Result<()> {
        let mut scratch = [0u8; 258];
        for row in self.since(seen)? {
            consume(QueuedRow {
                sequence: row.sequence,
                stamp_ms: row.millis,
                event: self.event(row, &mut scratch),
            })?;
        }
        Ok(())
    }

    /// Return the IPC slot and the relevant bytes only. All hex, full
    /// declared length and padding have already been checked by mm-core.
    fn event<'b>(&self, row: &Row, scratch: &'b mut [u8; 258]) -> Option<(Slot, Sec<'b>)> {
        let start = row.start as usize;
        let mut fields = self.input[start..start + row.size as usize]
            .split(|c| matches!(c,b' '|9..=13|28..=31))
            .filter(|s| !s.is_empty())
            .skip(2);
        let slot = match fields.next()? {
            b"ipc0" => Slot::One,
            b"ipc1" => Slot::Two,
            _ => return None,
        };
        let (indication, limit) = match fields.next()? {
            b"0c08/3" => (true, 258),
            b"8001/2" => (false, 5),
            _ => return Some((slot, Sec::Other)),
        };
        let hex = fields.next().unwrap_or_default();
        let size = limit.min(hex.len() / 2);
        let pairs = hex.as_chunks::<2>().0;
        for (byte, pair) in scratch[..size].iter_mut().zip(pairs) {
            *byte = nibble(pair[0]) * 16 + nibble(pair[1]);
        }
        Some((
            slot,
            if indication {
                Sec::Indication(&scratch[..size])
            } else {
                Sec::Verdict(&scratch[..size])
            },
        ))
    }
}

fn nibble(b: u8) -> u8 {
    if b.is_ascii_digit() {
        b - b'0'
    } else {
        (b | 0x20) - b'a' + 10
    }
}

/// Preserve earlier completions even when another event fails. The owner
/// reports faults separately and never replays a partially consumed batch.
#[must_use]
#[derive(Default)]
pub struct Batch {
    pub changes: Vec<(Binding, Update)>,
    pub fault: Option<Error>,
}

impl Batch {
    fn push(&mut self, owner: Binding, update: Update) {
        if update.changed != Changed::default()
            || update.completed.is_some()
            || update.cancel_reply.is_some()
            || update.cleanup.is_some()
        {
            self.changes.push((owner, update));
        }
    }
}

impl State {
    /// MM already parsed and checked the shared SEC snapshot. Forward all
    /// rows, including Sec::Other, in original sequence order.
    pub fn sec(
        &mut self,
        owner: Binding,
        now: Clock,
        sequence: u32,
        stamp_ms: u32,
        kind: Sec<'_>,
    ) -> Result<Update> {
        self.observe_at(
            owner,
            now,
            Event::Sec {
                sequence,
                stamp_ms,
                kind,
            },
        )
    }

    /// Run independently of SEC I/O. A pending write before its deadline
    /// has no timer work yet.
    pub fn tick(&mut self, now: Clock) -> Result<Update> {
        self.sample(now)?;
        let Some(owner) = self.owner() else {
            return Ok(Update::default());
        };
        if self.pending.is_some() && self.deadline_ns().is_some_and(|t| now.boot_ns < t) {
            return Ok(Update::default());
        }
        self.observe_at(owner, now, Event::Tick)
    }

    /// Seed a line at its own current head. Attaching the other SIM to an
    /// active dialogue must never skip unread events of the existing SIM.
    pub fn bind_at(&mut self, owner: Binding, head: u32, now: Clock) -> Result<()> {
        self.sample(now)?;
        if head == u32::MAX || self.seen.is_some_and(|s| head < s) {
            return Err(Error::Stale);
        }
        if self.binding(owner.slot) == Some(owner) {
            return Ok(());
        }
        self.bind(owner)?;
        self.slot_floor[owner.slot as usize] = Some(head);
        if self.seen.is_none() {
            self.core.boundary(owner, head, now.mono_ms_low())?;
            self.seen = Some(head);
        }
        Ok(())
    }

    pub fn boundary_snapshot(
        &mut self,
        owner: Binding,
        snapshot: &Snapshot<'_>,
        floors: Floors,
        now: Clock,
    ) -> Result<u32> {
        self.require(owner)?;
        self.sample(now)?;
        self.cut = None;
        let head = snapshot.head();
        if let Some(seen) = self.seen {
            snapshot.since(seen)?;
        }
        if [
            floors.legacy_cb,
            floors.cs,
            self.slot_floor[owner.slot as usize],
        ]
        .into_iter()
        .flatten()
        .any(|floor| head < floor)
        {
            return Err(Error::Stale);
        }
        self.boundary(owner, head, now.mono_ms_low())?;
        Ok(head)
    }

    /// Advance the boot-time timers before draining a shared SEC read.
    /// CS time advances after the queued rows, via tick(now), even if the
    /// read fails. This keeps a slow poll from discarding a queued answer
    /// while still expiring the IMS proof and USSI deadlines first.
    pub fn before_sec(&mut self, now: Clock) -> Result<Update> {
        if now.monotonic_ns < self.now.monotonic_ns {
            return Err(Error::Protocol);
        }
        let mut first = now;
        if self.pending.is_none()
            && self
                .active
                .is_some_and(|a| matches!(a.route, crate::Route::Cs { .. }))
        {
            first.monotonic_ns = self.now.monotonic_ns;
        }
        let update = self.tick(first)?;
        self.sample(now)?;
        self.cut = None;
        Ok(update)
    }

    /// Process timers even on missing or malformed SEC. A first passive
    /// scan only seeds the cursor and never grants a write boundary.
    pub fn poll_at(&mut self, now: Clock, raw: Result<&[u8]>) -> Batch {
        self.poll(now, raw, None)
    }

    /// Service the independent CB, management and USSD cursors from one
    /// read. A failing read never suppresses pending timeout delivery.
    pub fn poll_shared_at(
        &mut self,
        now: Clock,
        raw: Result<&[u8]>,
        floors: &mut Floors,
        consumers: &mut dyn Consumers,
    ) -> Batch {
        self.poll(now, raw, Some((floors, consumers)))
    }

    fn poll(
        &mut self,
        now: Clock,
        raw: Result<&[u8]>,
        shared: Option<(&mut Floors, &mut dyn Consumers)>,
    ) -> Batch {
        let mut batch = Batch::default();
        let prior = self.owner();
        match self.before_sec(now) {
            Ok(u) => {
                if let Some(owner) = prior {
                    batch.push(owner, u)
                }
            }
            Err(e) => {
                batch.fault = Some(e);
                return batch;
            }
        }
        if let Err(e) = self.read_batch(now, raw, &mut batch, shared) {
            batch.fault = Some(e);
        }
        if let Some(owner) = self.owner() {
            match self.tick(now) {
                Ok(u) => batch.push(owner, u),
                Err(e) => batch.fault = Some(e),
            }
        }
        batch
    }

    fn read_batch(
        &mut self,
        now: Clock,
        raw: Result<&[u8]>,
        batch: &mut Batch,
        shared: Option<(&mut Floors, &mut dyn Consumers)>,
    ) -> Result<()> {
        let snapshot = Snapshot::parse(raw?)?;
        if let Some((floors, consumers)) = shared {
            snapshot.share(self.seen, floors, consumers)?;
        }
        if self.pending.is_some() {
            // As in the MM queue, a pre-receipt SEC row is not an answer.
            // Retire it now so a later copy cannot open a reply-capable menu.
            if let Some(seen) = self.seen {
                snapshot.since(seen)?;
            }
            self.seen = Some(snapshot.head());
            return Err(Error::InProgress);
        }
        let Some(seen) = self.seen else {
            let owner = self
                .bindings
                .iter()
                .flatten()
                .next()
                .copied()
                .ok_or(Error::WrongState)?;
            self.core
                .boundary(owner, snapshot.head(), now.mono_ms_low())?;
            self.seen = Some(snapshot.head());
            return Ok(());
        };
        snapshot.visit_since(seen, |row| {
            if let Some((slot, kind)) = row.event {
                if let Some(owner) = self
                    .binding(slot)
                    .filter(|_| self.slot_floor[slot as usize].is_none_or(|n| row.sequence > n))
                {
                    match self.sec(owner, now, row.sequence, row.stamp_ms, kind) {
                        Ok(update) => batch.push(owner, update),
                        Err(Error::Protocol) if self.core.cursor() == Some(row.sequence) => {
                            batch.fault = Some(Error::Protocol);
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
            self.seen = Some(row.sequence);
            Ok(())
        })
    }
}

trait Millis {
    fn mono_ms_low(self) -> u32;
}
impl Millis for Clock {
    fn mono_ms_low(self) -> u32 {
        (self.monotonic_ns / 1_000_000) as u32
    }
}
