//! One nonblocking MM scheduler turn. The outer service owns worker
//! admission, transport, wakeups and the lifetime of the trusted ports.
use super::{
    ims_adapter::Route,
    ims_journal::Journal,
    ims_owner::{Owner, Queue},
    ims_pump::{Live, Stamp},
    Backend, Binding, Error, Result, Work,
};
pub(crate) use super::{
    ims_owner::{Dispatch, Record},
    ims_pump::Action,
};
use a22x_ims_runtime::{
    self as rt,
    service::dispatch::{cp, Response},
    Operation,
};
use std::{collections::VecDeque, os::fd::RawFd};

/// One instance per admitted MM process. The caller supplies its real
/// transport journal and fences concurrent worker admission for SIM2.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "ims_interface.rs"]
pub(crate) mod interface;

pub(crate) enum Feed<'a> {
    Packet {
        binding: Binding,
        epoch: u64,
        text: &'a str,
    },
    Response {
        ticket: rt::client::Ticket,
        response: Response<'a>,
    },
    Result {
        action: Action,
        input: rt::Input<'a>,
    },
    Sms {
        binding: Binding,
        command: rt::service::dispatch::SmsCommand,
    },
    Unknown(Action),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Handoff {
    /// Accepted by the outer owner. A distinct completion must follow.
    Submitted,
    /// Proof that the operation was never entered.
    Rejected,
    /// The external owner cannot prove whether the action was entered.
    Unknown,
}

/// The transport returns promptly, owns the sole reader and never retries
/// an action. Every method runs at most once per turn except record.
pub(crate) trait Transport {
    fn input(&mut self) -> Result<Option<Feed<'_>>>;
    fn handoff(&mut self, dispatch: Dispatch) -> Handoff;
    fn record(&mut self, record: Record);
    /// Keep a queued action in its original reservation if this very
    /// iteration first made a worker ready. No new deadline is assigned.
    fn needs_observation(&self, _work: &Work) -> bool {
        false
    }
    /// The lines which still hand over a request of their registration.
    fn occupied(&self) -> [bool; 2] {
        [false; 2]
    }
}

#[derive(Default, Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) struct Progress {
    pub(crate) turn: u64,
    pub(crate) input: bool,
    pub(crate) issued: bool,
    pub(crate) records: usize,
}

#[derive(Default)]
pub(crate) struct Scheduler {
    queue: Queue,
    journal: Journal,
    turn: u64,
    now_ns: u64,
    deferred: Option<(Binding, rt::Input<'static>)>,
    /// Refusals which the dispatcher has not heard about yet.
    refused: VecDeque<(Stamp, rt::Input<'static>)>,
    /// How far the last turn came before the queue, for the journal.
    held: &'static str,
}

// Leave enough headroom for normal worker and non-IMS work on the same MM
// loop. Backlog is ready immediately, without reading another input first.
const RECORD_BUDGET: usize = 32;

fn negative(action: Action, uncertain: bool) -> Result<rt::Input<'static>> {
    answer(action.stamp, uncertain)
}

fn answer(stamp: Stamp, uncertain: bool) -> Result<rt::Input<'static>> {
    match stamp.operation {
        Some(Operation::Dispatch(key)) => Ok(rt::Input::Delivery {
            key,
            outcome: if uncertain {
                rt::Outcome::Unknown
            } else {
                rt::Outcome::Rejected
            },
        }),
        Some(Operation::Cp { key, step }) => {
            let token = cp::Token {
                serial: key.serial,
                step,
            };
            Ok(rt::Input::Cp(if uncertain {
                cp::Event::SendUnknown(token)
            } else {
                cp::Event::SendFailed(token)
            }))
        }
        _ => Err(Error::Protocol),
    }
}

/// Handoff transfers the payload exactly once. In particular, accepting it
/// does not manufacture Delivery::Written or a successful network result.
fn handoff(io: &mut impl Transport, dispatch: Dispatch) -> Result<Option<Feed<'static>>> {
    let a = dispatch.action;
    match io.handoff(dispatch) {
        Handoff::Submitted => Ok(None),
        Handoff::Rejected => Ok(Some(Feed::Result {
            action: a,
            input: negative(a, false)?,
        })),
        Handoff::Unknown => Ok(Some(Feed::Unknown(a))),
    }
}

impl Scheduler {
    pub(crate) fn queue(&self) -> &Queue {
        &self.queue
    }
    pub(crate) fn journal(&self) -> &Journal {
        &self.journal
    }
    pub(crate) fn journal_mut(&mut self) -> &mut Journal {
        &mut self.journal
    }
    pub(crate) fn parts(&self) -> (&Queue, &Journal) {
        (&self.queue, &self.journal)
    }

    /// Where the last turn ended.
    #[cfg(test)]
    pub(crate) fn stage(&self) -> &'static str {
        self.held
    }

    /// A line in doubt takes no more input.
    pub(crate) fn fence(&mut self, slot: a22x_ims_runtime::Slot) {
        self.deferred.take_if(|(b, _)| b.slot == slot);
        self.refused.retain(|(s, _)| s.binding.slot != slot);
    }

    pub(crate) fn release(&mut self, slot: a22x_ims_runtime::Slot) {
        self.fence(slot);
        self.queue.release(slot);
        self.journal.release(slot);
    }

    /// The attach owner supplies a separate trusted demand, file, marker
    /// and exact journal reservation before borrowing these same parts.
    pub(crate) fn owner<'a, P: rt::Ports>(
        &'a mut self,
        ports: &'a mut P,
        circuit: [Option<Binding>; 2],
    ) -> Owner<'a, P> {
        Owner::new(ports, &mut self.journal, &mut self.queue, circuit)
    }

    pub(crate) fn poll_fds(&self, work: &Work) -> [RawFd; 4] {
        work.ims_poll_fds()
    }
    pub(crate) fn deadline_ns(&self, work: &Work) -> Option<u64> {
        if self.deferred.is_some() || !self.refused.is_empty() {
            return Some(0);
        }
        work.ims_deadline_ns()
            .into_iter()
            .chain(self.queue.deadline_ns())
            .min()
    }
    pub(crate) fn idle(&self, work: &Work) -> bool {
        self.quiet() && work.ims_drained()
    }

    /// The common writer is free. This does not claim that a worker
    /// on the other line has exited, or authorize its retirement.
    pub(crate) fn quiet(&self) -> bool {
        self.deferred.is_none()
            && self.refused.is_empty()
            && self.queue.idle()
            && self.journal.idle()
    }
    pub(crate) fn holds(&self, binding: Binding) -> bool {
        self.deferred
            .as_ref()
            .is_some_and(|(b, _)| b.slot == binding.slot)
            || self.queue.holds(binding)
            || self.journal.holds(binding)
    }
    pub(crate) fn fault(&self) -> bool {
        self.queue.fault()
    }
    pub(crate) fn reader_available(&self, work: &Work, binding: Binding) -> bool {
        !self.fault() && self.deferred.is_none() && work.ims_reader_available(binding)
    }

    fn validate<'a>(&mut self, feed: Feed<'a>) -> Result<(Binding, rt::Input<'a>)> {
        match feed {
            Feed::Packet {
                binding,
                epoch,
                text,
            } => Ok((binding, rt::Input::Packet { epoch, text })),
            Feed::Sms { binding, command } => Ok((binding, rt::Input::Sms(command))),
            Feed::Response { ticket, response } => {
                Ok((ticket.owner, rt::Input::Response { ticket, response }))
            }
            Feed::Result { action, input } => {
                Ok((action.stamp.binding, self.queue.result(action, input)?))
            }
            Feed::Unknown(action) => {
                self.queue.unknown(action)?;
                Ok((action.stamp.binding, negative(action, true)?))
            }
        }
    }

    fn drain(&mut self, io: &mut impl Transport, progress: &mut Progress) {
        while progress.records < RECORD_BUDGET {
            let Some(record) = self.queue.pop() else {
                break;
            };
            progress.records += 1;
            // An action refused at a gate never reached its owner. Without
            // an answer the dispatcher takes the missing receipt for an
            // unknown effect, which fences the line and ends the service.
            if let Record::Rejected(stamp, _) = &record {
                if stamp.route == Route::Execute {
                    if let Ok(input) = answer(*stamp, false) {
                        self.refused.push_back((*stamp, input));
                    }
                }
            }
            io.record(record);
        }
    }

    /// An already validated, locally deferred result wins over io.input.
    /// Drop it before entering Work so a failure cannot repeat the input.
    fn intake(
        &mut self,
        work: &mut Work,
        b: &mut Backend,
        ports: &mut impl rt::Ports,
        circuit: [Option<Binding>; 2],
        io: &mut impl Transport,
    ) -> Result<bool> {
        let refused = std::iter::from_fn(|| self.refused.pop_front()).find(|(s, _)| {
            // Only the worker which asked, and only while it is not fenced.
            work.ims.worker_epoch(s.binding) == Some(s.worker_epoch)
                && work.ims.uncertain(s.binding.slot).is_none()
        });
        let (binding, input) = if let Some((stamp, input)) = refused {
            (stamp.binding, input)
        } else if let Some(value) = self.deferred.take() {
            value
        } else {
            let Some(feed) = io.input()? else {
                return Ok(false);
            };
            self.validate(feed)?
        };
        work.ims_input(
            b,
            binding,
            input,
            &mut self.owner(ports, circuit),
            &mut Live,
        )?;
        Ok(true)
    }

    /// One external iteration. Do not retry a failed turn. A new turn may
    /// process pending cleanup but cannot recover an already handed-off item.
    pub(crate) fn turn(
        &mut self,
        work: &mut Work,
        b: &mut Backend,
        ports: &mut impl rt::Ports,
        circuit: [Option<Binding>; 2],
        now_ns: u64,
        io: &mut impl Transport,
    ) -> Result<Progress> {
        if now_ns < self.now_ns {
            return Err(Error::Stale);
        }
        self.turn = self.turn.checked_add(1).ok_or(Error::TooMany)?;
        self.now_ns = now_ns;
        let mut progress = Progress {
            turn: self.turn,
            ..Progress::default()
        };
        // Before anything else of this turn can end it early.
        for _expired in self.queue.expire(now_ns) {
            #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
            eprintln!(
                "a22x-modemd: IMS {} refused after {} ms in the queue (last turn: {})",
                if _expired.control {
                    "control step"
                } else {
                    "transmission"
                },
                _expired.waited_ns / 1_000_000,
                self.held,
            );
        }
        self.held = "records";
        self.drain(io, &mut progress);
        if self.fault() {
            self.held = "fault";
            return Err(Error::InProgress);
        }
        if progress.records == RECORD_BUDGET {
            return Ok(progress);
        }

        self.held = "input";
        let input = self.intake(work, b, ports, circuit, io);
        // Keep the worker timers and the other slot moving even if a stale
        // reply was rejected by the first slot. Always deliver its records.
        let step = work.ims_step(b, &mut self.owner(ports, circuit), &mut Live);
        self.drain(io, &mut progress);
        progress.input = input?;
        self.held = "worker step";
        #[cfg(test)]
        let step = work.step_model.map_or(step, Err);
        // A line whose owner has moved on, or which refuses its new worker, is
        // no reason to keep what both lines have in the queue.
        let failed = match step {
            Err(error @ (Error::Stale | Error::WrongState)) => Some(error),
            other => {
                other?;
                None
            }
        };
        self.held = if progress.records >= RECORD_BUDGET {
            "records"
        } else if io.needs_observation(work) {
            "observation"
        } else {
            "taken"
        };
        if progress.records < RECORD_BUDGET && !io.needs_observation(work) {
            self.queue.occupy(io.occupied());
            let taken = self.queue.take(self.turn, work, b, now_ns);
            // A refused action consumes the turn and yields a refusal record.
            self.drain(io, &mut progress);
            if let Some(dispatch) = taken? {
                progress.issued = true;
                if let Some(feed) = handoff(io, dispatch)? {
                    // Fence uncertainty now. Only the next turn may reenter
                    // the controller with the corresponding negative input.
                    self.deferred = Some(self.validate(feed)?);
                }
                self.drain(io, &mut progress);
            }
        }
        failed.map_or(Ok(progress), Err)
    }
}

#[cfg(test)]
#[path = "ims_scheduler_tests.rs"]
mod tests;
