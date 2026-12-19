//! Fixed synthetic storage batches in the private bus directory only.
//! No outside reader, arbitrary packet, real command, number or message.
use super::bus::*;
use a22x_telephony::{
    backend::Backend,
    sms_store::{Layout, Progress, ReceiptSink, StoreError},
    Error,
};
use dbus::Message;
use std::{
    fmt::Write as _,
    io,
    path::Path,
    thread::{self, ThreadId},
};

pub(super) struct Fixture {
    owner: ThreadId,
    count: u32,
}

impl ReceiptSink for Fixture {
    fn confirm(&mut self, sequence: u32) -> io::Result<()> {
        if thread::current().id() != self.owner || self.count.checked_add(1) != Some(sequence) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.count = sequence;
        Ok(())
    }
}

impl Fixture {
    pub fn prepare(engine: &mut Backend, path: &Path) -> Result<Self, &'static str> {
        engine
            .attach_sms_store(path, Layout::Inbox2, 0)
            .map_err(|_| "store unavailable")?;
        engine
            .start_sms_writer()
            .map_err(|_| "cannot start private writer")?;
        Ok(Self {
            owner: thread::current().id(),
            count: 0,
        })
    }

    pub fn control(&mut self, engine: &mut Backend, req: &Message, method: &str) -> Reply {
        let error = |e| {
            failure(
                REPLAY,
                match e {
                    StoreError::Busy => Error::InProgress,
                    StoreError::ConfirmationUnknown => Error::Aborted,
                    StoreError::Unavailable => Error::WrongState,
                    _ => Error::Rejected,
                },
            )
        };
        let result = req.method_return();
        match method {
            "StoreBatch" => {
                let mut batch = String::new();
                // Bound synthetic disk usage to 16 batches, regardless of client input.
                if self.count >= 256 {
                    return Err(failure(REPLAY, Error::TooMany));
                }
                for offset in 1..=16 {
                    let seq = self.count + offset;
                    writeln!(&mut batch, "{seq} {} 020100000002{seq:04x}", seq % 2)
                        .map_err(|_| invalid())?;
                }
                engine
                    .queue_incoming_sms(batch.as_bytes(), u64::from(self.count))
                    .map_err(error)?;
                Ok(result)
            }
            "StoreCount" => Ok(result.append1(self.count)),
            _ => {
                let phase: u8 = match engine.poll_sms_writer(self).map_err(error)? {
                    Progress::Waiting => 0,
                    Progress::Confirmed => 1,
                    Progress::Complete(counts) if counts.confirmed == 16 => 2,
                    _ => return Err(failure(REPLAY, Error::Protocol)),
                };
                Ok(result.append2(phase, self.count))
            }
        }
    }
}
