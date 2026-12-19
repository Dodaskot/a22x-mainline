//! Typed callback boundary for one owner. No service, executor or OS I/O.
use super::{Mode, Pending, Probe, RadioEvents, Scan, TICK_NS, TOKEN};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenError {
    Missing,
    Fault,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    Complete,
    Fallback,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Condition {
    pub input: bool,
    pub error: bool,
    pub hangup: bool,
    pub invalid: bool,
}

/// The owner supplies the same fixed input and event loop for its lifetime.
/// IDs identify *registrations* and must be fresh across queued callbacks.
/// Each method reports faults as a value. Callbacks must not re-enter.
pub trait Port {
    type Input;
    type Id: Copy + Eq;
    /// File identity includes device and inode.
    type Identity: Eq;

    /// Open only events_v1, read-only, nonblocking, close-on-exec, no following links.
    fn open_v1(&mut self) -> Result<Self::Input, OpenError>;
    /// One read of at most three bytes. A short read or error yields None.
    fn token(&mut self, input: &Self::Input) -> Option<[u8; 3]>;
    fn input_identity(&mut self, input: &Self::Input) -> Option<Self::Identity>;
    /// Inspect the same fixed name without following links.
    fn name_identity(&mut self) -> Option<Self::Identity>;
    /// Register input, error, hangup and invalid-descriptor indications.
    fn watch(&mut self, input: &Self::Input) -> Option<Self::Id>;
    /// Use the owner's single periodic deadline.
    fn timer(&mut self, interval_ns: u64) -> Self::Id;
    fn remove(&mut self, id: Self::Id);
    /// Consume the handle once, including on a close error.
    fn close(&mut self, input: Self::Input);

    /// Presence across both SIMs. A request with identifier zero is present.
    fn pending(&self) -> Pending;
    /// Drain all histories once. Report false for any incomplete history.
    fn scan(&mut self) -> bool;
}

/// Owns the logical registrations and the input supplied by the port.
/// A false callback return removes the currently executing source in the loop.
pub struct Listener<P: Port> {
    port: P,
    state: RadioEvents,
    input: Option<P::Input>,
    watch: Option<P::Id>,
    timer: Option<P::Id>,
}

impl<P: Port> Listener<P> {
    pub fn new(port: P, use_v1: bool) -> Self {
        let mut this = Self {
            port,
            state: RadioEvents::new(use_v1),
            input: None,
            watch: None,
            timer: None,
        };
        this.arm();
        this
    }

    pub fn mode(&self) -> Mode {
        self.state.mode()
    }

    pub fn timer_armed(&self) -> bool {
        self.timer.is_some()
    }

    pub fn arm(&mut self) {
        self.state.arm();
        if self.state.timer_armed() && self.timer.is_none() {
            self.timer = Some(self.port.timer(TICK_NS));
        }
    }

    fn detach(&mut self, in_watch: bool) {
        if let Some(id) = self.watch.take() {
            if !in_watch {
                self.port.remove(id);
            }
        }
        if let Some(input) = self.input.take() {
            self.port.close(input);
        }
    }

    pub fn stop(&mut self) {
        self.state.stop();
        self.detach(false);
        if let Some(id) = self.timer.take() {
            self.port.remove(id);
        }
    }

    fn scan(port: &mut P, request: Option<Scan<'_>>) {
        if let Some(scan) = request {
            if port.scan() {
                scan.finish(port.pending(), false);
            } else {
                scan.finish(Pending::default(), true);
            }
        }
    }

    fn update(&mut self, in_watch: bool) {
        if self.state.mode() == Mode::Polling {
            self.detach(in_watch);
        }
        if self.state.timer_armed() {
            self.arm();
        }
    }

    fn current(&mut self) -> bool {
        let Some(input) = self.input.as_ref() else {
            return false;
        };
        let Some(pinned) = self.port.input_identity(input) else {
            return false;
        };
        self.port
            .name_identity()
            .is_some_and(|named| pinned == named)
    }

    /// Called only from the owner's existing regular poll.
    pub fn check(&mut self) -> Check {
        let token;
        let probe = match self.state.mode() {
            Mode::Stopped | Mode::Polling => return Check::Complete,
            Mode::Probing => match self.port.open_v1() {
                Err(OpenError::Missing) => Probe::Missing,
                Err(OpenError::Fault) => Probe::Fault,
                Ok(input) => {
                    token = self.port.token(&input);
                    let bytes = token.as_ref().map_or(&[][..], |v| v.as_slice());
                    if bytes == TOKEN {
                        self.watch = self.port.watch(&input);
                    }
                    self.input = Some(input);
                    Probe::Opened {
                        token: bytes,
                        installed: self.watch.is_some(),
                    }
                }
            },
            Mode::Watching if self.current() => Probe::Current,
            Mode::Watching => Probe::Fault,
        };
        Self::scan(&mut self.port, self.state.check(probe));
        self.update(false);
        if self.state.mode() == Mode::Polling {
            Check::Fallback
        } else {
            Check::Complete
        }
    }

    #[must_use]
    pub fn ready(&mut self, id: P::Id, condition: Condition) -> bool {
        if self.watch != Some(id) || self.state.mode() != Mode::Watching {
            return false;
        }
        let fault = condition.error || condition.hangup || condition.invalid;
        let token = if condition.input && !fault {
            self.input.as_ref().and_then(|input| self.port.token(input))
        } else {
            None
        };
        let bytes = token.as_ref().map_or(&[][..], |v| v.as_slice());
        Self::scan(
            &mut self.port,
            self.state.ready(condition.input, fault, bytes),
        );
        self.update(true);
        self.watch.is_some()
    }

    #[must_use]
    pub fn tick(&mut self, id: P::Id) -> bool {
        if self.timer != Some(id) {
            return false;
        }
        let pending = if self.state.mode() == Mode::Watching {
            self.port.pending()
        } else {
            Pending::default()
        };
        Self::scan(&mut self.port, self.state.tick(pending));
        self.update(false);
        if !self.state.timer_armed() {
            self.timer = None;
        }
        self.timer.is_some()
    }
}

impl<P: Port> Drop for Listener<P> {
    fn drop(&mut self) {
        self.stop();
    }
}
