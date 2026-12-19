//! Receipt correlation on the MM thread. The producer owns persistence
//! and checks the same snapshot independently before issuing a receipt.
use crate::disk::{Job, Reply};
use crate::{Backend, Binding, Clock, Error, Inbox, Record, Result, Slot};
use a22x_telephony::sms_store::{
    file_name, Progress, ReceiptSink, StoreError, Stored, MAX_SNAPSHOT,
};
use std::collections::BTreeMap;
use std::io;

pub(crate) fn store_error(error: StoreError) -> Error {
    match error {
        StoreError::Snapshot => Error::InvalidArgs,
        StoreError::Busy => Error::InProgress,
        StoreError::Unavailable => Error::WrongState,
        StoreError::UnsafePath | StoreError::Conflict => Error::Protocol,
        StoreError::Storage | StoreError::ConfirmationUnknown | StoreError::AfterConfirmation => {
            Error::Aborted
        }
    }
}

struct Row {
    owner: Binding,
    seq: u32,
    name: String,
    raw: Vec<u8>,
    confirmed: bool,
}

enum Phase {
    Preparing,
    Writing,
    Finishing(Option<Stored>),
}

pub(crate) struct Batch {
    phase: Phase,
    rows: Vec<Row>,
    snapshot: Vec<u8>,
    uptime_cs: u64,
}

impl Batch {
    // Match the native Inbox2 grammar here to capture the receiving line
    // and sequence before the job crosses the asynchronous boundary.
    fn parse(lines: [Option<Binding>; 2], now: Clock, input: &[u8]) -> Result<Self> {
        let bad = Error::InvalidArgs;
        if input.len() > MAX_SNAPSHOT || (!input.is_empty() && !input.ends_with(b"\n")) {
            return Err(bad);
        }
        let text = std::str::from_utf8(input).map_err(|_| bad)?;
        let mut rows: Vec<Row> = Vec::new();
        for line in text.split_terminator('\n') {
            let mut fields = line.split(' ');
            let digits = fields.next().ok_or(bad)?;
            let seq = digits.parse::<u32>().map_err(|_| bad)?;
            if digits != seq.to_string() || rows.len() >= 16 || rows.iter().any(|r| r.seq == seq) {
                return Err(bad);
            }
            let slot = match fields.next() {
                Some("0") => Slot::One,
                Some("1") => Slot::Two,
                _ => return Err(bad),
            };
            let owner = lines[slot as usize].ok_or(Error::WrongState)?;
            let hex = fields.next().ok_or(bad)?;
            if fields.next().is_some() {
                return Err(bad);
            }
            let name = file_name(Some(slot), hex).map_err(store_error)?;
            let raw = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).map_err(|_| bad))
                .collect::<Result<_>>()?;
            rows.push(Row {
                owner,
                seq,
                name,
                raw,
                confirmed: false,
            });
        }
        Ok(Self {
            phase: Phase::Preparing,
            rows,
            snapshot: input.to_vec(),
            uptime_cs: now.boottime_ns / 10_000_000,
        })
    }

    fn marker(&self) -> [u8; 32] {
        let mut bytes = [0u8; 32];
        bytes[..6].copy_from_slice(b"MMWR01");
        bytes[6] = self.rows.len() as u8;
        for row in &self.rows {
            let offset = 8 + 8 * row.owner.slot as usize;
            bytes[offset..offset + 8].copy_from_slice(&row.owner.generation.to_le_bytes());
        }
        bytes
    }
    fn current(&self, lines: [Option<Binding>; 2]) -> bool {
        self.rows
            .iter()
            .all(|r| lines[r.owner.slot as usize] == Some(r.owner))
    }
}

struct Sink<'a, F> {
    rows: &'a mut [Row],
    valid: bool,
    ack: F,
}
impl<F: FnMut(Binding, u32) -> Result<()>> ReceiptSink for Sink<'_, F> {
    fn confirm(&mut self, seq: u32) -> io::Result<()> {
        let reject = || io::Error::from(io::ErrorKind::InvalidData);
        let row = self
            .rows
            .iter_mut()
            .find(|r| r.seq == seq)
            .ok_or_else(reject)?;
        if !self.valid || row.confirmed {
            return Err(reject());
        }
        // Consumption is final even when transport reports ambiguity.
        row.confirmed = true;
        (self.ack)(row.owner, seq).map_err(|_| reject())
    }
}

impl Inbox {
    /// Submit one complete, verified n084 Inbox2 snapshot. Empty snapshots
    /// let the native owner retire sequence numbers that have disappeared.
    pub fn queue(&mut self, backend: &mut Backend, now: Clock, snapshot: &[u8]) -> Result<()> {
        self.refresh(backend, Some(now))?;
        if self.busy() {
            return Err(Error::InProgress);
        }
        let batch = Batch::parse(self.lines, now, snapshot)?;
        if batch
            .rows
            .iter()
            .any(|row| self.waiting.iter().any(|(b, _)| *b == row.owner))
        {
            return Err(Error::TooMany);
        }
        self.disk.send(Job::Begin(batch.marker()))?;
        self.writer = Some(batch);
        Ok(())
    }

    pub fn writer_pending(&self) -> bool {
        self.writer.is_some()
    }

    /// Drive at most one stage. True means idle. Only this call invokes the
    /// provided callback. The owner must check its live card/queue witness
    /// and reserve the transport attempt immediately before the single ack.
    pub fn poll_writer(
        &mut self,
        backend: &mut Backend,
        ack: impl FnMut(Binding, u32) -> Result<()>,
    ) -> Result<bool> {
        self.refresh(backend, None)?;
        let Some(mut batch) = self.writer.take() else {
            return Ok(true);
        };
        // Any unexpected worker failure leaves the instance fenced, even
        // if the sender vanished after a completed external side effect.
        self.fault = true;
        let current = batch.current(self.lines);
        match batch.phase {
            Phase::Preparing => {
                if let Some(reply) = self.disk.poll()? {
                    if !matches!(reply, Reply::Prepared) {
                        return Err(Error::Protocol);
                    }
                    if current {
                        backend
                            .queue_incoming_sms(&batch.snapshot, batch.uptime_cs)
                            .map_err(store_error)?;
                        batch.phase = Phase::Writing;
                    } else {
                        // Loss before dispatch. Settle the reservation without
                        // writing a snapshot against a replacement generation.
                        self.disk.send(Job::Finish)?;
                        batch.phase = Phase::Finishing(None);
                    }
                }
            }
            Phase::Writing => {
                let mut sink = Sink {
                    rows: &mut batch.rows,
                    valid: current,
                    ack,
                };
                if let Progress::Complete(stored) =
                    backend.poll_sms_writer(&mut sink).map_err(store_error)?
                {
                    // The required scan covers hints already queued by the
                    // writer. Events arriving after this read remain queued.
                    self.watch.changed()?;
                    self.changed = false;
                    self.disk.send(Job::Finish)?;
                    batch.phase = Phase::Finishing(Some(stored));
                }
            }
            Phase::Finishing(stored) => {
                if let Some(reply) = self.disk.poll()? {
                    let Reply::Written(records) = reply else {
                        return Err(Error::Protocol);
                    };
                    if let Some(stats) = stored {
                        self.admit(batch.rows, stats, records)?;
                        self.fault = false;
                        return Ok(true);
                    }
                    self.history(records)?;
                    self.fault = false;
                    return Err(Error::Stale);
                }
            }
        }
        self.writer = Some(batch);
        self.fault = false;
        Ok(false)
    }

    fn admit(&mut self, rows: Vec<Row>, stats: Stored, records: Vec<Record>) -> Result<()> {
        let confirmed = rows.iter().filter(|r| r.confirmed).count();
        if confirmed != usize::from(stats.confirmed)
            || confirmed + usize::from(stats.already_confirmed) != rows.len()
            || stats.created + stats.existing != stats.confirmed
        {
            return Err(Error::Protocol);
        }
        // An existing copy does not prove which card wrote it. Admit only
        // the first new file per name and require the producer's exact
        // created count plus full bytes, including volatile IPC bytes.
        let mut expected = BTreeMap::new();
        for row in rows.into_iter().filter(|r| r.confirmed) {
            if !self.inventory.contains_key(&row.name) {
                expected.entry(row.name).or_insert((row.owner, row.raw));
            }
        }
        if expected.len() != usize::from(stats.created) {
            return Err(Error::Stale);
        }
        for record in records {
            self.index(&record)?;
            if let Some((owner, raw)) = expected.remove(&record.name) {
                if record.slot() != Some(owner.slot) || record.raw != raw {
                    return Err(Error::Stale);
                }
                if self.current(owner) {
                    self.arrivals.push((owner, record))
                }
            }
        }
        if !expected.is_empty() {
            return Err(Error::Stale);
        }
        Ok(())
    }
}
