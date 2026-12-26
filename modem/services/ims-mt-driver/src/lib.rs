//! Single-reader driver for incoming IMS voice. No I/O, ambient clock,
//! credentials, SIM-global state, or automatic re-dispatch after uncertainty.
#![forbid(unsafe_code)]

pub use a22x_ims_adapters::incoming::{AnswerPlacement, Report};
use a22x_ims_adapters::{cp, incoming, multi, sip, voice, worker::service::Voice};
pub use a22x_telephony::{backend::Outcome, subscription::Binding, Error};
use std::collections::VecDeque;
use std::sync::Arc;
pub mod observation;
use observation::{Observations, Reply, Sample, Timeline};

/// Construct from the owner's registration and one fresh per-dialog BYE
/// transaction. The owner executes each plan under the same binding. The
/// dialog probes (OPTIONS) take the CSeqs from bye_cseq on and the branches
/// after bye_branch; a later local BYE takes the next CSeq.
pub struct Config {
    pub incoming: incoming::Config,
    pub invite: String,
    pub profile: Arc<cp::Profile>,
    pub pc: u16,
    pub security_verify: String,
    pub bye_branch: u64,
    pub bye_cseq: u32,
}

pub enum Input<'a> {
    Tick,
    Packet(&'a str),
    Control { action: &'a Voice, rejected: bool },
    Complete { serial: u64, outcome: Outcome },
}

/// Every Plan, Packet or Handoff consumes its own serial. The reader completes
/// it exactly once under the original (binding, dialog, serial) tuple.
#[must_use]
pub enum Output {
    Plan {
        serial: u64,
        plan: cp::Plan,
    },
    Packet {
        serial: u64,
        answer: bool,
        text: String,
    },
    Unannounced,
    Report(Report),
    Handoff {
        serial: u64,
        value: Box<multi::Handoff>,
    },
    Idle(String),
    Failed {
        serial: u64,
        error: Error,
        uncertain: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Wait {
    Preparation,
    Configure,
    Media,
    OtherPlan,
    Packet(Reply),
    /// Response to an update of the answered session.
    Renewal,
    Bye {
        deadline_ns: u64,
    },
    Probe,
    Handoff,
}

// Incoming::phase advances when it creates intents, often before the
// packet and CP receipts that allow a report to reach the worker.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Publication {
    Pending,
    Visible,
    Released,
}

/// All queues and serials are local to this one registered dialog.
pub struct Driver {
    owner: Binding,
    dialog: u64,
    now: u64,
    serial: u64,
    waiting: Option<Wait>,
    activation: Option<cp::Plan>,
    call: incoming::Incoming,
    invite: String,
    profile: Arc<cp::Profile>,
    pc: u16,
    security_verify: String,
    bye_branch: u64,
    probe_branch: u64,
    intents: VecDeque<incoming::Intent>,
    packets: sip::Pending,
    // Preserve a matching CANCEL even if unrelated traffic filled the FIFO.
    cancel: Option<(String, Option<observation::Timing>)>,
    timeline: Timeline,
    observations: Option<Observations>,
    controls: VecDeque<incoming::Event<'static>>,
    stop: Option<incoming::Event<'static>>,
    publication: Publication,
    done: bool,
}

impl Driver {
    pub fn new(
        binding: Binding,
        dialog: u64,
        now_ns: u64,
        config: Config,
    ) -> Result<(Self, Vec<Output>), Error> {
        Self::new_timed(binding, dialog, now_ns, config, Sample::boot(now_ns))
    }

    /// Additional clock fields are observational only. The driver continues
    /// to use the owner's BOOTTIME parameter for every protocol decision.
    pub fn new_timed(
        binding: Binding,
        dialog: u64,
        now_ns: u64,
        config: Config,
        sample: Sample,
    ) -> Result<(Self, Vec<Output>), Error> {
        Self::create(
            binding,
            dialog,
            now_ns,
            config,
            sample,
            AnswerPlacement::OnAcceptance,
        )
    }

    /// Select how the terminating IMS endpoint publishes its SDP answer.
    /// Both policies keep QoS preconditions and non-reliable calls unchanged.
    pub fn with_placement(
        binding: Binding,
        dialog: u64,
        now_ns: u64,
        config: Config,
        placement: AnswerPlacement,
    ) -> Result<(Self, Vec<Output>), Error> {
        Self::create(
            binding,
            dialog,
            now_ns,
            config,
            Sample::boot(now_ns),
            placement,
        )
    }

    fn create(
        binding: Binding,
        dialog: u64,
        now_ns: u64,
        config: Config,
        sample: Sample,
        placement: AnswerPlacement,
    ) -> Result<(Self, Vec<Output>), Error> {
        if binding.generation == 0 || dialog == 0 || config.incoming.owner != binding {
            return Err(Error::Stale);
        }
        if config.pc == 0
            || config.bye_branch >= 1 << 48
            || config.bye_cseq >= 1 << 31
            || config.security_verify.is_empty()
            || config.security_verify.len() > sip::MAX_HEADER
            || config
                .security_verify
                .bytes()
                .any(|b| b.is_ascii_control() && b != b'\t')
        {
            return Err(Error::InvalidArgs);
        }
        let (mut call, intents) =
            incoming::Incoming::with_placement(config.incoming, now_ns, &config.invite, placement)?;
        call.first_cseq(config.bye_cseq)?;
        let mut driver = Self {
            owner: binding,
            dialog,
            now: now_ns,
            serial: 0,
            waiting: None,
            activation: None,
            publication: Publication::Pending,
            call,
            invite: config.invite,
            profile: config.profile,
            pc: config.pc,
            security_verify: config.security_verify,
            bye_branch: config.bye_branch,
            probe_branch: config.bye_branch,
            intents: intents.into(),
            packets: sip::Pending::default(),
            cancel: None,
            timeline: Timeline::new(sample),
            observations: None,
            controls: VecDeque::new(),
            stop: None,
            done: false,
        };
        let out = driver.dispatch()?;
        Ok((driver, out))
    }

    /// Interval of the RFC 5057 dialog probe; zero turns it off. Only the
    /// parity tests against the legacy Python, which never probed, use zero.
    pub fn probe_interval(&mut self, interval_ns: u64) {
        self.call.probe_interval(interval_ns);
    }

    /// Another caller, while this call still needs the line. A caller who
    /// arrives after its end waits for the last receipt and rings then.
    pub fn refuses(&self, call_id: &str) -> bool {
        !self.call.is_done()
            && sip::headers_with_compact(&self.invite, "Call-ID").next() != Some(call_id)
    }

    /// The peer holds this answered call. Read it after each step.
    pub fn peer_holds(&self) -> bool {
        self.call.peer_holds()
    }

    pub fn next_sdp_version(&self) -> u64 {
        self.call.session().sdp_ver
    }

    pub fn local_identity(&self) -> Option<&str> {
        let identity = self.call.local_identity();
        (!identity.is_empty()).then_some(identity)
    }

    /// The worker owns deadlines for dispatched operations. A pending
    /// dispatch must resolve before even a reliable SIP retransmission.
    pub fn deadline_ns(&self) -> Option<u64> {
        if self.done || self.waiting.is_some() {
            None
        } else {
            self.call.deadline_ns()
        }
    }

    pub fn done(&self) -> bool {
        self.done
    }

    /// Receive the summaries once, after all dialog outputs have been
    /// produced. This does not submit a packet, a plan or a log record.
    pub fn take_observations(&mut self) -> Option<Observations> {
        self.observations.take()
    }

    pub fn pending(&self) -> Option<u64> {
        self.waiting.map(|_| self.serial)
    }

    /// The dispatcher owns the single delivery timer. A pending BYE keeps
    /// its original two-second limit as later observations advance the clock.
    pub fn pending_release_deadline_ns(&self) -> Option<u64> {
        match self.waiting {
            Some(Wait::Bye { deadline_ns }) => Some(deadline_ns),
            _ => None,
        }
    }

    pub fn step(
        &mut self,
        binding: Binding,
        dialog: u64,
        now_ns: u64,
        event: Input<'_>,
    ) -> Result<Vec<Output>, Error> {
        self.step_timed(binding, dialog, now_ns, event, Sample::boot(now_ns))
    }

    pub fn step_timed(
        &mut self,
        binding: Binding,
        dialog: u64,
        now_ns: u64,
        event: Input<'_>,
        sample: Sample,
    ) -> Result<Vec<Output>, Error> {
        if binding != self.owner || dialog != self.dialog || now_ns < self.now || self.done {
            return Err(Error::Stale);
        }
        if let Input::Complete { serial, .. } = event {
            if self.pending() != Some(serial) {
                return Err(Error::Stale);
            }
        }
        self.now = now_ns;
        self.timeline.now = sample;
        match event {
            Input::Tick if self.waiting.is_none() => self.observe(incoming::Event::Tick)?,
            Input::Tick => {}
            Input::Packet(packet) => {
                if self.waiting.is_none() {
                    self.observe(incoming::Event::Request(packet))?;
                } else {
                    self.defer(packet)?;
                }
            }
            Input::Control { action, rejected } => {
                if self.waiting == Some(Wait::Handoff) {
                    return Err(Error::InProgress);
                }
                if let Some(event) = voice::incoming_control(action, rejected)? {
                    self.control(event)?;
                }
            }
            Input::Complete { outcome, .. } => {
                let wait = self.waiting.take().ok_or(Error::Stale)?;
                if outcome == Outcome::Unknown {
                    return Ok(self.failed(Error::Aborted, true));
                }
                let ok = outcome == Outcome::Confirmed;
                if matches!(wait, Wait::Packet(_))
                    && self.call.is_done()
                    && matches!(self.stop, Some(incoming::Event::SessionLost))
                {
                    // CANCEL finishes the dialog before its 200 is delivered.
                    // Never send a queued 487 on a lost registration. The
                    // dispatcher records any refusal against the original
                    // packet key. Keep only the outstanding local cleanup.
                    self.intents.retain(incoming::Intent::is_local_release);
                } else if !ok && matches!(wait, Wait::OtherPlan | Wait::Packet(_)) {
                    return Ok(self.failed(Error::Rejected, false));
                }
                if ok && !(wait == Wait::Packet(Reply::Trying) && self.call.is_done()) {
                    self.timeline.confirmed(wait);
                }
                if !self.preempt()? {
                    match wait {
                        Wait::Preparation => self.observe(incoming::Event::Prepared(ok))?,
                        Wait::Configure if ok => self.observe(incoming::Event::MediaConfigured)?,
                        Wait::Configure => {
                            self.activation = None;
                            self.observe(incoming::Event::MediaStarted(false))?;
                        }
                        Wait::Packet(Reply::Answer) if self.activation.is_some() => {
                            // Only a confirmed final response can release this exact
                            // single-use start. The CP deadline and fencing still apply.
                            let plan = self.activation.take().ok_or(Error::Stale)?;
                            return Ok(vec![Output::Plan {
                                serial: self.issue(Wait::Media)?,
                                plan,
                            }]);
                        }
                        Wait::Media => self.observe(incoming::Event::MediaStarted(ok))?,
                        Wait::Handoff => self.observe(incoming::Event::Handoff(ok))?,
                        // The dispatcher already records a known refusal on
                        // the original packet key. Continue only the queued
                        // local end, media release and list clear, as for a
                        // completed BYE. Unknown returned above is terminal.
                        Wait::Bye { .. } => {}
                        // A refused probe only waits for the next one.
                        Wait::Probe => {}
                        // The conversation does not depend on it. A final
                        // response goes out again until the peer's ACK.
                        Wait::Renewal => {}
                        Wait::Packet(_) | Wait::OtherPlan => {}
                    }
                }
            }
        }
        self.dispatch()
    }

    fn observe(&mut self, event: incoming::Event<'_>) -> Result<(), Error> {
        let candidate = match &event {
            incoming::Event::Request(packet) if packet.starts_with("CANCEL ") => Some(*packet),
            _ => None,
        };
        let talking = self.call.phase() == incoming::Phase::Talking;
        let intents = self.call.observe(self.owner, self.now, event)?;
        if let Some(packet) = candidate {
            if matches!(intents.first(), Some(incoming::Intent::Reply(reply)) if Reply::from_response(reply) == Reply::Cancel)
            {
                self.timeline.matched(&self.invite, packet, talking);
            }
        }
        self.intents.extend(intents);
        Ok(())
    }

    /// The last words of a service which can not finish this call: the BYE, or
    /// the refusal of a caller who still waits, and no command for the modem.
    /// Nobody waits for an answer. The driver is of no use afterwards.
    pub fn farewell(&mut self) -> Vec<String> {
        self.intents.clear();
        if self.call.is_done() || self.observe(incoming::Event::Quit).is_err() {
            return Vec::new();
        }
        let intents = std::mem::take(&mut self.intents);
        let seq = self.call.next_cseq();
        let words = intents.into_iter().filter_map(|intent| match intent {
            incoming::Intent::Reply(text) => Some(text.to_string()),
            incoming::Intent::Bye(bye) => bye
                .render(self.pc, self.bye_branch, seq, &self.security_verify)
                .ok(),
            _ => None,
        });
        words.collect()
    }

    fn defer(&mut self, packet: &str) -> Result<(), Error> {
        if packet.len() > sip::MAX_HEADER + 4 + sip::MAX_BODY {
            return Err(Error::TooMany);
        }
        // Reject bad framing at the call site, before consuming a later CP
        // receipt. An invalid queued CANCEL must never strand a media plan.
        if !packet.starts_with("SIP/2.0 ") {
            let mut vias = Vec::new();
            let req = a22x_ims_adapters::packet::request(packet, &mut vias, None)?;
            let (head, _) = packet.split_once("\r\n\r\n").ok_or(Error::Protocol)?;
            if head
                .bytes()
                .any(|b| b.is_ascii_control() && !matches!(b, b'\r' | b'\n' | b'\t'))
                || req.method.len() > 256
                || !req
                    .method
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".!%*_+~'-\x60".contains(&b))
            {
                return Err(Error::Protocol);
            }
            // The original transaction is already owned. Do not return an
            // INVITE retransmission to idle dispatch after ambiguous delivery.
            if req.method == "INVITE"
                && sip::transaction_key(packet) == sip::transaction_key(&self.invite)
            {
                return Ok(());
            }
            // Keep just one matching CANCEL outside the ordinary FIFO. This
            // also reserves room when unrelated requests fill every slot.
            if req.method == "CANCEL"
                && matches!(
                    self.call.phase(),
                    incoming::Phase::Preparing
                        | incoming::Phase::Early
                        | incoming::Phase::Ringing
                        | incoming::Phase::Starting
                )
                && sip::matches_cancel(&self.invite, packet)
            {
                self.cancel
                    .get_or_insert_with(|| (packet.to_owned(), self.timeline.now.timing));
                return Ok(());
            }
        }
        self.packets
            .defer(packet.to_owned())
            .map_err(|_| Error::TooMany)?;
        Ok(())
    }

    fn control(&mut self, event: incoming::Event<'static>) -> Result<(), Error> {
        use incoming::Event::*;
        if matches!(event, SessionLost | Quit) {
            // Service::stop and registration loss have already consumed the
            // worker dialog, including any terminal pipe notification.
            self.publication = Publication::Released;
            if !matches!(self.stop, Some(SessionLost)) {
                self.stop = Some(event);
            }
        } else if self.waiting.is_none() {
            self.observe(event)?;
        } else if !self.call.is_done() {
            if self.controls.len() >= sip::MAX_RECORDS {
                return Err(Error::TooMany);
            }
            self.controls.push_back(event);
        }
        Ok(())
    }

    /// Check already received traffic before the preparation/start verdict
    /// can create Ringing or OK. A matched CANCEL only changes that dialog.
    fn preempt(&mut self) -> Result<bool, Error> {
        if self.call.is_done() {
            return Ok(false);
        }
        if let Some(stop) = self.stop.take() {
            self.activation = None;
            self.intents.clear();
            self.observe(stop)?;
            return Ok(true);
        }
        if matches!(
            self.call.phase(),
            incoming::Phase::Talking | incoming::Phase::Handoff
        ) {
            return Ok(false);
        }
        if let Some((cancel, timing)) = self.cancel.take() {
            self.activation = None;
            self.intents.clear();
            self.timeline.now.timing = timing;
            self.observe(incoming::Event::Request(&cancel))?;
            return Ok(true);
        }
        if let Some(index) = self.controls.iter().position(|event| {
            matches!(
                event,
                incoming::Event::Hangup | incoming::Event::Busy | incoming::Event::Rejected
            )
        }) {
            let event = self.controls.remove(index).ok_or(Error::WrongState)?;
            self.intents.clear();
            self.observe(event)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// A response to an INVITE or UPDATE inside the answered dialog.
    fn renews(&self, reply: &str) -> bool {
        let seq = sip::header(reply, "CSeq");
        self.call.phase() == incoming::Phase::Talking
            && (seq.ends_with(" INVITE") || seq.ends_with(" UPDATE"))
            && seq != sip::header(&self.invite, "CSeq")
            && sip::headers_with_compact(reply, "Call-ID")
                .eq(sip::headers_with_compact(&self.invite, "Call-ID"))
    }

    fn issue(&mut self, wait: Wait) -> Result<u64, Error> {
        self.serial = self.serial.checked_add(1).ok_or(Error::TooMany)?;
        self.waiting = Some(wait);
        Ok(self.serial)
    }

    fn finish(&mut self, out: &mut Vec<Output>) {
        self.done = true;
        self.waiting = None;
        self.controls.clear();
        self.intents.clear();
        while let Some(packet) = self.packets.pop() {
            out.push(Output::Idle(packet));
        }
        if let Some((packet, _)) = self.cancel.take() {
            out.push(Output::Idle(packet));
        }
        self.observations =
            Some(std::mem::take(&mut self.timeline).finish(&self.invite, self.call.offer_flags()));
    }

    fn failed(&mut self, error: Error, uncertain: bool) -> Vec<Output> {
        let mut out = vec![Output::Failed {
            serial: self.serial,
            error,
            uncertain,
        }];
        // A known refusal retires the worker's dialog as well as this
        // driver. No new SIP or CP operation follows a failed submission.
        // Uncertain delivery must remain fenced for the owning dispatcher.
        if !uncertain {
            match self.publication {
                Publication::Pending => out.push(Output::Unannounced),
                Publication::Visible => {
                    let cause = self.intents.iter().find_map(|intent| match intent {
                        incoming::Intent::Report(Report::Ended(end)) => Some(*end),
                        _ => None,
                    });
                    out.push(Output::Report(Report::Ended(
                        cause.unwrap_or(incoming::End::Unavailable),
                    )));
                }
                Publication::Released => {}
            }
        }
        self.finish(&mut out);
        out
    }

    fn dispatch(&mut self) -> Result<Vec<Output>, Error> {
        use incoming::Intent;
        let mut out = Vec::new();
        while self.waiting.is_none() {
            self.preempt()?;
            let Some(intent) = self.intents.pop_front() else {
                if self.call.is_done() {
                    if self.publication == Publication::Pending {
                        out.push(Output::Unannounced);
                    }
                    self.finish(&mut out);
                    break;
                }
                if let Some(control) = self.controls.pop_front() {
                    self.observe(control)?;
                } else if let Some(packet) = self.packets.pop() {
                    self.observe(incoming::Event::Request(&packet))?;
                } else {
                    break;
                }
                continue;
            };
            match intent {
                Intent::Reply(text) => {
                    let wait = if self.renews(&text) {
                        Wait::Renewal
                    } else {
                        Wait::Packet(Reply::from_response(&text))
                    };
                    out.push(Output::Packet {
                        serial: self.issue(wait)?,
                        answer: true,
                        text: text.to_string(),
                    });
                }
                Intent::Bye(bye) => {
                    let serial = self.issue(Wait::Bye {
                        deadline_ns: self.now.saturating_add(incoming::Bye::TIMEOUT_NS),
                    })?;
                    // Above the CSeq of every probe already sent.
                    match bye.render(
                        self.pc,
                        self.bye_branch,
                        self.call.next_cseq(),
                        &self.security_verify,
                    ) {
                        Ok(text) => out.push(Output::Packet {
                            serial,
                            answer: false,
                            text,
                        }),
                        Err(error) => {
                            out.extend(self.failed(error, false));
                            break;
                        }
                    }
                }
                Intent::Probe(probe) => {
                    let serial = self.issue(Wait::Probe)?;
                    self.probe_branch = (self.probe_branch + 1) % (1 << 48);
                    match probe.render(self.pc, self.probe_branch, &self.security_verify) {
                        Ok(text) => out.push(Output::Packet {
                            serial,
                            answer: false,
                            text,
                        }),
                        Err(error) => {
                            out.extend(self.failed(error, false));
                            break;
                        }
                    }
                }
                Intent::Handoff(handoff) => out.push(Output::Handoff {
                    serial: self.issue(Wait::Handoff)?,
                    value: Box::new(voice::incoming_handoff(*handoff)),
                }),
                Intent::Report(report) => {
                    if self.publication != Publication::Released {
                        self.timeline.published(&report);
                        self.publication = match report {
                            Report::Incoming(_) | Report::Active => Publication::Visible,
                            Report::Ended(_) => Publication::Released,
                        };
                        out.push(Output::Report(report));
                    }
                }
                Intent::Idle(text) => out.push(Output::Idle(text)),
                Intent::Quit => {} // Already issued by the worker.
                plan => {
                    let wait = match plan {
                        Intent::Prepare => {
                            self.timeline.preparing();
                            Wait::Preparation
                        }
                        Intent::MediaStart(_) if self.call.phase() == incoming::Phase::Starting => {
                            Wait::Configure
                        }
                        Intent::MediaStart(_) => Wait::Media,
                        _ => Wait::OtherPlan,
                    };
                    match voice::incoming_plan(&plan, &self.profile, self.call.session().me) {
                        Ok(Some(plan)) if wait == Wait::Configure => {
                            let (configure, activation) =
                                plan.stage_answer().map_err(|_| Error::Protocol)?;
                            self.activation = Some(activation);
                            out.push(Output::Plan {
                                serial: self.issue(wait)?,
                                plan: configure,
                            });
                        }
                        Ok(Some(plan)) => out.push(Output::Plan {
                            serial: self.issue(wait)?,
                            plan,
                        }),
                        Err(_) if matches!(wait, Wait::Media | Wait::Configure) => {
                            self.observe(incoming::Event::MediaStarted(false))?
                        }
                        _ => {
                            self.issue(wait)?;
                            out.extend(self.failed(Error::Protocol, false));
                            break;
                        }
                    }
                }
            }
        }
        Ok(out)
    }
}
