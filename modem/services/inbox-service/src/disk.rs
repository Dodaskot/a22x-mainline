//! Single bounded worker. No backend reference, device descriptor or
//! message-bus connection crosses this boundary.
use crate::journal::{Journal, Operation};
use crate::{Error, Result};
use a22x_inbox_io::{Receipt, Record, Spool};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::Arc;

pub(crate) enum Job {
    Begin([u8; 32]),
    Finish,
    Scan,
    Archive(Operation, Vec<Arc<Record>>),
}
pub(crate) enum Reply {
    Prepared,
    Written(Vec<Record>),
    Scanned(Vec<Record>),
    Archived(Operation),
    Refused(Operation, Error),
}

pub(crate) struct Disk {
    send: SyncSender<Job>,
    receive: Receiver<Result<Reply>>,
    _thread: std::thread::JoinHandle<()>,
}

impl Disk {
    pub fn spawn(mut spool: Spool, journal: Journal) -> Result<Self> {
        let (send, requests) = mpsc::sync_channel(1);
        let (out, receive) = mpsc::sync_channel(1);
        let worker = std::thread::Builder::new()
            .name("a22x-inbox".into())
            .spawn(move || {
                let mut writing = None;
                while let Ok(work) = requests.recv() {
                    let reply =
                        match work {
                            Job::Begin(marker) if writing.is_none() => {
                                journal.begin(marker).map(|pinned| {
                                    writing = Some((marker, pinned));
                                    Reply::Prepared
                                })
                            }
                            Job::Finish => writing.take().ok_or(Error::Protocol).and_then(
                                |(marker, pinned)| {
                                    let records =
                                        spool.scan_owned_inbox().map_err(crate::io_error)?;
                                    journal.settle(marker, pinned)?;
                                    Ok(Reply::Written(records))
                                },
                            ),
                            Job::Scan if writing.is_none() => spool
                                .scan_owned_inbox()
                                .map(Reply::Scanned)
                                .map_err(crate::io_error),
                            Job::Archive(op, records) if writing.is_none() => {
                                archive(&mut spool, &journal, op, records)
                            }
                            _ => Err(Error::Protocol),
                        };
                    let stop = reply.is_err();
                    if out.send(reply).is_err() || stop {
                        break;
                    }
                }
            })
            .map_err(|_| Error::Aborted)?;
        Ok(Self {
            send,
            receive,
            _thread: worker,
        })
    }
    pub fn send(&self, job: Job) -> Result<()> {
        self.send.try_send(job).map_err(|_| Error::Aborted)
    }
    pub fn poll(&self) -> Result<Option<Reply>> {
        match self.receive.try_recv() {
            Ok(reply) => reply.map(Some),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(Error::Aborted),
        }
    }
}

fn archive(
    spool: &mut Spool,
    journal: &Journal,
    op: Operation,
    records: Vec<Arc<Record>>,
) -> Result<Reply> {
    let marker = journal.begin(op.bytes())?;
    let inputs = records.iter().map(AsRef::as_ref).collect::<Vec<_>>();
    match spool.archive(op.owner, op.serial, &inputs) {
        Ok(Receipt::Archived {
            owner,
            serial,
            ids,
            moved,
            duplicates,
        }) if owner == op.owner
            && serial == op.serial
            && ids.iter().copied().eq(records.iter().map(|r| r.id))
            && moved + duplicates == u16::from(op.count) =>
        {
            journal.settle(op.bytes(), marker)?;
            Ok(Reply::Archived(op))
        }
        // No archive effect has begun on a preflight error. It takes a fresh
        // explicit client request to attempt another deletion.
        Err(err) => {
            journal.settle(op.bytes(), marker)?;
            Ok(Reply::Refused(op, crate::io_error(err)))
        }
        // Keep both the MM and spool markers after an unknown outcome.
        _ => Err(Error::Aborted),
    }
}
