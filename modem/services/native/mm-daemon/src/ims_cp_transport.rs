//! A control plan may emit several steps before its first report. Each step
//! owns a separate durable prefix. The outer voice operation keeps its own
//! prefix throughout, so neither kind of completion can retire the other.
use super::{identity, Attempt, Delivery, Endpoint, Error, Exclusive, Result, Transport};
use crate::engine::{ims_adapter::ResultOf, ims_scheduler::Record};
use a22x_ims_runtime::{service::dispatch::cp, Key, Operation};
use std::time::{SystemTime, UNIX_EPOCH};

const PLAN_LIMIT: usize = cp::MAX_STEPS;

struct Entry {
    receive: bool,
    worker: u64,
    operation: Operation,
    verdict: bool,
    receipt: bool,
    marker: Exclusive,
}

#[derive(Default)]
pub(crate) struct Claims {
    held: Vec<Entry>,
    uncertain: bool,
}

impl Claims {
    pub(crate) fn idle(&self) -> bool {
        !self.uncertain && self.held.is_empty()
    }

    pub(crate) fn observe(&mut self, record: &Record) -> Result<()> {
        let Record::Complete(c) = record else {
            return Ok(());
        };
        let Some(entry) = self
            .held
            .iter_mut()
            .find(|e| e.operation == c.operation && e.worker == c.worker_epoch)
        else {
            // A pre-entry refusal has no durable claim.
            return Ok(());
        };
        let known = (entry.receive
            && entry.verdict
            && matches!(c.result, ResultOf::Control(cp::Verdict::FirstRtp)))
            || matches!(
                (entry.verdict, c.result),
                (false, ResultOf::Control(cp::Verdict::Queued))
                    | (
                        true,
                        ResultOf::Control(cp::Verdict::Accepted | cp::Verdict::Refused)
                    )
            );
        if self.uncertain || entry.receipt || c.serial.is_some() || !known {
            self.uncertain = true;
            return Err(Error::Aborted);
        }
        entry.receipt = true;
        Ok(())
    }

    /// The client of this line has ended. Each of these commands was written,
    /// only its answer is missing, and a late one belongs to nobody. A write
    /// which is itself in doubt has stopped `io`, and nothing is settled.
    pub(crate) fn abandon(&mut self, io: &mut Transport) -> Result<()> {
        io.ready()?;
        while let Some(claim) = self.held.first().map(|e| e.marker) {
            io.settle_marker(claim.attempt, Some(claim.file))?;
            self.held.remove(0);
        }
        self.uncertain = false;
        Ok(())
    }

    pub(crate) fn flush(&mut self, io: &mut Transport) -> Result<()> {
        if self.uncertain {
            io.unknown();
            return Err(Error::Aborted);
        }
        while let Some(i) = self.held.iter().position(|e| e.receipt) {
            let claim = self.held[i].marker;
            if io.settle_marker(claim.attempt, Some(claim.file)).is_err() {
                self.uncertain = true;
                io.unknown();
                return Err(Error::Aborted);
            }
            self.held.remove(i);
        }
        Ok(())
    }

    pub(crate) fn submit(
        &mut self,
        io: &mut Transport,
        worker: u64,
        serial: u64,
        intent: &mut cp::Intent,
        confirm: impl FnOnce(&Transport) -> Result<u64>,
    ) -> Result<(Delivery, u32)> {
        let owner = intent.binding;
        let mut before = 0;
        self.issue(io, worker, serial, intent, |io, attempt, intent| {
            // The time of the command begins with this check, never with the
            // record in front of it.
            let expires = confirm(io)?;
            // Until the durable claim and the authority check complete,
            // no command could have been sent. Reports from that interval
            // must precede this step, never invalidate or acknowledge it.
            // The wire still requires an unchanged cut across its own
            // independent line verification immediately before entry.
            before = io.boundary(owner, true, 0)?;
            if before == u32::MAX {
                return Err(Error::Stale);
            }
            if intent.command == cp::Command::Timestamp {
                let ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|_| Error::Stale)?
                    .as_millis();
                intent
                    .stamp(ms.try_into().map_err(|_| Error::Stale)?)
                    .map_err(|_| Error::Stale)?;
            }
            match &mut io.endpoint {
                Endpoint::Device(wire) => wire.submit_cp(attempt, intent, before, expires),
                #[cfg(test)]
                Endpoint::JournalOnly(_) => Err(Error::Unsupported),
            }
        })
        .map(|sent| (sent, before))
    }

    fn record(&mut self, io: &mut Transport, attempt: Attempt) -> Result<Exclusive> {
        let file = io.mark(attempt)?;
        let marker = file.metadata().map(|m| Exclusive {
            attempt,
            file: identity(&m),
        });
        match marker {
            Ok(marker)
                if io
                    .check_marker(attempt)
                    .is_ok_and(|m| identity(&m) == marker.file) =>
            {
                Ok(marker)
            }
            _ => {
                self.uncertain = true;
                io.unknown();
                Err(Error::Aborted)
            }
        }
    }

    fn issue(
        &mut self,
        io: &mut Transport,
        worker: u64,
        serial: u64,
        intent: &mut cp::Intent,
        write: impl FnOnce(&mut Transport, Attempt, &mut cp::Intent) -> Result<Delivery>,
    ) -> Result<Delivery> {
        let owner = intent.binding;
        let key = Key {
            binding: owner,
            serial: intent.token.serial,
        };
        let step = intent.token.step;
        if self.uncertain
            || io.interface.is_some()
            || matches!(owner.generation, 0 | u64::MAX)
            || worker == 0
            || worker >= serial
            || serial > i64::MAX as u64
            || key.serial == 0
            || step as usize >= PLAN_LIMIT
            || self.held.len() >= PLAN_LIMIT || self.held.iter().any(|e| {
            e.worker != worker
                || !matches!(e.operation, Operation::Cp { key: k, step: n } if k == key && n < step)
        }) {
            return Err(Error::Stale);
        }
        let attempt = io.number(owner, serial, 0, crate::transport::OpKind::ImsCp)?;
        // Nothing of the disk stands in front of the end of a channel. A stop
        // whose record is lost does no harm. One which comes late does.
        let before = if intent.closes {
            None
        } else {
            Some(self.record(io, attempt)?)
        };
        let operation = Operation::Cp { key, step };
        let verdict = matches!(intent.wait, cp::Wait::Verdict { .. });
        let receive = intent.awaits_first_rtp();
        let sent = match write(io, attempt, intent) {
            Err(e) => {
                // Err is permitted only while a write is provably unentered.
                if let Some(marker) = before {
                    io.settle_marker(attempt, Some(marker.file))?;
                }
                return Err(e);
            }
            Ok(outcome) => outcome,
        };
        let marker = match before.map_or_else(|| self.record(io, attempt), Ok) {
            Ok(marker) => marker,
            Err(_) => {
                self.uncertain = true;
                io.unknown();
                return Ok(Delivery::Unknown);
            }
        };
        self.held.push(Entry {
            receive,
            worker,
            operation,
            verdict,
            receipt: false,
            marker,
        });
        // From this point an error must be returned as an uncertain delivery.
        if sent == Delivery::Unknown
            || !io
                .check_marker(attempt)
                .is_ok_and(|m| identity(&m) == marker.file)
        {
            self.uncertain = true;
            io.unknown();
            return Ok(Delivery::Unknown);
        }
        Ok(sent)
    }
}

#[cfg(test)]
#[path = "ims_cp_transport_tests.rs"]
mod tests;
