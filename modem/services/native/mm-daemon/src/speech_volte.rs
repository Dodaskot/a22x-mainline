//! Bind a fresh LTE observation, an MM Start and its exact pipe receipt.
//! The IMS worker owns progress and the voice service owns the call object.
//! Neither a terminal worker event nor a usable CS lane grants permission.
use super::*;
#[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
use {a22x_ims_live_ports as live, a22x_profile_service::Home, std::sync::Arc};

/// Keep the same public plan and exact HOME as the outgoing adapter.
/// A separate usable circuit observation belongs to this MM turn only.
#[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
struct Offer {
    plan: Arc<live::DialPlan>,
    home: Home,
    circuit: Option<(Binding, Id)>,
    // Initially gated by media installation. Number validation can only
    // narrow this one offer, never restore it.
    ims_eligible: bool,
}

/// One observation for a new outgoing call. This contains no address or
/// number. An existing dialog can still end after radio or lease loss.
#[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
pub(super) struct Start {
    owner: Binding,
    worker: u64,
    registration: u64,
    sampled_ns: u64,
    until_ns: u64,
    offer: Offer,
}

#[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
impl Start {
    #[cfg(test)]
    fn new(
        owner: Binding,
        worker: u64,
        registration: Option<u64>,
        radio: Option<(Binding, u32)>,
        sampled_ns: u64,
        until_ns: u64,
    ) -> Option<Self> {
        Self::observed(
            owner,
            worker,
            registration,
            radio,
            sampled_ns,
            until_ns,
            start_tests::offer(true),
        )
    }

    fn observed(
        owner: Binding,
        worker: u64,
        registration: Option<u64>,
        radio: Option<(Binding, u32)>,
        sampled_ns: u64,
        until_ns: u64,
        offer: Offer,
    ) -> Option<Self> {
        let registration = registration.filter(|n| *n != 0)?;
        (owner.generation != 0
            && worker != 0
            && radio == Some((owner, 33))
            && sampled_ns != 0
            && sampled_ns < until_ns)
            .then_some(Self {
                owner,
                worker,
                registration,
                sampled_ns,
                until_ns,
                offer,
            })
    }

    /// The registration is still there, but the cell which carried it is
    /// not. This one can only become the circuit call of exactly this draft.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn older(
        (owner, worker, registration): (Binding, u64, Option<u64>),
        sampled: std::ops::Range<u64>,
        (home, plan): (Home, &Arc<live::DialPlan>),
        draft: (Binding, Id),
    ) -> Option<Self> {
        let registration = registration.filter(|n| *n != 0)?;
        (owner.generation != 0
            && worker != 0
            && draft.0 == owner
            && sampled.start != 0
            && !sampled.is_empty())
        .then(|| Self {
            owner,
            worker,
            registration,
            sampled_ns: sampled.start,
            until_ns: sampled.end,
            offer: Offer {
                plan: Arc::clone(plan),
                home,
                circuit: Some(draft),
                ims_eligible: false,
            },
        })
    }

    pub(super) fn live(&self, now: u64) -> Result<()> {
        if now < self.sampled_ns || !self.offer.plan.current() {
            return Err(Error::Stale);
        }
        if now >= self.until_ns {
            return Err(Error::Timeout);
        }
        Ok(())
    }

    fn check(
        &self,
        owner: Binding,
        worker: u64,
        registration: Option<u64>,
        now: u64,
    ) -> Result<()> {
        if (self.owner, self.worker, Some(self.registration)) != (owner, worker, registration) {
            return Err(Error::Stale);
        }
        self.live(now)
    }

    /// D18 leaves short codes and unrecognized national numbers to ordinary
    /// dialing. Never change the draft number or retain the formatted output.
    fn check_destination(
        &mut self,
        number: &str,
        format: impl FnOnce(&str, &str) -> Option<String>,
    ) -> Result<()> {
        let plan = &self.offer.plan;
        if !plan.current() {
            return Err(Error::Stale);
        }
        self.offer.ims_eligible = self.offer.ims_eligible
            && plan
                .full_number_for_home_with(number, self.offer.home.as_str(), format)
                .is_some();
        if !plan.current() {
            return Err(Error::Stale);
        }
        Ok(())
    }

    /// A definitive local refusal can leave this draft to the initial CS
    /// path. Never convert a lost receipt into a second attempt.
    fn select(
        &self,
        voice: &mut calls::Service,
        ready: ims_adapter::Readiness,
        lane: bool,
        cs: bool,
        id: Id,
    ) -> Result<()> {
        if !ready.worker
            || !ready.registered
            || !ready.voice
            || !voice.ims_start_ready(self.owner)?
            || voice.owns_ims()
            || voice.uncertain().is_some()
            || voice.cs().uncertain().is_some()
        {
            return Err(Error::InProgress);
        }
        if self.offer.ims_eligible {
            return Ok(());
        }
        if !lane || self.offer.circuit != Some((self.owner, id)) {
            return Err(Error::InProgress);
        }
        voice.refresh_worker(self.owner, self.worker, cs, ready.registered, false)
    }

    pub(super) fn take(
        pending: &mut Option<Self>,
        owner: Binding,
        worker: u64,
        registration: Option<u64>,
        now: u64,
    ) -> Result<Self> {
        let start = pending.take().ok_or(Error::InProgress)?;
        start.check(owner, worker, registration, now)?;
        if !start.offer.ims_eligible {
            return Err(Error::InProgress);
        }
        Ok(start)
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
impl Work {
    /// Only a live, unattempted draft warrants the extra CS witness.
    pub(crate) fn volte_draft(&self, b: &Backend, owner: Binding) -> Option<(Binding, Id)> {
        let id = self.voice.current_call(b, owner).ok()??;
        let object = b.object(id).ok()?;
        (object.owner == owner
            && object.direction == a22x_telephony::backend::Direction::Outgoing
            && matches!(object.state, State::Call(CallState::Draft, _))
            && !self.voice.pending(id)
            && !self.call_pending(owner, id)
            && b.unresolved().is_none())
        .then_some((owner, id))
    }

    /// The registered line whose draft goes to an emergency number. It uses
    /// the circuit path, whether or not that domain is registered now.
    pub(crate) fn emergency_line(&self, b: &Backend, owner: Binding) -> Option<Binding> {
        let (owner, id) = self.volte_draft(b, owner)?;
        (b.line(owner.slot).state.registered()
            && voice::wire::emergency(&b.object(id).ok()?.number, true))
        .then_some(owner)
    }

    pub(crate) fn volte_clear(&mut self) {
        self.ims_voice.2 = [None, None];
    }
    pub(crate) fn volte_clear_line(&mut self, slot: a22x_ims_runtime::Slot) {
        self.ims_voice.2[slot as usize] = None;
    }

    fn volte_free(&self, p: super::super::ims_work::Process) -> bool {
        p.registered
            && p.accepts(p.owner, p.worker)
            && self.ims.worker_epoch(p.owner) == Some(p.worker)
            && self.ims.registration_epoch(p.owner) == p.registration
            && self.ims.readiness(p.owner).voice
            && self.ims_voice.idle()
            && !self.ims.voice_busy()
            && !self.voice.owns_ims()
    }

    /// The draft which the circuit domain of an older network can take now,
    /// although the client of the lost LTE is still there. An emergency
    /// number is one like any other here: only the wait is gone, and it
    /// leaves as the same dial as before.
    pub(crate) fn volte_older_draft(
        &self,
        b: &Backend,
        owner: Binding,
        circuit: Option<Binding>,
        access: u32,
    ) -> Option<(Binding, Id)> {
        use a22x_radio_core::access::{LTE, NR};
        let older = access != 0 && access & (LTE | NR) == 0;
        let owner = circuit.filter(|&line| older && line == owner)?;
        self.volte_draft(b, owner)
    }

    pub(crate) fn volte_unanswered(&self, b: &Backend, owner: Binding) -> Option<Id> {
        self.voice.unanswered(b, owner)
    }

    pub(crate) fn volte_expect_retry(&mut self, owner: Binding, call: Option<Id>) {
        self.voice.expect_retry(owner, call);
    }

    pub(crate) fn volte_older(
        &mut self,
        p: super::super::ims_work::Process,
        sampled: std::ops::Range<u64>,
        numbering: (Home, &Arc<live::DialPlan>),
        draft: (Binding, Id),
    ) {
        self.volte_clear_line(p.owner.slot);
        if self.volte_free(p) {
            let line = (p.owner, p.worker, p.registration);
            self.ims_voice.2[p.owner.slot as usize] = Start::older(line, sampled, numbering, draft);
        }
    }

    pub(crate) fn volte_sample(
        &mut self,
        p: super::super::ims_work::Process,
        radio: Option<(Binding, u32)>,
        sampled: std::ops::Range<u64>,
        media_installed: bool,
        numbering: (Home, &Arc<live::DialPlan>),
        circuit: Option<(Binding, Id)>,
    ) {
        self.volte_clear_line(p.owner.slot);
        if self.volte_free(p) {
            self.ims_voice.2[p.owner.slot as usize] = Start::observed(
                p.owner,
                p.worker,
                p.registration,
                radio,
                sampled.start,
                sampled.end,
                Offer {
                    plan: Arc::clone(numbering.1),
                    home: numbering.0,
                    circuit,
                    // The second try of a call has one way only.
                    ims_eligible: media_installed
                        && self.redial.is_none_or(|(line, _)| line != p.owner),
                },
            );
        }
    }

    /// No modem write may be open beside the first circuit dial. The audio
    /// lease of the draft that is being dialed is not one.
    pub(crate) fn circuit_journal(&self, owner: Binding) -> Result<()> {
        let lease = self.audio.as_ref().and_then(|a| a.lease(owner));
        self.io
            .as_ref()
            .ok_or(Error::Unsupported)?
            .journal_idle_beside(owner, lease)
    }

    /// Only a new draft with a privately and publicly registered worker
    /// reaches this check. Absence of IMS leaves normal CS routing intact.
    pub(super) fn volte_start(
        &mut self,
        owner: Binding,
        cs: bool,
        object: &a22x_telephony::backend::Object,
        now: u64,
    ) -> Result<()> {
        if object.owner != owner {
            return Err(Error::Stale);
        }
        self.start_stage = "IMS line in use";
        if !self.ims_voice.idle() || self.ims.voice_busy() {
            return Err(Error::InProgress);
        }
        self.start_stage = "no line sample";
        let mut start = self.ims_voice.2[owner.slot as usize]
            .take()
            .ok_or(Error::InProgress)?;
        self.start_stage = "old line sample";
        start.check(
            owner,
            self.ims.worker_epoch(owner).ok_or(Error::Stale)?,
            self.ims.registration_epoch(owner),
            now,
        )?;
        start.check_destination(&object.number, live::normalize_national)?;
        self.start_stage = "IMS route";
        if !start.offer.ims_eligible {
            self.start_stage = "circuit route";
            if self.call.is_some() || self.active.is_some() || !self.ims_journal.idle() {
                return Err(Error::InProgress);
            }
            self.circuit_journal(owner)?;
        }
        let checked = boottime()?;
        if checked < now {
            return Err(Error::Stale);
        }
        start.live(checked)?;
        // Without the circuit domain only an emergency number goes on.
        let lane = cs || voice::wire::emergency(&object.number, true);
        let ready = self.ims.readiness(owner);
        start.select(&mut self.voice, ready, lane, cs, object.id)?;
        if start.offer.ims_eligible {
            self.ims_voice.2[owner.slot as usize] = Some(start);
        }
        Ok(())
    }
}

impl ImsSession {
    /// Check the durable opening, even after the caller received its reply.
    /// A taken Start with a lost result must never become another dial.
    fn check_start(self, candidate: calls::Candidate, epoch: u64) -> Result<()> {
        if self.outgoing(candidate.binding, epoch, candidate.serial)? != candidate.id {
            return Err(Error::Stale);
        }
        Ok(())
    }

    pub(super) fn outgoing(self, owner: Binding, epoch: u64, dial: u64) -> Result<Id> {
        if epoch == 0
            || dial == 0
            || owner.generation == 0
            || (self.owner, self.epoch, self.dial) != (owner, epoch, Some(dial))
            || !self
                .opening
                .is_some_and(|a| a.owner == owner && a.matches_serial(dial))
        {
            return Err(Error::Stale);
        }
        self.id.ok_or(Error::Stale)
    }

    /// The caller records a closing attempt only after submit. Keep the
    /// opening until the original terminal notice, including after Delete.
    pub(super) fn volte_hangup(self, serial: u64) -> Result<()> {
        let start = self.opening.ok_or(Error::Stale)?;
        if start.owner != self.owner
            || start.tag == 0
            || self
                .dial
                .is_some_and(|dial| serial <= dial || !start.matches_serial(dial))
        {
            return Err(Error::Stale);
        }
        Ok(())
    }
}

/// A separately admitted owner must reserve its journal and select audio
/// before entering the one allowed handoff. No transport is installed here.
/// The number is borrowed from the original call only for this invocation.
pub(super) trait Transfer {
    /// Return a fresh BOOTTIME stamp after reservation. An error is a
    /// definite pre-handoff refusal with no reservation left behind.
    fn reserve_audio(&mut self, token: calls::Token) -> Result<u64>;
    fn submit(&mut self, token: calls::Token, number: &str) -> Outcome;
    fn finish(&mut self, token: calls::Token, outcome: Outcome) -> Result<()>;
}

#[derive(Clone, Copy)]
struct Route {
    epoch: u64,
    observed_ns: u64,
    enabled: bool,
    cs: bool,
    uncertain: bool,
}

impl Route {
    fn resolve(
        self,
        b: &mut Backend,
        service: &mut calls::Service,
        session: ImsSession,
        candidate: calls::Candidate,
        serial: u64,
        transfer: Option<&mut dyn Transfer>,
    ) -> Result<calls::Update<'static>> {
        session.check_start(candidate, self.epoch)?;
        let now = self.observed_ns;
        let owner = candidate.binding;
        let line = b.line(owner.slot);
        if line.owner != owner || serial <= candidate.serial {
            return Err(Error::Stale);
        }
        let object = b.object(candidate.id)?;
        if object.owner != owner || object.direction != a22x_telephony::backend::Direction::Outgoing
        {
            return Err(Error::Stale);
        }
        let allowed = transfer.is_some()
            && self.cs
            && self.enabled
            && !self.uncertain
            && session.closing.is_none()
            && service.uncertain().is_none()
            && line.state.unlocked()
            && line.state.registered()
            && matches!(object.state, State::Call(CallState::Dialing, _));
        // prepare consumes the matching one-time offer even on refusal.
        let mut update = service.prepare(
            b,
            owner,
            serial,
            now,
            calls::Request::Fallback { candidate, allowed },
        )?;
        if let Some(intent) = update.intent.take() {
            let calls::Intent::CsFallback(token) = intent else {
                return Err(Error::Protocol);
            };
            if !allowed
                || token.binding != owner
                || token.serial != serial
                || token.operation != calls::Operation::Fallback(candidate)
                || update.reply.is_some()
            {
                return Err(Error::Protocol);
            }
            let port = transfer.ok_or(Error::Protocol)?;
            let reserved = port.reserve_audio(token);
            let stamp = reserved.unwrap_or(now).max(now);
            let outcome = if reserved.is_ok_and(|at| at >= now) {
                match crate::api::per_sim::fallback_dial(b, service, candidate, token, stamp) {
                    Ok(number) => port.submit(token, number),
                    Err(_) => Outcome::Rejected,
                }
            } else {
                Outcome::Rejected
            };
            let failed = reserved.is_ok() && port.finish(token, outcome).is_err();
            let outcome = if failed && outcome == Outcome::Confirmed {
                Outcome::Unknown
            } else {
                outcome
            };
            update = service.observe(b, owner, stamp, calls::Event::Handoff { token, outcome })?;
            if failed {
                return Err(Error::Aborted);
            }
        }
        // This is an internal serial. The original Start already has a reply.
        let reply = update.reply.take().ok_or(Error::Protocol)?;
        if (reply.binding, reply.serial) != (owner, serial) {
            return Err(Error::Protocol);
        }
        match reply.result {
            Ok(()) | Err(Error::Rejected) => Ok(update),
            // Reservation expired before take_fallback could hand off. The
            // offer is consumed and the failed call still needs publication.
            Err(Error::Timeout) if service.uncertain().is_none() => Ok(update),
            Err(error) => Err(error),
        }
    }
}

impl Work {
    pub(super) fn volte_fallback(
        &mut self,
        b: &mut Backend,
        candidate: calls::Candidate,
        epoch: u64,
        cs: bool,
        transfer: Option<&mut dyn Transfer>,
    ) -> Result<()> {
        self.check_outgoing_generation(b)?;
        let owner = candidate.binding;
        let session = self.ims_voice.0[owner.slot as usize].ok_or(Error::Stale)?;
        if self.ims.worker_epoch(owner) != Some(epoch) {
            return Err(Error::Stale);
        }
        let route = Route {
            epoch,
            observed_ns: boottime()?,
            enabled: self.ims.readiness(owner).worker && self.switch.is_none(),
            cs,
            uncertain: self.ims.uncertain(owner.slot).is_some(),
        };
        // Start deliberately suppresses speculative CS. Sample its current
        // availability only for an explicitly authorized transfer.
        if transfer.is_some() && route.enabled && !route.uncertain {
            super::super::worker_gate::Evidence::read(&self.ims, owner).apply(
                &mut self.voice,
                owner,
                cs,
            )?;
        }
        let serial = self.next_serial()?;
        let result = route.resolve(b, &mut self.voice, session, candidate, serial, transfer);
        if self.voice.uncertain().is_some() || matches!(result, Err(Error::Aborted)) {
            self.io()?.unknown();
            return Err(Error::InProgress);
        }
        self.voice_update(result?)
    }
}

#[cfg(test)]
#[path = "speech_volte_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "speech_volte_start_tests.rs"]
mod start_tests;
