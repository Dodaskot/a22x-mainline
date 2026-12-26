//! An in-process FIFO around the IMS call control state machine.
//! No I/O, implicit retries or cross-generation state sharing.
#![forbid(unsafe_code)]

pub use a22x_ims_adapters::cp;
pub use a22x_telephony::{backend::Outcome, subscription::Binding, Error};
use std::collections::VecDeque;

pub const MAX_QUEUED: usize = 32;
pub const SEND_TIMEOUT_NS: u64 = 5_000_000_000;

/// The transport owner consumes each Submit once. Only Complete carries
/// observed CP receipts. Failed never implies a negative modem verdict.
#[must_use]
pub enum Output {
    Submit(cp::Intent),
    Complete {
        serial: u64,
        report: cp::Report,
    },
    Failed {
        serial: u64,
        error: Error,
        uncertain: bool,
    },
}

struct Queued {
    serial: u64,
    // Interruption drops unissued data immediately. Only the serial remains
    // until the owner drains its explicit cancellation on the next step.
    plan: Option<cp::Plan>,
}

#[derive(Clone, Copy)]
enum Phase {
    Sending(cp::Wait),
    Delay,
    Verdict,
}

#[derive(Clone, Copy)]
struct Flight {
    token: cp::Token,
    phase: Phase,
    deadline_ns: u64,
}

fn translate(error: cp::Error) -> Error {
    match error {
        cp::Error::Stale => Error::Stale,
        cp::Error::Busy => Error::InProgress,
        cp::Error::InvalidEvent => Error::Protocol,
        cp::Error::UnsupportedCodec
        | cp::Error::UnsupportedMode
        | cp::Error::UnsupportedTransport => Error::Unsupported,
        cp::Error::InvalidSdp
        | cp::Error::InvalidProfile
        | cp::Error::InvalidPort
        | cp::Error::InvalidAddress
        | cp::Error::InvalidNumber
        | cp::Error::InvalidTimestamp => Error::InvalidArgs,
    }
}

fn token_of(event: &cp::Event<'_>) -> cp::Token {
    match event {
        cp::Event::Sent { token, .. }
        | cp::Event::Record { token, .. }
        | cp::Event::SendFailed(token)
        | cp::Event::SendUnknown(token)
        | cp::Event::Tick(token) => *token,
    }
}

/// Exactly one active plan per binding. Serial numbers are consumed on
/// admission, including those later cancelled before their first dispatch.
pub struct Driver {
    binding: Binding,
    state: cp::State,
    queue: VecDeque<Queued>,
    last_serial: u64,
    now_ns: u64,
    flight: Option<Flight>,
    blocked: Option<cp::Token>,
    cancelled: Option<(u64, bool)>,
}

impl Driver {
    pub fn new(binding: Binding) -> Result<Self, Error> {
        if binding.generation == 0 {
            return Err(Error::InvalidArgs);
        }
        Ok(Self {
            binding,
            state: cp::State::new(binding),
            queue: VecDeque::new(),
            last_serial: 0,
            now_ns: 0,
            flight: None,
            blocked: None,
            cancelled: None,
        })
    }

    fn check(&self, binding: Binding, now_ns: u64) -> Result<(), Error> {
        if binding != self.binding || now_ns < self.now_ns {
            Err(Error::Stale)
        } else {
            Ok(())
        }
    }

    pub fn enqueue(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        plan: cp::Plan,
    ) -> Result<(), Error> {
        self.check(binding, now_ns)?;
        if serial == 0 {
            return Err(Error::InvalidArgs);
        }
        if serial <= self.last_serial {
            return Err(Error::Stale);
        }
        if self.blocked.is_some() {
            return Err(Error::InProgress);
        }
        if self.queue.len() >= MAX_QUEUED {
            return Err(Error::TooMany);
        }
        self.queue.push_back(Queued {
            serial,
            plan: Some(plan),
        });
        self.last_serial = serial;
        self.now_ns = now_ns;
        Ok(())
    }

    /// The next time the owner must call step(None). Unissued plans and
    /// cancellations are ready immediately. A blocked queue has no timer.
    pub fn deadline_ns(&self) -> Option<u64> {
        if self.cancelled.is_some() || self.queue.front().is_some_and(|q| q.plan.is_none()) {
            return Some(self.now_ns);
        }
        if let Some(flight) = self.flight {
            return Some(flight.deadline_ns);
        }
        (self.blocked.is_none() && !self.queue.is_empty()).then_some(self.now_ns)
    }

    pub fn uncertain(&self) -> Option<(Binding, u64)> {
        self.blocked.map(|token| (self.binding, token.serial))
    }

    pub fn uncertain_step(&self) -> Option<cp::Token> {
        self.blocked
    }

    pub fn media(&self) -> cp::MediaState {
        self.state.media()
    }

    /// See [cp::ChannelState].
    pub fn channel(&self) -> cp::ChannelState {
        self.state.channel()
    }

    /// See [cp::State::settle].
    pub fn settle(&self) -> Option<cp::Plan> {
        self.state.settle()
    }

    pub fn inherit(&mut self, channel: cp::ChannelState) {
        self.state.inherit(channel);
    }

    /// Resolve only the outstanding operation. A late outcome does not
    /// fabricate a CP report, resume an unsent tail or reissue the operation.
    pub fn reconcile(
        &mut self,
        binding: Binding,
        serial: u64,
        outcome: Outcome,
    ) -> Result<(), Error> {
        if self.uncertain() != Some((binding, serial)) {
            return Err(Error::Stale);
        }
        if outcome == Outcome::Unknown {
            return Err(Error::Timeout);
        }
        self.blocked = None;
        Ok(())
    }

    /// Cancel all unissued work. An outstanding send or CP verdict remains
    /// unresolved. A queue-only acknowledgement already in Delay is known.
    pub fn interrupt(&mut self, binding: Binding) -> Result<(), Error> {
        self.check(binding, self.now_ns)?;
        if let Some(flight) = self.flight {
            self.state.interrupt(binding).map_err(translate)?;
            let uncertain = !matches!(flight.phase, Phase::Delay);
            if uncertain {
                self.blocked = Some(flight.token);
            }
            self.cancelled = Some((flight.token.serial, uncertain));
            self.flight = None;
        }
        for item in &mut self.queue {
            item.plan = None;
        }
        Ok(())
    }

    /// The rest of the plan which has just ended at a step that was never
    /// written. See [cp::State::take_unsent].
    pub fn take_unsent(&mut self) -> Option<cp::Plan> {
        self.state.take_unsent()
    }

    /// Take back every plan which has not started, in its order. The owner
    /// has never seen any of them. Nothing while an operation is open.
    pub fn withdraw(&mut self) -> Vec<(u64, cp::Plan)> {
        if self.flight.is_some()
            || self.blocked.is_some()
            || self.cancelled.is_some()
            || self.queue.iter().any(|q| q.plan.is_none())
        {
            return Vec::new();
        }
        self.queue
            .drain(..)
            .filter_map(|q| Some((q.serial, q.plan?)))
            .collect()
    }

    fn drain_cancelled(&mut self) -> Vec<Output> {
        let mut out = Vec::new();
        if let Some((serial, uncertain)) = self.cancelled.take() {
            out.push(Output::Failed {
                serial,
                error: Error::Aborted,
                uncertain,
            });
        }
        while let Some(Queued { serial, plan: None }) = self.queue.front() {
            out.push(Output::Failed {
                serial: *serial,
                error: Error::Aborted,
                uncertain: false,
            });
            self.queue.pop_front();
        }
        out
    }

    /// Consume at most one event. None pumps queued work or advances a due
    /// timer. The caller sees the terminal result before any later plan.
    pub fn step(
        &mut self,
        binding: Binding,
        now_ns: u64,
        wall_ms: u64,
        event: Option<cp::Event<'_>>,
    ) -> Result<Vec<Output>, Error> {
        self.check(binding, now_ns)?;
        if let Some(event) = &event {
            if self.flight.map(|f| f.token) != Some(token_of(event)) {
                return Err(Error::Stale);
            }
        }
        let outputs = if let Some(flight) = self.flight {
            self.observe(flight, now_ns, wall_ms, event)?
        } else {
            let cancelled = self.drain_cancelled();
            if !cancelled.is_empty() || self.blocked.is_some() {
                cancelled
            } else if let Some(Queued {
                serial,
                plan: Some(plan),
            }) = self.queue.pop_front()
            {
                match self.state.prepare(binding, serial, now_ns, plan) {
                    Ok(intent) => vec![self.issue(intent, now_ns, wall_ms)?],
                    Err(error) => vec![Output::Failed {
                        serial,
                        error: translate(error),
                        uncertain: false,
                    }],
                }
            } else {
                Vec::new()
            }
        };
        self.now_ns = now_ns;
        Ok(outputs)
    }

    fn issue(
        &mut self,
        mut intent: cp::Intent,
        now_ns: u64,
        wall_ms: u64,
    ) -> Result<Output, Error> {
        let serial = intent.token.serial;
        let deadline = now_ns.checked_add(SEND_TIMEOUT_NS).ok_or(Error::Timeout);
        let stamp = intent.stamp(wall_ms).map_err(translate);
        let deadline_ns = match stamp.and(deadline) {
            Ok(deadline) => deadline,
            Err(error) => {
                self.state.interrupt(self.binding).map_err(translate)?;
                self.flight = None;
                return Ok(Output::Failed {
                    serial,
                    error,
                    uncertain: false,
                });
            }
        };
        self.flight = Some(Flight {
            token: intent.token,
            phase: Phase::Sending(intent.wait),
            deadline_ns,
        });
        Ok(Output::Submit(intent))
    }

    fn unknown(&mut self, token: cp::Token) -> Result<Vec<Output>, Error> {
        // Abort before observing a timeout or unknown in the CP engine. Its
        // legacy permissive mode can otherwise advance to a subsequent step.
        self.state.interrupt(self.binding).map_err(translate)?;
        self.flight = None;
        self.blocked = Some(token);
        Ok(vec![Output::Failed {
            serial: token.serial,
            error: Error::Timeout,
            uncertain: true,
        }])
    }

    fn observe(
        &mut self,
        flight: Flight,
        now_ns: u64,
        wall_ms: u64,
        event: Option<cp::Event<'_>>,
    ) -> Result<Vec<Output>, Error> {
        let token = flight.token;
        let due = now_ns >= flight.deadline_ns;
        let event = match (flight.phase, event) {
            // The owner proves that nothing was written, only too late: the
            // system slept or its loop was held past the deadline. The
            // operation is known and fails as a whole; its tail is dropped
            // as for any other failure, and the queue goes on. The end of a
            // channel is not dropped: the modem still has it.
            (Phase::Sending(_), Some(cp::Event::SendFailed(_))) if due && !self.state.closing() => {
                self.state.interrupt(self.binding).map_err(translate)?;
                self.flight = None;
                return Ok(vec![Output::Failed {
                    serial: token.serial,
                    error: Error::Timeout,
                    uncertain: false,
                }]);
            }
            (Phase::Sending(_), Some(e @ cp::Event::SendFailed(_))) if due => e,
            (Phase::Sending(_) | Phase::Verdict, _) if due => return self.unknown(token),
            (Phase::Sending(_), Some(cp::Event::SendUnknown(_))) => return self.unknown(token),
            (Phase::Sending(_), Some(e @ (cp::Event::Sent { .. } | cp::Event::SendFailed(_)))) => e,
            (Phase::Verdict, Some(e @ cp::Event::Record { .. })) => e,
            (Phase::Delay, None | Some(cp::Event::Tick(_))) if due => cp::Event::Tick(token),
            (_, None | Some(cp::Event::Tick(_))) => return Ok(Vec::new()),
            _ => return Err(Error::Protocol),
        };
        let update = self
            .state
            .observe(self.binding, now_ns, event)
            .map_err(translate)?;
        Ok(match update {
            cp::Update::Pending => {
                if let Phase::Sending(wait) = flight.phase {
                    let phase = match wait {
                        cp::Wait::Verdict { .. } => Phase::Verdict,
                        cp::Wait::Delay => Phase::Delay,
                        cp::Wait::Immediate => return Err(Error::Protocol),
                    };
                    let deadline_ns = self.state.deadline_ns().ok_or(Error::Protocol)?;
                    self.flight = Some(Flight {
                        token,
                        phase,
                        deadline_ns,
                    });
                }
                Vec::new()
            }
            cp::Update::Next(intent) => vec![self.issue(intent, now_ns, wall_ms)?],
            cp::Update::Complete(report) => {
                self.flight = None;
                vec![Output::Complete {
                    serial: token.serial,
                    report,
                }]
            }
        })
    }
}
