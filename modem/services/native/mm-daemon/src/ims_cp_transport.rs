//! A control plan may emit several steps before its first report. Each step
//! owns a separate durable prefix. The outer voice operation keeps its own
//! prefix throughout, so neither kind of completion can retire the other.
use super::{bad, identity, Delivery, Endpoint, Error, Exclusive, Result, Transport};
use crate::engine::{ims_adapter::ResultOf, ims_scheduler::Record};
use a22x_ims_runtime::{service::dispatch::cp, Key, Operation};
use std::time::{SystemTime, UNIX_EPOCH};

const PLAN_LIMIT: usize = 7;

struct Entry {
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
        let known = matches!(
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
        expires: u64,
        confirm: impl FnOnce(&Transport) -> Result<()>,
    ) -> Result<(Delivery, u32)> {
        let owner = intent.binding;
        let before = io.boundary(owner, true, 0)?;
        if before == u32::MAX {
            return Err(Error::Stale);
        }
        self.issue(io, worker, serial, intent, |io, marker, intent| {
            confirm(io)?;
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
                Endpoint::Device(wire) => wire.submit_cp(marker.attempt, intent, before, expires),
                #[cfg(test)]
                Endpoint::JournalOnly(_) => Err(Error::Unsupported),
            }
        })
        .map(|sent| (sent, before))
    }

    fn issue(
        &mut self,
        io: &mut Transport,
        worker: u64,
        serial: u64,
        intent: &mut cp::Intent,
        write: impl FnOnce(&mut Transport, Exclusive, &mut cp::Intent) -> Result<Delivery>,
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
        let (attempt, file) =
            io.reserve_marker(owner, serial, 0, crate::transport::OpKind::ImsCp)?;
        let metadata = file.metadata().map_err(|e| {
            io.unknown();
            self.uncertain = true;
            bad(e)
        })?;
        let marker = Exclusive {
            attempt,
            file: identity(&metadata),
        };
        let operation = Operation::Cp { key, step };
        let verdict = matches!(intent.wait, cp::Wait::Verdict { .. });
        if !io
            .check_marker(attempt)
            .is_ok_and(|m| identity(&m) == marker.file)
        {
            self.uncertain = true;
            io.unknown();
            return Err(Error::Aborted);
        }
        let sent = match write(io, marker, intent) {
            Err(e) => {
                // Err is permitted only while a write is provably unentered.
                io.settle_marker(attempt, Some(marker.file))?;
                return Err(e);
            }
            Ok(outcome) => outcome,
        };
        self.held.push(Entry {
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
