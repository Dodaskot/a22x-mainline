//! Optional synchronous adapter for an owner able to give a final plan
//! result as part of a Control callback. No blocking, polling or resubmission.
//! A pending result is never interpreted as an acknowledgement.
use super::{cp, multi, voice, Binding, Driver, Error, Input, Output};
use std::net::Ipv6Addr;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Route {
    Send,
    Answer,
    Replay,
}

/// The owner allocates serials from its shared control-plan sequence.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Ticket {
    pub binding: Binding,
    pub dialog: u64,
    pub serial: u64,
}

pub enum Completion {
    Complete {
        ticket: Ticket,
        report: cp::Report,
    },
    Failed {
        ticket: Ticket,
        error: Error,
        uncertain: bool,
    },
}

/// The executor and the only SIP reader remain with the owner. A submit
/// consumes its plan once. A queue submission alone is not a completion.
/// If final evidence is unavailable, return Failed with uncertain=true.
pub trait Port {
    fn owner(&self) -> (Binding, u64);
    fn now_ns(&self) -> u64;
    fn random(&mut self) -> u64;
    fn packet(&mut self, route: Route, message: &str) -> multi::Delivery;
    fn reserve(&mut self) -> Result<u64, Error>;
    fn submit(&mut self, ticket: Ticket, plan: cp::Plan) -> Completion;
    fn binding_loss(&self) -> bool;
    fn dialog_rejected(&self, identity: &str) -> bool;
    fn queued_cancel(&mut self, invite: &str) -> Option<String>;
}

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub struct Fault {
    /// None means no plan was submitted.
    pub ticket: Option<Ticket>,
    pub error: Error,
    pub uncertain: bool,
}

#[derive(Clone, Copy)]
enum Operation {
    Prepare,
    Start,
    Stop,
    List,
}

impl Operation {
    fn commands(self) -> &'static [cp::Command] {
        use cp::Command::*;
        match self {
            Self::Prepare => &[CallInfo, Activity],
            Self::Start => &[CallInfo, Channel, Channel, Codec, Dtmf, Rtcp, Media],
            Self::Stop => &[Media, Channel, Activity],
            Self::List => &[CallList],
        }
    }

    /// Check every step, including the shape of the report. An empty,
    /// truncated or displaced success cannot authorize another media owner.
    fn validate(self, ticket: Ticket, report: &cp::Report) -> Result<(), Fault> {
        use cp::Verdict::*;
        let invalid = Fault {
            ticket: Some(ticket),
            error: Error::Protocol,
            uncertain: true,
        };
        let expected = self.commands();
        let mut failure = None;
        for (index, item) in report.receipts.iter().enumerate() {
            let Some(receipt) = item else {
                if index < expected.len() && failure.is_none() {
                    return Err(invalid);
                }
                if report.receipts[index..].iter().any(Option::is_some) {
                    return Err(invalid);
                }
                break;
            };
            if receipt.token.serial != ticket.serial
                || usize::from(receipt.token.step) != index
                || expected.get(index) != Some(&receipt.command)
            {
                return Err(invalid);
            }
            match receipt.verdict {
                Queued if matches!(self, Self::List) => {}
                Accepted if !matches!(self, Self::List) => {}
                SendFailed | Refused => {
                    failure.get_or_insert(*receipt);
                }
                Timeout | Interrupted | SendUnknown => {
                    let error = if receipt.verdict == Timeout {
                        Error::Timeout
                    } else {
                        Error::Aborted
                    };
                    return Err(Fault {
                        ticket: Some(ticket),
                        error,
                        uncertain: true,
                    });
                }
                _ => return Err(invalid),
            }
        }
        if report.failure != failure {
            return Err(invalid);
        }
        if failure.is_some() {
            return Err(Fault {
                ticket: Some(ticket),
                error: Error::Rejected,
                uncertain: false,
            });
        }
        Ok(())
    }
}

/// Keep this adapter for the entire dialog, including the final cleanup.
/// Dropping it does not dispatch anything. The initial media is already
/// owned by the primary call, so handoff does not issue setup commands.
pub struct PlanControl<'a> {
    binding: Binding,
    dialog: u64,
    local: Ipv6Addr,
    profile: &'a cp::Profile,
    port: &'a mut dyn Port,
    last_serial: u64,
    claimed: bool,
    media_owned: bool,
    signal_unknown: bool,
    clear_failed: bool,
    blocked: bool,
    cleared: bool,
    fault: Option<Fault>,
    outputs: Vec<Output>,
}

impl<'a> PlanControl<'a> {
    pub fn new(
        binding: Binding,
        dialog: u64,
        local: Ipv6Addr,
        profile: &'a cp::Profile,
        port: &'a mut dyn Port,
    ) -> Result<Self, Error> {
        if binding.generation == 0 || dialog == 0 || port.owner() != (binding, dialog) {
            return Err(Error::Stale);
        }
        // The channel profile belongs to one generation. Check it before
        // accepting the handoff, even for callers outside ims-media. This
        // isolated CP state never reserves a ticket or dispatches a step.
        let _ = cp::State::new(binding)
            .prepare(binding, 1, 0, cp::incoming_prepare(profile, local, true))
            .map_err(|_| Error::Stale)?;
        Ok(Self {
            binding,
            dialog,
            local,
            profile,
            port,
            last_serial: 0,
            claimed: false,
            media_owned: true,
            signal_unknown: false,
            clear_failed: false,
            blocked: false,
            cleared: false,
            fault: None,
            outputs: Vec::new(),
        })
    }

    /// Most recent rejected plan or sticky uncertainty. The group carries
    /// the dialog serial, while this witness retains the plan serial.
    pub fn fault(&self) -> Option<Fault> {
        self.fault
    }

    pub fn blocked(&self) -> bool {
        self.blocked || self.signal_unknown
    }

    /// For direct use with multi::State. Driver intercepts both callbacks
    /// and returns them in its own output, so this is empty in that case.
    pub fn take_outputs(&mut self) -> Vec<Output> {
        std::mem::take(&mut self.outputs)
    }

    fn current(&self) -> bool {
        self.port.owner() == (self.binding, self.dialog)
    }

    fn fail(&mut self, fault: Fault) -> bool {
        if !self.blocked {
            self.fault = Some(fault);
        }
        self.blocked |= fault.uncertain;
        false
    }

    fn plan(&mut self, op: Operation, plan: cp::Plan) -> bool {
        if self.blocked || self.cleared {
            return false;
        }
        if !self.current() {
            return self.fail(Fault {
                ticket: None,
                error: Error::Stale,
                uncertain: true,
            });
        }
        let serial = match self.port.reserve() {
            Ok(serial) if serial > self.last_serial && self.current() => serial,
            Ok(_) => {
                return self.fail(Fault {
                    ticket: None,
                    error: Error::Stale,
                    uncertain: true,
                })
            }
            Err(error) => {
                return self.fail(Fault {
                    ticket: None,
                    error,
                    uncertain: false,
                })
            }
        };
        let ticket = Ticket {
            binding: self.binding,
            dialog: self.dialog,
            serial,
        };
        self.last_serial = serial;
        // A reservation failure alone has not touched the previously
        // released channel. A submitted prepare may only partly succeed.
        if matches!(op, Operation::Prepare) {
            self.media_owned = true;
        }
        let result = match self.port.submit(ticket, plan) {
            Completion::Complete {
                ticket: reply,
                report,
            } if reply == ticket && self.current() => op.validate(ticket, &report),
            Completion::Failed {
                ticket: reply,
                error,
                uncertain,
            } if reply == ticket && self.current() => {
                let uncertain = uncertain || matches!(error, Error::InProgress | Error::Timeout);
                Err(Fault {
                    ticket: Some(ticket),
                    error,
                    uncertain,
                })
            }
            _ => Err(Fault {
                ticket: Some(ticket),
                error: Error::Stale,
                uncertain: true,
            }),
        };
        match result {
            Ok(()) => true,
            Err(fault) => self.fail(fault),
        }
    }

    fn signal(&mut self, route: Route, packet: &str) -> multi::Delivery {
        if self.signal_unknown || !self.current() || self.cleared {
            return multi::Delivery::Unknown;
        }
        let verdict = self.port.packet(route, packet);
        self.signal_unknown = !self.current() || verdict == multi::Delivery::Unknown;
        if self.signal_unknown {
            multi::Delivery::Unknown
        } else {
            verdict
        }
    }

    fn validate_owner(&self, binding: Binding, dialog: u64) -> Result<(), Error> {
        if self.binding != binding || self.dialog != dialog || !self.current() {
            return Err(Error::Stale);
        }
        if self.blocked() || self.cleared {
            return Err(Error::WrongState);
        }
        Ok(())
    }
}

impl multi::Control for PlanControl<'_> {
    fn random(&mut self) -> u64 {
        self.port.random()
    }
    fn answer_sdp(&mut self, me: Ipv6Addr, id: u64, offer: &str) -> Result<String, Error> {
        if me != self.local {
            return Err(Error::Stale);
        }
        voice::answer_sdp(me, id, offer)
    }
    fn answer_update(
        &mut self,
        me: Ipv6Addr,
        origin: (u64, u64),
        offer: &str,
        current: &str,
    ) -> Result<String, Error> {
        if me != self.local {
            return Err(Error::Stale);
        }
        voice::answer_update(me, origin, offer, current)
    }
    fn send(&mut self, packet: &str) -> multi::Delivery {
        self.signal(Route::Send, packet)
    }
    fn answer(&mut self, packet: &str) -> multi::Delivery {
        self.signal(Route::Answer, packet)
    }
    fn replay(&mut self, packet: &str) -> multi::Delivery {
        self.signal(Route::Replay, packet)
    }

    fn acquire(&mut self, media: multi::Media<'_>) -> bool {
        if self.media_owned || self.blocked() || self.cleared {
            return false;
        }
        // Validate the entire sequence before issuing the first plan.
        let start = cp::media_start(
            self.profile,
            self.local,
            (media.remote, media.port),
            Some(media.body),
            media.incoming,
            true,
        );
        let list = cp::call_list(media.number, Some(1), media.incoming);
        let (Ok(start), Ok(list)) = (start, list) else {
            return self.fail(Fault {
                ticket: None,
                error: Error::InvalidArgs,
                uncertain: false,
            });
        };
        self.plan(
            Operation::Prepare,
            cp::incoming_prepare(self.profile, self.local, true),
        ) && self.plan(Operation::Start, start)
            && self.plan(Operation::List, list)
    }

    fn release(&mut self) -> bool {
        if self.blocked {
            return false;
        }
        if !self.media_owned {
            return true;
        }
        let ok = self.plan(Operation::Stop, cp::media_stop(self.profile, true));
        self.media_owned = false;
        // A refused stop also leaves ownership unresolved. Never issue it twice.
        self.blocked |= !ok;
        ok
    }

    fn clear_call_list(&mut self) {
        if !self.cleared && !self.blocked {
            self.clear_failed = match cp::call_list("", None, false) {
                Ok(plan) => !self.plan(Operation::List, plan),
                Err(_) => !self.fail(Fault {
                    ticket: None,
                    error: Error::InvalidArgs,
                    uncertain: false,
                }),
            };
        }
        self.cleared = true;
    }
    fn terminal_failure(&self) -> Option<(Error, bool)> {
        self.fault
            .filter(|_| self.blocked || self.clear_failed)
            .map(|fault| (fault.error, fault.uncertain))
    }
    fn line(&mut self, line: &str) {
        self.outputs.push(Output::Line(line.to_owned()));
    }
    fn idle_request(&mut self, packet: &str) {
        self.outputs.push(Output::Idle(packet.to_owned()));
    }
    fn binding_loss(&self) -> bool {
        !self.current() || self.port.binding_loss()
    }
    fn dialog_rejected(&self, identity: &str) -> bool {
        self.current() && self.port.dialog_rejected(identity)
    }
    fn queued_cancel(&mut self, invite: &str) -> Option<String> {
        if !self.current() {
            return None;
        }
        self.port.queued_cancel(invite)
    }
    fn now_ns(&self) -> Option<u64> {
        Some(self.port.now_ns())
    }
}

impl Driver {
    /// The typed entry point also checks the plan owner's binding, dialog
    /// and local address before accepting responsibility.
    pub fn new_planned(
        binding: Binding,
        dialog: u64,
        now_ns: u64,
        config: super::Config,
        first: multi::Handoff,
        io: &mut PlanControl<'_>,
    ) -> Result<(Self, Vec<Output>), Error> {
        io.validate_owner(binding, dialog)?;
        if io.claimed {
            return Err(Error::InProgress);
        }
        if config.path.me != io.local {
            return Err(Error::Stale);
        }
        let accepted = Self::new(binding, dialog, now_ns, config, first, io)?;
        io.claimed = true;
        Ok(accepted)
    }

    /// Validate the typed transfer before using the same final receipt
    /// handling as the dispatcher's generic group port.
    pub fn step_planned(
        &mut self,
        binding: Binding,
        dialog: u64,
        now_ns: u64,
        input: Input<'_>,
        io: &mut PlanControl<'_>,
    ) -> Result<Vec<Output>, Error> {
        io.validate_owner(binding, dialog)?;
        if !io.claimed {
            return Err(Error::WrongState);
        }
        self.step(binding, dialog, now_ns, input, io)
    }
}
