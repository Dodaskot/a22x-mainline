//! One CS dialogue for both lines. The MM serial owns the D-Bus reply,
//! while the IO tag names the durable reservation and transport receipt.
use super::*;
use crate::transport::SecFrame;
use ussd::{Phase, Request, Route, Slot};

// The standalone queue readers supply a single shared cut. MM tracks a
// separate admission cut for each SIM until it consumes a newer SEC row.
trait SecFloor {
    fn cut(&self, slot: Slot) -> u32;
    fn advance(&mut self, sequence: u32);
}

impl SecFloor for u32 {
    fn cut(&self, _: Slot) -> u32 {
        *self
    }

    fn advance(&mut self, sequence: u32) {
        *self = (*self).max(sequence);
    }
}

impl SecFloor for [u32; 2] {
    fn cut(&self, slot: Slot) -> u32 {
        self[slot as usize]
    }

    fn advance(&mut self, sequence: u32) {
        // Consumed rows are ordered across both IPC lanes. Preserve a
        // newer admission boundary on the other card.
        *self = self.map(|floor| floor.max(sequence));
    }
}

struct Cs<'a> {
    io: &'a mut Transport,
    marker: Attempt,
    serial: u64,
}

impl ussd::Ports for Cs<'_> {
    fn n084(
        &mut self,
        attempt: ussd::Attempt,
        _: ussd::Clock,
        deadline_ns: u64,
        command: ussd::n084::Command<'_>,
    ) -> Result<Delivery> {
        let (Route::Cs { cut }, ussd::n084::Command::Ussd(bytes)) = (attempt.route, command) else {
            return Err(Error::Unsupported);
        };
        if attempt.owner != self.marker.owner
            || attempt.io_serial != Some(self.marker.tag)
            || attempt.serial != self.serial
            || attempt.pipe_serial.is_some()
            || cut.is_some() != (bytes[0] != 3)
        {
            return Err(Error::Stale);
        }
        // Wire repeats the line witness check after fsync, then compares
        // the complete current SEC head to the one admitted by the service.
        self.io
            .write(self.marker, Output::Ussd(bytes, cut), deadline_ns)
    }

    fn ims(
        &mut self,
        _: ussd::Attempt,
        _: ussd::Clock,
        _: u64,
        _: ussd::ims::Command<'_>,
    ) -> Result<ussd::ims::Receipt> {
        Err(Error::Unsupported)
    }
}

impl Work {
    pub(super) fn sec_high_water(&self) -> u32 {
        self.sec_floor
            .cut(Slot::One)
            .max(self.sec_floor.cut(Slot::Two))
    }

    pub(super) fn request_ussd(
        &mut self,
        b: &Backend,
        owner: Binding,
        serial: u64,
        wrapped: bool,
        action: &Op,
    ) -> Result<Admission> {
        let registered = b.line(owner.slot).state.registered();
        if !registered || wrapped && !matches!(action, Op::Initiate(_)) && !self.ussd.bound(owner) {
            return Err(Error::WrongState);
        }
        let request = match action {
            Op::Initiate(text) => Request::Initiate(text),
            Op::Respond(text) => Request::Respond(text),
            Op::Cancel => Request::Cancel,
            _ => return Err(Error::Unsupported),
        };
        let other = match owner.slot {
            Slot::One => Slot::Two,
            Slot::Two => Slot::One,
        };
        if crate::api::per_sim::ussd_busy(
            owner.slot,
            self.ussd.properties(other).state == Phase::Idle,
            self.ussd.pending().map(|a| a.owner.slot),
            self.ussd
                .active()
                .is_some_and(|a| matches!(a.route, Route::Ussi { .. })),
        ) {
            // Direct Cancel on the idle sibling is a local no-op. Never
            // touch the other dialogue, its cursor or its pending receipt.
            if matches!(request, Request::Cancel)
                && self.ussd.properties(owner.slot).state == Phase::Idle
            {
                return Ok(Admission::Done(Response::Empty));
            }
            return Err(Error::WrongState);
        }
        if self.ussd.pending().is_some() {
            return Err(Error::InProgress);
        }
        if !matches!(request, Request::Cancel) {
            if self.ussd.owner().is_some_and(|active| active != owner) {
                return Err(Error::WrongState);
            }
            // D18 maps a request already awaiting the network, a second
            // Initiate at a menu, and a direct idle Respond to Core.Failed.
            match (&request, self.ussd.properties(owner.slot).state) {
                (Request::Initiate(_), Phase::Idle)
                | (Request::Respond(_), Phase::UserResponse) => (),
                _ => return Err(Error::Rejected),
            }
        }
        self.ims_ussd_before(b, owner, &request)?;
        let cut = if self.ussd.needs_boundary(owner, &request) {
            let seen = self.sec_high_water();
            let head = self
                .io()?
                .boundary(owner, true, seen)
                .map_err(|e| match e {
                    Error::InProgress | Error::Aborted => Error::Rejected,
                    other => other,
                })?;
            self.ussd.boundary(owner, head, clocks()?.mono_ms())?;
            self.sec_floor.advance(head);
            Some(head)
        } else {
            None
        };
        let intent = self
            .ussd
            .prepare_mm(owner, serial, clocks()?, request, wrapped, registered)
            .map_err(|e| {
                if e == Error::InvalidArgs {
                    Error::Rejected
                } else {
                    e
                }
            })?;
        match intent.action {
            ussd::Action::Noop => return Ok(Admission::Done(Response::Empty)),
            ussd::Action::Ussi(_) => return self.ims_ussd_dispatch(b, intent),
            ussd::Action::Cs(_) => (),
        }
        let marker = match self
            .io()?
            .reserve_op(owner, serial, 0, crate::transport::OpKind::Ussd)
        {
            Ok(marker) => marker,
            Err(e) => {
                let update = self.ussd.reject_at(owner, serial, clocks()?)?;
                self.ussd_update(owner, update);
                return Err(e);
            }
        };
        let permit = ussd::Permit {
            owner,
            serial,
            io_serial: marker.tag,
            route: Route::Cs { cut },
        };
        let io = self.io.as_mut().ok_or(Error::Protocol)?;
        let result = self
            .ussd
            .submit_at(intent, permit, clocks()?, &mut Cs { io, marker, serial });
        match result {
            Ok(ussd::Submission::Pending(ticket))
                if self.ussd.pending() == Some(ticket)
                    && ticket.owner == owner
                    && ticket.serial == serial
                    && ticket.io_serial == Some(marker.tag) =>
            {
                self.dialogue = Some((marker, ticket));
            }
            Ok(ussd::Submission::Resolved {
                attempt, update, ..
            }) if attempt.owner == owner
                && attempt.serial == serial
                && attempt.io_serial.is_none_or(|tag| tag == marker.tag) =>
            {
                if self.ussd.uncertain().is_some() {
                    io.unknown();
                } else {
                    io.settle(marker)?;
                }
                self.ussd_update(owner, update);
            }
            _ => {
                // The operation may have reached the transport. Retain the
                // reservation until independent reconciliation.
                io.unknown();
                return Err(Error::Aborted);
            }
        }
        Ok(Admission::Await(serial))
    }

    pub(super) fn dispatch_ussd(
        &mut self,
        marker: Attempt,
        ticket: ussd::Attempt,
        outcome: Outcome,
    ) -> Result<()> {
        let owner = marker.owner;
        if self.ussd.pending() != Some(ticket)
            || ticket.io_serial != Some(marker.tag)
            || ticket.owner != owner
        {
            self.io()?.unknown();
            return Err(Error::Stale);
        }
        let update = self
            .ussd
            .receipt_at(owner, marker.tag, clocks()?, outcome)?;
        if self.ussd.uncertain().is_some() {
            self.io()?.unknown();
        } else if outcome == Outcome::Confirmed && self.ussd.bound(owner) {
            if let Some(prior) = self.session.replace(marker) {
                self.io()?.settle(prior)?;
            }
        } else {
            // A rejected Cancel or Respond settles only its own attempt.
            // The previous session marker still belongs to the dialogue.
            self.io()?.settle(marker)?;
        }
        self.dialogue = None;
        self.ussd_update(owner, update);
        Ok(())
    }

    pub(super) fn ussd_update(&mut self, owner: Binding, u: ussd::Update) {
        if u.changed != ussd::Changed::default() {
            let changed = &mut self.ussd_changed[owner.slot as usize];
            changed.state |= u.changed.state;
            changed.network_request |= u.changed.network_request;
            changed.network_notification |= u.changed.network_notification;
            self.authority_changed = true;
        }
        if let Some(c) = u.completed {
            let result = match c.result {
                Ok(text) => Ok(Response::Text(text)),
                Err(ussd::Failure::OwnerChanged) => Err(Error::WrongState),
                Err(reason @ (ussd::Failure::Unknown | ussd::Failure::Rejected)) => {
                    Ok(Response::UssdFailure(reason.message().into_owned()))
                }
                Err(reason) => Ok(Response::UssdFailure(format!("USSD: {}", reason.message()))),
            };
            self.completed.push(Completion {
                owner: c.owner,
                serial: c.serial,
                result,
            });
        }
        if let Some(c) = u.cancel_reply {
            self.completed.push(Completion {
                owner: c.owner,
                serial: c.serial,
                result: c.result.map(|_| Response::Empty).map_err(|e| e.error()),
            });
        }
    }

    pub(super) fn ussd_timer(&mut self, before: bool) -> Result<()> {
        let Some(owner) = self.ussd.owner() else {
            return Ok(());
        };
        let now = clocks()?;
        let mut update = if before {
            self.ussd.before_sec(now)?
        } else {
            self.ussd.tick(now)?
        };
        if self.ussd.uncertain().is_some() {
            self.io()?.unknown();
            self.dialogue = None;
        }
        let cleanup = update.cleanup.take();
        self.ussd_update(owner, update);
        if let Some(cleanup) = cleanup {
            self.ims_ussd_schedule(cleanup, now)?;
        }
        Ok(())
    }

    pub(super) fn ussd_event(&mut self, event: &Event, frame: SecFrame) -> Result<()> {
        if event.sequence <= self.sec_floor.cut(event.owner.slot) {
            return Ok(());
        }
        self.sec_floor.advance(event.sequence);
        // A SEC row cannot act as the tagged write receipt. A reply
        // received before that receipt must not authorize Respond.
        if self.ussd.pending().is_some() {
            return Ok(());
        }
        let kind = match frame {
            SecFrame::Indication => ussd::Sec::Indication(&event.data),
            SecFrame::Verdict => ussd::Sec::Verdict(&event.data),
            SecFrame::Other
            | SecFrame::Management(_)
            | SecFrame::LineService
            | SecFrame::Silence => ussd::Sec::Other,
        };
        let now = clocks()?;
        self.ims_ussd_sec(event.owner, now)?;
        let update = self
            .ussd
            .sec(event.owner, now, event.sequence, event.stamp_ms, kind)?;
        self.ussd_update(event.owner, update);
        Ok(())
    }
}
