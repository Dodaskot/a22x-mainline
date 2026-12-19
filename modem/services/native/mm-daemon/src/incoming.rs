//! The spool, its inotify watcher and filesystem workers have no modem FD.
//! Only the MM thread can use a durable receipt to acknowledge a queue row.
// Channel establishment stays closed until a verified bearer owner
// supplies the context. The shared inbox still checks every completion.
#[allow(dead_code)]
#[path = "mms_adapter.rs"]
pub(crate) mod mms_adapter;
use crate::{
    api::Response,
    engine::Completion,
    transport::{Output, Transport},
};
use a22x_inbox_service::{Backend, Binding, Clock, Error, Id, Inbox, Slot};
use a22x_n084_io::{clock, Delivery};
use a22x_telephony::{
    backend::MAX_OBJECTS,
    sms_store::{file_name, Progress, ReceiptSink, Stored, MAX_SNAPSHOT},
};
#[cfg(not(feature = "guest"))]
use std::fs::File;
use std::{collections::VecDeque, time::Duration};

type Result<T> = std::result::Result<T, Error>;
const INTERVAL: u64 = 150_000_000;
const LIMIT: u64 = 1_200_000_000;
fn now() -> Result<Clock> {
    let c = clock()?;
    Ok(Clock {
        boottime_ns: c.boot_ns,
        realtime_ns: c.realtime_ns,
    })
}

struct Row<'a> {
    slot: Slot,
    seq: u32,
    bytes: &'a [u8],
}

fn rows(raw: &[u8]) -> Result<Vec<Row<'_>>> {
    if raw.len() > MAX_SNAPSHOT || !raw.is_empty() && !raw.ends_with(b"\n") {
        return Err(Error::Protocol);
    }
    let mut out: Vec<Row> = Vec::new();
    for line in std::str::from_utf8(raw)
        .map_err(|_| Error::Protocol)?
        .split_terminator('\n')
    {
        let mut f = line.split(' ');
        let digits = f.next().ok_or(Error::Protocol)?;
        let seq = digits.parse::<u32>().map_err(|_| Error::Protocol)?;
        if out.len() == 16 || digits != seq.to_string() || out.iter().any(|r| r.seq == seq) {
            return Err(Error::Protocol);
        }
        let slot = match f.next() {
            Some("0") => Slot::One,
            Some("1") => Slot::Two,
            _ => return Err(Error::Protocol),
        };
        let payload = f.next().ok_or(Error::Protocol)?;
        if f.next().is_some() || file_name(Some(slot), payload).is_err() {
            return Err(Error::Protocol);
        }
        out.push(Row {
            slot,
            seq,
            bytes: line.as_bytes(),
        });
    }
    Ok(out)
}

fn row(raw: &[u8], slot: Slot, seq: u32) -> Result<&[u8]> {
    rows(raw)?
        .into_iter()
        .find(|r| r.slot == slot && r.seq == seq)
        .map(|r| r.bytes)
        .ok_or(Error::Stale)
}

pub fn recheck(raw: &[u8], slot: Slot, seq: u32, expected: &[u8]) -> Result<()> {
    if row(raw, slot, seq)? != expected {
        return Err(Error::Stale);
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Delete {
    owner: Binding,
    id: Id,
    serial: u64,
}
impl Delete {
    fn complete(self, result: Result<()>) -> Completion {
        Completion {
            owner: self.owner,
            serial: self.serial,
            result: result.map(|()| Response::Empty),
        }
    }
}

/// Empty snapshots only retire in-memory sequence numbers. They cannot
/// produce a receipt, a file or a crash fence.
struct NoReceipt;
impl ReceiptSink for NoReceipt {
    fn confirm(&mut self, _: u32) -> std::io::Result<()> {
        Err(std::io::ErrorKind::InvalidData.into())
    }
}

pub struct Receiver {
    pub inbox: Inbox,
    pub(crate) mms: mms_adapter::Controller,
    #[cfg(not(feature = "service"))]
    pub(crate) mms_registration: Option<a22x_mms_service::Registration<'static>>,
    batch: Vec<u8>,
    retire: bool,
    resetting: bool,
    next: u64,
    disk: u64,
    current: Option<(Delete, u64)>,
    deletes: VecDeque<Delete>,
    fault: bool,
}

impl Receiver {
    #[cfg(not(feature = "guest"))]
    pub fn attach(backend: &mut Backend, root: File, journal: File) -> Result<Self> {
        let c = now()?;
        Ok(Self {
            inbox: Inbox::attach_mm(backend, root, journal, c)?,
            mms: mms_adapter::Controller::default(),
            #[cfg(not(feature = "service"))]
            mms_registration: None,
            batch: Vec::new(),
            retire: false,
            resetting: false,
            next: c.boottime_ns.saturating_add(INTERVAL),
            disk: 0,
            current: None,
            deletes: VecDeque::new(),
            fault: false,
        })
    }

    pub fn bind(&mut self, io: &Transport, owner: Binding) -> Result<()> {
        // A lane does not identify a card. Start from an empty boundary,
        // never from the outstanding messages of the previous generation.
        if rows(&io.inbox()?)?.iter().any(|r| r.slot == owner.slot) {
            eprintln!("a22x-modemd: inbox has no empty generation boundary");
            return Err(Error::Stale);
        }
        Ok(())
    }

    pub fn interrupt(&mut self, backend: &mut Backend, owner: Binding) -> Result<()> {
        // A bearer withdrawal alone must not retire ordinary SMS on SIM1.
        self.mms.retire_notifications(owner)?;
        if owner.slot == Slot::One {
            #[cfg(not(feature = "service"))]
            {
                self.mms_registration = None;
            }
            let actions = self.mms.interrupt(owner);
            let update = self.mms.apply(backend, &mut self.inbox, actions)?;
            Self::check_effects(&update.actions)?;
        }
        self.inbox.interrupt(owner)
    }

    fn check_effects(actions: &[a22x_mms_service::Action]) -> Result<()> {
        // Withdrawal already removes local exports. Other bearer effects
        // need an independently admitted MMS owner and may not be ignored.
        if actions
            .iter()
            .any(|a| !matches!(a, a22x_mms_service::Action::Withdraw { .. }))
        {
            return Err(Error::Unsupported);
        }
        Ok(())
    }

    #[cfg(not(feature = "guest"))]
    pub fn mms_idle(&self) -> bool {
        !self.mms.uncertain()
            && self.mms.state().intent().is_none()
            && self.mms.state().context().is_none()
    }

    pub fn faulted(&self) -> bool {
        self.fault || self.mms.uncertain()
    }

    pub fn pending(&self, id: Id) -> bool {
        self.inbox.pending(id) || self.deletes.iter().any(|d| d.id == id)
    }

    pub fn delete(&mut self, owner: Binding, id: Id, serial: u64) -> Result<()> {
        if self.fault {
            return Err(Error::Aborted);
        }
        if self.pending(id) {
            return Err(Error::InProgress);
        }
        if self.deletes.len() >= MAX_OBJECTS {
            return Err(Error::TooMany);
        }
        self.deletes.push_back(Delete { owner, id, serial });
        Ok(())
    }

    pub fn wait(&self) -> Duration {
        if self.fault || self.resetting || !self.deletes.is_empty() || self.inbox.busy() {
            return Duration::from_millis(6);
        }
        let deadline = self
            .inbox
            .deadline_ns()
            .into_iter()
            .chain(self.mms.deadline_ns())
            .fold(self.next, u64::min);
        let boot = clock().map_or(deadline, |c| c.boot_ns);
        Duration::from_nanos(deadline.saturating_sub(boot))
    }

    /// Nothing is being stored, deleted or assembled.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub fn resting(&self) -> bool {
        !self.fault && !self.resetting && self.deletes.is_empty() && !self.inbox.busy()
    }

    pub fn due(&self) -> bool {
        self.resetting || self.inbox.busy() || !self.deletes.is_empty() || self.wait().is_zero()
    }

    pub fn needs_sample(&self) -> bool {
        // Busy completions, explicit Delete and multipart expiry can publish
        // new state. An ordinary idle scan validates any nonempty row against
        // its own fresh physical witness before queueing.
        self.inbox.busy()
            || !self.deletes.is_empty()
            || self.inbox.deadline_ns().is_some()
            || self.mms.deadline_ns().is_some()
    }

    fn archive(&mut self, backend: &mut Backend, completed: &mut Vec<Completion>) -> Result<()> {
        if self.inbox.busy() {
            return Ok(());
        }
        let Some(request) = self.deletes.pop_front() else {
            return Ok(());
        };
        if self.current.is_some() {
            return Err(Error::Protocol);
        }
        if backend.line(request.owner.slot).owner != request.owner || !self.inbox.owns(request.id) {
            completed.push(request.complete(Err(Error::Stale)));
            return Ok(());
        }
        self.disk = self.disk.checked_add(1).ok_or(Error::TooMany)?;
        match self.inbox.delete(backend, request.id, self.disk) {
            Ok(_) => self.current = Some((request, self.disk)),
            Err(e) => {
                self.fault = e == Error::Aborted;
                completed.push(request.complete(Err(e)));
            }
        }
        Ok(())
    }

    pub fn advance(
        &mut self,
        backend: &mut Backend,
        io: &mut Transport,
        completed: &mut Vec<Completion>,
        verify: &mut impl FnMut() -> Result<()>,
    ) -> Result<bool> {
        if self.fault {
            return Err(Error::Aborted);
        }
        if self.resetting {
            match backend
                .poll_sms_writer(&mut NoReceipt)
                .map_err(|_| Error::Aborted)?
            {
                Progress::Waiting => return Ok(false),
                Progress::Complete(stats) if stats == Stored::default() => self.resetting = false,
                _ => return Err(Error::Protocol),
            }
        }
        if self.inbox.writer_pending() {
            let original = &self.batch;
            let done = self.inbox.poll_writer(backend, |owner, seq| {
                let expected = row(original, owner.slot, seq)?;
                let start = clock()?.boot_ns;
                let attempt =
                    io.reserve_op(owner, u64::from(seq), 0, crate::transport::OpKind::SmsAck)?;
                // Check the bus and selector again after the journal fsync.
                // All errors from this callback leave both barriers intact.
                let outcome = verify().and_then(|()| {
                    io.write(
                        attempt,
                        Output::Ack {
                            sequence: seq,
                            row: expected,
                        },
                        start.saturating_add(LIMIT),
                    )
                });
                if outcome != Ok(Delivery::Written) {
                    io.unknown();
                    return Err(Error::Aborted);
                }
                io.settle(attempt)
            })?;
            if !done {
                return Ok(false);
            }
            self.retire = !self.batch.is_empty();
            self.batch.clear();
        }
        let time = now()?;
        if self.disk == u64::MAX {
            return Err(Error::TooMany);
        }
        self.mms.admit_notifications(&mut *verify)?;
        #[cfg(not(feature = "service"))]
        let registration = self.mms_registration.take();
        #[cfg(feature = "service")]
        let registration = None;
        let changes = self.mms.poll(
            backend,
            &mut self.inbox,
            time,
            registration,
            self.current.is_some(),
            &mut || {
                self.disk = self.disk.saturating_add(1);
                self.disk
            },
        )?;
        Self::check_effects(&changes.actions)?;
        let update = changes.inbox;
        let changed =
            update.completion.is_some() || !update.added.is_empty() || !update.removed.is_empty();
        if let Some(reply) = update.completion {
            let (request, tag) = self.current.take().ok_or(Error::Protocol)?;
            self.mms.complete(&reply, request.owner, tag, request.id)?;
            self.fault = reply.result == Err(Error::Aborted);
            completed.push(request.complete(reply.result));
        }
        if self.fault {
            return Ok(true);
        }
        if !self.deletes.is_empty() {
            self.archive(backend, completed)?;
            return Ok(true);
        }
        if !changed && !self.inbox.busy() && time.boottime_ns >= self.next {
            self.next = time.boottime_ns.saturating_add(INTERVAL);
            if io.ready().is_err() {
                return Ok(false);
            }
            let raw = io.inbox()?;
            if raw.is_empty() {
                if self.retire {
                    // The disk service's ordinary queue reserves pending.inbox
                    // before every transaction. Never create it for zero rows.
                    backend
                        .queue_incoming_sms(b"", time.boottime_ns / 10_000_000)
                        .map_err(|_| Error::Aborted)?;
                    self.resetting = true;
                    self.retire = false;
                }
                return Ok(false);
            }
            // All rows refer to unlocked, positively witnessed lines.
            // Revalidate them again at dispatch on the original thread.
            verify()?;
            let mut observed = [false; 2];
            for record in rows(&raw)? {
                let key = record.slot as usize;
                if !observed[key] {
                    let line = backend.line(record.slot);
                    if !line.state.unlocked() {
                        eprintln!("a22x-modemd: inbox has no confirmed unlocked line");
                        return Err(Error::Stale);
                    }
                    io.confirm_line(line.owner)?;
                    observed[key] = true;
                }
            }
            match self.inbox.queue(backend, now()?, &raw) {
                Ok(()) => self.batch = raw,
                Err(Error::TooMany) => (),
                Err(e) => return Err(e),
            }
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_original_row_survives_table_reuse_and_wrap() {
        let p = "020000000002aabb";
        let a = format!("0 0 {p}");
        let mixed = format!("4294967295 1 {p}\n{a}\n");
        assert_eq!(
            recheck(mixed.as_bytes(), Slot::One, 0, a.as_bytes()),
            Ok(())
        );
        for other in [
            format!("{a}\n0 1 {p}\n"),
            a.clone(),
            format!("00 0 {p}\n"),
            format!("0 1 {p}\n"),
            "0 0 0200aaaaaa02aabb\n".to_owned(),
            format!("{a}\n2 1 garbage\n"),
            String::new(),
        ] {
            assert!(recheck(other.as_bytes(), Slot::One, 0, a.as_bytes()).is_err())
        }
    }
}
