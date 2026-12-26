//! Single-reader controller. The adapter owns materialized SIP transactions,
//! media I/O and entropy. It must not expose their contents on a log stream.
use crate::{
    marker::Store,
    registration::{self as reg, Loss, Reason, ResultOf, Ticket},
    session::Network,
    wire::{self, Command, Control, Word},
    Binding, Clock, Error,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Idle {
    Ignore,
    Incoming,
    Reply(u16, &'static str, &'static str),
}
/// A matched reg-event NOTIFY, late response or USSI dialog is consumed by
/// the corresponding engine before idle dispatch.
pub fn idle_request(method: &str, subscription: bool, removed: bool, occupied: bool) -> Idle {
    match method {
        "ACK" | "SIP/2.0" => Idle::Ignore,
        "INVITE" if removed => Idle::Reply(480, "Temporarily Unavailable", ""),
        "INVITE" if occupied => Idle::Reply(486, "Busy Here", ""),
        "INVITE" => Idle::Incoming,
        "MESSAGE" => Idle::Reply(480, "Temporarily Unavailable", ""),
        "OPTIONS" => Idle::Reply(
            200,
            "OK",
            "Allow: INVITE,ACK,CANCEL,BYE,UPDATE,PRACK,OPTIONS,NOTIFY\r\n",
        ),
        "NOTIFY" if subscription => Idle::Reply(481, "Subscription Does Not Exist", ""),
        "NOTIFY" => Idle::Reply(200, "OK", ""),
        "BYE" | "CANCEL" | "UPDATE" | "PRACK" => {
            Idle::Reply(481, "Call/Transaction Does Not Exist", "")
        }
        _ => Idle::Reply(501, "Not Implemented", ""),
    }
}

/// Only short, non-identifying failure classes may cross the worker link.
/// No transport messages, input bytes or exception text are accepted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    SessionLost,
    Invalid,
    Io,
    Runtime,
    Timeout,
}
impl Failure {
    pub fn code(self) -> &'static str {
        match self {
            Self::SessionLost => "session-lost",
            Self::Invalid => "invalid",
            Self::Io => "io",
            Self::Runtime => "runtime",
            Self::Timeout => "timeout",
        }
    }
    pub(crate) fn parse(text: &str) -> Result<Self, Error> {
        [
            Self::SessionLost,
            Self::Invalid,
            Self::Io,
            Self::Runtime,
            Self::Timeout,
        ]
        .into_iter()
        .find(|f| f.code() == text)
        .ok_or(Error::Protocol)
    }
    fn ended(self) -> &'static str {
        match self {
            Self::SessionLost => "ended failed:session-lost",
            Self::Invalid => "ended failed:ValueError",
            Self::Io => "ended failed:OSError",
            Self::Runtime => "ended failed:RuntimeError",
            Self::Timeout => "ended failed:TimeoutError",
        }
    }
}

pub enum Voice {
    Dial { number: String, multi: bool },
    Incoming { multi: bool },
    Control(Control),
    Multi(String),
    SessionLost,
    BindingRemoved(Loss),
    Quit,
}
pub enum Intent {
    Line(String),
    Registration(reg::Action),
    Voice {
        serial: u64,
        action: Voice,
    },
    Ussi {
        epoch: u64,
        usable: bool,
        voice: bool,
        commands: Vec<String>,
    },
    ResetUssi {
        epoch: u64,
        withdraw: bool,
    },
}
#[derive(Clone, Copy)]
enum Dialog {
    Outgoing {
        id: Option<u64>,
        invited: bool,
        ending: bool,
        active: bool,
    },
    Incoming {
        announced: bool,
        active: bool,
    },
    Multi,
}
impl Dialog {
    fn line(self, message: &str) -> String {
        match self {
            Dialog::Outgoing { id, .. } => wire::outgoing(id, message),
            _ => message.into(),
        }
    }
}

// A rejected dial gives control back to the reader. Complete this reply
// before running due idle work. Never defer an outstanding exchange.
enum IdleTurn {
    Ready,
    ReplyFirst,
    Resume(u64),
}

pub struct Service<S> {
    reg: reg::State<S>,
    actions: Vec<reg::Action>,
    dialog: Option<Dialog>,
    serial: u64,
    last_id: u64,
    deferred: Option<(u64, Vec<Command>)>,
    idle: IdleTurn,
    multi: bool,
}
impl<S: Store> Service<S> {
    pub fn new(owner: Binding, clock: Clock, store: S) -> std::io::Result<Self> {
        Self::after_ticket(owner, clock, store, 0)
    }
    /// Continue only the ticket counter of a drained worker of this binding.
    /// All sessions, flows and permissions still start empty.
    pub fn after_ticket(
        owner: Binding,
        clock: Clock,
        store: S,
        floor: u64,
    ) -> std::io::Result<Self> {
        Ok(Self {
            reg: reg::State::after_ticket(owner, clock, store, floor)?,
            actions: Vec::new(),
            dialog: None,
            serial: 0,
            last_id: 0,
            deferred: None,
            idle: IdleTurn::Ready,
            multi: false,
        })
    }
    pub fn registration(&self) -> &reg::State<S> {
        &self.reg
    }
    pub fn voice(&self) -> Option<u64> {
        self.dialog.map(|_| self.serial)
    }
    pub fn deadline_ns(&self) -> Option<u64> {
        self.reg
            .deadline_ns(self.dialog.is_some())
            .into_iter()
            .chain(self.deferred.as_ref().map(|(at, _)| *at))
            .chain(match self.idle {
                IdleTurn::Resume(at) => Some(at),
                _ => None,
            })
            .min()
    }

    fn collect(&mut self, out: &mut Vec<Intent>) {
        self.collect_with(out, Failure::SessionLost);
    }
    fn collect_with(&mut self, out: &mut Vec<Intent>, cause: Failure) {
        for action in self.actions.drain(..) {
            match action {
                reg::Action::Registered { .. } => out.push(Intent::Line("registered".into())),
                reg::Action::Unregistered { epoch, reason } => {
                    if reason != Reason::Stopped {
                        // Normal loss terminates USSI before releasing a
                        // refresh lease. Stopping closes the wake owner first.
                        let release = matches!(
                            out.last(),
                            Some(Intent::Registration(reg::Action::Lease(
                                reg::Lease::Release
                            )))
                        );
                        out.insert(
                            out.len() - usize::from(release),
                            Intent::ResetUssi {
                                epoch,
                                withdraw: false,
                            },
                        );
                    }
                    if let Some(dialog) = self.dialog {
                        if let Reason::Removed(event) = reason {
                            out.push(Intent::Voice {
                                serial: self.serial,
                                action: Voice::BindingRemoved(event),
                            });
                        } else {
                            self.dialog = None;
                            out.push(Intent::Voice {
                                serial: self.serial,
                                action: Voice::SessionLost,
                            });
                            let line = match dialog {
                                Dialog::Multi => "multi done".into(),
                                _ => dialog.line(cause.ended()),
                            };
                            out.push(Intent::Line(line));
                        }
                    }
                    out.push(Intent::Line(format!("unregistered {}", reason.as_str())));
                }
                reg::Action::Close { .. } if self.dialog.is_some() => {
                    if let Some(dialog) = self.dialog.take() {
                        out.push(Intent::Voice {
                            serial: self.serial,
                            action: Voice::SessionLost,
                        });
                        out.push(Intent::Line(match dialog {
                            Dialog::Multi => "multi done".into(),
                            _ => dialog.line("ended failed:session-lost"),
                        }));
                    }
                }
                _ => {}
            }
            out.push(Intent::Registration(action));
        }
    }

    pub fn advance(&mut self, owner: Binding, clock: Clock) -> Result<(), Error> {
        self.reg.check(owner, clock)
    }
    pub fn sample(&mut self, owner: Binding, now: Clock, network: Network) -> Result<(), Error> {
        self.reg.sample(owner, now, network)
    }
    pub fn tick(&mut self, owner: Binding, now: Clock, out: &mut Vec<Intent>) -> Result<(), Error> {
        if matches!(self.idle, IdleTurn::ReplyFirst)
            && self.dialog.is_none()
            && !self.reg.stopping()
            && self.reg.pending().is_none()
            && self.reg.binding_loss().is_none()
        {
            // Advancing the clock keeps an expired grant unusable immediately.
            // Yield only the public reply. The next poll is already due.
            self.reg.check(owner, now)?;
            self.idle = IdleTurn::Resume(now.boot_ns);
            return Ok(());
        }
        self.reg
            .tick(owner, now, self.dialog.is_some(), &mut self.actions)?;
        self.idle = IdleTurn::Ready;
        self.collect(out);
        Ok(())
    }
    pub fn complete(
        &mut self,
        ticket: Ticket,
        clock: Clock,
        result: ResultOf,
        out: &mut Vec<Intent>,
    ) -> Result<(), Error> {
        self.reg.complete_for(
            ticket,
            clock,
            result,
            self.dialog.is_some(),
            &mut self.actions,
        )?;
        self.collect(out);
        Ok(())
    }
    pub fn removed(
        &mut self,
        owner: Binding,
        epoch: u64,
        clock: Clock,
        event: Loss,
        matches: bool,
        out: &mut Vec<Intent>,
    ) -> Result<(), Error> {
        self.reg
            .removed(owner, epoch, clock, event, matches, &mut self.actions)?;
        self.collect(out);
        Ok(())
    }
    pub fn reader_ready(&mut self, owner: Binding, clock: Clock) -> Result<bool, Error> {
        self.reg.reader_ready(owner, clock)
    }
    pub fn stop(&mut self, owner: Binding, now: Clock, out: &mut Vec<Intent>) -> Result<(), Error> {
        if owner != self.reg.owner() {
            return Err(Error::Stale);
        }
        if self.reg.stopping() {
            return Ok(());
        }
        // The last epoch remains available for correlation after Close.
        // Preserve the EOF handshake for a pending or draining epoch.
        let reset_ussi =
            self.reg.online() || self.reg.pending().is_some() || self.reg.binding_loss().is_some();
        self.reg.stop(owner, now, &mut self.actions)?;
        self.deferred = None;
        self.idle = IdleTurn::Ready;
        if self.dialog.take().is_some() {
            out.push(Intent::Voice {
                serial: self.serial,
                action: Voice::Quit,
            });
        }
        if reset_ussi {
            out.push(Intent::ResetUssi {
                epoch: self.reg.epoch(),
                withdraw: true,
            });
        }
        self.collect(out);
        Ok(())
    }

    pub fn fail(&mut self, owner: Binding, now: Clock, out: &mut Vec<Intent>) -> Result<(), Error> {
        self.reg.fail(owner, now, &mut self.actions)?;
        self.collect(out);
        Ok(())
    }

    /// A known failure at the idle reader or single-call boundary. A
    /// simultaneous handoff, replacement or withdrawal revokes that source.
    pub fn failure(
        &mut self,
        owner: Binding,
        now: Clock,
        epoch: u64,
        dialog: Option<u64>,
        cause: Failure,
        out: &mut Vec<Intent>,
    ) -> Result<(), Error> {
        if self.reg.owner() != owner
            || self.reg.epoch() != epoch
            || epoch == 0
            || self.reg.stopping()
            || dialog != self.voice()
            || matches!(self.dialog, Some(Dialog::Multi))
            || !(self.reg.online() || (dialog.is_none() && self.reg.binding_loss().is_some()))
        {
            return Err(Error::Stale);
        }
        if cause == Failure::SessionLost {
            self.reg.session_lost(owner, now, &mut self.actions)?;
        } else {
            self.reg.fail(owner, now, &mut self.actions)?;
        }
        if dialog.is_none() {
            out.push(Intent::Line(cause.ended().into()));
        }
        self.collect_with(out, cause);
        Ok(())
    }

    /// Input order is significant. Quit terminates the whole batch. A pending
    /// dial command blocks USSI starts regardless of their order on the pipe.
    pub fn commands(
        &mut self,
        owner: Binding,
        now: Clock,
        mut batch: Vec<Command>,
        out: &mut Vec<Intent>,
    ) -> Result<(), Error> {
        if owner != self.reg.owner() {
            return Err(Error::Stale);
        }
        if self.reg.stopping() {
            return Ok(());
        }
        self.advance(owner, now)?;
        if wire::take_word(&mut batch, &[Word::Quit]).is_some() {
            return self.stop(owner, now, out);
        }
        let held = self.deferred.as_ref().map_or(0, |(_, calls)| calls.len());
        if held.saturating_add(batch.len()) > wire::MAX_COMMANDS {
            return Err(Error::TooMany);
        }
        if let Some((_, mut old)) = self.deferred.take() {
            old.append(&mut batch);
            batch = old;
        }
        // The idle controller consumes just the first extension in a turn.
        // Never reinterpret a stale or unknown multi operation as enable.
        if self.dialog.is_none() {
            if matches!(
                wire::take_word(&mut batch, &[Word::Multi]),
                Some(Command::EnableMulti)
            ) {
                self.multi = true;
                out.push(Intent::Line("multi ready".into()));
            }
            // Stale extensions never belong to a future dialog.
            wire::drop_words(&mut batch, &[Word::Multi]);
        }
        let busy = self.dialog.is_some() || batch.iter().any(|c| matches!(c, Command::Call { .. }));
        // The idle reader consumes a single voice command before upkeep.
        // An obsolete answer/hangup cannot absorb a later, valid call.
        if self.dialog.is_none()
            && busy
            && matches!(
                batch
                    .iter()
                    .find(|c| matches!(c, Command::Call { .. } | Command::Control(_))),
                Some(Command::Control(_))
            )
        {
            let calls = batch
                .extract_if(.., |c| matches!(c, Command::Call { .. }))
                .collect();
            self.deferred = Some((now.boot_ns, calls));
        }
        let mut ussi = Vec::new();
        batch.retain_mut(|c| {
            if let Command::Ussi(value) = c {
                ussi.push(std::mem::take(value));
                false
            } else {
                true
            }
        });
        if !ussi.is_empty() {
            // Voice claims the reader first. Otherwise process a due loss,
            // initial exchange or renewal before deciding USSI eligibility.
            if self.dialog.is_none() && (!busy || self.deferred.is_some()) {
                self.tick(owner, now, out)?;
            }
            if self.reg.online() {
                out.push(Intent::Ussi {
                    epoch: self.reg.epoch(),
                    usable: self.reg.usable(),
                    voice: busy,
                    commands: ussi,
                });
            } else {
                for command in ussi {
                    if let Some(token) = wire::ussi_token(&command) {
                        out.push(Intent::Line(format!("ussi {token} lost -")));
                    }
                }
            }
        }
        for command in batch {
            match command {
                Command::Call { id, number } => {
                    if let Some(id) = id {
                        if id <= self.last_id {
                            continue;
                        }
                        self.last_id = id;
                    }
                    let decline = match self.dialog {
                        Some(Dialog::Outgoing { .. }) => continue,
                        Some(_) => Some("fallback incoming-collision"),
                        None if !self.reg.usable() => {
                            // A second dial must not starve the previous upkeep.
                            if matches!(self.idle, IdleTurn::Ready) {
                                self.idle = IdleTurn::ReplyFirst;
                            }
                            Some("fallback not-registered")
                        }
                        None => None,
                    };
                    if let Some(message) = decline {
                        out.push(Intent::Line(wire::outgoing(id, message)));
                    } else {
                        self.serial = self.serial.checked_add(1).ok_or(Error::TooMany)?;
                        self.dialog = Some(Dialog::Outgoing {
                            id,
                            invited: false,
                            ending: false,
                            active: false,
                        });
                        out.push(Intent::Voice {
                            serial: self.serial,
                            action: Voice::Dial {
                                number,
                                multi: self.multi,
                            },
                        });
                    }
                }
                Command::Control(cmd) => {
                    let allowed = match self.dialog {
                        Some(Dialog::Incoming { .. }) => true,
                        Some(_) => cmd == Control::Hangup,
                        None => false,
                    };
                    if allowed {
                        if let Some(Dialog::Outgoing { ending, .. }) = &mut self.dialog {
                            *ending = true;
                        }
                        out.push(Intent::Voice {
                            serial: self.serial,
                            action: Voice::Control(cmd),
                        });
                    }
                }
                Command::Multi(value) if matches!(self.dialog, Some(Dialog::Multi)) => {
                    out.push(Intent::Voice {
                        serial: self.serial,
                        action: Voice::Multi(value),
                    })
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn incoming(
        &mut self,
        owner: Binding,
        epoch: u64,
        out: &mut Vec<Intent>,
    ) -> Result<(), Error> {
        if owner != self.reg.owner() || epoch != self.reg.epoch() {
            return Err(Error::Stale);
        }
        if !self.reg.usable() || self.dialog.is_some() {
            return Err(Error::WrongState);
        }
        self.serial = self.serial.checked_add(1).ok_or(Error::TooMany)?;
        self.dialog = Some(Dialog::Incoming {
            announced: false,
            active: false,
        });
        out.push(Intent::Voice {
            serial: self.serial,
            action: Voice::Incoming { multi: self.multi },
        });
        Ok(())
    }

    /// An invalid or cancelled offer can be rejected without a visible call.
    pub fn release_unannounced(&mut self, owner: Binding, serial: u64) -> Result<(), Error> {
        if owner != self.reg.owner() || self.voice() != Some(serial) {
            return Err(Error::Stale);
        }
        if !matches!(
            self.dialog,
            Some(Dialog::Incoming {
                announced: false,
                ..
            })
        ) {
            return Err(Error::WrongState);
        }
        self.dialog = None;
        Ok(())
    }

    /// The transport must mark the INVITE *before* attempting delivery.
    /// Ambiguous delivery must never be reported as a CS fallback.
    pub fn inviting(&mut self, owner: Binding, serial: u64) -> Result<(), Error> {
        if owner != self.reg.owner() || self.voice() != Some(serial) {
            return Err(Error::Stale);
        }
        match &mut self.dialog {
            Some(Dialog::Outgoing {
                invited,
                ending: false,
                ..
            }) if !*invited && self.reg.usable() => {
                *invited = true;
                Ok(())
            }
            _ => Err(Error::WrongState),
        }
    }

    pub fn ussi_report(
        &self,
        owner: Binding,
        epoch: u64,
        line: &str,
        out: &mut Vec<Intent>,
    ) -> Result<(), Error> {
        if owner != self.reg.owner() || self.reg.epoch() != epoch || epoch == 0 {
            return Err(Error::Stale);
        }
        let message = line.strip_prefix("ussi ").ok_or(Error::Protocol)?;
        if !wire::ussi_report(message) {
            return Err(Error::Protocol);
        }
        if !self.reg.online() && !message.ends_with(" lost -") {
            return Err(Error::Stale);
        }
        out.push(Intent::Line(line.into()));
        Ok(())
    }

    pub fn voice_report(
        &mut self,
        owner: Binding,
        serial: u64,
        line: &str,
        out: &mut Vec<Intent>,
    ) -> Result<(), Error> {
        if owner != self.reg.owner() || self.voice() != Some(serial) {
            return Err(Error::Stale);
        }
        let dialog = self.dialog.ok_or(Error::WrongState)?;
        let (word, detail) = line.split_once(' ').unwrap_or((line, ""));
        match (dialog, word) {
            (
                Dialog::Outgoing {
                    id,
                    invited: true,
                    ending,
                    active: false,
                },
                "progress" | "ringing" | "active",
            ) if line == word => {
                self.dialog = Some(Dialog::Outgoing {
                    id,
                    invited: true,
                    ending,
                    active: word == "active",
                });
            }
            (
                Dialog::Outgoing {
                    invited: false,
                    ending: false,
                    ..
                },
                "fallback",
            ) if matches!(detail, "not-a-full-number" | "not-registered") => {
                self.dialog = None;
            }
            (
                Dialog::Incoming {
                    announced: false, ..
                },
                "incoming",
            ) if detail.is_empty() || wire::number(detail) => {
                self.dialog = Some(Dialog::Incoming {
                    announced: true,
                    active: false,
                });
            }
            (
                Dialog::Incoming {
                    announced: true,
                    active: false,
                },
                "active",
            ) if line == word => {
                self.dialog = Some(Dialog::Incoming {
                    announced: true,
                    active: true,
                });
            }
            (Dialog::Outgoing { .. } | Dialog::Incoming { .. }, "ended")
                if wire::detail(detail) =>
            {
                self.dialog = None;
            }
            (Dialog::Multi, "multi") if detail == "done" => {
                self.dialog = None;
                out.push(Intent::Line(line.into()));
                return Ok(());
            }
            // A second dial that could not even reserve its place.
            (Dialog::Multi, "multi")
                if detail.strip_prefix("refused ").is_some_and(wire::detail) =>
            {
                out.push(Intent::Line(line.into()));
                return Ok(());
            }
            (
                Dialog::Multi
                | Dialog::Incoming { active: true, .. }
                | Dialog::Outgoing { active: true, .. },
                "multi",
            ) if self.multi => {
                let (key, rest) = detail.split_once(' ').ok_or(Error::Protocol)?;
                let (state, data) = rest.split_once(' ').unwrap_or((rest, ""));
                if !wire::leg_key(key)
                    || !matches!(
                        state,
                        "active"
                            | "held"
                            | "waiting"
                            | "dialing"
                            | "alerting"
                            | "joined"
                            | "ended"
                            | "failed"
                    )
                    || (!data.is_empty() && !wire::detail(data))
                    || (state == "waiting" && !data.is_empty() && !wire::number(data))
                    // A real call opens the group, never a conference server.
                    || (!matches!(dialog, Dialog::Multi)
                        && (state != "active" || key.starts_with("3-")))
                {
                    return Err(Error::Protocol);
                }
                self.dialog = Some(Dialog::Multi);
                out.push(Intent::Line(line.into()));
                return Ok(());
            }
            _ => return Err(Error::Protocol),
        }
        out.push(Intent::Line(dialog.line(line)));
        Ok(())
    }
}
