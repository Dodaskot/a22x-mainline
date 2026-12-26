//! SIM2 IMS operations after MM admission. The owner holds the durable
//! reservation, the pinned writer and the independent calls1 reader.
//! Only a complete, attributed SIM2 verdict on that stream can confirm
//! a stage. No payload is retained and this module opens no descriptor.
use super::{Action, Binding, Error, Generation, Intent, Interface, Link, Outcome, Sample, Slot};
use a22x_n084_io::{Command, Delivery, FileName};

/// The owner confirms its marker and samples the continuous calls1 boundary
/// immediately before dispatch. The tag is the transport's I/O serial, not
/// the MM intent serial. Both stages need a separate reservation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Reservation {
    pub intent: Intent,
    pub tag: u64,
    pub channel: FileName,
    pub floor: u32,
    pub deadline_ns: u64,
}

// Same bounded snapshot as native/mm-core::events. A read past the bound
// is allowed only to establish that the current batch has ended.
const MAX_ROWS: usize = 64;

#[derive(Debug, Eq, PartialEq)]
enum Reply {
    Other,
    Confirmed(Action),
    Ambiguous,
}

/// A row retains the original reservation captured by the sole reader.
/// The wire verdict does not carry an MM serial, transport tag or CID.
/// The owner must exclude all competing operations on this channel.
#[derive(Debug, Eq, PartialEq)]
pub struct Row {
    key: Reservation,
    sequence: u32,
    reply: Reply,
}

impl Row {
    /// Consume the complete decoded calls1 row, including its three-byte
    /// header. A different length, kind, operation or status in the PDN
    /// response family cannot be interpreted as a known rejection.
    pub fn parse(key: Reservation, sequence: u32, bytes: &[u8]) -> Self {
        let reply = match bytes {
            [0x80, 0x01, 2, 0x0d, 1, 3, 0x00, 0x80] => Reply::Confirmed(Action::Define),
            [0x80, 0x01, 2, 0x0d, 4, 3, 0x00, 0x80] => Reply::Confirmed(Action::Activate),
            [0x80, 0x01, 2, group, _, _, _, _, ..] if *group != 0x0d => Reply::Other,
            [0x80, 0x01, ..] => Reply::Ambiguous,
            [_, _, _, ..] => Reply::Other,
            _ => Reply::Ambiguous,
        };
        Self {
            key,
            sequence,
            reply,
        }
    }
}

/// Implemented by the sole MM owner only when both operations have an
/// authoritative reply source. Recheck ownership, policy and the exact
/// journal tag before handing the typed command to the existing writer.
pub trait Port {
    fn submit(&mut self, key: Reservation, command: Command<'_>) -> Result<Delivery, Error>;
    /// Drain one fixed, complete calls1 snapshot in order, preserving even
    /// unrelated sequence numbers. Return None at its end. Return an error
    /// for missing provenance, discontinuity or an unreadable snapshot.
    fn next(&mut self, after: u32) -> Result<Option<Row>, Error>;
}

struct Flight {
    key: Reservation,
    sample: Sample,
    cursor: u32,
    result: Option<Outcome>,
    reported: bool,
}

impl Flight {
    fn current(&self, now: u64, sample: Option<Sample>) -> bool {
        now < self.key.deadline_ns
            && sample.is_some_and(|s| {
                let expected = self.sample;
                // Activate can create the alias, but that is never its verdict.
                s == expected
                    || (self.key.intent.action == Action::Activate
                        && Sample {
                            link: Link::Missing,
                            ..s
                        } == expected)
            })
    }

    fn drain(&mut self, port: &mut impl Port) -> Option<Outcome> {
        let mut found = false;
        for index in 0..=MAX_ROWS {
            let row = match port.next(self.cursor) {
                Ok(None) => return found.then_some(Outcome::Confirmed),
                Ok(Some(row)) if index < MAX_ROWS => row,
                _ => return Some(Outcome::Unknown),
            };
            if row.key != self.key || self.cursor.checked_add(1) != Some(row.sequence) {
                return Some(Outcome::Unknown);
            }
            self.cursor = row.sequence;
            match row.reply {
                Reply::Other => (),
                // The data session of this card uses the same commands on the
                // same stream. Its receipts beside ours are no contradiction:
                // what really opened is the interface, observed separately.
                Reply::Confirmed(action) => found |= action == self.key.intent.action,
                Reply::Ambiguous => return Some(Outcome::Unknown),
            }
        }
        Some(Outcome::Unknown)
    }
}

/// Only an independently confirmed activation, followed by an observed
/// ready link, can be retired. A replay of READY cannot recreate that chain.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Session {
    #[default]
    Spent,
    Activated,
    Ready,
    Retired,
}

#[derive(Default)]
pub(super) struct State {
    issued: Option<Sample>,
    flight: Option<Flight>,
    tag: u64,
    last_define: Option<Generation>,
    session: Session,
    losses: u32,
    /// The module itself has counted the losses before the open session of
    /// this card. Its next loss is then proof enough of the end.
    counted: Option<(Generation, u32)>,
    // Retained only after the actual Define verdict and MM journal finish.
    defined: Option<(Binding, Sample, u32)>,
}

impl State {
    pub(super) fn issue(&mut self, action: Action, sample: Sample) {
        self.issued = (action != Action::Configure).then_some(sample);
        if action != Action::Activate {
            self.defined = None;
        }
    }

    pub(super) fn observe(&mut self, now: u64, sample: Option<Sample>) {
        if matches!(self.session, Session::Activated | Session::Ready) {
            let ready = sample.is_some_and(|s| {
                Some(s.generation) == self.last_define && s.eligible() && s.link == Link::Ready
            });
            if ready {
                self.session = Session::Ready;
            } else if self.session == Session::Ready {
                self.session = Session::Spent;
            }
        }
        if let Some(active) = self.flight.as_mut() {
            if !active.current(now, sample) {
                active.result = Some(Outcome::Unknown);
            }
        } else if sample != self.issued {
            self.issued = None;
        }
        if self
            .defined
            .is_some_and(|(_, original, _)| Some(original) != sample)
        {
            self.defined = None;
        }
    }

    pub(super) fn finish(&mut self, intent: Intent, outcome: Outcome) -> Result<(), Error> {
        if let Some(active) = &self.flight {
            if active.key.intent != intent {
                return Err(Error::Stale);
            }
            if outcome == Outcome::Unknown {
                self.interrupt();
                return Ok(());
            }
            if active.result != Some(outcome) {
                return Err(Error::InProgress);
            }
            self.defined = (intent.action == Action::Define && outcome == Outcome::Confirmed)
                .then_some((intent.binding, active.sample, active.cursor));
            if intent.action == Action::Activate && outcome == Outcome::Confirmed {
                self.session = Session::Activated;
            }
            self.flight = None;
        } else {
            // A plain complete() on a non-operational intent cannot supply
            // the independent receipt needed by submit_pdn(Activate).
            self.defined = None;
        }
        self.issued = None;
        Ok(())
    }

    pub(super) fn interrupt(&mut self) {
        self.session = Session::Spent;
        self.issued = None;
        self.defined = None;
        if let Some(active) = self.flight.as_mut() {
            active.result = Some(Outcome::Unknown);
        }
    }

    pub(super) fn unresolved(&self) -> bool {
        self.flight.is_some()
    }
}

impl Interface {
    /// The module names the session which is ready now, and how many of this
    /// card it has seen closed before. That identifies it also for an owner
    /// which did not open it itself: the service has started again meanwhile.
    /// Without this the end of such a session was no known end, and SIM2 got
    /// no other one until the phone was started anew (23.12., r7.8).
    pub fn count_pdn(
        &mut self,
        owner: Binding,
        now: u64,
        sample: Sample,
        losses: u32,
    ) -> Result<(), Error> {
        self.check(owner, now)?;
        if self.pending.is_some() || self.pdn.unresolved() {
            return Err(Error::InProgress);
        }
        if !sample.eligible()
            || sample.link != Link::Ready
            || losses >= u32::MAX - 1
            || self
                .pdn
                .last_define
                .is_some_and(|old| old > sample.generation)
        {
            return Err(Error::Stale);
        }
        self.pdn.last_define = Some(sample.generation);
        self.pdn.session = Session::Ready;
        self.pdn.losses = losses;
        self.pdn.counted = Some((sample.generation, losses));
        Ok(())
    }

    /// The MM owner supplies a coherent terminal CID6 event after stopping the
    /// previous client. This spends the old READY once. It grants no receipt,
    /// changes no deadline and never clears an outstanding reservation.
    pub fn retire_pdn(
        &mut self,
        owner: Binding,
        now: u64,
        sample: Sample,
        closed: u32,
    ) -> Result<(), Error> {
        self.check(owner, now)?;
        if self.pending.is_some()
            || self.pdn.unresolved()
            || !(self.pdn.session == Session::Ready
                || self.pdn.session == Session::Spent
                    && self.pdn.counted == Some((sample.generation, self.pdn.losses)))
            || self.pdn.last_define != Some(sample.generation)
            || !sample.eligible()
            || sample.link != Link::Missing
            || closed == u32::MAX
            || self.pdn.losses.checked_add(1) != Some(closed)
        {
            return Err(Error::Stale);
        }
        self.now = now;
        // The pause between two set-ups is for one and the same session.
        self.configured = None;
        self.pdn.counted = None;
        self.pdn.session = Session::Retired;
        self.pdn.losses = closed;
        Ok(())
    }

    /// The module has a closed session of this card, and this owner knows of
    /// none: the service was started anew, or began this line again, after
    /// the end. `configs == losses` in that record says that nothing is open.
    /// The next one follows as after any other end. Without this there was
    /// none until the phone was started again.
    pub fn adopt_closed(
        &mut self,
        owner: Binding,
        now: u64,
        sample: Sample,
        closed: u32,
    ) -> Result<(), Error> {
        self.check(owner, now)?;
        if self.pending.is_some()
            || self.pdn.unresolved()
            || self.pdn.last_define.is_some()
            || self.pdn.session != Session::Spent
            || !sample.eligible()
            || sample.link != Link::Missing
            || matches!(closed, 0 | u32::MAX)
        {
            return Err(Error::Stale);
        }
        self.now = now;
        self.pdn.last_define = Some(sample.generation);
        self.pdn.session = Session::Retired;
        self.pdn.losses = closed;
        Ok(())
    }

    /// The owner itself had the session closed for a new one. Its first
    /// request needs no pause, further ones have the usual ones again.
    pub fn follow_at_once(&mut self) {
        if let Some(p) = self.previous.as_mut() {
            p.delay = 0;
        }
    }

    /// The network had accepted the session which has just ended. The pauses
    /// after a refusal begin anew, and the next request may follow `pause`
    /// after the last one.
    pub fn begin_anew(&mut self, pause: u64) {
        if self.pdn.session == Session::Retired {
            let last = self.previous.take();
            self.resume = last.map(|p| p.at.saturating_add(pause)).or(self.resume);
        }
    }

    /// `retire_pdn` for a session which was activated and never had an address.
    /// It carried nothing, so there is no READY to spend. The first of them
    /// may be followed at once; the pauses between further ones stay.
    pub fn retire_dead_pdn(
        &mut self,
        owner: Binding,
        now: u64,
        sample: Sample,
        closed: u32,
    ) -> Result<(), Error> {
        if self.pdn.session != Session::Activated {
            return Err(Error::Stale);
        }
        self.pdn.session = Session::Ready;
        let retired = self.retire_pdn(owner, now, sample, closed);
        if retired.is_err() {
            self.pdn.session = Session::Activated;
            return retired;
        }
        if let Some(p) = self.previous.as_mut().filter(|p| p.tries <= 1) {
            p.delay = 0;
        }
        Ok(())
    }

    /// Call once after issue, using the current, independently admitted MM
    /// marker. No callback is entered if the fresh observation disagrees.
    /// After entering submit, any error is ambiguous. Retain the reservation
    /// after complete(Unknown). A later row on this same ambiguous stream
    /// cannot settle the marker or release a follow-up.
    pub fn submit_pdn(
        &mut self,
        key: Reservation,
        now_ns: u64,
        sample: Sample,
        port: &mut impl Port,
    ) -> Result<Delivery, Error> {
        let intent = key.intent;
        if intent.action == Action::Configure {
            return Err(Error::InvalidArgs);
        }
        self.check(intent.binding, now_ns)?;
        if self.pending != Some(intent) || self.unknown || self.pdn.flight.is_some() {
            return Err(Error::Stale);
        }
        self.now = now_ns;
        self.pdn.observe(now_ns, Some(sample));
        let g = intent.generation;
        if self.pdn.issued != Some(sample)
            || sample.generation != g
            || !sample.eligible()
            || sample.link != Link::Missing
            || intent.binding.slot != Slot::Two
            || [intent.binding.generation, g.run_ns, g.epoch, g.card_event]
                .into_iter()
                .any(|v| v == 0 || v == u64::MAX)
            || intent.serial > i64::MAX as u64
            || key.tag <= self.pdn.tag
            || key.channel != FileName::Calls1
            || key.floor == u32::MAX
        {
            return Err(Error::Stale);
        }
        if now_ns >= key.deadline_ns {
            self.pdn.interrupt();
            return Err(Error::Timeout);
        }
        let command = match intent.action {
            Action::Define => {
                match self.pdn.last_define {
                    Some(old) if g == old && self.pdn.session == Session::Retired => (),
                    Some(old) if g <= old => return Err(Error::Stale),
                    _ => self.pdn.losses = 0,
                }
                self.pdn.session = Session::Spent;
                self.pdn.counted = None;
                self.pdn.last_define = Some(g);
                Command::Ims2Define
            }
            Action::Activate => {
                let (owner, original, sequence) = self.pdn.defined.ok_or(Error::WrongState)?;
                if owner != intent.binding || original != sample || key.floor < sequence {
                    return Err(Error::Stale);
                }
                self.pdn.defined = None;
                Command::Ims2Activate
            }
            Action::Configure => return Err(Error::InvalidArgs),
        };
        self.pdn.tag = key.tag;
        let active = self.pdn.flight.insert(Flight {
            key,
            sample,
            cursor: key.floor,
            result: Some(Outcome::Unknown),
            reported: false,
        });
        let delivery = port.submit(key, command)?;
        if delivery == Delivery::Written {
            active.result = None;
        }
        Ok(delivery)
    }

    /// Drain one bounded snapshot. An absent verdict is pending. A gap,
    /// clock discontinuity, withdrawn observation or ambiguous attribution
    /// must reach the owner's journal as Unknown without a second write.
    pub fn poll_pdn(
        &mut self,
        key: Reservation,
        now_ns: u64,
        sample: Option<Sample>,
        port: &mut impl Port,
    ) -> Result<Option<Outcome>, Error> {
        let active = self.pdn.flight.as_mut().ok_or(Error::Stale)?;
        if active.key != key || active.reported || self.unknown || self.stopped {
            return Err(Error::Stale);
        }
        if now_ns < self.now
            || now_ns >= key.deadline_ns
            || sample.is_some_and(|s| s.generation != active.sample.generation)
        {
            active.result = Some(Outcome::Unknown);
        }
        self.now = self.now.max(now_ns);
        // The packet domain of the same card moves at every change between
        // LTE and 5G. That is no verdict on the request. Read the receipt
        // only under the original sample, until the deadline.
        if active.result.is_none() && !active.current(now_ns, sample) {
            return Ok(None);
        }
        if active.result.is_none() {
            active.result = active.drain(port);
        }
        active.reported = active.result.is_some();
        Ok(active.result)
    }
}

#[cfg(test)]
#[path = "pdn_tests.rs"]
mod tests;
