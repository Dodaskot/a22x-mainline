use crate::{
    codec::{self, Kind},
    ims::{self, Dialog, Ims, Probe, Proof, MENU_NS, MS},
    Action, Availability, Binding, Cleanup, Clock, Completion, Error, Event, Failure, Intent,
    Outcome, Phase, Properties, Reason, Request, Sec, Slot, Uncertain, Update, UssiCommand,
    UssiEvent, WAIT_NS,
};

#[derive(Default)]
struct Line {
    generation: u64,
    admitted: bool,
    properties: Properties,
    hold_until: Option<u64>,
}

#[derive(Clone, Copy)]
struct Session {
    owner: Binding,
    serial: u64,
    awaiting: bool,
    ims: Option<Dialog>,
    // CS timers use monotonic time, USSI uses boot time. CS menus do
    // not have a timer. The worker grants 120 s for a USSI response.
    until: Option<u64>,
}

#[derive(Clone, Copy)]
struct Dispatch {
    ticket: Uncertain,
    issued: bool,
    deadline_ns: u64,
    kind: Kind,
    ims: Option<Dialog>,
}

struct Boundary {
    owner: Binding,
    mono_ms: u32,
}

#[derive(Default)]
pub struct State {
    lines: [Line; 2],
    session: Option<Session>,
    sending: Option<Dispatch>,
    uncertain: Option<Uncertain>,
    serial: u64,
    clock: Clock,
    cursor: Option<u32>,
    boundary: Option<Boundary>,
    ims: Ims,
    probe: Option<Probe>,
}

impl State {
    pub fn properties(&self, slot: Slot) -> &Properties {
        &self.lines[slot as usize].properties
    }

    pub fn owner(&self) -> Option<Binding> {
        self.sending
            .map(|s| s.ticket.owner)
            .or_else(|| self.session.map(|s| s.owner))
    }

    /// Authority1 bit 3. A staged start, unbound indication or retired
    /// generation never authorizes Respond.
    pub fn bound(&self, binding: Binding) -> bool {
        self.check(binding).is_ok() && self.session.is_some_and(|s| s.owner == binding)
    }

    pub fn uncertain(&self) -> Option<Uncertain> {
        self.uncertain
    }

    pub fn cursor(&self) -> Option<u32> {
        self.cursor
    }

    pub fn ussi_selected(&self) -> bool {
        self.ims.selected
    }

    /// Return the next timer in boot-time ns, projected from the most
    /// recent clock sample. Refresh on resume, even without SEC traffic.
    pub fn deadline_ns(&self) -> Option<u64> {
        if let Some(sent) = self.sending {
            return Some(sent.deadline_ns);
        }
        let session = self.session?;
        let until = session.until?;
        let deadline = if session.ims.is_some() {
            until
        } else {
            self.clock
                .boot_ns
                .saturating_add(until.saturating_sub(self.clock.monotonic_ns))
        };
        // A late first proof cannot extend the original network invocation.
        Some(
            self.probe
                .as_ref()
                .map_or(deadline, |probe| probe.deadline_ns.min(deadline)),
        )
    }

    fn clock(&mut self, now: Clock) -> Result<(), Error> {
        if now.boot_ns < self.clock.boot_ns || now.monotonic_ns < self.clock.monotonic_ns {
            return Err(Error::Protocol);
        }
        self.clock = now;
        Ok(())
    }

    fn check(&self, binding: Binding) -> Result<(), Error> {
        let line = &self.lines[binding.slot as usize];
        if line.admitted && binding.generation == line.generation {
            Ok(())
        } else {
            Err(Error::Stale)
        }
    }

    /// Must be called only for a currently usable SIM. Withdraw the old
    /// binding first to complete pending calls and erase retained properties.
    pub fn bind(&mut self, binding: Binding) -> Result<(), Error> {
        let line = &mut self.lines[binding.slot as usize];
        if line.admitted {
            return self.check(binding);
        }
        if binding.generation <= line.generation {
            return Err(Error::Stale);
        }
        line.generation = binding.generation;
        line.admitted = true;
        Ok(())
    }

    /// The owner provides one complete boundary per CS start or answer
    /// after checking all other readers' floors. The empty head is zero.
    /// Call with the initial head before unsolicited indications as well.
    pub fn boundary(
        &mut self,
        binding: Binding,
        sequence: u32,
        monotonic_ms: u32,
    ) -> Result<(), Error> {
        self.check(binding)?;
        self.boundary = None;
        if self.sending.is_some()
            || self.uncertain.is_some()
            || self
                .session
                .is_some_and(|s| s.owner != binding || s.awaiting || s.ims.is_some())
        {
            return Err(Error::InProgress);
        }
        if self.cursor.is_some_and(|n| sequence < n) || sequence == u32::MAX {
            return Err(Error::Stale);
        }
        self.cursor = Some(sequence);
        self.boundary = Some(Boundary {
            owner: binding,
            mono_ms: monotonic_ms,
        });
        Ok(())
    }

    /// Update external policy before Ready, each preparation and each
    /// probe observation. Deliver RegistrationEnded on a worker reset.
    pub fn availability(&mut self, binding: Binding, evidence: Availability) -> Result<(), Error> {
        self.check(binding)?;
        if binding.slot != Slot::One {
            return Err(Error::Unsupported);
        }
        self.ims.available = evidence;
        Ok(())
    }

    /// Supply a fresh token from the caller's entropy source for one
    /// explicit Start. Replies and cancellation use the existing token.
    pub fn ussi_token(&mut self, binding: Binding, token: u64) -> Result<(), Error> {
        self.check(binding)?;
        if binding.slot != Slot::One
            || !self.ims.selected
            || self.owner().is_some()
            || self.ims.last_token == Some(token)
            || self.uncertain.is_some()
        {
            return Err(Error::WrongState);
        }
        self.ims.next_token = Some(token);
        Ok(())
    }

    pub fn prepare<'a>(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        request: Request<'a>,
    ) -> Result<Intent<'a>, Error> {
        self.prepare_at(binding, serial, now_ns.into(), request)
    }

    /// Serials are nonzero and strictly increasing across the two modems.
    /// The owner must tick an expired session before preparing new work.
    pub fn prepare_at<'a>(
        &mut self,
        binding: Binding,
        serial: u64,
        now: Clock,
        request: Request<'a>,
    ) -> Result<Intent<'a>, Error> {
        self.check(binding)?;
        self.clock(now)?;
        if serial <= self.serial {
            return Err(Error::Stale);
        }
        let prior = self.session;
        let (kind, text) = match request {
            Request::Initiate(v) => (Kind::Initiate, v),
            Request::Respond(v) => (Kind::Respond, v),
            Request::Cancel => (Kind::Cancel, ""),
        };
        if self.uncertain.is_some() || self.sending.is_some() {
            return Err(Error::InProgress);
        }
        let boundary = self.boundary.take();
        if kind == Kind::Cancel && !prior.is_some_and(|s| s.owner == binding) {
            self.serial = serial;
            return Ok(Intent {
                owner: binding,
                serial,
                deadline_ns: now.boot_ns,
                action: Action::Noop,
            });
        }
        if prior.is_some_and(|s| s.owner != binding) {
            return Err(Error::WrongState);
        }
        if self.deadline_ns().is_some_and(|d| now.boot_ns >= d) {
            return Err(Error::Timeout);
        }
        if kind != Kind::Cancel {
            if self.lines[binding.slot as usize]
                .hold_until
                .is_some_and(|h| now.monotonic_ns < h)
            {
                return Err(Error::WrongState);
            }
            if prior.is_some_and(|s| s.awaiting) {
                return Err(Error::InProgress);
            }
            if (kind == Kind::Respond) != prior.is_some() {
                return Err(Error::WrongState);
            }
        }
        let cs_until = now.boot_ns.checked_add(WAIT_NS).ok_or(Error::Protocol)?;
        // The probe, USSI submission and on-wire deadline all start on
        // the same whole boot millisecond. Keep the CS clock independent.
        let ussi_until = now.ussi_base_ns() + WAIT_NS;
        now.monotonic_ns
            .checked_add(WAIT_NS)
            .ok_or(Error::Protocol)?;
        let mut dialog = prior.and_then(|s| s.ims);
        let start = kind == Kind::Initiate && binding.slot == Slot::One && self.ims.selected;
        let until = if start || dialog.is_some() {
            ussi_until
        } else {
            cs_until
        };
        let action = if start || dialog.is_some() {
            let cmd = if kind == Kind::Cancel {
                dialog.ok_or(Error::WrongState)?.cancel()
            } else {
                if !ims::valid_text(text) {
                    return Err(Error::InvalidArgs);
                }
                let deadline_ms = until / MS;
                if start {
                    let d = self.ims.start(text)?;
                    dialog = Some(d);
                    UssiCommand::Start {
                        cookie: d.cookie,
                        token: d.token,
                        deadline_ms,
                        text,
                    }
                } else {
                    let d = dialog.ok_or(Error::WrongState)?;
                    if self.ims.cookie() != Some(d.cookie) {
                        return Err(Error::WrongState);
                    }
                    UssiCommand::Reply {
                        cookie: d.cookie,
                        token: d.token,
                        deadline_ms,
                        text,
                    }
                }
            };
            Action::Ussi(cmd)
        } else {
            let frame = codec::frame(kind, text)?;
            if kind != Kind::Cancel {
                let b = boundary
                    .filter(|b| b.owner == binding)
                    .ok_or(Error::WrongState)?;
                if kind == Kind::Initiate && binding.slot == Slot::One {
                    self.probe = self.ims.cookie().map(|cookie| Probe {
                        owner: binding,
                        cookie,
                        deadline_ns: ussi_until,
                        first: None,
                        next: self.cursor.and_then(|n| n.checked_add(1)),
                        sent_ns: now.ussi_base_ns(),
                        mono_ms: b.mono_ms,
                    });
                }
            }
            Action::Cs(frame)
        };
        self.serial = serial;
        self.sending = Some(Dispatch {
            issued: false,
            ticket: Uncertain {
                owner: binding,
                serial,
            },
            kind,
            deadline_ns: until,
            ims: dialog,
        });
        Ok(Intent {
            owner: binding,
            serial,
            deadline_ns: until,
            action,
        })
    }

    /// Last possible ownership check before the caller submits the prepared
    /// intent. Do not retain or replay an intent after it leaves the owner.
    pub fn check_dispatch(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
    ) -> Result<(), Error> {
        self.check(binding)?;
        let sent = self
            .sending
            .as_mut()
            .filter(|s| {
                s.ticket
                    == Uncertain {
                        owner: binding,
                        serial,
                    }
            })
            .ok_or(Error::Stale)?;
        if sent.issued {
            return Err(Error::InProgress);
        }
        if now_ns < self.clock.boot_ns {
            return Err(Error::Protocol);
        }
        if now_ns >= sent.deadline_ns {
            return Err(Error::Timeout);
        }
        if let Some(dialog) = sent.ims {
            if sent.kind != Kind::Cancel && self.ims.cookie() != Some(dialog.cookie) {
                return Err(Error::WrongState);
            }
        }
        sent.issued = true;
        self.clock.boot_ns = now_ns;
        Ok(())
    }

    /// Withdraw using the most recent clock sample. Prefer interrupt_at
    /// with a fresh sample on real clock boundaries.
    pub fn interrupt(&mut self, binding: Binding) -> Result<Update, Error> {
        self.interrupt_at(binding, self.clock)
    }

    pub fn interrupt_at(&mut self, binding: Binding, now: Clock) -> Result<Update, Error> {
        self.check(binding)?;
        self.clock(now)?;
        let own = self.owner() == Some(binding);
        let mut update = Update::default();
        if own {
            update = self.close(binding, Err(Failure::OwnerChanged), true);
            if let Some(sent) = self.sending.take() {
                Self::fail_submission(sent, Failure::OwnerChanged, &mut update);
                if sent.issued {
                    self.uncertain = Some(sent.ticket);
                }
            }
            self.hold(binding);
        }
        let line = &mut self.lines[binding.slot as usize];
        line.admitted = false;
        if !own {
            update.changed =
                line.properties
                    .set(Phase::Idle, Some(String::new()), Some(String::new()));
        }
        if binding.slot == Slot::One {
            self.ims = Ims::default();
            self.probe = None;
        }
        if self.boundary.as_ref().is_some_and(|b| b.owner == binding) {
            self.boundary = None;
        }
        Ok(update)
    }

    fn hold(&mut self, owner: Binding) {
        self.lines[owner.slot as usize].hold_until =
            Some(self.clock.monotonic_ns.saturating_add(WAIT_NS));
    }

    /// Independent evidence for this exact old ticket only. No pending
    /// invocation is revived and no data or follow-up action is returned.
    pub fn reconcile(&mut self, ticket: Uncertain, outcome: Outcome) -> Result<(), Error> {
        if self.uncertain != Some(ticket) {
            return Err(Error::Stale);
        }
        if outcome == Outcome::Unknown {
            return Err(Error::Timeout);
        }
        self.uncertain = None;
        Ok(())
    }

    fn close(&mut self, owner: Binding, result: Result<String, Failure>, clear: bool) -> Update {
        debug_assert!(self.session.is_none_or(|s| s.owner == owner));
        let props = &mut self.lines[owner.slot as usize].properties;
        let changed = props.set(
            Phase::Idle,
            clear.then(String::new),
            clear.then(String::new),
        );
        self.probe = None;
        let completed = self
            .session
            .take()
            .filter(|s| s.awaiting)
            .map(|s| Completion {
                owner,
                serial: s.serial,
                result,
            });
        Update {
            changed,
            completed,
            ..Update::default()
        }
    }

    fn fail_submission(sent: Dispatch, reason: Failure, update: &mut Update) {
        let serial = sent.ticket.serial;
        if sent.kind == Kind::Cancel {
            update.cancel_reply = Some(Completion {
                owner: sent.ticket.owner,
                serial,
                result: Err(reason),
            });
        } else {
            update.completed = Some(Completion {
                owner: sent.ticket.owner,
                serial,
                result: Err(reason),
            });
        }
    }

    fn dispatch(&mut self, owner: Binding, serial: u64, outcome: Outcome) -> Result<Update, Error> {
        let sent = self
            .sending
            .filter(|s| s.ticket == Uncertain { owner, serial })
            .ok_or(Error::Stale)?;
        if !sent.issued && outcome != Outcome::Rejected {
            return Err(Error::WrongState);
        }
        self.sending = None;
        let now = self.clock;
        if outcome == Outcome::Unknown || (sent.issued && now.boot_ns >= sent.deadline_ns) {
            let mut update = self.close(owner, Err(Failure::Unknown), true);
            Self::fail_submission(sent, Failure::Unknown, &mut update);
            self.uncertain = Some(sent.ticket);
            self.hold(owner);
            return Ok(update);
        }
        if outcome == Outcome::Rejected {
            let ims = sent.ims.is_some();
            let failure = if ims {
                Failure::ControlUnavailable
            } else {
                Failure::Rejected
            };
            let mut update = if ims {
                self.close(owner, Err(failure), true)
            } else {
                if sent.kind != Kind::Cancel {
                    self.probe = None;
                }
                Update::default()
            };
            Self::fail_submission(sent, failure, &mut update);
            return Ok(update);
        }
        if sent.kind == Kind::Cancel {
            let mut update = self.close(owner, Err(Failure::Cancelled), sent.ims.is_some());
            let request = &mut self.lines[owner.slot as usize].properties.network_request;
            update.changed.network_request |= !request.is_empty();
            request.clear();
            update.cancel_reply = Some(Completion {
                owner,
                serial,
                result: Ok(()),
            });
            return Ok(update);
        }
        let props = &mut self.lines[owner.slot as usize].properties;
        let clear = sent.ims.is_some();
        let changed = props.set(
            Phase::Active,
            clear.then(String::new),
            clear.then(String::new),
        );
        let until = if clear {
            sent.deadline_ns
        } else {
            now.monotonic_ns.saturating_add(WAIT_NS)
        };
        self.session = Some(Session {
            owner,
            ims: sent.ims,
            serial,
            awaiting: true,
            until: Some(until),
        });
        Ok(Update {
            changed,
            ..Update::default()
        })
    }

    pub fn observe(
        &mut self,
        binding: Binding,
        now_ns: u64,
        event: Event<'_>,
    ) -> Result<Update, Error> {
        self.observe_at(binding, now_ns.into(), event)
    }

    pub fn observe_at(
        &mut self,
        binding: Binding,
        now: Clock,
        event: Event<'_>,
    ) -> Result<Update, Error> {
        self.check(binding)?;
        self.clock(now)?;
        if let Event::Dispatch { serial, outcome } = event {
            return self.dispatch(binding, serial, outcome);
        }
        if let Event::RegistrationEnded = event {
            if binding.slot != Slot::One {
                return Err(Error::Unsupported);
            }
            self.ims = Ims::default();
            self.probe = None;
            if let Some(sent) = self.sending.filter(|s| s.ims.is_some()) {
                let outcome = if sent.issued {
                    Outcome::Unknown
                } else {
                    Outcome::Rejected
                };
                return self.dispatch(binding, sent.ticket.serial, outcome);
            }
            if self.session.is_some_and(|s| s.ims.is_some()) {
                return Ok(self.close(binding, Err(Failure::Ims(Reason::Lost)), true));
            }
            return Ok(Update::default());
        }
        if let Some(sent) = self.sending {
            if matches!(event, Event::Tick)
                && sent.ticket.owner == binding
                && now.boot_ns >= sent.deadline_ns
            {
                let outcome = if sent.issued {
                    Outcome::Unknown
                } else {
                    Outcome::Rejected
                };
                return self.dispatch(binding, sent.ticket.serial, outcome);
            }
            return Err(Error::InProgress);
        }
        match event {
            Event::Tick => self.tick(binding),
            Event::Sec {
                sequence,
                stamp_ms,
                kind,
            } => self.sec(binding, sequence, stamp_ms, kind),
            Event::Ussi(event) => self.ussi(binding, event),
            Event::RegistrationEnded | Event::Dispatch { .. } => unreachable!(),
        }
    }

    fn tick(&mut self, owner: Binding) -> Result<Update, Error> {
        let Some(s) = self.session.filter(|s| s.owner == owner) else {
            return Ok(Update::default());
        };
        if let Some(probe) = &self.probe {
            if self.clock.boot_ns >= probe.deadline_ns {
                let reason = match probe.first {
                    Some((Proof::Refused, _)) => Failure::Refused(0x8124),
                    Some((Proof::Unsupported, _)) => Failure::Network(5),
                    None => Failure::Timeout,
                };
                return Ok(self.close(owner, Err(reason), true));
            }
        }
        if let Some(until) = s.until {
            if let Some(dialog) = s.ims {
                if self.clock.boot_ns >= until {
                    return Ok(self.cancel_ims(owner, dialog, Failure::Timeout));
                }
            } else if self.clock.monotonic_ns >= until {
                return Ok(self.close(owner, Err(Failure::Timeout), false));
            }
        }
        Ok(Update::default())
    }

    fn cancel_ims(&mut self, owner: Binding, dialog: Dialog, reason: Failure) -> Update {
        let cleanup = self.session.map(|s| Cleanup {
            owner,
            serial: s.serial,
            command: dialog.cancel(),
        });
        let mut update = self.close(owner, Err(reason), true);
        update.cleanup = cleanup;
        update
    }

    fn ussi(&mut self, owner: Binding, event: UssiEvent) -> Result<Update, Error> {
        if owner.slot != Slot::One {
            return Err(Error::Unsupported);
        }
        let token = match &event {
            UssiEvent::Ready { cookie, mode } => {
                if !self.ims.available.registered
                    || !self.ims.available.worker_available
                    || self.ims.ready.is_some()
                {
                    return Err(Error::WrongState);
                }
                self.ims.ready = Some((*cookie, *mode));
                return Ok(Update::default());
            }
            UssiEvent::Need { token, .. }
            | UssiEvent::Result { token, .. }
            | UssiEvent::Error { token, .. }
            | UssiEvent::Invalid { token } => *token,
        };
        let session = self
            .session
            .filter(|s| s.owner == owner)
            .ok_or(Error::Stale)?;
        let dialog = session
            .ims
            .filter(|d| d.token == token)
            .ok_or(Error::Stale)?;
        if session.until.is_none_or(|end| self.clock.boot_ns >= end) {
            return Ok(self.cancel_ims(owner, dialog, Failure::LateResponse));
        }
        let need = matches!(event, UssiEvent::Need { .. });
        let text = match event {
            UssiEvent::Need { text, .. } | UssiEvent::Result { text, .. } => text,
            UssiEvent::Invalid { .. } => {
                return Ok(self.cancel_ims(owner, dialog, Failure::InvalidImsResponse))
            }
            UssiEvent::Error { reason, .. } => {
                if reason == Reason::Unsupported {
                    self.ims.ready = None;
                    self.ims.selected = false;
                    self.ims.next_token = None;
                }
                return Ok(self.close(owner, Err(Failure::Ims(reason)), true));
            }
            UssiEvent::Ready { .. } => unreachable!(),
        };
        // At most 2732 base64 bytes. The worker's XML limit is tighter.
        if text.len() > 2049 || text.contains('\0') || (need && text.is_empty()) {
            return Ok(self.cancel_ims(owner, dialog, Failure::InvalidImsResponse));
        }
        if !need {
            return Ok(self.close(owner, Ok(text), true));
        }
        if !session.awaiting {
            return Err(Error::Stale);
        }
        let until = self
            .clock
            .ussi_base_ns()
            .checked_add(MENU_NS)
            .ok_or(Error::Protocol)?;
        Ok(self.menu(owner, text, Some(dialog), Some(until)))
    }

    fn menu(
        &mut self,
        owner: Binding,
        text: String,
        ims: Option<Dialog>,
        until: Option<u64>,
    ) -> Update {
        let props = &mut self.lines[owner.slot as usize].properties;
        let Some(session) = self.session.as_mut() else {
            // Unsolicited content is visible but has no authenticated
            // invocation, so it cannot open a reply-capable dialogue.
            let changed = props.set(Phase::Idle, Some(text), None);
            return Update {
                changed,
                ..Update::default()
            };
        };
        let completed = session.awaiting.then(|| Completion {
            owner,
            serial: session.serial,
            result: Ok(text.clone()),
        });
        let changed = props.set(
            Phase::UserResponse,
            Some(text),
            ims.is_some().then(String::new),
        );
        session.awaiting = false;
        session.until = until;
        self.probe = None;
        Update {
            changed,
            completed,
            ..Update::default()
        }
    }

    fn sec(
        &mut self,
        owner: Binding,
        sequence: u32,
        stamp_ms: u32,
        kind: Sec<'_>,
    ) -> Result<Update, Error> {
        if self.cursor.is_none_or(|n| sequence <= n) {
            return Err(Error::Stale);
        }
        let row = Row::parse(kind)?;
        self.cursor = Some(sequence);
        self.boundary = None;
        if self.uncertain.is_some()
            || self
                .session
                .is_some_and(|s| s.owner != owner || s.ims.is_some())
        {
            return Ok(Update::default());
        }
        let line = &mut self.lines[owner.slot as usize];
        if let Some(hold) = line.hold_until {
            if self.clock.monotonic_ns < hold
                || stamp_ms.wrapping_sub((hold / MS) as u32) >= 0x8000_0000
            {
                return Ok(Update::default());
            }
            line.hold_until = None;
        }
        if let Some(mut probe) = self.probe.take() {
            if probe.owner == owner && probe.next == Some(sequence) {
                probe.next = sequence.checked_add(1);
                match row.proof() {
                    Candidate::Unrelated => self.probe = Some(probe),
                    Candidate::Disqualified => (),
                    Candidate::Match(proof) => {
                        let outcome = match probe.record(self.clock, stamp_ms, proof) {
                            Err(_) => Failure::Inconclusive,
                            Ok(false) => {
                                self.probe = Some(probe);
                                return Ok(Update {
                                    ussi_evidence: true,
                                    ..Update::default()
                                });
                            }
                            Ok(true) => {
                                self.ims.selected = self.ims.cookie() == Some(probe.cookie);
                                Failure::Unsupported
                            }
                        };
                        let mut update = self.close(owner, Err(outcome), true);
                        update.ussi_evidence = true;
                        return Ok(update);
                    }
                }
            }
        }
        match row {
            Row::Text(status, dcs, body) => {
                let text = codec::text(dcs, body)?;
                if text.contains('\0') {
                    // NUL cannot be a D-Bus string. Never send a truncated
                    // or substituted reply or expose it as a menu.
                    if self.session.is_none() {
                        return Err(Error::Protocol);
                    }
                    return Ok(self.close(owner, Err(Failure::InvalidResponse), true));
                }
                if status == 2 {
                    return Ok(self.menu(owner, text, None, None));
                }
                let result = if status >= 3 && text.is_empty() {
                    Err(Failure::Network(status))
                } else if self.session.is_some_and(|s| s.awaiting) {
                    Ok(text.clone())
                } else {
                    Ok(String::new())
                };
                let mut update = self.close(owner, result, false);
                let props = &mut self.lines[owner.slot as usize].properties;
                update.changed.network_notification = props.network_notification != text;
                props.network_notification = text;
                Ok(update)
            }
            Row::Verdict(_, code) if code != 0x8000 => {
                Ok(self.close(owner, Err(Failure::Refused(code)), false))
            }
            _ => Ok(Update::default()),
        }
    }
}

enum Row<'a> {
    Text(u8, u8, &'a [u8]),
    Verdict(u8, u16),
    Other,
}

enum Candidate {
    Unrelated,
    Disqualified,
    Match(Proof),
}

impl<'a> Row<'a> {
    fn parse(kind: Sec<'a>) -> Result<Self, Error> {
        Ok(match kind {
            Sec::Indication([status, dcs, length, body @ ..]) => {
                let body = body.get(..usize::from(*length)).ok_or(Error::Protocol)?;
                Self::Text(*status, *dcs, body)
            }
            Sec::Indication(_) => return Err(Error::Protocol),
            Sec::Verdict([0x0c, 0x08, command, low, high, ..]) => {
                Self::Verdict(*command, u16::from_le_bytes([*low, *high]))
            }
            Sec::Verdict(_) | Sec::Other => Self::Other,
        })
    }

    fn proof(&self) -> Candidate {
        match self {
            Self::Text(5, _, []) => Candidate::Match(Proof::Unsupported),
            Self::Verdict(1, 0x8124) => Candidate::Match(Proof::Refused),
            Self::Text(..) | Self::Verdict(1, _) => Candidate::Disqualified,
            _ => Candidate::Unrelated,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_sec_update_reports_its_own_probe_disposition_once() {
        let owner = Binding {
            slot: Slot::One,
            generation: 1,
        };
        let refusal = || Sec::Verdict(&[12, 8, 1, 0x24, 0x81]);
        for duplicate in [false, true] {
            let mut s = State::default();
            s.bind(owner).unwrap();
            s.availability(
                owner,
                Availability {
                    registered: true,
                    worker_available: true,
                    connected: true,
                    act: Some(33),
                    ..Availability::default()
                },
            )
            .unwrap();
            let ready = UssiEvent::Ready {
                cookie: 1,
                mode: crate::Mode::Online,
            };
            assert!(
                !s.observe(owner, 0, Event::Ussi(ready))
                    .unwrap()
                    .ussi_evidence
            );
            s.boundary(owner, 0, 0).unwrap();
            let intent = s.prepare(owner, 1, 0, Request::Initiate("*00#")).unwrap();
            assert!(matches!(intent.action, Action::Cs(_)));
            s.check_dispatch(owner, 1, 0).unwrap();
            let receipt = Event::Dispatch {
                serial: 1,
                outcome: Outcome::Confirmed,
            };
            assert!(!s.observe(owner, 0, receipt).unwrap().ussi_evidence);
            let mut row = |sequence, kind| {
                let event = Event::Sec {
                    sequence,
                    stamp_ms: sequence,
                    kind,
                };
                s.observe(owner, u64::from(sequence) * MS, event).unwrap()
            };
            let first = row(1, refusal());
            assert!(first.ussi_evidence && first.completed.is_none());
            assert!(!row(2, Sec::Other).ussi_evidence);
            let second = row(
                3,
                if duplicate {
                    refusal()
                } else {
                    Sec::Indication(&[5, 15, 0])
                },
            );
            assert!(second.ussi_evidence);
            assert_eq!(
                second.completed.unwrap().result,
                Err(if duplicate {
                    Failure::Inconclusive
                } else {
                    Failure::Unsupported
                })
            );
            assert!(!row(4, Sec::Other).ussi_evidence);
            assert_eq!(s.ussi_selected(), !duplicate);
        }
    }
}
