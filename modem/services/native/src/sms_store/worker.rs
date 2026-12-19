//! One bounded disk worker. The transport receipt callback and all
//! subscription state stay on the backend thread.
use super::{parse, Layout, ReceiptSink, Store, StoreError, Stored};
use crate::{
    backend::Backend,
    subscription::{Binding, Slot},
};
use std::{
    io,
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
    thread,
};

type Lease = [Option<Binding>; 2];
struct Job {
    snapshot: Vec<u8>,
    uptime_cs: u64,
}
enum Update {
    Prepared(u32, SyncSender<bool>),
    Done(Result<Stored, StoreError>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Progress {
    Waiting,
    Confirmed,
    Complete(Stored),
}

struct Relay(SyncSender<Update>);
impl ReceiptSink for Relay {
    fn confirm(&mut self, sequence: u32) -> io::Result<()> {
        let (sender, receiver) = mpsc::sync_channel(1);
        let stopped = || io::Error::from(io::ErrorKind::BrokenPipe);
        self.0
            .send(Update::Prepared(sequence, sender))
            .map_err(|_| stopped())?;
        if receiver.recv().map_err(|_| stopped())? {
            Ok(())
        } else {
            Err(stopped())
        }
    }
}

pub(crate) struct Writer {
    jobs: SyncSender<Job>,
    updates: Receiver<Update>,
    active: Option<Lease>,
    failed: bool,
    _thread: thread::JoinHandle<()>,
}

impl Writer {
    fn spawn(mut store: Box<Store>) -> Result<Self, StoreError> {
        let (jobs, pending) = mpsc::sync_channel::<Job>(1);
        let (sender, updates) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("a22x-store".into())
            .spawn(move || {
                let mut relay = Relay(sender);
                while let Ok(job) = pending.recv() {
                    let result = store.apply(&job.snapshot, job.uptime_cs, &mut relay);
                    if relay.0.send(Update::Done(result)).is_err() {
                        break;
                    }
                }
            })?;
        // Closing the owner's channels also releases a worker blocked
        // waiting for an acknowledgment. No join on the bus thread.
        Ok(Self {
            jobs,
            updates,
            active: None,
            failed: false,
            _thread: worker,
        })
    }
}

impl Backend {
    fn store_lease(&self) -> Lease {
        Slot::ALL.map(|slot| {
            let line = self.line(slot);
            (line.owner.generation != 0 && line.state.visible()).then_some(line.owner)
        })
    }

    /// Switch the attached n084 store to the bounded worker. Run this
    /// after startup, while no job is pending and before exposing the API.
    pub fn start_sms_writer(&mut self) -> Result<(), StoreError> {
        if self.writer.is_some() {
            return Err(StoreError::Busy);
        }
        if !self
            .store
            .as_ref()
            .is_some_and(|s| s.layout == Layout::Inbox2)
        {
            return Err(StoreError::Unavailable);
        }
        let store = self.store.take().ok_or(StoreError::Unavailable)?;
        self.writer = Some(Box::new(Writer::spawn(store)?));
        Ok(())
    }

    /// Enqueue at most one validated n084 snapshot. A busy result means
    /// the caller must retain its current cursor and never issue a receipt.
    pub fn queue_incoming_sms(
        &mut self,
        snapshot: &[u8],
        uptime_cs: u64,
    ) -> Result<(), StoreError> {
        let lease = self.store_lease();
        let writer = self.writer.as_mut().ok_or(StoreError::Unavailable)?;
        if writer.failed {
            return Err(StoreError::ConfirmationUnknown);
        }
        if writer.active.is_some() {
            return Err(StoreError::Busy);
        }
        let mut captured = [None; 2];
        for row in parse(snapshot, Layout::Inbox2)? {
            let index = row.slot.ok_or(StoreError::Snapshot)? as usize;
            captured[index] = Some(lease[index].ok_or(StoreError::Unavailable)?);
        }
        let job = Job {
            snapshot: snapshot.to_vec(),
            uptime_cs,
        };
        writer
            .jobs
            .try_send(job)
            .map_err(|_| StoreError::Unavailable)?;
        writer.active = Some(captured);
        Ok(())
    }

    /// Handle at most one completion without blocking for the disk. Only
    /// this call on the current owner thread can invoke the receipt sink.
    pub fn poll_sms_writer(&mut self, sink: &mut impl ReceiptSink) -> Result<Progress, StoreError> {
        let live = self.store_lease();
        let writer = self.writer.as_mut().ok_or(StoreError::Unavailable)?;
        if writer.failed {
            return Err(StoreError::ConfirmationUnknown);
        }
        let captured = writer.active.ok_or(StoreError::Unavailable)?;
        match writer.updates.try_recv() {
            Ok(Update::Done(result)) => {
                writer.active = None;
                result.map(Progress::Complete)
            }
            Ok(Update::Prepared(seq, answer)) => {
                let valid = captured
                    .iter()
                    .zip(live)
                    .all(|(was, now)| was.is_none() || *was == now);
                let accepted = valid && sink.confirm(seq).is_ok();
                if answer.send(accepted).is_err() || !accepted {
                    // The marker remains intact. No automatic replay even
                    // if the application disconnects during the handoff.
                    writer.failed = true;
                    return Err(StoreError::ConfirmationUnknown);
                }
                Ok(Progress::Confirmed)
            }
            Err(TryRecvError::Empty) => Ok(Progress::Waiting),
            Err(TryRecvError::Disconnected) => {
                writer.failed = true;
                Err(StoreError::ConfirmationUnknown)
            }
        }
    }
}
