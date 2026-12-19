//! Optional single-turn owner interface. No operation opens a source or
//! starts a process here. All callbacks run on the original owner's turn.
use super::*;
use a22x_cb_core::{ActiveContext, Boundary, Change, ChannelSource, Document, Notice, RingSource};

pub trait Input {
    /// Return NotFound only for an absent file, not for short or failed reads.
    fn head(&mut self) -> Result<String>;
    fn context(&mut self) -> Option<ActiveContext>;
    fn boot_ns(&mut self) -> u64;
    fn monotonic_ms(&mut self) -> u64;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DispatchError {
    Io,
    Runtime,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Dispatch {
    Unchanged,
    Pending,
    WriteFailed(DispatchError),
    LogFailed(DispatchError),
    TimerFailed(DispatchError),
}

pub trait Setup: Input {
    fn document(&mut self) -> Option<Document<'_>>;
    fn invocation(&mut self) -> &str;
    /// The caller checks the other users of the shared SEC sequence space.
    fn legacy(&mut self) -> Result<String>;
    fn command(&mut self, change: &Change) -> std::result::Result<(), DispatchError>;
    fn flush_request(&mut self, ranges: &[(u16, u16)]) -> std::result::Result<(), DispatchError>;
    fn arm(&mut self, deadline_ns: u64) -> std::result::Result<(), DispatchError>;
}

pub trait Receiver: Input {
    fn rows(&mut self) -> Result<String>;
    fn fault(&mut self);
    fn missing(&mut self, count: u64);
    fn verdict(&mut self, serial: u64, result: Verdict);
    /// Confirm the physical binding again immediately before publication.
    fn current(&mut self, owner: Binding) -> bool;
    fn received(&mut self, channel: u16, chars: usize);
    #[cfg(feature = "history-append")]
    fn history(&mut self) -> Option<(File, String)> {
        None
    }
    /// One handoff. Unknown means the owner cannot establish publication.
    fn notify(&mut self, alert: &Alert) -> Outcome;
}

fn bounded_head(input: &mut impl Input) -> Result<String> {
    let head = input.head()?;
    // A readable but malformed counter still latches the dedicated source.
    Ok(if head.len() <= MAX_HEAD_BYTES && head.is_ascii() {
        head
    } else {
        String::new()
    })
}

struct Policy<'a, P> {
    port: &'a mut P,
    dedicated: bool,
    cursor: Option<u64>,
    text: String,
}

impl<P: Setup> ChannelSource for Policy<'_, P> {
    fn document(&mut self) -> Option<Document<'_>> {
        self.port.document()
    }
    fn context(&mut self) -> Option<ActiveContext> {
        self.port.context()
    }
    fn boot_ns(&mut self) -> u64 {
        self.port.boot_ns()
    }
    fn invocation(&mut self) -> &str {
        self.port.invocation()
    }
    fn boundary(&mut self, dedicated: bool) -> Boundary<'_> {
        match bounded_head(self.port) {
            Ok(head) => {
                self.text = head;
                Boundary::Dedicated(&self.text)
            }
            Err(Error::NotFound) if !dedicated && !self.dedicated => {
                let Ok(sec) = self.port.legacy() else {
                    return Boundary::Missing;
                };
                if !valid_sec(&sec, self.cursor) {
                    return Boundary::Missing;
                }
                self.text = sec;
                Boundary::Legacy(&self.text)
            }
            _ => Boundary::Missing,
        }
    }
}

impl Service {
    /// Reserve before the single typed write. Neither transport failure nor
    /// a failed flush permits a repeated operation. A timer failure leaves
    /// the original deadline and the pending verdict intact.
    pub fn setup(
        &mut self,
        owner: Binding,
        serial: u64,
        mode: &str,
        port: &mut impl Setup,
    ) -> Result<Dispatch> {
        self.current(owner)?;
        if !cfg!(feature = "local-v1") || mode != "local-v1" {
            return Err(Error::Unsupported);
        }
        if self.book.config.is_some() {
            return Err(Error::InProgress);
        }
        let mut policy = Policy {
            port,
            dedicated: self.dedicated(),
            cursor: self.cursor(),
            text: String::new(),
        };
        let outcome = self
            .core
            .prepare_with(owner, serial, mode, &mut self.now_ns, &mut policy);
        let Intent::Apply(change) = self.save_policy(owner, serial, outcome)? else {
            return Ok(Dispatch::Unchanged);
        };
        if let Err(cause) = port.command(&change) {
            self.process(owner, self.now_ns, Event::DispatchUnknown { serial })?;
            return Ok(Dispatch::WriteFailed(cause));
        }
        let ranges = change.payload()[3..]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&[a, b, c, d]| (u16::from_le_bytes([a, b]), u16::from_le_bytes([c, d])))
            .collect::<Vec<_>>();
        if let Err(cause) = port.flush_request(&ranges) {
            self.process(owner, self.now_ns, Event::DispatchUnknown { serial })?;
            return Ok(Dispatch::LogFailed(cause));
        }
        self.process(
            owner,
            self.now_ns,
            Event::Published {
                serial,
                logged_ms: port.monotonic_ms(),
            },
        )?;
        let deadline = self.deadline_ns().ok_or(Error::WrongState)?;
        Ok(match port.arm(deadline) {
            Ok(()) => Dispatch::Pending,
            Err(cause) => Dispatch::TimerFailed(cause),
        })
    }

    /// Drive one dedicated read and all ordered, synchronous handoffs.
    /// False lets the owner supply the independently validated SEC snapshot.
    pub fn read(&mut self, owner: Binding, port: &mut impl Receiver) -> Result<bool> {
        self.drive(owner, None, port)
    }

    /// Borrow the owner's validated SEC snapshot after read returned false.
    /// No head or dedicated file is opened a second time.
    pub fn read_legacy(
        &mut self,
        owner: Binding,
        sec: &str,
        port: &mut impl Receiver,
    ) -> Result<()> {
        self.drive(owner, Some(sec), port).map(|_| ())
    }

    fn drive(
        &mut self,
        owner: Binding,
        sec: Option<&str>,
        port: &mut impl Receiver,
    ) -> Result<bool> {
        self.current(owner)?;
        if let Some(text) = sec {
            if self.dedicated() || !valid_sec(text, self.cursor()) {
                return Err(Error::WrongState);
            }
        }
        let mut state = std::mem::take(&mut self.core);
        let result = {
            let mut reader = Reader {
                service: self,
                owner,
                port,
                head: String::new(),
                regressed: false,
            };
            let result = match sec {
                Some(text) => state.legacy_with(owner, text, &mut reader).map(|()| true),
                None => state.read_with(owner, &mut reader),
            };
            if reader.regressed {
                Err(Error::Stale)
            } else {
                result
            }
        };
        self.core = state;
        if result.is_err() {
            self.stopped = true;
        } else if self.core.dedicated() && !self.book.dedicated {
            self.book.dedicated = true;
            self.persist()?;
        }
        result
    }
}

struct Reader<'a, P> {
    service: &'a mut Service,
    owner: Binding,
    port: &'a mut P,
    head: String,
    regressed: bool,
}

impl<P> Drop for Reader<'_, P> {
    fn drop(&mut self) {
        // A panic in an owner callback can unwind past the temporary move
        // of State. An interrupted suffix must never be treated as fresh.
        if std::thread::panicking() {
            self.service.stopped = true;
        }
    }
}

impl<P: Receiver> RingSource for Reader<'_, P> {
    fn head(&mut self) -> Result<&str> {
        self.head = match bounded_head(self.port) {
            Err(Error::NotFound) if self.service.dedicated() => return Err(Error::Protocol),
            result => result?,
        };
        Ok(&self.head)
    }
    fn rows(&mut self) -> Result<String> {
        let rows = self.port.rows()?;
        if rows.len() > MAX_ROWS_BYTES || !rows.is_ascii() {
            return Err(Error::Protocol);
        }
        Ok(rows)
    }
    fn boot_ns(&mut self) -> u64 {
        let now = self.port.boot_ns();
        if self.service.sample(self.owner, now).is_err() {
            self.regressed = true;
        }
        now
    }
    fn monotonic_ms(&mut self) -> u64 {
        self.port.monotonic_ms()
    }
    fn context(&mut self) -> Option<ActiveContext> {
        self.port.context()
    }
    fn emit(&mut self, notice: Notice) -> Result<()> {
        if self.regressed {
            return Err(Error::Stale);
        }
        let mut observed = a22x_cb_core::Update {
            owner: self.owner,
            alerts: Vec::new(),
            verdict: None,
            recheck: None,
            read_fault: false,
            missing: 0,
        };
        match notice {
            Notice::Fault => self.port.fault(),
            Notice::Gap(n) => self.port.missing(n),
            Notice::Verdict(serial, result) => {
                observed.verdict = Some((serial, result));
                self.service.admit(observed, false)?;
                self.port.verdict(serial, result);
            }
            Notice::Alert(alert) => {
                observed.alerts.push(alert);
                let mut out = self.service.admit(observed, false)?;
                let alert = out.alerts.first_mut().ok_or(Error::WrongState)?;
                self.port
                    .received(alert.channel, alert.body.chars().count());
                #[cfg(feature = "history-append")]
                if self.port.current(self.owner) {
                    if let Some((file, stamp)) = self.port.history() {
                        let _ = self.service.append_history(file, &stamp, alert);
                    }
                }
                let outcome = if self.port.current(self.owner)
                    && self.service.reserved(self.owner, alert.serial)
                {
                    self.port.notify(alert)
                } else {
                    Outcome::Rejected
                };
                self.service.complete(self.owner, alert.serial, outcome)?;
            }
        }
        Ok(())
    }
}
