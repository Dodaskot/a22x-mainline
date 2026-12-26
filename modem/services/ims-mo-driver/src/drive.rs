use super::*;
use a22x_ims_adapters::{packet, voice};
use mo::{Event, Intent, Phase};

impl Stop {
    fn merge(self, next: Self, flight: Kind) -> Self {
        use Stop::*;
        match (self, next) {
            (Lost, _) | (_, Lost) => Lost,
            // Quit already silenced the worker. It cannot shorten the
            // transaction window of a rejected reliable provisional.
            (Rejected, Quit) | (Quit, Rejected) if matches!(flight, Kind::List | Kind::Prack) => {
                Rejected
            }
            (Quit, _) | (_, Quit) => Quit,
            (Hangup, Hangup) => Hangup,
            (Rejected, Rejected) => Rejected,
            (Hangup, Rejected) | (Rejected, Hangup) => {
                // Before Permit a user cancellation suppresses fallback.
                // Once INVITE is issued, Service.outgoing latches rejection
                // of this dialog's identity even if hangup is also pending.
                if matches!(flight, Kind::Dialing | Kind::Prepare) {
                    Hangup
                } else {
                    Rejected
                }
            }
        }
    }
}

fn engine_error(e: mo::Error) -> Error {
    match e {
        mo::Error::TimeReversed => Error::Stale,
        mo::Error::UnexpectedEvent => Error::WrongState,
        mo::Error::InvalidSession => Error::InvalidArgs,
        mo::Error::InvalidMessage | mo::Error::MissingSdpAnswer => Error::Protocol,
        mo::Error::SequenceExhausted => Error::TooMany,
    }
}

impl Driver {
    pub(super) fn start(
        owner: Binding,
        dialog: u64,
        now: u64,
        config: Config,
        sdp_ver: u64,
    ) -> Result<(Self, Vec<Output>), Error> {
        if owner.generation == 0 || dialog == 0 {
            return Err(Error::InvalidArgs);
        }
        let Config {
            session,
            normalized,
            policy,
            multi,
            profile,
        } = config;
        let (mut call, mut initial) = voice::outgoing(now, normalized.as_deref(), policy, multi);
        let identity = session.identity.clone();
        let sdp = incoming_sdp::Session {
            me: session.me,
            sdp_id: session.sdp_id,
            sdp_ver,
        };
        if call.phase() == Phase::WaitingForSession {
            if session.rtp_port != cp::RTP {
                return Err(Error::InvalidArgs);
            }
            initial.extend(
                call.observe(now, Event::Ready(session))
                    .map_err(engine_error)?,
            );
        }
        let mut driver = Self {
            owner,
            dialog,
            now,
            call,
            identity,
            profile,
            sdp,
            queue: initial.into(),
            flight: None,
            serial: 0,
            awaiting_permit: false,
            prepared_again: false,
            stopped: None,
            quiet: false,
            retired: false,
            closed: false,
            unpublished: None,
            last_offer: None,
            local_sdp: None,
        };
        let mut out = Vec::new();
        driver.drain(&mut out)?;
        Ok((driver, out))
    }

    pub(super) fn advance(&mut self, now: u64, input: Input<'_>) -> Result<Vec<Output>, Error> {
        // Invalid receipts cannot consume a flight, move its clock or grant permission.
        match &input {
            Input::Complete { serial, .. } if self.pending() != Some(*serial) => {
                return Err(Error::Stale)
            }
            Input::Permit(_) if !self.awaiting_permit => return Err(Error::Stale),
            Input::Packet(_) | Input::HangupWithResponse(_) if self.flight.is_some() => {
                return Err(Error::InProgress)
            }
            Input::HangupWithResponse(_) if self.call.phase() != Phase::Inviting => {
                return Err(Error::WrongState)
            }
            _ => {}
        }
        self.now = now;
        self.unpublished = None;
        let mut out = Vec::new();
        match input {
            Input::Tick if self.flight.is_some() || self.awaiting_permit => {}
            Input::Tick => self.observe(Event::Tick)?,
            Input::Packet(text) => self.receive(text, &mut out)?,
            Input::HangupWithResponse(text) => {
                let mut routes = Vec::new();
                match packet::response(text, &mut routes) {
                    Ok(response) => self.observe(Event::HangupWithResponse(response))?,
                    Err(_) => self.stop(Stop::Hangup)?,
                }
            }
            Input::Permit(granted) => {
                self.awaiting_permit = false;
                // The worker has marked its dialog as invited only on Permit.
                // Until then even the INVITE transaction clock has not started.
                self.observe(if granted {
                    Event::Prepared(true)
                } else {
                    Event::Hangup
                })?;
            }
            Input::Complete { outcome, .. } => self.complete(outcome, &mut out)?,
            Input::Control { action, rejected } => {
                let stop = match voice::outgoing_control(action, rejected)? {
                    Some(Event::Hangup) => Stop::Hangup,
                    Some(Event::Quit) => Stop::Quit,
                    Some(Event::SessionLost) => Stop::Lost,
                    Some(Event::Rejected) => Stop::Rejected,
                    None => return Ok(out),
                    _ => return Err(Error::WrongState),
                };
                self.quiet |= matches!(stop, Stop::Quit | Stop::Lost);
                if let Some(flight) = self.flight {
                    // A control message cannot un-send an issued operation.
                    self.stopped =
                        Some(self.stopped.map_or(stop, |prior| prior.merge(stop, flight)));
                } else {
                    self.stop(stop)?;
                }
            }
        }
        self.drain(&mut out)?;
        Ok(out)
    }

    fn observe(&mut self, event: Event<'_>) -> Result<(), Error> {
        let actions = self.call.observe(self.now, event).map_err(engine_error)?;
        self.queue.extend(actions);
        Ok(())
    }

    /// The last words of a service which can not finish this call: the BYE or
    /// the CANCEL, as for a hangup, and no command for the modem. Nobody
    /// waits for an answer. The driver is of no use afterwards.
    pub fn farewell(&mut self) -> Vec<String> {
        self.queue.clear();
        if self.call.phase() == Phase::Detached || self.observe(Event::Quit).is_err() {
            return Vec::new();
        }
        let sends = self.queue.drain(..).filter_map(|intent| match intent {
            Intent::Send(text) => Some(text.to_string()),
            _ => None,
        });
        sends.collect()
    }

    fn stop(&mut self, stop: Stop) -> Result<(), Error> {
        self.awaiting_permit = false;
        match self.call.phase() {
            Phase::Done | Phase::Delegated => return Ok(()),
            Phase::Detached => {
                if matches!(stop, Stop::Lost | Stop::Quit) {
                    self.observe(Event::SessionLost)?;
                }
                return Ok(());
            }
            _ => {}
        }
        // Unissued setup, progress or handoff work cannot run after a stop.
        self.queue.clear();
        self.observe(match stop {
            Stop::Hangup => Event::Hangup,
            Stop::Quit => Event::Quit,
            Stop::Rejected => Event::Rejected,
            Stop::Lost => Event::SessionLost,
        })
    }

    fn complete(&mut self, outcome: Outcome, out: &mut Vec<Output>) -> Result<(), Error> {
        let kind = self.flight.take().ok_or(Error::Stale)?;
        if outcome == Outcome::Unknown {
            // Neither media nor dialog ownership can be inferred. Recovery belongs
            // to the supervisor. Do not retry, report fallback or start cleanup.
            self.queue.clear();
            self.closed = true;
            out.push(Output::Failed {
                serial: self.serial,
                error: Error::Aborted,
                uncertain: true,
            });
            return Ok(());
        }
        let accepted = outcome == Outcome::Confirmed;
        if kind == Kind::InitialAck {
            // StartMedia is still queued behind this exact ACK. A refusal
            // follows FailedBeforeMedia below even if a stop also arrived.
            if let Some(stop) = self.stopped.take().filter(|_| accepted) {
                self.queue.clear();
                return self.observe(Event::StopBeforeMedia(match stop {
                    Stop::Hangup | Stop::Quit => mo::End::Local,
                    Stop::Rejected => mo::End::Rejected,
                    Stop::Lost => mo::End::SessionLost,
                }));
            }
        }
        if kind == Kind::Handoff {
            self.observe(Event::Handoff(accepted))?;
        }
        if kind == Kind::List
            && self.call.phase() == Phase::Inviting
            && matches!(
                self.stopped,
                Some(Stop::Hangup | Stop::Rejected | Stop::Quit)
            )
            && matches!(
                self.queue.front(),
                Some(Intent::Report(mo::Report::Ringing))
            )
            && matches!(self.queue.get(1), Some(Intent::Send(bytes)) if bytes.starts_with("PRACK "))
        {
            // A reliable 180 queued its PRACK behind the CP list update.
            // Suppress stale ringing, but consume the PRACK receipt before
            // applying the latched stop and starting the CANCEL deadline.
            if accepted {
                self.queue.pop_front();
                return Ok(());
            }
            self.stopped = None;
        }
        if kind == Kind::Prack
            && (!accepted || self.call.cancel_behind_prack())
            && self.stopped != Some(Stop::Lost)
        {
            // A stop cannot hide a refused PRACK. If rejection preceded
            // the response, its CANCEL is already queued by the dialog.
            self.stopped = None;
            if accepted {
                self.call
                    .begin_queued_cancel(self.now)
                    .map_err(engine_error)?;
            }
        }
        if kind == Kind::Release && self.stopped != Some(Stop::Lost) {
            // BYE already owns the reason and deadline. A second stop must
            // not consume its receipt: a known refusal ends the wait now.
            // Quit has already suppressed publication. Session loss still
            // closes the dialog through the normal owner-loss path.
            self.stopped = None;
        }
        if kind == Kind::Packet && !accepted && self.stopped.is_none() && self.call.invite_only() {
            // One refused request is no loss of the registration.
            self.observe(Event::InviteNotSent)?;
            out.push(Output::Failed {
                serial: self.serial,
                error: Error::Rejected,
                uncertain: false,
            });
            return Ok(());
        }
        if let Some(stop) = self.stopped.take() {
            if !matches!(
                self.call.phase(),
                Phase::Done | Phase::Detached | Phase::Delegated
            ) {
                return self.stop(stop);
            }
            self.stop(stop)?;
        }
        match kind {
            Kind::Prepare if accepted => {
                self.awaiting_permit = true;
                out.push(Output::Inviting);
            }
            Kind::Media => self.observe(Event::MediaStarted(accepted))?,
            // Nothing has left for the network. Take back what the modem did
            // accept and ask it once more.
            Kind::Prepare
                if self.call.phase() == Phase::Preparing
                    && !std::mem::replace(&mut self.prepared_again, true) =>
            {
                self.queue.push_front(Intent::Prepare);
                self.queue.push_front(Intent::DisableVoice);
                out.push(Output::Failed {
                    serial: self.serial,
                    error: Error::Rejected,
                    uncertain: false,
                });
            }
            Kind::Prepare
            | Kind::Dialing
            | Kind::InitialAck
            | Kind::Packet
            | Kind::Prack
            | Kind::Release
            | Kind::List
                if !accepted =>
            {
                // A rejected CP command is not registration loss. Only an
                // explicit unavailable binding can justify CS fallback.
                // A failed terminal ACK or BYE reply cannot erase an already
                // observed final result or a queued teardown.
                if !matches!(self.call.phase(), Phase::Done | Phase::Detached) {
                    self.queue.clear();
                    self.observe(if kind == Kind::InitialAck {
                        Event::FailedBeforeMedia
                    } else if self.call.phase() == Phase::Preparing {
                        // There is no INVITE yet, not even its text, so the
                        // registration is sound and stays. A stop of the user
                        // came first above.
                        Event::Prepared(false)
                    } else {
                        Event::Failed
                    })?;
                }
                out.push(Output::Failed {
                    serial: self.serial,
                    error: Error::Rejected,
                    uncertain: false,
                });
            }
            // A failed 481 for a different dialog must not release this
            // call. An unknown delivery was already handled above.
            // The same holds for the answer to an update of this session.
            Kind::ForeignReply | Kind::Cleanup if !accepted => {
                out.push(Output::Failed {
                    serial: self.serial,
                    error: Error::Rejected,
                    uncertain: false,
                });
            }
            _ => {}
        }
        Ok(())
    }

    fn receive(&mut self, text: &str, out: &mut Vec<Output>) -> Result<(), Error> {
        let mut headers = Vec::new();
        if text.starts_with("SIP/2.0 ") {
            let response = packet::response(text, &mut headers)?;
            return self.observe(Event::Response(response));
        }

        // The same bytes again belong to the same transaction.
        let cached = self
            .last_offer
            .as_ref()
            .filter(|(raw, _)| &**raw == text)
            .map(|(_, answer)| answer.clone());
        let mut answer = None;
        let phase = self.call.phase();
        let mut request = if phase == Phase::Active && text.starts_with("BYE ") {
            packet::active_bye(text, &mut headers)?
        } else {
            packet::request(text, &mut headers, None)?
        };
        if !matches!(phase, Phase::Inviting | Phase::Active) {
            out.push(Output::Idle(text.to_owned()));
            return Ok(());
        }

        let matched = self.call.matches_dialog(&request);
        let offer = !request.body.is_empty() && self.call.accepts_offer(&request);
        // An INVITE without an offer asks for ours, e.g. to refresh or resume.
        let asked = phase == Phase::Active
            && request.method == "INVITE"
            && request.body.is_empty()
            && matched;
        let mut staged = incoming_sdp::Session {
            me: self.sdp.me,
            sdp_id: self.sdp.sdp_id,
            sdp_ver: self.sdp.sdp_ver,
        };
        if offer || asked {
            if let Some(cached) = &cached {
                request.answer_sdp = Some(cached);
            } else {
                let local = self.local_sdp.as_deref();
                let result = if asked {
                    incoming_sdp::offer_again(
                        &mut staged,
                        local.unwrap_or_else(|| self.call.local_sdp()),
                    )
                } else if let Some(media) = self.call.media_body().filter(|_| matched) {
                    incoming_sdp::answer_update(&mut staged, request.body, media)
                } else {
                    incoming_sdp::answer_sdp(&mut staged, request.body, true)
                };
                answer = match result {
                    Ok(value) => Some(value),
                    // Nothing changed. The conversation continues as it was.
                    Err(_) => return self.observe(Event::Unacceptable(request)),
                };
                request.answer_sdp = answer.as_deref();
            }
        }
        let actions = self
            .call
            .observe(self.now, Event::Request(request))
            .map_err(engine_error)?;
        for action in actions {
            match action {
                Intent::OtherRequest => out.push(Output::Idle(text.to_owned())),
                Intent::Reply(ref reply)
                    if reply.starts_with("SIP/2.0 200 ") && answer.is_some() =>
                {
                    // One accepted offer keeps a stable SDP version across duplicates.
                    self.sdp.sdp_ver = staged.sdp_ver;
                    if matched {
                        self.local_sdp = answer.as_deref().map(Into::into);
                    }
                    self.last_offer = answer.take().map(|s| (text.into(), s.into_boxed_str()));
                    self.queue.push_back(action);
                }
                _ => self.queue.push_back(action),
            }
        }
        Ok(())
    }

    fn issue(&mut self, kind: Kind) -> Result<u64, Error> {
        debug_assert!(self.flight.is_none() && !self.awaiting_permit);
        self.serial = self.serial.checked_add(1).ok_or(Error::TooMany)?;
        self.flight = Some(kind);
        Ok(self.serial)
    }

    fn drain(&mut self, out: &mut Vec<Output>) -> Result<(), Error> {
        while self.flight.is_none() && !self.awaiting_permit && !self.closed {
            let Some(action) = self.queue.pop_front() else {
                break;
            };
            match action {
                Intent::Report(report) => {
                    if !self.quiet {
                        if report == mo::Report::Active {
                            self.call.active_reported(self.now).map_err(engine_error)?;
                        }
                        self.unpublished = Some(report);
                        out.push(Output::Report(report));
                    }
                }
                Intent::Send(text) => {
                    let kind = match self.call.phase() {
                        Phase::Inviting if text.starts_with("PRACK ") => Kind::Prack,
                        Phase::StartingMedia if text.starts_with("ACK ") => Kind::InitialAck,
                        Phase::Releasing if text.starts_with("BYE ") => Kind::Release,
                        _ => Kind::Packet,
                    };
                    out.push(Output::Packet {
                        serial: self.issue(kind)?,
                        answer: false,
                        text: text.to_string(),
                    });
                }
                Intent::Reply(text) => {
                    let seq = text.lines().find_map(|l| l.strip_prefix("CSeq: "));
                    let update = matches!(self.call.phase(), Phase::Active | Phase::StartingMedia)
                        && seq.is_some_and(|s| s.ends_with(" INVITE") || s.ends_with(" UPDATE"));
                    let kind = if update || text.starts_with("SIP/2.0 481 ") {
                        Kind::ForeignReply
                    } else {
                        Kind::Packet
                    };
                    out.push(Output::Packet {
                        serial: self.issue(kind)?,
                        answer: true,
                        text,
                    });
                }
                Intent::Handoff(handoff) => out.push(Output::Handoff {
                    serial: self.issue(Kind::Handoff)?,
                    value: Box::new(voice::outgoing_handoff(*handoff)),
                }),
                _ => {
                    let kind = match action {
                        Intent::CallList(mo::CallState::Dialing) => Kind::Dialing,
                        Intent::Prepare => Kind::Prepare,
                        Intent::StartMedia { .. } => Kind::Media,
                        Intent::CallList(mo::CallState::Clear)
                        | Intent::StopMedia
                        | Intent::DisableVoice
                        | Intent::EndVoice => Kind::Cleanup,
                        Intent::CallList(_) => Kind::List,
                        _ => return Err(Error::WrongState),
                    };
                    match voice::outgoing_plan(
                        &action,
                        self.call.number(),
                        &self.profile,
                        self.sdp.me,
                    ) {
                        Ok(Some(plan)) => out.push(Output::Plan {
                            serial: self.issue(kind)?,
                            plan,
                        }),
                        Err(
                            cp::Error::InvalidSdp
                            | cp::Error::UnsupportedTransport
                            | cp::Error::UnsupportedCodec
                            | cp::Error::UnsupportedMode,
                        ) if kind == Kind::Media => self.observe(Event::InvalidMedia)?,
                        Err(_) if kind == Kind::Media => {
                            self.observe(Event::MediaStarted(false))?
                        }
                        _ => return Err(Error::Protocol),
                    }
                }
            }
        }
        Ok(())
    }
}
