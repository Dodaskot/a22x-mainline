//! Durable Cell Broadcast effects for the single MM owner.
//! Input streams are supplied by MM. Nothing here opens a device or sends a notification.
#![deny(unsafe_op_in_unsafe_fn)]
pub use a22x_telephony::{
    backend::Outcome,
    subscription::{Binding, Slot},
    Error,
};
type Result<T> = std::result::Result<T, Error>;
mod document;
pub use document::cb_document;
mod sec;
pub use sec::SecReaders;
mod driver;
pub use driver::{Dispatch, DispatchError, Input, Receiver, Setup};
mod files;
mod journal;

use a22x_cb_core::State;
pub use a22x_cb_core::{Event, Reason, Receipt, Verdict};
pub use a22x_cb_core::{Intent, Request};
use files::Directory;
use journal::Book;
use sec::valid_sec;
use std::fs::File;

#[cfg(feature = "history-append")]
mod history;

pub const MAX_HEAD_BYTES: usize = 64;
pub const MAX_ROWS_BYTES: usize = 8192;

/// Single-use notification effect. Its serial identifies a reservation in
/// this CB journal, independently of message serials and operation tickets.
pub struct Alert {
    pub owner: Binding,
    pub serial: u64,
    pub title: &'static str,
    pub body: String,
    pub channel: u16,
    pub message_serial: u16,
    #[cfg(feature = "history-append")]
    history_started: bool,
}

pub struct Update {
    pub owner: Binding,
    pub alerts: Vec<Alert>,
    pub verdict: Option<(u64, Verdict)>,
    pub recheck: Option<u64>,
    pub read_fault: bool,
    pub missing: u64,
}

pub struct Service {
    directory: Directory,
    book: Book,
    core: State,
    owner: Option<Binding>,
    retired_generation: u64,
    now_ns: u64,
    stopped: bool,
}

impl Service {
    /// Use a separate owner-only 0700 directory under the MM journal.
    pub fn open(journal: File) -> Result<Self> {
        let (directory, bytes) = Directory::open(journal, journal::MAX_BYTES)?;
        let book = bytes
            .as_deref()
            .map(Book::decode)
            .transpose()?
            .unwrap_or_default();
        Ok(Self {
            directory,
            book,
            core: State::default(),
            owner: None,
            retired_generation: 0,
            now_ns: 0,
            stopped: false,
        })
    }

    fn persist(&mut self) -> Result<()> {
        self.stopped = true;
        self.directory.commit(&self.book.encode(self.now_ns))?;
        self.stopped = false;
        Ok(())
    }

    fn current(&self, owner: Binding) -> Result<()> {
        if self.stopped {
            return Err(Error::Aborted);
        }
        if owner.slot != Slot::One {
            return Err(Error::Unsupported);
        }
        if self.owner != Some(owner) {
            return Err(Error::Stale);
        }
        Ok(())
    }

    fn sample(&mut self, owner: Binding, now_ns: u64) -> Result<()> {
        self.current(owner)?;
        if now_ns < self.now_ns {
            return Err(Error::Stale);
        }
        self.now_ns = now_ns;
        Ok(())
    }

    /// The caller independently witnesses the n084 run and physical SIM1
    /// event counter. A D-Bus generation alone cannot establish continuity.
    pub fn bind(
        &mut self,
        owner: Binding,
        run_ns: u64,
        card_event: u64,
        now_ns: u64,
    ) -> Result<()> {
        if self.stopped {
            return Err(Error::Aborted);
        }
        if owner.slot != Slot::One {
            return Err(Error::Unsupported);
        }
        if self.owner.is_some() {
            return Err(Error::InProgress);
        }
        if owner.generation <= self.retired_generation || now_ns < self.now_ns {
            return Err(Error::Stale);
        }
        let receipts = self.book.resume(owner, run_ns, card_event, now_ns)?;
        let mut core = State::default();
        core.restore(owner, now_ns, &receipts)?;
        if self.book.after_ns != 0 {
            core.observe(owner, self.book.after_ns, Event::ContextLost)?;
        }
        self.core = core;
        self.now_ns = now_ns;
        self.owner = Some(owner);
        self.persist()
    }

    /// Incomplete, unexpired (message serial, channel) pairs in this generation.
    pub fn receiving(&self, owner: Binding) -> Result<impl Iterator<Item = (u16, u16)> + '_> {
        self.current(owner)?;
        Ok(self.core.receiving(self.now_ns))
    }

    pub fn cursor(&self) -> Option<u64> {
        self.core.cursor()
    }
    pub fn dedicated(&self) -> bool {
        self.book.dedicated
    }
    pub fn deadline_ns(&self) -> Option<u64> {
        self.core.deadline_ns()
    }

    /// The original owner and serial of an unconfirmed channel change,
    /// including one left unresolved by a prior process.
    pub fn pending_channel(&self) -> Option<(Binding, u64)> {
        self.book.config
    }

    /// Channel writes require both explicit build-time admission and an
    /// independently checked local-v1 request. No poll initiates a change.
    pub fn prepare(
        &mut self,
        owner: Binding,
        serial: u64,
        now_ns: u64,
        request: Request<'_>,
    ) -> Result<Intent> {
        self.sample(owner, now_ns)?;
        if !cfg!(feature = "local-v1") || request.mode != "local-v1" {
            return Err(Error::Unsupported);
        }
        if self.book.config.is_some() {
            return Err(Error::InProgress);
        }
        match &request.boundary {
            a22x_cb_core::Boundary::Legacy(raw)
                if self.dedicated() || !valid_sec(raw, self.cursor()) =>
            {
                return Err(Error::WrongState);
            }
            a22x_cb_core::Boundary::Dedicated(head)
                if head.len() > MAX_HEAD_BYTES || !head.is_ascii() =>
            {
                return Err(Error::Protocol);
            }
            _ => {}
        }
        let outcome = self.core.prepare(owner, serial, now_ns, request);
        self.save_policy(owner, serial, outcome)
    }

    pub fn after_ns(&self) -> u64 {
        self.book.after_ns
    }

    fn save_policy(
        &mut self,
        owner: Binding,
        serial: u64,
        outcome: Result<Intent>,
    ) -> Result<Intent> {
        let mut dirty = self.core.dedicated() && !self.book.dedicated;
        self.book.dedicated |= self.core.dedicated();
        if matches!(outcome, Ok(Intent::Apply(_))) {
            self.book.config = Some((owner, serial));
            dirty = true;
        }
        if self.book.after_ns != self.core.after_ns() {
            self.book.after_ns = self.core.after_ns();
            dirty = true;
        }
        if dirty {
            self.persist()?;
        }
        outcome
    }

    pub fn process(&mut self, owner: Binding, now_ns: u64, event: Event<'_>) -> Result<Update> {
        self.sample(owner, now_ns)?;
        let event = match event {
            Event::Legacy(text) if self.dedicated() || !valid_sec(text, self.cursor()) => {
                Event::ReadFault
            }
            Event::Dedicated {
                head,
                rows,
                seen_ms,
            } if head.len() > MAX_HEAD_BYTES
                || !head.is_ascii()
                || rows.is_some_and(|s| s.len() > MAX_ROWS_BYTES || !s.is_ascii()) =>
            {
                // Seeing the dedicated interface is sticky even on a bad
                // read. Never import another event from the legacy cursor.
                Event::Dedicated {
                    head: "",
                    rows: None,
                    seen_ms,
                }
            }
            e => e,
        };
        let lost = matches!(event, Event::ContextLost);
        let observed = self.core.observe(owner, now_ns, event)?;
        self.admit(observed, lost)
    }

    fn admit(&mut self, observed: a22x_cb_core::Update, context_lost: bool) -> Result<Update> {
        let owner = observed.owner;
        let mut dirty = context_lost
            || !observed.alerts.is_empty()
            || (self.core.dedicated() && !self.book.dedicated);
        self.book.dedicated |= self.core.dedicated();
        if context_lost {
            self.book.after_ns = self.now_ns;
        }
        if let Some((serial, Verdict::Accepted | Verdict::Refused(_))) = observed.verdict {
            if self.book.config != Some((owner, serial)) {
                self.stopped = true;
                return Err(Error::Stale);
            }
            self.book.config = None;
            self.book.after_ns = self.now_ns;
            dirty = true;
        }
        // No partially admitted batch escapes. A failed disk commit or
        // exhausted serial space leaves this instance unable to emit effects.
        self.stopped = true;
        let mut alerts = Vec::with_capacity(observed.alerts.len());
        for alert in observed.alerts {
            let receipt = Receipt {
                owner,
                serial: alert.serial,
                channel: alert.channel,
                delivered_ns: self.now_ns,
            };
            let serial = self.book.reserve(receipt)?;
            alerts.push(Alert {
                owner,
                serial,
                title: alert.title(),
                body: alert.body,
                channel: alert.channel,
                message_serial: alert.serial,
                #[cfg(feature = "history-append")]
                history_started: false,
            });
        }
        if dirty {
            self.persist()?;
        }
        self.stopped = false;
        Ok(Update {
            owner,
            alerts,
            verdict: observed.verdict,
            recheck: observed.recheck,
            read_fault: observed.read_fault,
            missing: observed.missing,
        })
    }

    /// Recheck immediately before the owner dispatches this single effect.
    pub fn reserved(&self, owner: Binding, serial: u64) -> bool {
        self.current(owner).is_ok()
            && self.book.reservation(owner, serial).is_ok()
            && self.directory.check().is_ok()
    }

    /// Acknowledges exactly one reservation. Unknown is terminal for this
    /// effect and never causes an automatic retry.
    pub fn complete(&mut self, owner: Binding, serial: u64, result: Outcome) -> Result<()> {
        self.current(owner)?;
        self.book.complete(owner, serial, result, self.now_ns)?;
        self.persist()
    }

    pub fn interrupt(&mut self, owner: Binding) -> Result<Update> {
        self.current(owner)?;
        let observed = self.core.interrupt(owner)?;
        self.book.abandon();
        self.owner = None;
        self.retired_generation = owner.generation;
        self.admit(observed, true)
    }
}

#[cfg(test)]
mod d18;
