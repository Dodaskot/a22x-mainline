//! Bounded IMS turns for the existing MM scheduler. This module owns no
//! reader, executor, policy, journal, timer, or second worker instance.
//! Each call borrows the one Controller already held by Work.
use super::{
    ims_adapter::{Completion, Controller, Event, Route, Update},
    ussd, worker_gate, Backend, Binding, Error, Id, Result, Work, WriterDoubt,
};
use a22x_ims_runtime::{self as rt, NoticeKind, Operation, Output, Slot};
use std::os::fd::RawFd;

/// How long a SIM keeps its own calls back for the end of an older sound.
const LEFT_NS: u64 = 30_000_000_000;
/// And how long the other SIM does. By then the next client was there and has
/// asked for that end, see `Cooldown::soon`. On 25.12.2026 both cards had no
/// call at all for as long as the modem owed one answer.
const PEER_NS: u64 = 6_000_000_000;
/// A modem with nothing to say is quiet for minutes. While a sound is open it
/// is asked for its cell this often, which it always knows. One that does not
/// answer that for so long has stopped.
const ASK_NS: u64 = 1_000_000_000;
const MUTE_NS: u64 = 3_000_000_000;

#[path = "ims_reserve.rs"]
mod reserve;

/// No default admission. The MM owner reserves the exact attempt and
/// correlates private pipe receipts separately from external effects.
pub(crate) trait Journal {
    fn admit(&mut self, attempt: rt::Attempt) -> Result<()>;
    /// Called only after successful admission. Ok(None) is an attach.
    /// A possibly entered write always retains its original receipt.
    fn finish(&mut self, attempt: rt::Attempt, result: Result<Option<rt::Receipt>>);
    fn complete(&mut self, value: Completion);
    /// Full current snapshot across both slots, including an empty one.
    fn doubts(&mut self, values: &[rt::Doubt]);
}

/// Non-payload correlation fields for a rejected or reserved event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Stamp {
    pub(crate) binding: Binding,
    pub(crate) worker_epoch: u64,
    pub(crate) registration_epoch: Option<u64>,
    pub(crate) operation: Option<Operation>,
    pub(crate) serial: Option<u64>,
    pub(crate) route: Route,
}

impl From<&Event> for Stamp {
    fn from(event: &Event) -> Self {
        Self {
            binding: event.notice.binding,
            worker_epoch: event.worker_epoch,
            registration_epoch: event.registration_epoch,
            operation: event.notice.operation,
            serial: event.notice.serial,
            route: event.route,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Action {
    pub(crate) stamp: Stamp,
    pub(crate) mm_serial: u64,
    pub(crate) deadline_ns: Option<u64>,
}

/// The owner supplies fresh authorized synchronous ports and is the sole
/// executor of queued actions. reserve must retain capacity for enqueue.
/// Recheck owner, epochs and deadline again before any deferred effect.
pub(crate) trait Owner: Journal {
    type Io: rt::Ports;
    fn ports(&mut self) -> Result<&mut Self::Io>;
    fn circuit(&self, owner: Binding) -> bool;
    fn reserve(&mut self, action: Action) -> Result<()>;
    fn enqueue(&mut self, action: Action, notice: rt::Notice);
    /// Final refusal. For an unsent action, queue the corresponding
    /// negative feedback if required. Never retry a failed turn.
    fn reject(&mut self, event: Stamp, error: Error);
    fn notice(&mut self, event: Event) -> Result<()>;
}

/// Glue to the MM call and dialogue owners. Borrow the same withdrawal
/// while retiring both views of the original registration.
pub(crate) trait Consumers {
    fn voice_target(&mut self, work: &Work, event: &Event) -> Result<Option<Id>>;
    fn voice_event(
        &mut self,
        work: &mut Work,
        b: &mut Backend,
        event: &Event,
        target: Option<Id>,
        cs: bool,
    ) -> Result<()>;
    fn ussd_event(&mut self, work: &mut Work, b: &mut Backend, event: &Event) -> Result<()>;
    fn ussd_refresh(&mut self, work: &mut Work, b: &Backend, owner: Binding) -> Result<()>;
}

/// Dispatch from the live controller to the two views of the same line.
/// A withdrawal borrows the same event twice. Each view checks the original
/// registration and resolves its own object instead of using the current SIM.
pub(crate) struct Live;
impl Consumers for Live {
    fn voice_target(&mut self, work: &Work, event: &Event) -> Result<Option<Id>> {
        work.ims_voice_target(event)
    }

    fn voice_event(
        &mut self,
        work: &mut Work,
        b: &mut Backend,
        event: &Event,
        target: Option<Id>,
        cs: bool,
    ) -> Result<()> {
        work.ims_voice_event(b, event, target, cs)
    }

    fn ussd_event(&mut self, work: &mut Work, b: &mut Backend, event: &Event) -> Result<()> {
        work.ims_ussd_event(b, event)
    }

    fn ussd_refresh(&mut self, work: &mut Work, b: &Backend, owner: Binding) -> Result<()> {
        work.ims_ussd_refresh(b, owner)
    }
}

fn current(b: &Backend, binding: Binding) -> Result<()> {
    if binding.generation == 0 || b.line(binding.slot).owner != binding {
        return Err(Error::Stale);
    }
    Ok(())
}

// A backend replacement does not transfer a wait to the new line. Keep the
// original scheduler's independent receipt only if the controller has already
// recorded this exact result. The unacknowledged view change remains stale.
fn stale_view(
    owner: &mut impl Owner,
    event: Event,
    waited: impl FnOnce(Binding, u64) -> Option<(i32, bool)>,
) -> Result<()> {
    let n = &event.notice;
    let NoticeKind::Withdraw(rt::EventKind::Exited {
        code,
        signal,
        planned,
    }) = n.kind
    else {
        return Err(Error::Stale);
    };
    let rc = match (code, signal) {
        (Some(rc @ 0..=255), None) => rc,
        (None, Some(s @ 1..=64)) => -s,
        _ => return Err(Error::Stale),
    };
    if event.route == Route::Withdraw
        && n.binding.generation != 0
        && event.worker_epoch != 0
        && n.serial.is_none()
        && n.operation.is_none()
        && waited(n.binding, event.worker_epoch) == Some((rc, planned))
    {
        owner.notice(Event {
            route: Route::Owner,
            ..event
        })?;
    }
    Err(Error::Stale)
}

fn admitted(
    journal: &mut impl Journal,
    issue: impl FnOnce(&mut dyn FnMut(rt::Attempt) -> Result<()>) -> Result<Option<rt::Receipt>>,
) -> Result<Option<rt::Receipt>> {
    let mut reserved = None;
    let result = issue(&mut |attempt| {
        journal.admit(attempt)?;
        reserved = Some(attempt);
        Ok(())
    });
    if let Some(attempt) = reserved {
        journal.finish(attempt, result);
    }
    result
}

fn record(journal: &mut impl Journal, update: Update) -> Vec<Event> {
    for completion in update.completed {
        journal.complete(completion);
    }
    journal.doubts(&update.uncertain);
    update.events
}

fn written(
    controller: &mut Controller,
    binding: Binding,
    serial: u64,
    receipt: rt::Receipt,
    journal: &mut impl Journal,
) -> rt::Receipt {
    // The controller stores exactly this receipt until local consumes it.
    // Even an internal bookkeeping failure cannot turn Unknown into an
    // unentered attempt. An unmatched local receipt fences further writes.
    match controller.local(binding, serial, receipt) {
        Ok(update) => {
            debug_assert!(update.events.is_empty());
            record(journal, update);
        }
        Err(_) => {
            let doubts: Vec<_> = Slot::ALL
                .into_iter()
                .flat_map(|s| controller.uncertain_all(s))
                .collect();
            journal.doubts(&doubts);
        }
    }
    receipt
}

/// Split borrow for dialogue and voice owners. The caller has already
/// obtained a Work serial and reserved its own transport marker.
pub(crate) fn submit(
    controller: &mut Controller,
    b: &Backend,
    owner: Binding,
    serial: u64,
    value: rt::Command<'_>,
    journal: &mut impl Journal,
) -> Result<rt::Receipt> {
    current(b, owner)?;
    let receipt = admitted(journal, |check| {
        controller.submit(owner, serial, value, check).map(Some)
    })?
    .ok_or(Error::Protocol)?;
    Ok(written(controller, owner, serial, receipt, journal))
}

impl Work {
    pub(crate) fn ims_ussd_registration(
        &self,
        owner: Binding,
        policy: ussd::Policy,
    ) -> Option<ussd::Registration> {
        self.ims.ussd_registration(owner, policy)
    }

    pub(crate) fn ims_submit(
        &mut self,
        b: &Backend,
        owner: Binding,
        serial: u64,
        value: rt::Command<'_>,
        journal: &mut impl Journal,
    ) -> Result<rt::Receipt> {
        if serial == 0 || serial > self.serial {
            return Err(Error::Stale);
        }
        submit(&mut self.ims, b, owner, serial, value, journal)
    }
}

// A controller can finish or revoke an offer later in the same turn.
// The authoritative check follows reservation, before transferring it.
fn authorize(
    stamp: Stamp,
    serial: u64,
    event: Event,
    owner: &mut impl Owner,
    take: impl FnOnce(Event) -> Result<rt::Notice>,
) -> Result<()> {
    let deadline_ns = match &event.notice.kind {
        NoticeKind::Action(
            Output::Prepare { deadline_ns, .. }
            | Output::Protected { deadline_ns, .. }
            | Output::Send { deadline_ns, .. },
        ) => Some(*deadline_ns),
        NoticeKind::Action(Output::Cp(_)) => None,
        _ => return Err(Error::Protocol),
    };
    let valid = match stamp.operation {
        Some(Operation::Dispatch(key)) if deadline_ns.is_some() => key,
        Some(Operation::Cp { key, .. }) if deadline_ns.is_none() => key,
        _ => return Err(Error::Protocol),
    };
    if valid.binding != stamp.binding || valid.serial == 0 {
        return Err(Error::Stale);
    }
    let action = Action {
        stamp,
        mm_serial: serial,
        deadline_ns,
    };
    owner.reserve(action)?;
    let notice = take(event)?;
    owner.enqueue(action, notice);
    Ok(())
}

struct Turn<'a, P, C> {
    work: &'a mut Work,
    backend: &'a mut Backend,
    owner: &'a mut P,
    consumers: &'a mut C,
}

impl<P: Owner, C: Consumers> Turn<'_, P, C> {
    fn voice(&mut self, event: &Event) -> Result<()> {
        let target = self.consumers.voice_target(self.work, event)?;
        let cs = self.owner.circuit(event.notice.binding);
        self.consumers
            .voice_event(self.work, self.backend, event, target, cs)
    }

    fn forward(
        &mut self,
        event: Event,
        stamp: Stamp,
        blocked: bool,
        take: impl FnOnce(&mut Controller, Binding, Event) -> Result<rt::Notice>,
    ) -> Result<()> {
        let binding = stamp.binding;
        // Bookkeeping, including a terminal receipt, retains its original
        // attribution even after the Backend has advanced to another SIM.
        if stamp.route == Route::Owner {
            return self.owner.notice(event);
        }
        if current(self.backend, binding).is_err() {
            return stale_view(self.owner, event, |b, epoch| {
                self.work.ims.wait_status(b, epoch)
            });
        }
        match stamp.route {
            Route::Voice => self.voice(&event),
            Route::Ussi => {
                if binding.slot != Slot::One || !matches!(stamp.registration_epoch, Some(1..)) {
                    return Err(Error::Stale);
                }
                self.consumers.ussd_event(self.work, self.backend, &event)
            }
            Route::Withdraw => {
                let reaped = matches!(
                    event.notice.kind,
                    NoticeKind::Withdraw(rt::EventKind::Exited { .. })
                );
                if (reaped
                    || matches!(
                        event.notice.kind,
                        NoticeKind::Withdraw(rt::EventKind::Fault(_))
                    ))
                    && !self.work.ims.claim_loss(&event)?
                {
                    return self.owner.notice(Event {
                        route: Route::Owner,
                        ..event
                    });
                }
                let voice = self.voice(&event);
                // Even if retiring a call failed, a dialogue on the original
                // owner must be closed. Never deliver to a successor.
                let ussd = if binding.slot == Slot::One {
                    current(self.backend, binding)
                        .and_then(|_| self.consumers.ussd_event(self.work, self.backend, &event))
                } else {
                    Ok(())
                };
                // The wait status has an independent owner even on a clean
                // planned exit. Record it once, after both views have run.
                let status = if reaped {
                    self.owner.notice(Event {
                        route: Route::Owner,
                        ..event
                    })
                } else {
                    Ok(())
                };
                voice.and(ussd).and(status)
            }
            Route::Execute => {
                if blocked || self.work.ims.uncertain(binding.slot).is_some() {
                    // Known and unsent. The doubt of this line is no error
                    // of a turn, which may be the one of the other line.
                    self.owner.reject(stamp, Error::InProgress);
                    return Ok(());
                }
                let serial = self.work.next_serial()?;
                authorize(stamp, serial, event, self.owner, |event| {
                    take(&mut self.work.ims, binding, event)
                })
            }
            Route::Owner => unreachable!(),
        }
    }

    fn refresh(&mut self, slot: Slot) -> Result<()> {
        let binding = self.backend.line(slot).owner;
        if self.work.ims.binding(slot) != Some(binding) {
            return Ok(());
        }
        if let Some(epoch) = self.work.ims.stopping_voice(binding) {
            // Stop revokes registration immediately. Keep the existing
            // dialog until its final status or the original worker's EOF.
            return self.work.voice.refresh_worker(
                binding,
                epoch,
                self.owner.circuit(binding),
                false,
                false,
            );
        }
        if !self.work.ims.readiness(binding).worker {
            return Ok(());
        }
        let cs = self.owner.circuit(binding);
        let voice = worker_gate::Evidence::read(&self.work.ims, binding).apply(
            &mut self.work.voice,
            binding,
            cs,
        );
        let ussd = if slot == Slot::One {
            self.consumers
                .ussd_refresh(self.work, self.backend, binding)
        } else {
            Ok(())
        };
        voice.and(ussd)
    }

    fn drain(&mut self, update: Update) -> Result<()> {
        self.route(update, Controller::worker_epoch, Controller::take_action)
    }

    // Only the private Controller can supply events on the production path.
    // These two short borrows end before each mutable consumer callback.
    fn route(
        &mut self,
        update: Update,
        epoch: impl Fn(&Controller, Binding) -> Option<u64>,
        mut take: impl FnMut(&mut Controller, Binding, Event) -> Result<rt::Notice>,
    ) -> Result<()> {
        let mut blocked = [false; 2];
        for doubt in &update.uncertain {
            blocked[doubt.key.binding.slot as usize] = true;
        }
        let mut first = Ok(());
        for event in record(self.owner, update) {
            let stamp = Stamp::from(&event);
            let i = stamp.binding.slot as usize;
            let result = if stamp.worker_epoch == 0
                || epoch(&self.work.ims, stamp.binding) != Some(stamp.worker_epoch)
            {
                Err(Error::Stale)
            } else {
                self.forward(event, stamp, blocked[i], &mut take)
            };
            if let Err(error) = result {
                self.owner.reject(stamp, error);
                blocked[i] = true;
                first = first.and(Err(error));
            }
        }
        // Public and private registration can arrive on separate turns.
        // This runs for both lanes even on an empty turn.
        for slot in Slot::ALL {
            first = first.and(self.refresh(slot));
        }
        first
    }
}

impl Work {
    /// A line in doubt loses its own client and nothing else. Run before
    /// looking up a live process, and again after a turn.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn ims_contain(
        &mut self,
        b: &mut Backend,
        scheduler: &mut super::ims_scheduler::Scheduler,
    ) -> Result<()> {
        for slot in Slot::ALL {
            if self.ims.uncertain(slot).is_some() || scheduler.queue().doubtful(slot) {
                self.ims_fence(slot)?;
                scheduler.fence(slot);
            }
        }
        for slot in Slot::ALL {
            // Nothing can be settled with a writer in doubt. The queue of the
            // line is still freed: the call of the other SIM needs it.
            if let Some(owner) = self.ims.gone(slot).filter(|_| !self.ims_writer_doubt()) {
                self.ims_voice_gone(b, owner)?;
            }
            if self.ims.recovered(slot)? {
                scheduler.release(slot);
                crate::note(match slot {
                    Slot::One => "IMS SIM1 starts anew after a doubt",
                    Slot::Two => "IMS SIM2 starts anew after a doubt",
                });
            }
        }
        Ok(())
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn ims_fence(&mut self, slot: Slot) -> Result<()> {
        self.ims.fence(slot)
    }

    /// The service only waits for the end of a call, see `WriterDoubt`.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn ims_writer_doubt(&self) -> bool {
        self.writer_doubt != WriterDoubt::None
    }

    /// The modem still has the sound of a call which is over. No other sound
    /// may start on it, on neither SIM, but nobody waits for that for ever.
    pub(crate) fn sound_keeps(&self, calling: Slot) -> bool {
        Slot::ALL.into_iter().any(|slot| {
            self.sound_owed_by(slot) && (slot == calling || !self.sound_left[slot as usize].2)
        })
    }

    /// A sound is open, and the modem has said nothing since. The caller asks
    /// it now and tells with `asked` that the question was written.
    pub(crate) fn asks(&self, now_ns: u64) -> bool {
        !self.flight
            && (self.asked_ns).is_none_or(|(_, last)| now_ns.saturating_sub(last) >= ASK_NS)
            && self
                .sound_left
                .iter()
                .any(|(since, ..)| since.is_some_and(|at| at < now_ns && self.heard_ns <= at))
    }

    pub(crate) fn asked(&mut self, now_ns: u64) {
        let first = self.asked_ns.map_or(now_ns, |(first, _)| first);
        self.asked_ns = Some((first, now_ns));
    }

    /// Nothing is known of this modem any more. Both lines say so until it
    /// answers again.
    pub(crate) fn modem_silent(&self) -> bool {
        self.silent != [false; 2]
    }

    pub(crate) fn sound_owed_by(&self, slot: Slot) -> bool {
        self.owed(slot).is_some() && !self.sound_left[slot as usize].1
    }

    /// The same for the first commands of a call on the other card. A call for
    /// help goes over the circuit and has none of them. Should one ever have
    /// them, a risk for the modem is less than no call.
    pub(crate) fn sound_keeps_out(&self, b: &Backend, left_by: Slot) -> bool {
        use a22x_telephony::backend::{CallState, State};
        let helps = b.objects().any(|o| {
            matches!(o.state, State::Call(phase, _) if phase != CallState::Ended)
                && a22x_voice_service::cs::wire::emergency(&o.number, true)
        });
        self.sound_owed_by(left_by) && !self.sound_left[left_by as usize].2 && !helps
    }

    fn owed(&self, slot: Slot) -> Option<bool> {
        #[cfg(test)]
        if let Some(model) = self.sound_model[slot as usize] {
            return Some(model);
        }
        self.ims.owed(slot)
    }

    /// Once per turn. Outside LTE and NR the modem has no such sound any more,
    /// and a line must not lose its calls to one which nobody can close. The
    /// next client over the cell still begins with it, in front of its
    /// registration, so no call over IMS starts on top of it.
    ///
    /// Time alone opens nothing. On 24.12.2026 the modem was about to end with
    /// an exception and said nothing any more; a new sound is only for one
    /// which has answered something since.
    pub(crate) fn watch_sound(&mut self, slot: Slot, older: bool, now_ns: u64) {
        let owed = self.owed(slot);
        let (since, left, peer) = &mut self.sound_left[slot as usize];
        *since = owed.and(since.or(Some(now_ns)));
        let heard = since.is_some_and(|since| self.heard_ns > since);
        let long = |limit| since.is_some_and(|since| now_ns.saturating_sub(since) >= limit);
        *left = older || long(LEFT_NS) && heard;
        *peer = long(PEER_NS) && heard;
        // The radio is off by the user's wish: nobody is asked, nobody answers.
        if self.flight {
            self.asked_ns = None;
        }
        let asked = (self.asked_ns).is_some_and(|(at, _)| now_ns.saturating_sub(at) >= MUTE_NS);
        let silent = !older && long(PEER_NS) && !heard && asked;
        if std::mem::replace(&mut self.silent[slot as usize], silent) != silent {
            crate::note(if silent {
                "the modem answers nothing any more, no call starts"
            } else {
                "the modem is no longer silent"
            });
        }
        if self.sound_left.iter().all(|(since, ..)| since.is_none()) {
            self.asked_ns = None;
        }
    }

    /// See `Controller::apart`.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn ims_apart(&mut self, owner: Binding) -> Result<()> {
        self.ims.apart(owner)
    }

    /// See `Controller::farewell`.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn ims_farewell(&mut self, slot: Slot) -> Vec<String> {
        self.ims.farewell(slot)
    }

    /// See `Controller::left_in_doubt`.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn ims_left_in_doubt(&mut self, slot: Slot) -> bool {
        self.ims.left_in_doubt(slot)
    }

    /// A doubt about a write to the modem itself is one of both SIMs: they
    /// share that writer. So is a queue which lost its order.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn ims_shared_doubt(
        &mut self,
        b: &Backend,
        scheduler: &super::ims_scheduler::Scheduler,
    ) -> bool {
        let doubt = |s: Slot| self.ims.uncertain(s).is_some() || scheduler.queue().doubtful(s);
        let talks = Slot::ALL
            .into_iter()
            .any(|s| !doubt(s) && self.line_call(b, b.line(s).owner));
        if self.writer_doubt == WriterDoubt::None
            && self.writer_stopped()
            && Slot::ALL.into_iter().any(doubt)
        {
            self.writer_doubt = WriterDoubt::AfterCall;
            crate::note(if talks {
                "a write to the modem has no known result, both SIMs start anew after the call"
            } else {
                "a write to the modem has no known result, both SIMs start anew"
            });
        }
        // Nobody can end the doubt of a line without a client. It would keep
        // the queue of both lines closed for good.
        let orphan = |s: Slot| scheduler.queue().doubtful(s) && self.ims.binding(s).is_none();
        scheduler.fault()
            || Slot::ALL.into_iter().any(orphan)
            || match self.writer_doubt {
                WriterDoubt::None => false,
                WriterDoubt::AfterCall => !talks,
                WriterDoubt::Now => true,
            }
    }

    /// Run before looking up a live process, and again if a turn failed.
    /// A failed scheduler must never be borrowed for ports, receipts or
    /// new work. Only the original views can consume the terminal events.
    /// Once every wait has arrived, surface the permanent owner failure.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn ims_drain_failed(
        &mut self,
        b: &mut Backend,
        scheduler: &mut super::ims_scheduler::Scheduler,
    ) -> Result<bool> {
        let failed = self.ims_shared_doubt(b, scheduler);
        let Some(losses) = self.ims.drain_failed(failed)? else {
            self.ims_contain(b, scheduler)?;
            return Ok(false);
        };
        // Stop itself can fence a command between its write and the public
        // result. Preserve all those keys before delivering a loss. Never
        // acknowledge an entry or replace a retained fence with empty state.
        let snapshot: Vec<_> = Slot::ALL
            .into_iter()
            .flat_map(|slot| self.ims.uncertain_all(slot))
            .collect();
        if !snapshot.is_empty() {
            scheduler.owner(&mut (), [None; 2]).retain_doubts(&snapshot);
        }
        for event in losses {
            let binding = event.notice.binding;
            if current(b, binding).is_err() || self.ims.claim_loss(&event) != Ok(true) {
                continue;
            }
            // No new call, CS fallback, or USSI request is admissible here.
            // A failed consumer cannot prevent the other view from retiring
            // or prevent the next bounded child wait. The fault is sticky.
            let voice = self.ims_voice_event(b, &event, None, false);
            let ussd = self.ims_ussd_event(b, &event);
            if voice.and(ussd).is_err() {
                self.authority_changed = true;
            }
        }
        if self.ims.reaped() {
            return Err(Error::Aborted);
        }
        Ok(true)
    }

    pub(crate) fn ims_update(
        &mut self,
        b: &Backend,
        owner: Binding,
        demand: rt::Demand,
    ) -> Result<rt::Decision> {
        current(b, owner)?;
        self.ims.update(owner, demand)
    }

    pub(crate) fn ims_attach(
        &mut self,
        b: &Backend,
        binding: Binding,
        config: rt::Config,
        owner: &mut impl Owner,
    ) -> Result<u64> {
        current(b, binding)?;
        owner.ports()?;
        let serial = self.next_serial()?;
        reserve::Issue::Attach(config).enter(&mut self.ims, binding, serial, owner, || Ok(()))?;
        Ok(serial)
    }

    pub(crate) fn ims_observe(
        &mut self,
        b: &Backend,
        binding: Binding,
        serial: u64,
        observation: rt::Observation<'_>,
        journal: &mut impl Journal,
    ) -> Result<rt::Receipt> {
        current(b, binding)?;
        if serial == 0 || serial > self.serial {
            return Err(Error::Stale);
        }
        reserve::Issue::Observe(observation)
            .enter(&mut self.ims, binding, serial, journal, || Ok(()))?
            .ok_or(Error::Protocol)
    }

    /// Perform one bounded nonblocking controller turn. The owner queues
    /// any replies for separate calls to ims_input, without recursion.
    pub(crate) fn ims_step(
        &mut self,
        b: &mut Backend,
        owner: &mut impl Owner,
        consumers: &mut impl Consumers,
    ) -> Result<()> {
        let update = self.ims.step(owner.ports()?)?;
        Turn {
            work: self,
            backend: b,
            owner,
            consumers,
        }
        .drain(update)
    }

    pub(crate) fn ims_input(
        &mut self,
        b: &mut Backend,
        binding: Binding,
        input: rt::Input<'_>,
        owner: &mut impl Owner,
        consumers: &mut impl Consumers,
    ) -> Result<()> {
        current(b, binding)?;
        let update = self.ims.input(binding, input, owner.ports()?)?;
        Turn {
            work: self,
            backend: b,
            owner,
            consumers,
        }
        .drain(update)
    }

    /// The caller holds the matching reader and worker reservation. Consume
    /// one REGISTER reply and drain its effects before the next reader turn.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ims_response_reserved(
        &mut self,
        backend: &mut Backend,
        registration: &mut a22x_ims_channel_native::Registration,
        ticket: rt::client::Ticket,
        now_ns: u64,
        source: a22x_ims_channel_native::Path,
        text: &str,
        owner: &mut impl Owner,
        consumers: &mut impl Consumers,
    ) -> Result<()> {
        current(backend, ticket.owner)?;
        let update = self.ims.response_reserved(
            registration,
            ticket,
            now_ns,
            source,
            text,
            owner.ports()?,
        )?;
        Turn {
            work: self,
            backend,
            owner,
            consumers,
        }
        .drain(update)
    }

    pub(crate) fn ims_reader_available(&self, binding: Binding) -> bool {
        self.ims.reader_available(binding)
    }
    pub(crate) fn ims_poll_fds(&self) -> [RawFd; 4] {
        self.ims.poll_fds()
    }
    pub(crate) fn ims_deadline_ns(&self) -> Option<u64> {
        self.ims.deadline_ns()
    }
    pub(crate) fn ims_stop(&mut self, binding: Binding) -> Result<()> {
        self.ims.stop(binding)
    }
    pub(crate) fn ims_shutdown(&mut self) -> Result<()> {
        self.ims.shutdown()
    }
    pub(crate) fn ims_drained(&self) -> bool {
        self.ims.all_drained()
    }
}

#[cfg(test)]
#[path = "../tests/ims_pump/mod.rs"]
mod tests;
