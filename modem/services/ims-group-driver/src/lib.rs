//! Single-reader group driver for a confirmed incoming or outgoing IMS call.
//!
//! The dispatcher transfers an owned handoff once. On success it completes
//! the originating driver before routing any further packets to this group.
//! Reports and idle requests leave through [Output] only. No transport,
//! timer loop, physical device, credentials or mutable global state live here.
#![forbid(unsafe_code)]

use std::net::Ipv6Addr;

pub use a22x_ims_adapters::{cp, multi, voice, worker};
pub use worker::{service::Voice, Binding, Error};
mod plans;
pub mod queued;
pub use plans::{Completion, Fault, PlanControl, Port, Route, Ticket};
pub use queued::Queued;

/// Each binding keeps a monotonically increasing leg serial across dialogs.
/// The worker's dialog serial and the group leg serial are independent.
pub struct Config {
    pub path: multi::Config,
    pub last_serial: u64,
}

pub enum Input<'a> {
    Tick,
    Packet(&'a str),
    Control {
        action: &'a Voice,
        /// Match of the registration rejection to the primary identity.
        /// Control::dialog_rejected still evaluates each other identity.
        rejected: bool,
    },
}

/// Private values are intentionally neither Debug nor Clone. Failed.serial is
/// the service dialog serial. Never retry a step after consuming these outputs.
pub enum Output {
    Line(String),
    Idle(String),
    Failed {
        serial: u64,
        error: Error,
        uncertain: bool,
    },
}

#[derive(Default, Clone, Copy)]
struct Loss {
    removed: bool,
    rejected: bool,
}

pub struct Driver {
    owner: Binding,
    dialog: u64,
    group: multi::State,
    primary_serial: u64,
    primary: Option<String>,
    loss: Loss,
}

impl Driver {
    /// An Err is a clean rejection with no dispatched packet or media action.
    /// On Ok the primary media owner transfers without another media start.
    pub fn new(
        binding: Binding,
        dialog: u64,
        now_ns: u64,
        config: Config,
        first: multi::Handoff,
        io: &mut dyn multi::Control,
    ) -> Result<(Self, Vec<Output>), Error> {
        if binding.generation == 0 || dialog == 0 {
            return Err(Error::Stale);
        }
        let primary_serial = config.last_serial.checked_add(1).ok_or(Error::TooMany)?;
        let identity = match &first {
            multi::Handoff::Incoming { local_identity, .. }
            | multi::Handoff::Outgoing { local_identity, .. } => local_identity,
        };
        let primary = (!identity.is_empty()).then(|| identity.clone());
        let mut group = multi::State::new(binding, config.path, config.last_serial)?;
        let loss = Loss::default();
        let mut capture = Capture::new(io, loss, primary.as_deref());
        group.start(binding, now_ns, first, &mut capture)?;
        let output = capture.outputs;
        Ok((
            Self {
                owner: binding,
                dialog,
                group,
                primary_serial,
                primary,
                loss,
            },
            output,
        ))
    }

    /// In-dialog probe interval of the calls (default 15 s); 0 turns it off.
    pub fn probe_interval(&mut self, interval_ns: u64) {
        self.group.probe_interval(interval_ns);
    }

    /// See [multi::State::legacy_rules].
    pub fn legacy_rules(&mut self) {
        self.group.legacy_rules();
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.group.deadline_ns()
    }

    pub fn done(&self) -> bool {
        !self.group.active()
    }

    pub fn serial(&self) -> u64 {
        self.group.serial()
    }

    pub fn local_identity(&self) -> Option<&str> {
        self.primary.as_deref()
    }

    /// Reject mismatched ownership before any callback. An error after
    /// dispatch is returned in the ordered output alongside terminal reports.
    pub fn step(
        &mut self,
        binding: Binding,
        dialog: u64,
        now_ns: u64,
        event: Input<'_>,
        io: &mut dyn multi::Control,
    ) -> Result<Vec<Output>, Error> {
        if self.owner != binding || self.dialog != dialog {
            return Err(Error::Stale);
        }
        if self.done() {
            return Err(Error::WrongState);
        }
        let mut loss = self.loss;
        if let Input::Control {
            action: Voice::BindingRemoved(reason),
            rejected,
        } = &event
        {
            loss.removed = true;
            // Only a rejection of this identity can end established media.
            // A deactivation or withdrawal still bars new waiting calls.
            loss.rejected |= *reason == worker::registration::Loss::Rejected && *rejected;
        }
        let mut capture = Capture::new(io, loss, self.primary.as_deref());
        let result = match event {
            Input::Tick => self.group.tick(binding, now_ns, &mut capture),
            Input::Packet(packet) => self.group.inbound(binding, now_ns, packet, &mut capture),
            Input::Control { action, .. } => {
                voice::multi_control(&mut self.group, binding, now_ns, action, &mut capture)
            }
        };
        // The real dispatcher passes a dyn Control. A failed final clear
        // must survive that boundary, even when the dialog ended normally.
        // Keep a single ordered failure if release already failed.
        let fault = if self.done() {
            capture.io.terminal_failure()
        } else {
            None
        };
        if let Some(error) = fault.map(|f| f.0).or_else(|| result.err()) {
            if !capture.dispatched && capture.outputs.is_empty() && self.group.active() {
                return Err(error);
            }
            capture.outputs.push(Output::Failed {
                serial: dialog,
                error,
                uncertain: capture.uncertain || fault.is_some_and(|f| f.1),
            });
        }
        self.loss = loss;
        let output = capture.outputs;
        if self.done() || output.iter().any(|out| self.primary_ended(out)) {
            self.primary = None;
        }
        Ok(output)
    }

    fn primary_ended(&self, out: &Output) -> bool {
        let Output::Line(line) = out else {
            return false;
        };
        let Some((serial, state)) = line
            .strip_prefix("multi 1-")
            .and_then(|v| v.split_once(' '))
        else {
            return false;
        };
        serial.parse::<u64>() == Ok(self.primary_serial) && state.starts_with("ended ")
    }
}

/// Separate callback delivery from ordered worker outputs. An unknown
/// signaling outcome blocks a further signaling submission in this step.
/// Independent media cleanup still runs once for an owned channel.
struct Capture<'a> {
    io: &'a mut dyn multi::Control,
    primary: Option<&'a str>,
    loss: Loss,
    outputs: Vec<Output>,
    dispatched: bool,
    uncertain: bool,
    signal_unknown: bool,
}

impl<'a> Capture<'a> {
    fn new(io: &'a mut dyn multi::Control, loss: Loss, primary: Option<&'a str>) -> Self {
        Self {
            io,
            primary,
            loss,
            outputs: Vec::new(),
            dispatched: false,
            uncertain: false,
            signal_unknown: false,
        }
    }

    fn signal(&mut self, route: Route, packet: &str) -> multi::Delivery {
        if self.signal_unknown {
            return multi::Delivery::Unknown;
        }
        self.dispatched = true;
        let status = match route {
            Route::Send => self.io.send(packet),
            Route::Answer => self.io.answer(packet),
            Route::Replay => self.io.replay(packet),
        };
        if status == multi::Delivery::Unknown {
            self.uncertain = true;
            self.signal_unknown = true;
        }
        status
    }
}

impl multi::Control for Capture<'_> {
    fn random(&mut self) -> u64 {
        self.io.random()
    }
    fn answer_sdp(&mut self, me: Ipv6Addr, id: u64, offer: &str) -> Result<String, Error> {
        self.io.answer_sdp(me, id, offer)
    }
    fn answer_update(
        &mut self,
        me: Ipv6Addr,
        origin: (u64, u64),
        offer: &str,
        current: &str,
    ) -> Result<String, Error> {
        self.io.answer_update(me, origin, offer, current)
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
        self.dispatched = true;
        self.io.acquire(media)
    }
    fn release(&mut self) -> bool {
        self.dispatched = true;
        let released = self.io.release();
        self.uncertain |= !released;
        released
    }
    fn acquire_media(&mut self, media: multi::Media<'_>) -> multi::Acquired {
        self.dispatched = true;
        self.io.acquire_media(media)
    }
    fn clear_call_list(&mut self) {
        self.dispatched = true;
        self.io.clear_call_list();
    }
    fn line(&mut self, line: &str) {
        self.outputs.push(Output::Line(line.to_owned()));
    }
    fn caller_refused(&mut self, invite: &str) {
        self.io.caller_refused(invite);
    }
    fn idle_request(&mut self, packet: &str) {
        self.outputs.push(Output::Idle(packet.to_owned()));
    }
    fn binding_loss(&self) -> bool {
        self.loss.removed || self.io.binding_loss()
    }
    fn dialog_rejected(&self, identity: &str) -> bool {
        self.loss.rejected && self.primary == Some(identity) || self.io.dialog_rejected(identity)
    }
    fn queued_cancel(&mut self, invite: &str) -> Option<String> {
        self.io.queued_cancel(invite)
    }
    fn now_ns(&self) -> Option<u64> {
        self.io.now_ns()
    }
}
