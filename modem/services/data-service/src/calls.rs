use super::*;

impl Service {
    // A Disconnect on the peer can finish before the first asynchronous
    // NM peer read. bearer-core orders actual admissions, MM retains the
    // original request number in every external effect and reply.
    fn admit(&mut self, serial: u64) -> Result<u64, Error> {
        self.core_order = self
            .core_order
            .checked_add(1)
            .ok_or(Error::TooMany)?
            .max(serial);
        Ok(self.core_order)
    }

    pub(super) fn public_op(&self, binding: Binding, serial: u64) -> Operation {
        self.translated
            .filter(|(op, n)| op.binding == binding && *n == serial)
            .map_or(Operation { binding, serial }, |(op, _)| op)
    }

    fn admission(&self, op: Operation) -> u64 {
        self.translated
            .filter(|(held, _)| *held == op)
            .map_or(op.serial, |(_, n)| n)
    }

    /// serial is the MM owner's monotonic request number, shared by both
    /// logical modems. Bit 63 is reserved for background I/O operations.
    pub fn prepare(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        request: Request,
        sender: &str,
    ) -> Result<Update, Error> {
        self.require(binding)?;
        if serial <= self.last_serial || serial >= INTERNAL {
            return Err(Error::Stale);
        }
        self.clock(now_ns)?;
        self.last_serial = serial;
        let mut out = Update::default();
        if matches!(request, Request::SimpleConnect(_) | Request::BearerConnect) {
            let slot = binding.slot;
            let s = self.sample(binding)?;
            if self.call.is_some()
                || self.checking_wwan()
                || self.uncertain().is_some()
                || !s.visible
                || s.selected != Some(slot)
                || !s.mobile_enabled
                || !s.radio_on
                || self.bearer.connected(peer(slot))
            {
                #[cfg(not(test))]
                eprintln!(
                    "a22x-modemd: data request SIM{} refused (busy={} wwan={} uncertain={} visible={} selected={} enabled={} radio={} peer={})",
                    slot.number(),
                    self.call.is_some(),
                    self.checking_wwan(),
                    self.uncertain().is_some(),
                    s.visible,
                    s.selected == Some(slot),
                    s.mobile_enabled,
                    s.radio_on,
                    self.bearer.connected(peer(slot))
                );
                return Err(Error::WrongState);
            }
            if sender.len() > 255 || sender.contains('\0') {
                return Err(Error::InvalidArgs);
            }
            // Its activation has lifted NetworkManager's latch.
            self.refused[slot as usize] = false;
            self.late[slot as usize] = false;
            let op = Operation { binding, serial };
            self.call = Some(Call {
                timing: ConnectTime {
                    start: now_ns,
                    ..Default::default()
                },
                op,
                request,
                sender: sender.into(),
                pin: None,
                deadline: now_ns.saturating_add(bearer::PREPARE_NS),
                peer_idle: false,
                setup: if self.staged_links {
                    SetupPhase::Queued
                } else {
                    SetupPhase::External
                },
                next: Some(Work::Start),
            });
        } else {
            let admitted = self.admit(serial)?;
            let mut update = self.bearer.prepare(binding, admitted, now_ns, request)?;
            let immediate = update.reply.take();
            // A disconnect can arrive while the first peer check is still
            // queued, before bearer-core has accepted the held invocation.
            if self.call.as_ref().is_some_and(|c| c.op.binding == binding)
                && update.cancelled.is_none()
            {
                self.cancel_call(&mut out)?;
            }
            self.absorb(update, &mut out)?;
            if let Some(mut reply) = immediate {
                if self.staged_links && self.uncertain().is_some() {
                    // The view was withdrawn, but link ownership is still
                    // unresolved. No successful disconnect or follow-up work.
                    reply.result = Err(Error::Aborted);
                    out.reset_mms = false;
                }
                out.replies.push(Reply { serial, ..reply });
            }
        }
        Ok(out)
    }

    /// Spend the queued operation once, immediately before the MM owner
    /// hands it to link-io. A refusal here has not touched the interface.
    pub fn dispatch_setup(&mut self, op: Operation, now_ns: u64) -> Result<(), Error> {
        self.require(op.binding)?;
        if self.uncertain().is_some()
            || self.bearer.pending() != Some((op.binding, self.admission(op)))
            || !self.flight.is_some_and(|f| {
                f.op == op && matches!(f.stage, Stage::Setup(_)) && now_ns < f.deadline
            })
        {
            return Err(Error::Stale);
        }
        self.clock(now_ns)?;
        let call = self
            .call
            .as_mut()
            .filter(|c| c.op == op && c.setup == SetupPhase::Queued)
            .ok_or(Error::Stale)?;
        call.timing.setup = Some(now_ns);
        call.setup = SetupPhase::External;
        Ok(())
    }

    /// Only the MM owner using dispatch_setup can retire an in-flight link
    /// on a settings edit. Owner loss, interrupted cards and expired grants
    /// retain the ordinary cancellation barrier.
    pub(super) fn retire_setup(&mut self) -> bool {
        let Some(call) = self.call.as_mut() else {
            return false;
        };
        if !self.staged_links
            || !matches!(call.setup, SetupPhase::External | SetupPhase::Retiring)
            || !self.flight.is_some_and(|f| {
                f.op == call.op && matches!(f.stage, Stage::Setup(_)) && self.now < f.deadline
            })
            || self.now >= call.deadline
        {
            return false;
        }
        call.setup = SetupPhase::Retiring;
        true
    }

    /// The caller must stop link-io before it can dispatch another child.
    /// Keep the original operation, journal and expiry until its receipt.
    pub fn retiring_setup(&self) -> Option<Operation> {
        self.call
            .as_ref()
            .filter(|c| c.setup == SetupPhase::Retiring)
            .map(|c| c.op)
    }

    fn finish_reply(&mut self, mut reply: Reply, out: &mut Update) {
        let op = self.public_op(reply.binding, reply.serial);
        reply.serial = op.serial;
        if let Some(call) = self.call.as_ref().filter(|c| c.op == op) {
            // bearer-core conservatively fences any cancellation in Setup.
            // MM knows if handoff never started or already completed before
            // SIM2's final NM recheck. No such evidence exists in between.
            let known = match call.setup {
                SetupPhase::Queued => Some(Outcome::Rejected),
                SetupPhase::Confirmed | SetupPhase::Rechecked(_) => Some(Outcome::Confirmed),
                SetupPhase::External | SetupPhase::Retiring => None,
            };
            if let Some(outcome) =
                known.filter(|_| self.bearer.unresolved() == Some((op.binding, self.admission(op))))
            {
                let _ = self.bearer.observe(
                    op.binding,
                    self.now,
                    bearer::Event::Reconciled {
                        serial: self.admission(op),
                        outcome,
                    },
                );
            }
            let timing = call
                .timing
                .line(op.binding.slot, self.now, reply.result.is_ok());
            #[cfg(not(test))]
            eprintln!("a22x-modemd: {timing}");
            #[cfg(test)]
            {
                self.last_timing = Some(timing);
            }
            self.call = None;
            if self.bearer.unresolved().is_none() {
                self.translated = None;
            }
            self.preparation.cancel(op);
            if self
                .flight
                .is_some_and(|f| f.op == op && matches!(f.stage, Stage::Setup(_) | Stage::Queue(_)))
            {
                self.flight = None;
            }
        }
        out.replies.push(reply);
    }

    /// Only the retained SIM2 invocation is exposed, not a simultaneous
    /// settings query or lane switch. The caller must pass its exact ticket
    /// back if its own authorization or invocation disappears.
    pub fn retained(&self) -> Option<net::Retained> {
        self.preparation.retained().or_else(|| {
            let call = self.call.as_ref()?;
            matches!(call.setup, SetupPhase::Rechecked(_)).then_some(net::Retained {
                op: call.op,
                expires_ns: call.deadline,
                stage: net::PreparationStage::Rechecking,
            })
        })
    }

    pub fn cancel_activation(&mut self, op: Operation, now_ns: u64) -> Result<Update, Error> {
        if self.retained().is_none_or(|p| p.op != op)
            || self.call.as_ref().is_none_or(|c| c.op != op)
        {
            return Err(Error::Stale);
        }
        self.clock(now_ns)?;
        let mut out = Update::default();
        self.cancel_call(&mut out)?;
        Ok(out)
    }

    pub(super) fn cancel_call(&mut self, out: &mut Update) -> Result<(), Error> {
        let Some(c) = &self.call else { return Ok(()) };
        let binding = c.op.binding;
        let serial = self.admission(c.op);
        if self.bearer.pending() == Some((binding, serial)) {
            let update =
                self.bearer
                    .observe(binding, self.now, bearer::Event::Cancel { serial })?;
            self.absorb(update, out)
        } else {
            self.finish_reply(
                Reply {
                    binding,
                    serial,
                    result: Err(Error::WrongState),
                },
                out,
            );
            Ok(())
        }
    }

    /// The peer read also proves the current unique NM owner. Only that
    /// sender may retain a first SIM2 Simple.Connect during a lane change.
    pub(super) fn peer_read(
        &mut self,
        task: Task,
        idle: bool,
        owner: &str,
        out: &mut Update,
    ) -> Result<(), Error> {
        let op = task.op;
        let call = self
            .call
            .as_mut()
            .filter(|c| c.op == op)
            .ok_or(Error::Stale)?;
        if task.work == Work::Start {
            call.timing.peer = Some(self.now);
        }
        call.peer_idle = idle;
        if task.work == Work::CheckPeer {
            if !idle {
                return self.cancel_call(out);
            }
            self.preparation.repeat(op, self.now)?;
            call.next = Some(Work::Prepare(bearer::Check::Confirm));
            return Ok(());
        }
        let request = call.request;
        let caller = net::nm::nm_caller(&call.sender, owner);
        let mut sample = self.sample(op.binding)?;
        sample.nm_caller = caller;
        let update = self.observe_bearer(op.binding, bearer::Event::Snapshot(sample))?;
        self.absorb(update, out)?;
        let admitted = self.admit(op.serial)?;
        self.translated = (admitted != op.serial).then_some((op, admitted));
        let update = match self.bearer.prepare(op.binding, admitted, self.now, request) {
            Ok(u) => u,
            Err(error) => {
                self.finish_reply(
                    Reply {
                        binding: op.binding,
                        serial: op.serial,
                        result: Err(error),
                    },
                    out,
                );
                self.connect_failed(op.binding.slot);
                return Ok(());
            }
        };
        if let Some(bearer::Action::Check {
            check: bearer::Check::Initial,
            roaming,
            ..
        }) = update.action
        {
            let call = self.call.as_ref().ok_or(Error::Stale)?;
            self.preparation.begin_until(
                op,
                self.now,
                call.deadline,
                &call.sender,
                owner,
                roaming == bearer::Roaming::Home,
            )?;
        }
        self.absorb(update, out)
    }

    pub(super) fn prepared(
        &mut self,
        op: Operation,
        check: bearer::Check,
        id: u64,
        pin: nm::Pin,
        out: &mut Update,
    ) -> Result<(), Error> {
        let call = self
            .call
            .as_mut()
            .filter(|c| c.op == op)
            .ok_or(Error::Stale)?;
        call.pin = Some(pin);
        // Persist the most recent peer read, including the second check.
        let sample = self.sample(op.binding)?;
        let update = self.observe_bearer(op.binding, bearer::Event::Snapshot(sample))?;
        self.absorb(update, out)?;
        if self.call.is_none() {
            return Ok(());
        }
        let event = bearer::Event::Prepared {
            serial: self.admission(op),
            check,
            activation: Some(id),
        };
        let update = self.bearer.observe(op.binding, self.now, event)?;
        self.absorb(update, out)
    }

    pub(super) fn rechecked(
        &mut self,
        op: Operation,
        id: u64,
        out: &mut Update,
    ) -> Result<(), Error> {
        if !self.staged_links {
            return self.completed(op, Outcome::Confirmed, Some(id), out);
        }
        let call = self
            .call
            .as_mut()
            .filter(|c| {
                c.op == op
                    && op.binding.slot == Slot::Two
                    && id == op.serial
                    && c.setup == SetupPhase::Confirmed
            })
            .ok_or(Error::Stale)?;
        call.setup = SetupPhase::Rechecked(self.now);
        out.resample = true;
        Ok(())
    }

    pub(super) fn completed(
        &mut self,
        op: Operation,
        outcome: Outcome,
        activation: Option<u64>,
        out: &mut Update,
    ) -> Result<(), Error> {
        let snapshot = self.sample(op.binding)?;
        let event = bearer::Event::Completed {
            serial: self.admission(op),
            outcome,
            activation,
            snapshot,
        };
        let update = self.observe_bearer(op.binding, event)?;
        self.absorb(update, out)
    }

    pub(super) fn absorb(&mut self, update: bearer::Update, out: &mut Update) -> Result<(), Error> {
        out.changed |= update.published.is_some() || update.withdrawn.is_some();
        out.reset_mms |= update.reset_mms;
        out.forget_primary |= update.forget_primary;
        out.primary_down |= update.primary_down;
        out.resample |= update.resample.is_some() || update.primary_down;
        for reply in [update.cancelled, update.reply].into_iter().flatten() {
            self.finish_reply(reply, out);
        }
        if let Some(old) = update.peer_disconnect {
            // A missing peer proof is not an instruction to disconnect.
            // Verify the exact old slot again before asking for an NM intent.
            self.old_peer = self.cards[old as usize];
        }
        match update.reconnect {
            Some(bearer::Reconnect::Cancel) => self.cancel_reconnect(),
            Some(bearer::Reconnect::Schedule { slot, delay_ns })
                if update.peer_disconnect.is_none() =>
            {
                self.schedule(slot, delay_ns)?;
            }
            _ => {}
        }
        match update.action {
            Some(bearer::Action::Check {
                binding,
                serial,
                check,
                ..
            }) => {
                let op = self.public_op(binding, serial);
                let c = self
                    .call
                    .as_mut()
                    .filter(|c| c.op == op)
                    .ok_or(Error::Stale)?;
                c.next = Some(match check {
                    bearer::Check::Initial => Work::Prepare(check),
                    bearer::Check::Confirm => Work::CheckPeer,
                });
            }
            Some(bearer::Action::Setup {
                binding,
                serial,
                activation,
            }) => {
                let op = self.public_op(binding, serial);
                let call = self
                    .call
                    .as_ref()
                    .filter(|c| c.op == op)
                    .ok_or(Error::Stale)?;
                let requested = match call.request {
                    Request::SimpleConnect(options) => options.family,
                    _ => None,
                };
                let session = self.sample(binding)?.session.ok_or(Error::WrongState)?;
                let family = bearer::select_family(
                    session,
                    requested,
                    self.bearer.config(binding.slot).family,
                )?;
                let deadline = self.now.saturating_add(bearer::SETUP_NS).min(call.deadline);
                self.issue(
                    op,
                    Stage::Setup(activation),
                    deadline,
                    Effect::Setup(Setup {
                        op,
                        session,
                        family,
                    }),
                    out,
                )?;
            }
            None => (),
        }
        Ok(())
    }
}

impl ConnectTime {
    /// Relative BOOTTIME only. A missing stage is -1, even after a
    /// rejected, superseded or interrupted request.
    fn line(&self, slot: Slot, now: u64, ok: bool) -> String {
        let ms = |at: Option<u64>| {
            at.and_then(|t| t.checked_sub(self.start))
                .map_or(-1, |ns| (ns / 1_000_000) as i64)
        };
        format!(
            "data connect time SIM{} ok={ok} peer_ms={} setup_ms={} done_ms={} reply_ms={}",
            slot.number(),
            ms(self.peer),
            ms(self.setup),
            ms(self.done),
            ms(Some(now))
        )
    }
}
