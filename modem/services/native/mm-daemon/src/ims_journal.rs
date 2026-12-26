//! Synchronous link between a durable MM transport marker and one IMS pipe
//! receipt. Higher layers keep their markers until the matching session ends.
//! No network destinations, payloads, or subscriber information are retained.
use super::{
    ims_adapter::{Completion, ResultOf},
    ims_pump, Binding, Error, Result,
};
use crate::transport::Attempt as Marker;
use a22x_ims_runtime::{Attempt, Delivery, Doubt, Kind, Operation, Receipt, Slot};

#[cfg(test)]
#[path = "ims_journal_tests.rs"]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Entry {
    attempt: Attempt,
    marker: Marker,
}

#[derive(Clone, Copy)]
enum Stage {
    Bound,
    Admitted,
    Awaiting(Receipt),
    NotWritten,
    Uncertain,
}

#[derive(Clone, Copy, Default)]
struct Line {
    generation: u64,
    epoch: u64,
    doubtful: bool,
}

#[derive(Default)]
pub(crate) struct Journal {
    lines: [Line; 2],
    serial: u64,
    tag: u64,
    current: Option<(Entry, Stage)>,
    fault: bool,
}

impl Journal {
    /// A failed controller can add a fence but cannot clear another line.
    pub(super) fn retain_doubts(&mut self, values: &[Doubt]) {
        for value in values {
            self.lines[value.key.binding.slot as usize].doubtful = true;
        }
    }

    /// The worker of this line has ended: the command to it has no more effect.
    pub(crate) fn release(&mut self, slot: Slot) {
        self.lines[slot as usize].doubtful = false;
        self.current
            .take_if(|(e, _)| e.attempt.binding.slot == slot);
    }

    /// This short entry point is restricted to the dialogue owner. The
    /// command type is checked again inside Runtime's admission closure.
    pub(crate) fn bind(&mut self, serial: u64, marker: Marker) -> Result<()> {
        self.expect(
            Attempt {
                binding: marker.owner,
                serial,
                kind: Kind::Ussi,
            },
            marker,
        )
    }

    pub(crate) fn expect(&mut self, attempt: Attempt, marker: Marker) -> Result<()> {
        if self.fault || self.current.is_some() {
            return Err(Error::InProgress);
        }
        let line = self.lines[attempt.binding.slot as usize];
        if line.doubtful {
            return Err(Error::InProgress);
        }
        if attempt.serial <= self.serial
            || attempt.serial > i64::MAX as u64
            || marker.tag <= self.tag
            || marker.owner != attempt.binding
            || !marker.matches_serial(attempt.serial)
            || attempt.binding.generation == 0
            || attempt.binding.generation < line.generation
            || (attempt.kind != Kind::Attach
                && line.generation != 0
                && line.generation != attempt.binding.generation)
        {
            return Err(Error::Stale);
        }
        // Consume both counters, also if the controller later refuses admission.
        self.serial = attempt.serial;
        self.tag = marker.tag;
        self.current = Some((Entry { attempt, marker }, Stage::Bound));
        Ok(())
    }

    /// The caller still owns the durable marker. Release of that marker
    /// requires this check when the private pipe refused the command.
    pub(crate) fn cancel_unissued(&mut self, serial: u64, marker: Marker) -> Result<()> {
        match self.current {
            Some((e, Stage::Bound | Stage::NotWritten))
                if e.attempt.serial == serial && e.marker == marker && !self.fault =>
            {
                self.current = None;
                Ok(())
            }
            Some((_, Stage::Admitted | Stage::Awaiting(_) | Stage::Uncertain)) => {
                Err(Error::InProgress)
            }
            _ => Err(Error::Stale),
        }
    }

    pub(crate) fn idle(&self) -> bool {
        !self.fault && self.current.is_none() && self.lines.iter().all(|l| !l.doubtful)
    }

    pub(crate) fn holds(&self, binding: Binding) -> bool {
        self.fault
            || self.lines[binding.slot as usize].doubtful
            || self
                .current
                .is_some_and(|(e, _)| e.attempt.binding.slot == binding.slot)
    }

    fn fail(&mut self) {
        self.fault = true;
        if let Some((_, stage)) = self.current.as_mut() {
            *stage = Stage::Uncertain;
        }
    }
}

impl ims_pump::Journal for Journal {
    fn admit(&mut self, attempt: Attempt) -> Result<()> {
        if self.fault || self.lines[attempt.binding.slot as usize].doubtful {
            return Err(Error::InProgress);
        }
        match &mut self.current {
            Some((e, stage @ Stage::Bound)) if e.attempt == attempt => {
                *stage = Stage::Admitted;
                Ok(())
            }
            _ => Err(Error::Stale),
        }
    }

    fn finish(&mut self, attempt: Attempt, result: Result<Option<Receipt>>) {
        let Some((entry, Stage::Admitted)) = self.current else {
            self.fail();
            return;
        };
        if entry.attempt != attempt {
            self.fail();
            return;
        }
        let next = match result {
            Err(_) => Stage::NotWritten,
            Ok(None) if attempt.kind == Kind::Attach => {
                self.lines[attempt.binding.slot as usize] = Line {
                    generation: attempt.binding.generation,
                    epoch: attempt.serial,
                    doubtful: false,
                };
                self.current = None;
                return;
            }
            Ok(Some(receipt))
                if attempt.kind != Kind::Attach
                    && receipt.serial == Some(attempt.serial)
                    && receipt.key.binding == attempt.binding
                    && receipt.key.serial != 0 =>
            {
                Stage::Awaiting(receipt)
            }
            _ => {
                self.fail();
                return;
            }
        };
        self.current = Some((entry, next));
    }

    fn complete(&mut self, value: Completion) {
        // Only a local command has a corresponding Transport::reserve here.
        // Background feedback, signalling and CP use distinct operation keys.
        let Some((entry, Stage::Awaiting(receipt))) = self.current else {
            return;
        };
        let line = &mut self.lines[entry.attempt.binding.slot as usize];
        if value.operation != Operation::Pipe(receipt.key)
            || value.serial != receipt.serial
            || value.result != ResultOf::Pipe(receipt.delivery)
            || value.worker_epoch == 0
            || value.worker_epoch >= entry.attempt.serial
            || (line.epoch != 0 && line.epoch != value.worker_epoch)
            || (line.generation != 0 && line.generation != entry.attempt.binding.generation)
        {
            self.fail();
            return;
        }
        line.generation = entry.attempt.binding.generation;
        line.epoch = value.worker_epoch;
        match receipt.delivery {
            Delivery::Written => self.current = None,
            Delivery::Unknown => self.current = Some((entry, Stage::Uncertain)),
        }
    }

    fn doubts(&mut self, values: &[Doubt]) {
        for slot in Slot::ALL {
            self.lines[slot as usize].doubtful = values.iter().any(|d| d.key.binding.slot == slot);
        }
        // An empty snapshot alone must never release our outstanding entry.
    }
}
