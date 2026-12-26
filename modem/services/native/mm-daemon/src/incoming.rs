//! The spool, its inotify watcher and filesystem workers have no modem FD.
//! Only the MM thread can use a durable receipt to acknowledge a queue row.
// Channel establishment stays closed until a verified bearer owner
// supplies the context. The shared inbox still checks every completion.
#[allow(dead_code)]
#[path = "mms_adapter.rs"]
pub(crate) mod mms_adapter;
use crate::{
    api::Response,
    engine::{
        ims_sms::{Arrival, Scope},
        Completion,
    },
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
/// Rows of one snapshot, and the numbers of ours. The store remembers a
/// number until a snapshot without it, and another message under the same
/// number is a fault for good. The modem counts from the other end.
const ROWS: usize = 16;
const OURS: u32 = u32::MAX - ROWS as u32 + 1;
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
        if out.len() == ROWS || digits != seq.to_string() || out.iter().any(|r| r.seq == seq) {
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
    /// Received over IMS. They never share a batch with rows of the modem,
    /// whose sequence numbers and receipts are its own.
    pub(crate) ims: VecDeque<Arrival>,
    ims_batch: Vec<Arrival>,
    /// For the registration which waits: this message is on the disk or not.
    pub(crate) ims_done: Vec<(Scope, u64, bool)>,
    retire: bool,
    resetting: bool,
    next: u64,
    disk: u64,
    current: Option<(Delete, u64)>,
    deletes: VecDeque<Delete>,
    fault: bool,
    count_log: a22x_inbox_service::CountLog,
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
            ims: VecDeque::new(),
            ims_batch: Vec::new(),
            ims_done: Vec::new(),
            retire: false,
            resetting: false,
            next: c.boottime_ns.saturating_add(INTERVAL),
            disk: 0,
            current: None,
            deletes: VecDeque::new(),
            fault: false,
            count_log: Default::default(),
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
        !self.fault
            && !self.resetting
            && self.deletes.is_empty()
            && self.ims.is_empty()
            && !self.inbox.busy()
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
            || !self.ims.is_empty()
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

    /// Messages of the registrations, after the rows of the modem and after
    /// the empty snapshot which ended their sequence numbers.
    fn queue_ims(
        &mut self,
        backend: &mut Backend,
        verify: &mut impl FnMut() -> Result<()>,
    ) -> Result<()> {
        if self.ims.is_empty() {
            return Ok(());
        }
        let time = now()?;
        let (mut batch, mut raw) = (Vec::new(), String::new());
        for row in std::mem::take(&mut self.ims) {
            let line = backend.line(row.scope.owner.slot);
            let current = line.owner == row.scope.owner && line.state.unlocked();
            let text = format!(
                "{} {} {}\n",
                OURS + batch.len() as u32,
                row.scope.owner.slot as u8,
                row.payload
            );
            // Not of this card, too late for its report, or no frame at all.
            // The network hears nothing and keeps the message.
            if !current || time.boottime_ns >= row.until || rows(text.as_bytes()).is_err() {
                self.ims_done.push((row.scope, row.token, false));
                continue;
            }
            // One file name stands for one receipt within a batch.
            if batch.len() < ROWS && !batch.iter().any(|b: &Arrival| b.payload == row.payload) {
                raw.push_str(&text);
                batch.push(row);
            } else {
                self.ims.push_back(row);
            }
        }
        if batch.is_empty() {
            return Ok(());
        }
        verify()?;
        match self.inbox.queue(backend, time, raw.as_bytes()) {
            Ok(()) => {
                self.batch = raw.into_bytes();
                self.ims_batch = batch;
                Ok(())
            }
            Err(Error::TooMany) => {
                batch.extend(self.ims.drain(..));
                self.ims = batch.into();
                Ok(())
            }
            Err(e) => Err(e),
        }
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
            let (over_ims, stored) = (&self.ims_batch, &mut self.ims_done);
            let done = self.inbox.poll_writer(backend, |owner, seq| {
                // Not a row of the modem: its receipt is an RP-ACK, which
                // the registration sends. This call follows the fsync.
                if !over_ims.is_empty() {
                    let row = seq
                        .checked_sub(OURS)
                        .and_then(|i| over_ims.get(i as usize))
                        .ok_or(Error::Protocol)?;
                    if row.scope.owner != owner {
                        return Err(Error::Stale);
                    }
                    verify()?;
                    stored.push((row.scope, row.token, true));
                    return Ok(());
                }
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
            self.ims_batch.clear();
        }
        let time = now()?;
        for slot in Slot::ALL {
            if let Some(line) =
                self.count_log
                    .due(slot as usize, time.boottime_ns, self.inbox.pdu_counts(slot))
            {
                eprintln!("{line}");
            }
        }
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
        // A report that matches nothing never reaches this list. A result
        // for a message already gone or no longer Sent changes nothing.
        for r in &update.reported {
            // The object may already be gone (clients delete sent SMS): the
            // report itself is what tells them.
            let _ = backend.set_sms_delivery(r.owner, r.id, r.status);
            let _ = backend.publish_status_report(r.owner, &r.number, r.reference, r.status);
        }
        let changed = update.completion.is_some()
            || !update.added.is_empty()
            || !update.removed.is_empty()
            || !update.reported.is_empty();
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
                } else {
                    self.queue_ims(backend, &mut *verify)?;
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
    #[cfg(not(feature = "guest"))]
    #[test]
    fn a_message_over_ims_leaves_every_number_to_the_modem() {
        use a22x_telephony::subscription::{Line, LineState};
        use std::os::unix::fs::DirBuilderExt;
        let base = std::env::temp_dir().join(format!("a22x-ims-rows-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        for name in ["", "spool", "spool/inbox", "journal"] {
            let mut dir = std::fs::DirBuilder::new();
            dir.mode(0o700).create(base.join(name)).unwrap();
        }
        let owner = Binding {
            slot: Slot::Two,
            generation: 3,
        };
        let mut b = Backend::new(std::num::NonZeroU32::MIN);
        b.update_line(Line {
            owner,
            state: LineState::Home,
        })
        .unwrap();
        let open = |name| File::open(base.join(name)).unwrap();
        let mut rx = Receiver::attach(&mut b, open("spool"), open("journal")).unwrap();
        let pdu = |c: u8| format!("02010000001100000281000008622151214365000200{c:02x}");
        let mut serial = 0;
        // Finish the writer and the scan. The numbers it asked a receipt for.
        let mut drain = |rx: &mut Receiver, b: &mut Backend| {
            let mut seen = Vec::new();
            let end = std::time::Instant::now() + Duration::from_secs(20);
            while rx.inbox.busy() {
                assert!(std::time::Instant::now() < end);
                rx.inbox
                    .poll_writer(b, |_, seq| {
                        seen.push(seq);
                        Ok(())
                    })
                    .unwrap();
                let mut serials = || {
                    serial += 1;
                    serial
                };
                rx.inbox.poll(b, now().unwrap(), &mut serials).unwrap();
                std::thread::sleep(Duration::from_millis(1));
            }
            seen
        };
        let row = |c| Arrival {
            scope: Scope {
                owner,
                worker: 1,
                epoch: 1,
            },
            token: u64::from(c),
            payload: pdu(c),
            until: u64::MAX,
        };
        rx.ims.extend([row(b'A'), row(b'B'), row(b'A')]);
        // Neither for another card nor after the wait of the network.
        let mut late = row(b'C');
        late.until = 0;
        let mut other = row(b'D');
        other.scope.owner.generation = 2;
        let mut broken = row(b'E');
        broken.payload = "02".into();
        rx.ims.extend([late, other, broken]);
        rx.queue_ims(&mut b, &mut || Ok(())).unwrap();
        assert_eq!(rx.ims.len(), 1);
        let refused: Vec<_> = rx.ims_done.iter().map(|d| (d.1, d.2)).collect();
        assert_eq!(refused, [(67, false), (68, false), (69, false)]);
        assert_eq!(drain(&mut rx, &mut b), [OURS, OURS + 1]);
        // A row of the modem right behind it, without an empty snapshot.
        let modem = format!("0 1 {}\n1 1 {}\n", pdu(b'M'), pdu(b'N'));
        rx.inbox
            .queue(&mut b, now().unwrap(), modem.as_bytes())
            .unwrap();
        assert_eq!(drain(&mut rx, &mut b), [0, 1]);
        // And the reverse: the second copy is known and gets its receipt.
        rx.queue_ims(&mut b, &mut || Ok(())).unwrap();
        assert_eq!(drain(&mut rx, &mut b), [OURS]);
        assert_eq!(b.objects().count(), 4);
        drop(rx);
        std::fs::remove_dir_all(&base).unwrap();
    }
}
