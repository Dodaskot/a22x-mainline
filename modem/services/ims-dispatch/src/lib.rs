//! Single-owner dispatcher for the private a22x-ims process. No file or
//! network I/O, no credential material and no clocks or background tasks.
//! Commands, events and packets must never be logged.
#![forbid(unsafe_code)]
pub use a22x_ims_adapters as adapters;
pub use a22x_ims_client as client;
pub use a22x_ims_cp_driver as control;
pub use a22x_ims_group_driver as group;
pub use a22x_ims_mo_driver as mo;
pub use a22x_ims_mt_driver as mt;
pub use a22x_ims_sms as sms;
pub use adapters::{cp, multi, reg_event, ussi, Response};
use adapters::{sip, worker, Engines};
use client::{Action, Event, EventKind, Kind, Loss, MediaFlow, ResultOf, Voice, SECOND};
pub use client::{Binding, Error, Outcome, Ticket};
use std::collections::{BTreeMap, VecDeque};

mod engine;
mod feedback;
mod message;
mod operations;
mod voice;
pub use feedback::{Feedback, VoiceReport};
pub use message::SmsCommand;
use operations::{Again, ControlJob, Exchange, Pending};
use voice::Calls;

const IO_TIMEOUT: u64 = 5 * SECOND;
const MAX_WAITING: usize = 32;

/// The dispatch serial is independent of the MM pipe serial, the REGISTER
/// ticket, the dialog serial and the individual CP step number.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Key {
    pub binding: Binding,
    pub serial: u64,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source {
    Setup,
    Registration,
    Subscription,
    Ussi,
    Sms,
    Control,
    Voice(u64),
    Idle,
    Worker,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Failure {
    pub key: Key,
    pub source: Source,
    pub error: Error,
    pub uncertain: bool,
}

/// Metadata is restricted to transaction matching and address selection.
/// The existing transport owns materialization and the opaque path handles.
pub enum Input<'a> {
    Worker(Event),
    Begin {
        key: Key,
        paths: &'a [u64],
        metadata: &'a str,
    },
    Protected {
        key: Key,
        path: u64,
        metadata: &'a str,
    },
    Delivery {
        key: Key,
        outcome: Outcome,
    },
    Response {
        ticket: Ticket,
        response: Response<'a>,
    },
    Packet {
        epoch: u64,
        text: &'a str,
    },
    Cp(cp::Event<'a>),
    Sms(SmsCommand),
    Tick,
}
pub enum Transmission {
    Registration {
        ticket: Ticket,
        path: u64,
        attempt: u8,
    },
    Packet {
        epoch: u64,
        answer: bool,
        text: String,
    },
}
#[must_use]
pub enum Output {
    /// Public MM events only. Invoke client::mm::transition after checking
    /// the bound object and the current dial owner.
    Publish(Event),
    /// Assign a fresh MM pipe serial and call client.observe exactly once.
    Observe {
        binding: Binding,
        value: Feedback,
    },
    /// The caller supplies only the resulting prepared matching metadata.
    Prepare {
        key: Key,
        ticket: Ticket,
        session: client::Session,
        requested: u32,
        deadline_ns: u64,
    },
    Protected {
        key: Key,
        ticket: Ticket,
        deadline_ns: u64,
    },
    /// A single submission which always requires Input::Delivery.
    Send {
        key: Key,
        source: Source,
        deadline_ns: u64,
        transmission: Transmission,
    },
    /// The caller must echo the full token in Input::Cp.
    Cp(cp::Intent),
    ControlReceipt {
        key: Key,
        report: cp::Report,
    },
    /// A synchronous port has already returned this disposition.
    InlineReceipt {
        key: Key,
        source: Source,
        outcome: Outcome,
    },
    Lease {
        binding: Binding,
        lease: client::Lease,
    },
    Cancel {
        binding: Binding,
        ticket: Ticket,
    },
    Declined(Failure),
    /// A received SMS to store, or the end of a sent one. Private.
    Sms(sms::engine::Event),
    /// Includes the previous dialog's sequence ceiling for the next MT.
    SdpVersion {
        binding: Binding,
        dialog: u64,
        version: u64,
    },
}

/// Synchronous callbacks must be nonblocking and final. A port without a
/// definitive disposition returns Unknown, never provisional success.
/// The default implementation refuses all external operations.
pub trait Ports {
    fn endpoint(&self, _binding: Binding, _epoch: u64) -> Option<reg_event::Endpoint<'_>> {
        None
    }
    fn registration(&self, _binding: Binding, _epoch: u64) -> Option<ussi::Registration<'_>> {
        None
    }
    fn ussi_policy(&mut self, _binding: Binding, _epoch: u64) -> Option<(u64, ussi::wire::Mode)> {
        None
    }
    fn entropy(&mut self, _binding: Binding, _dest: &mut [u8]) -> Result<(), Error> {
        Err(Error::Unsupported)
    }
    fn inline(&mut self, _key: Key, _source: Source, _answer: bool, _packet: &str) -> Outcome {
        Outcome::Rejected
    }
    fn outgoing(
        &mut self,
        _binding: Binding,
        _epoch: u64,
        _dialog: u64,
        _number: &str,
        _multi: bool,
    ) -> Result<mo::Config, Error> {
        Err(Error::Unsupported)
    }
    /// Next SDP answer version after a successful outgoing configuration.
    /// The original offer remains at 1. Returning less than 2 rejects setup.
    fn outgoing_sdp_version(&self, _binding: Binding, _epoch: u64, _dialog: u64) -> u64 {
        2
    }
    /// Discard a configuration reservation if driver creation fails. This
    /// callback never compensates or repeats operations on a started driver.
    fn voice_setup_failed(&mut self, _binding: Binding, _epoch: u64, _dialog: u64) {}
    fn incoming(
        &mut self,
        _binding: Binding,
        _epoch: u64,
        _dialog: u64,
        _invite: String,
        _multi: bool,
    ) -> Result<mt::Config, Error> {
        Err(Error::Unsupported)
    }
    fn group_config(
        &mut self,
        _binding: Binding,
        _epoch: u64,
        _dialog: u64,
        _last_serial: u64,
    ) -> Result<group::Config, Error> {
        Err(Error::Unsupported)
    }
    fn group(
        &mut self,
        _binding: Binding,
        _epoch: u64,
        _dialog: u64,
    ) -> Option<&mut dyn multi::Control> {
        None
    }
    /// The same transfer for an owner whose plans finish later. Unsupported
    /// selects the synchronous pair above and must not consume the dialog.
    fn group_queued(
        &mut self,
        _binding: Binding,
        _epoch: u64,
        _dialog: u64,
        _last_serial: u64,
    ) -> Result<group::queued::Config, Error> {
        Err(Error::Unsupported)
    }
    /// One more outgoing call inside the queued group of this dialog.
    fn group_outgoing(
        &mut self,
        _binding: Binding,
        _epoch: u64,
        _dialog: u64,
        _number: &str,
    ) -> Result<mo::Config, Error> {
        Err(Error::Unsupported)
    }
}
impl Ports for () {}

struct Ledger {
    binding: Binding,
    last: u64,
    unknown: VecDeque<Key>,
}
impl Ledger {
    fn key(&mut self) -> Result<Key, Error> {
        self.last = self.last.checked_add(1).ok_or(Error::TooMany)?;
        Ok(Key {
            binding: self.binding,
            serial: self.last,
        })
    }
    fn block(&mut self, key: Key) {
        if !self.unknown.contains(&key) {
            self.unknown.push_back(key)
        }
    }
    fn fail(
        &mut self,
        key: Key,
        source: Source,
        error: Error,
        uncertain: bool,
        out: &mut Vec<Output>,
    ) {
        if uncertain {
            self.block(key);
        }
        out.push(Output::Declined(Failure {
            key,
            source,
            error,
            uncertain,
        }));
    }
}

pub struct Dispatcher {
    owner: Binding,
    now: u64,
    wall: u64,
    ready: bool,
    stopped: bool,
    exited: bool,
    /// Since when the end of a sound channel waits to be written.
    unclosed: Option<u64>,
    /// Plans of a call which has not heard yet that it is over.
    let_go: Vec<(u64, u64)>,
    ledger: Ledger,
    epoch: u64,
    last_epoch: u64,
    last_ticket: u64,
    cancelled: u64,
    last_ussi: u64,
    engine_open: bool,
    setup_failed: bool,
    granted: bool,
    confirmed: bool,
    online: bool,
    loss: Option<Loss>,
    engines: Engines,
    subscription: bool,
    subscription_available: bool,
    exchange: Option<Exchange>,
    waiting: BTreeMap<u64, Pending>,
    cp: control::Driver,
    jobs: BTreeMap<u64, ControlJob>,
    sms: sms::engine::Engine,
    again: Option<Again>,
    tried: BTreeMap<u64, u8>,
    calls: Calls,
    /// See [Dispatcher::farewell].
    words: Vec<String>,
    /// What was last published about the sound channel.
    media: MediaFlow,
}
impl Dispatcher {
    pub fn new(binding: Binding) -> Result<Self, Error> {
        Ok(Self {
            owner: binding,
            now: 0,
            wall: 0,
            ready: false,
            stopped: false,
            exited: false,
            unclosed: None,
            let_go: Vec::new(),
            ledger: Ledger {
                binding,
                last: 0,
                unknown: VecDeque::new(),
            },
            epoch: 0,
            last_epoch: 0,
            last_ticket: 0,
            cancelled: 0,
            last_ussi: 0,
            engine_open: false,
            setup_failed: false,
            granted: false,
            confirmed: false,
            online: false,
            loss: None,
            engines: Engines::new(binding)?,
            subscription: false,
            subscription_available: true,
            exchange: None,
            waiting: BTreeMap::new(),
            cp: control::Driver::new(binding)?,
            jobs: BTreeMap::new(),
            sms: Default::default(),
            again: None,
            tried: BTreeMap::new(),
            calls: Calls::default(),
            words: Vec::new(),
            media: MediaFlow::default(),
        })
    }
    pub fn binding(&self) -> Binding {
        self.owner
    }
    pub fn epoch(&self) -> Option<u64> {
        (self.epoch != 0).then_some(self.epoch)
    }
    pub fn online(&self) -> bool {
        self.online && self.active() && !self.calls.failing()
    }
    pub fn active(&self) -> bool {
        self.ready && !self.stopped && self.ledger.unknown.is_empty()
    }
    /// An orderly process exit can precede the final CP receipts.
    pub fn drained(&self) -> bool {
        self.exited
            && self.jobs.is_empty()
            && self.waiting.is_empty()
            && self.exchange.is_none()
            && self.deadline_ns().is_none()
            && self.uncertain().is_none()
    }
    pub fn stopped(&self) -> bool {
        self.stopped
    }
    pub fn uncertain(&self) -> Option<(Binding, u64)> {
        self.ledger.unknown.front().map(|k| (k.binding, k.serial))
    }
    pub fn uncertain_all(&self) -> impl Iterator<Item = Key> + '_ {
        self.ledger.unknown.iter().copied()
    }
    /// Update the owner's local availability snapshot without performing
    /// any I/O. Only subscription transmissions pause while the bearer is
    /// down. The subscription retains its absolute deadline, even when due.
    pub fn set_subscription_available(
        &mut self,
        binding: Binding,
        available: bool,
    ) -> Result<(), Error> {
        self.verify(binding)?;
        self.subscription_available = available;
        Ok(())
    }
    fn subscription_deadline_ns(&self) -> Option<u64> {
        self.engines
            .subscription_deadline_ns()
            .filter(|_| self.subscription && self.subscription_available)
    }
    pub fn deadline_ns(&self) -> Option<u64> {
        if self.stopped || self.uncertain().is_some() {
            return None;
        }
        let timer = [
            self.cp.deadline_ns(),
            self.jobs
                .values()
                .filter_map(|j| match j {
                    ControlJob::Confirm { deadline_ns, .. } => Some(*deadline_ns),
                    _ => None,
                })
                .min(),
            self.again.as_ref().map(|a| a.at),
            self.exchange.as_ref().map(|x| x.deadline),
            self.exchange
                .as_ref()
                .filter(|x| x.watching)
                .and_then(|_| self.engines.exchange_deadline_ns()),
            self.engines.ussi_deadline_ns(),
            self.sms.deadline_ns().filter(|_| self.engine_open),
            self.subscription_deadline_ns(),
            self.calls.deadline_ns(),
            self.waiting.values().map(|w| w.deadline).min(),
        ];
        timer.into_iter().flatten().min()
    }
    fn verify(&self, binding: Binding) -> Result<(), Error> {
        if self.owner != binding {
            Err(Error::Stale)
        } else {
            Ok(())
        }
    }
    fn feedback(&self, value: Feedback, out: &mut Vec<Output>) {
        out.push(Output::Observe {
            binding: self.owner,
            value,
        })
    }
    /// See [cp::ChannelState].
    pub fn channel(&self) -> cp::ChannelState {
        self.cp.channel()
    }

    /// The modem still has something of a call which is over, see
    /// [cp::ChannelState::owed].
    pub fn owed(&self) -> bool {
        self.cp.channel().owed(self.stopped || self.exited)
    }

    pub fn inherit(&mut self, channel: cp::ChannelState) {
        self.cp.inherit(channel);
    }

    pub fn reconcile(
        &mut self,
        binding: Binding,
        serial: u64,
        outcome: Outcome,
    ) -> Result<(), Error> {
        self.verify(binding)?;
        if outcome == Outcome::Unknown {
            return Err(Error::InvalidArgs);
        }
        let pos = self
            .ledger
            .unknown
            .iter()
            .position(|k| k.serial == serial)
            .ok_or(Error::Stale)?;
        if self.cp.uncertain() == Some((binding, serial)) {
            self.cp.reconcile(binding, serial, outcome)?;
        }
        self.ledger.unknown.remove(pos);
        Ok(())
    }
    /// Revocation deliberately does not attempt another transmission. Call
    /// after orderly cleanup or immediately on a pipe/transport ambiguity.
    pub fn interrupt(&mut self, binding: Binding) -> Result<(), Error> {
        self.verify(binding)?;
        if self.stopped {
            return Ok(());
        }
        self.stopped = true;
        self.online = false;
        self.cp.interrupt(binding)?;
        if let Some((_, serial)) = self.cp.uncertain() {
            self.ledger.block(Key { binding, serial })
        }
        for (serial, entry) in std::mem::take(&mut self.waiting) {
            if entry.sent() {
                self.ledger.block(Key { binding, serial })
            }
        }
        if let Some(x) = self.exchange.take() {
            if x.watching {
                self.ledger.block(x.last)
            }
            let _ = self.engines.cancel(x.ticket);
        }
        self.jobs.clear();
        self.tried.clear();
        self.again = None;
        // Whatever has cut this dispatcher off, the other side of a call must
        // not stay in a silent conversation.
        self.words = std::mem::take(&mut self.calls).farewell();
        Ok(())
    }

    pub fn step(
        &mut self,
        binding: Binding,
        now_ns: u64,
        wall_ms: u64,
        input: Input<'_>,
        ports: &mut impl Ports,
    ) -> Result<Vec<Output>, Error> {
        self.turn(binding, now_ns, wall_ms, input, None, ports)
            .map(|(out, _)| out)
    }

    /// The reader has both an actual worker event and optionally one
    /// immediately readable packet. The bool transfers that packet exactly
    /// once. A false result leaves it in the reader, in its original order.
    pub fn step_worker(
        &mut self,
        binding: Binding,
        now_ns: u64,
        wall_ms: u64,
        event: Event,
        packet: Option<(u64, &str)>,
        ports: &mut impl Ports,
    ) -> Result<(Vec<Output>, bool), Error> {
        self.turn(
            binding,
            now_ns,
            wall_ms,
            Input::Worker(event),
            packet,
            ports,
        )
    }

    fn turn(
        &mut self,
        binding: Binding,
        now_ns: u64,
        wall_ms: u64,
        input: Input<'_>,
        packet: Option<(u64, &str)>,
        ports: &mut impl Ports,
    ) -> Result<(Vec<Output>, bool), Error> {
        self.verify(binding)?;
        if now_ns < self.now {
            return Err(Error::Stale);
        }
        if self.stopped {
            return Err(Error::WrongState);
        }
        if self.uncertain().is_some() {
            return Err(Error::InProgress);
        }
        self.now = now_ns;
        self.wall = wall_ms;
        let mut out = Vec::new();
        let mut consumed = false;
        let result = match input {
            Input::Worker(event) => {
                if let Some((dialog, text)) = packet.and_then(|(epoch, text)| {
                    self.paired_dialog(&event, epoch, text).map(|id| (id, text))
                }) {
                    consumed = true;
                    self.paired_hangup(dialog, text, ports, &mut out)
                } else {
                    self.worker(event, ports, &mut out)
                }
            }
            Input::Cp(event) => self.control(Some(event), ports, &mut out),
            Input::Sms(command) => {
                self.sms_command(command, ports, &mut out);
                Ok(())
            }
            Input::Begin {
                key,
                paths,
                metadata,
            } => self.begin(key, paths, metadata, ports, &mut out),
            Input::Protected {
                key,
                path,
                metadata,
            } => self.protected(key, path, metadata, ports, &mut out),
            Input::Delivery { key, outcome } => self.delivery(key, outcome, ports, &mut out),
            Input::Packet { epoch, text } => self.packet(epoch, text, ports, &mut out),
            Input::Response { ticket, response } => {
                self.response(ticket, response, ports, &mut out)
            }
            Input::Tick => self.tick(ports, &mut out),
        };
        if let Err(error) = result {
            if out.is_empty() {
                return Err(error);
            }
            let key = self.ledger.key()?;
            self.ledger
                .fail(key, Source::Worker, error, false, &mut out);
        }
        // Never leak a second authorization from the same step after an
        // ambiguous action. The owner reconciles before changing generation.
        if self.uncertain().is_some() {
            self.interrupt(binding)?;
            out.retain(|e| {
                matches!(
                    e,
                    Output::Declined(_)
                        | Output::Sms(_)
                        | Output::InlineReceipt { .. }
                        | Output::ControlReceipt { .. }
                        | Output::Observe {
                            value: Feedback::Complete {
                                result: ResultOf::Unknown,
                                ..
                            },
                            ..
                        }
                        | Output::Publish(Event {
                            kind: EventKind::Exited { .. } | EventKind::Fault(_),
                            ..
                        })
                        | Output::Cancel { .. }
                )
            });
        }
        self.media_flow(&mut out);
        Ok((out, consumed))
    }

    /// Only what the modem confirmed counts, never an offer or an answer.
    /// Reported last: a leg of a group already has its new state then.
    /// The end of the worker closes the line for its owner, although the last
    /// receipts of the modem can still follow. The owner forgets the sound
    /// together with the line, so nothing is told after that.
    fn media_flow(&mut self, out: &mut Vec<Output>) {
        let flow = match self.cp.media() {
            cp::MediaState::Idle | cp::MediaState::Unconfirmed => MediaFlow::Stopped,
            cp::MediaState::Changing => MediaFlow::Changing,
            cp::MediaState::Active(chosen) => MediaFlow::Running(chosen.map(|c| c.rate)),
        };
        if std::mem::replace(&mut self.media, flow) != flow && !self.exited && !self.stopped {
            out.push(Output::Publish(Event {
                binding: self.owner,
                serial: None,
                kind: EventKind::Media(flow),
            }));
        }
    }
}
