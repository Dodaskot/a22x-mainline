//! Lazy, single-owner observations. The owner supplies every input and
//! consumes every effect. This module has no file, timer or command backend.
use super::*;

/// A checked document can borrow the owner's bounded input buffer. It is
/// sampled anew on both sides of the cursor read.
pub trait ChannelSource {
    fn document(&mut self) -> Option<Document<'_>>;
    fn context(&mut self) -> Option<ActiveContext>;
    fn boot_ns(&mut self) -> u64;
    fn invocation(&mut self) -> &str;
    fn boundary(&mut self, dedicated: bool) -> Boundary<'_>;
}

/// Ordered observations. A page is emitted only after its receipt exists.
/// An unknown result never releases the outstanding channel change.
pub enum Notice {
    Fault,
    Gap(u64),
    Alert(Alert),
    Verdict(u64, Verdict),
}

pub trait RingSource {
    /// NotFound means that the dedicated file is absent. Other read errors
    /// are faults and never authorize a fallback.
    fn head(&mut self) -> Result<&str, Error>;
    fn rows(&mut self) -> Result<String, Error>;
    fn boot_ns(&mut self) -> u64;
    fn monotonic_ms(&mut self) -> u64;
    fn context(&mut self) -> Option<ActiveContext>;
    fn emit(&mut self, notice: Notice) -> Result<(), Error>;
}

impl State {
    fn sample_offer(
        &mut self,
        input: &mut impl ChannelSource,
        latest: &mut u64,
    ) -> Result<CBOffer, Error> {
        // Release the mutable borrow of the input before sampling context.
        // Document::checked bounds this temporary copy to 16 KiB.
        let raw = input.document().map(|d| d.0.to_vec());
        let context = raw.as_ref().and_then(|_| input.context());
        let sampled_ns = input.boot_ns();
        let invocation = if raw.is_some() {
            input.invocation()
        } else {
            ""
        };
        if sampled_ns < *latest {
            return Err(Error::Stale);
        }
        *latest = sampled_ns;
        let check = Check {
            document: raw.as_deref().map(Document),
            context,
            sampled_ns,
        };
        self.select(check, invocation)
    }

    /// The caller retains the last valid BOOTTIME observation even on
    /// rejection, so a durable barrier can use the actual observation time.
    pub fn prepare_with(
        &mut self,
        owner: Binding,
        serial: u64,
        mode: &str,
        latest: &mut u64,
        input: &mut impl ChannelSource,
    ) -> Result<Intent, Error> {
        self.admit(owner, serial, mode)?;
        let offer = self.sample_offer(input, latest)?;
        if self.unchanged(&offer) {
            return Ok(Intent::Unchanged);
        }
        let floor = self.capture(input.boundary(self.dedicated))?;
        if self.sample_offer(input, latest)? != offer {
            return Err(Error::Stale);
        }
        let start = input.boot_ns();
        if start < *latest {
            return Err(Error::Stale);
        }
        *latest = start;
        self.issue(owner, serial, start, floor, offer)
    }

    /// Return false only for an absent dedicated interface before the first
    /// successful head read. A malformed but readable head latches the source.
    pub fn read_with(&mut self, owner: Binding, port: &mut impl RingSource) -> Result<bool, Error> {
        self.bind(owner)?;
        let mut out = Update::new(owner);
        let high = match port.head() {
            Err(Error::NotFound) if !self.dedicated => return Ok(false),
            Err(_) => None,
            Ok(head) => {
                if !self.dedicated {
                    self.activate_dedicated();
                    self.uncertain(Reason::SourceChanged, &mut out);
                }
                cb_head(head)
            }
        };
        let raw;
        let rows = match high {
            Some(n) if self.reset_at(n) => {
                self.seq = Some(n);
                self.pages.gap();
                self.uncertain(Reason::CounterReset, &mut out);
                return Self::flush(port, &mut out).map(|()| true);
            }
            Some(n) if self.seq == Some(n) => Some(Vec::new()),
            Some(n) => {
                raw = port.rows().ok();
                raw.as_deref().and_then(|s| ring::snapshot(s, n))
            }
            None => None,
        };
        if rows.is_none() {
            port.emit(Notice::Fault)?;
        }
        let rows = rows.unwrap_or_default();
        if rows.last().is_some_and(|row| Some(row.seq) != high) {
            self.uncertain(Reason::HeadChanged, &mut out);
        }
        Self::flush(port, &mut out)?;
        if self.seq.is_none() {
            return Ok(true);
        }
        self.poll_with(owner, rows.into_iter(), port)?;
        Ok(true)
    }

    /// The caller validates the shared SEC snapshot before submitting it.
    /// SEC has no dedicated channel verdict, even for an 8001 event.
    pub fn legacy_with(
        &mut self,
        owner: Binding,
        sec: &str,
        port: &mut impl RingSource,
    ) -> Result<(), Error> {
        self.bind(owner)?;
        if self.dedicated {
            return Err(Error::WrongState);
        }
        let rows = ring::legacy(sec);
        if self.seq.is_none() {
            self.seq = Some(rows.last().map_or(0, |row| row.seq));
            return Ok(());
        }
        self.poll_with(owner, rows, port)
    }

    fn poll_with<'a>(
        &mut self,
        owner: Binding,
        rows: impl Iterator<Item = Row<'a>>,
        port: &mut impl RingSource,
    ) -> Result<(), Error> {
        let mut out = Update::new(owner);
        if self.flight.is_some_and(|f| f.active()) {
            self.expire(port.boot_ns(), &mut out);
            Self::flush(port, &mut out)?;
        }
        let seen_ms = if self.flight.is_some_and(|f| f.active()) {
            port.monotonic_ms()
        } else {
            0
        };
        for row in rows {
            if self.advance(row.seq, &mut out) {
                if !self.dedicated {
                    out.missing = 0;
                }
                Self::flush(port, &mut out)?;
                self.consume_new(row, seen_ms, || port.boot_ns(), &mut out);
                Self::flush(port, &mut out)?;
            }
        }
        if let Some(Flight {
            serial,
            context: expected,
            phase: Phase::Provisional(_),
            ..
        }) = self.flight
        {
            let context = port.context();
            if context.map(|v| v.0) != Some(expected) {
                self.uncertain(Reason::Context, &mut out);
            } else {
                out = self.observe(owner, port.boot_ns(), Event::Finalize { serial, context })?;
            }
            Self::flush(port, &mut out)?;
        }
        Ok(())
    }

    fn flush(port: &mut impl RingSource, out: &mut Update) -> Result<(), Error> {
        if out.missing != 0 {
            port.emit(Notice::Gap(std::mem::take(&mut out.missing)))?;
        }
        if let Some((serial, result)) = out.verdict.take() {
            port.emit(Notice::Verdict(serial, result))?;
        }
        for alert in out.alerts.drain(..) {
            port.emit(Notice::Alert(alert))?;
        }
        Ok(())
    }
}
