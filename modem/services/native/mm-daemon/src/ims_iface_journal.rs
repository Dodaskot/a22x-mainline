//! Real MM admission for the interface helper. The short-lived Guard is
//! rebuilt on each turn. The Work owner retains both the durable Transport
//! and the matching in-memory reservation across turns.
use super::{
    iface, rt, Action, Attempt, Binding, Error, Guard, Intent, Journal, Observation, Outcome,
    Pending, Profile, Result, Slot,
};
use crate::{
    engine::{ims_journal::Journal as Reservations, Work},
    transport::Transport,
};
use a22x_telephony::backend::Backend;

fn worker_busy(work: &Work) -> bool {
    work.ims2_interface_busy()
}

fn allocate(work: &mut Work, issued: &mut Option<u64>) -> Result<u64> {
    if issued.is_some() || !work.ims_journal.idle() || worker_busy(work) {
        return Err(Error::InProgress);
    }
    let serial = work.next_serial()?;
    *issued = Some(serial);
    Ok(serial)
}

impl<'a, F> Guard<'a, F>
where
    F: FnMut(&Transport, &Observation, bool, Action) -> Result<()>,
{
    /// The caller checks current policy, the radio generation, packet
    /// registration and the original Link lifetime. The callback runs
    /// twice with false on claim, then once with true immediately before
    /// a known result is settled. It never grants an additional effect.
    pub(crate) fn new(work: &'a mut Work, b: &'a Backend, check: F) -> Self {
        Self {
            work,
            backend: b,
            pdn: None,
            first: None,
            again: 0,
            check,
            issued: None,
        }
    }

    pub(crate) fn with_pdn(mut self, profile: &'a Profile) -> Self {
        self.pdn = Some(profile);
        self
    }

    /// How often this owner has begun the session of this card again.
    pub(crate) fn again(mut self, times: u32) -> Self {
        self.again = times;
        self
    }

    /// Asked when everything else allows the next command. While it holds,
    /// nothing is claimed.
    pub(crate) fn after(mut self, first: &'a mut dyn FnMut() -> bool) -> Self {
        self.first = Some(first);
        self
    }

    fn may_reopen(&self, observed: &Observation) -> bool {
        observed.closed.is_none()
            || (!self.work.ims_voice_pending(self.backend)
                && self
                    .work
                    .ims_process_for(Slot::Two)
                    .is_ok_and(|p| p.is_none()))
    }

    fn gate(&mut self) -> Result<Gate<'_, Transport, F>> {
        let busy = worker_busy(self.work);
        Ok(Gate {
            busy,
            latest: self.work.serial,
            backend: self.backend,
            reservations: &mut self.work.ims_journal,
            io: self.work.io.as_mut().ok_or(Error::Unsupported)?,
            check: &mut self.check,
        })
    }
}

impl<F> Journal for Guard<'_, F>
where
    F: FnMut(&Transport, &Observation, bool, Action) -> Result<()>,
{
    fn serial(&mut self) -> Result<u64> {
        self.work.io()?.journal_idle()?;
        allocate(self.work, &mut self.issued)
    }
    fn claim(&mut self, intent: Intent, observed: &Observation) -> Result<Attempt> {
        let issued = self.issued.take();
        if intent.action != Action::Configure {
            if issued != Some(intent.serial)
                || intent.binding != observed.binding
                || intent.generation != observed.generation
                || !self.allow_pdn(intent.action, observed)
                || !self.may_reopen(observed)
            {
                return Err(Error::Rejected);
            }
            // Spend the per-boot action before any transport reservation.
            // Failure here proves no command escaped.
            self.pdn
                .ok_or(Error::Rejected)?
                .claim_pdn(intent, observed.closed, self.again)
                .map_err(|_| Error::Rejected)?;
        }
        self.gate()?.claim(issued, intent, observed)
    }
    fn finish(
        &mut self,
        intent: Intent,
        attempt: Attempt,
        observed: &Observation,
        outcome: Outcome,
    ) -> Result<()> {
        self.gate()?.finish(intent, attempt, observed, outcome)
    }
    fn settled(&mut self) -> bool {
        self.work.ims_journal.idle() && self.work.io().is_ok_and(|io| io.journal_idle().is_ok())
    }
    fn allow_pdn(&self, action: Action, observed: &Observation) -> bool {
        self.pdn.is_some()
            && self.work.io.is_some()
            && !worker_busy(self.work)
            && matches!(action, Action::Define | Action::Activate)
            && observed.sample().is_ok_and(|s| {
                s.sim_ready
                    && s.ps_act == 33
                    && matches!(s.ps, 2 | 6)
                    && s.link == iface::Link::Missing
            })
    }

    fn ready_pdn(&mut self, observed: &Observation) -> Result<()> {
        let (owner, sample) = (observed.binding, observed.sample()?);
        self.work.io()?.interface_ready(owner, sample)?;
        match self.first.as_mut().is_some_and(|holds| holds()) {
            true => Err(Error::InProgress),
            false => Ok(()),
        }
    }

    fn submit_pdn(
        &mut self,
        p: &mut Pending,
        machine: &mut iface::Interface,
        now: u64,
    ) -> Result<()> {
        if !self.allow_pdn(p.intent.action, &p.before) {
            return Err(Error::Unsupported);
        }
        if p.key.is_some() || !self.work.ims_journal.holds(p.intent.binding) {
            return Err(Error::Stale);
        }
        if p.before.closed.is_some() {
            if !self.may_reopen(&p.before) {
                return Err(Error::InProgress);
            }
            (self.check)(self.work.io()?, &p.before, false, p.intent.action)?;
        }
        p.key = Some(self.work.io()?.submit_interface(
            p.marker,
            machine,
            p.intent,
            p.before.sample()?,
            now,
            p.expires,
        )?);
        Ok(())
    }

    fn poll_pdn(
        &mut self,
        p: &Pending,
        machine: &mut iface::Interface,
        now: u64,
        current: &Observation,
    ) -> Result<Option<Outcome>> {
        if !self.allow_pdn(p.intent.action, &p.before) {
            return Err(Error::Unsupported);
        }
        let key = p.key.ok_or(Error::Stale)?;
        if key.intent != p.intent
            || key.deadline_ns != p.expires
            || !current.continues(&p.before, p.intent.action)
            || !self.work.ims_journal.holds(p.intent.binding)
        {
            return Err(Error::Stale);
        }
        self.work
            .io()?
            .poll_interface(p.marker, machine, key, current.sample()?, now)
    }
}

/// Private seam for in-memory tests. Production takes only a real Work
/// transport. No alternate program, writer or journal path is accepted.
trait Ledger {
    fn idle(&self) -> Result<()>;
    fn pending(&mut self, attempt: Attempt, serial: u64) -> Result<()>;
    fn confirm(&self, binding: Binding) -> Result<()>;
    fn reserve(&mut self, binding: Binding, serial: u64) -> Result<Attempt>;
    fn settle(&mut self, attempt: Attempt, serial: u64) -> Result<()>;
    fn unknown(&mut self);
}
impl Ledger for Transport {
    fn idle(&self) -> Result<()> {
        self.journal_idle()
    }
    fn pending(&mut self, attempt: Attempt, serial: u64) -> Result<()> {
        self.confirm_interface(attempt, serial)
    }
    fn confirm(&self, binding: Binding) -> Result<()> {
        self.ready()?;
        self.confirm_line(binding)
    }
    fn reserve(&mut self, binding: Binding, serial: u64) -> Result<Attempt> {
        self.reserve_interface(binding, serial)
    }
    fn settle(&mut self, attempt: Attempt, serial: u64) -> Result<()> {
        self.settle_interface(attempt, serial)
    }
    fn unknown(&mut self) {
        Transport::unknown(self)
    }
}

struct Gate<'a, P, F> {
    backend: &'a Backend,
    reservations: &'a mut Reservations,
    latest: u64,
    busy: bool,
    io: &'a mut P,
    check: &'a mut F,
}
impl<P: Ledger, F: FnMut(&P, &Observation, bool, Action) -> Result<()>> Gate<'_, P, F> {
    fn owner(&self, intent: Intent, obs: &Observation) -> Result<()> {
        let s = obs.sample()?;
        let line = self.backend.line(Slot::Two);
        if intent.binding != obs.binding
            || intent.generation != obs.generation
            || intent.serial == 0
            || intent.serial > self.latest
            || intent.serial > i64::MAX as u64
            || line.owner != obs.binding
            || !line.state.unlocked()
            || !s.sim_ready
            || s.ps_act != 33
            || !matches!(s.ps, 2 | 6)
            || s.link
                != match intent.action {
                    Action::Configure => iface::Link::Alias,
                    Action::Define | Action::Activate => iface::Link::Missing,
                }
        {
            return Err(Error::Stale);
        }
        if self.busy {
            return Err(Error::InProgress);
        }
        self.io.confirm(intent.binding)
    }

    fn claim(&mut self, issued: Option<u64>, intent: Intent, obs: &Observation) -> Result<Attempt> {
        if issued != Some(intent.serial) || self.latest != intent.serial {
            return Err(Error::Stale);
        }
        if !self.reservations.idle() {
            return Err(Error::InProgress);
        }
        self.io.idle()?;
        self.owner(intent, obs)?;
        (self.check)(self.io, obs, false, intent.action)?;
        // A callback may observe a concurrent owner. Close the interval
        // with another directory check before entering reserve.
        self.io.idle()?;

        let claimed = (|| {
            let marker = self.io.reserve(intent.binding, intent.serial)?;
            // No private pipe command is sent here. Leave the entry Bound
            // until the interface owner supplies a separate final verdict.
            self.reservations.expect(
                rt::Attempt {
                    binding: intent.binding,
                    serial: intent.serial,
                    kind: rt::Kind::Network,
                },
                marker,
            )?;
            self.owner(intent, obs)?;
            self.io.pending(marker, intent.serial)?;
            (self.check)(self.io, obs, false, intent.action)?;
            self.io.pending(marker, intent.serial)?;
            Ok(marker)
        })();
        claimed.map_err(|_: Error| {
            self.io.unknown();
            Error::Aborted
        })
    }

    fn finish(
        &mut self,
        intent: Intent,
        marker: Attempt,
        obs: &Observation,
        outcome: Outcome,
    ) -> Result<()> {
        if intent.binding != obs.binding
            || intent.binding.slot != Slot::Two
            || intent.generation != obs.generation
            || intent.serial == 0
            || intent.serial > self.latest
            || marker.owner != intent.binding
            || !marker.matches_serial(intent.serial)
            || !self.reservations.holds(intent.binding)
        {
            self.io.unknown();
            return Err(Error::Aborted);
        }
        if outcome == Outcome::Unknown {
            // The network did not answer for the IMS context, or its state
            // changed meanwhile. The interface owner never repeats this
            // step in the same run. Other requests do not depend on it, so
            // close this exact entry instead of ending every service.
            return self
                .reservations
                .cancel_unissued(intent.serial, marker)
                .and_then(|_| self.io.settle(marker, intent.serial))
                .map_err(|_| {
                    self.io.unknown();
                    Error::Aborted
                });
        }
        // The radio can change in the very moment in which a step ends. The
        // entry is still exactly ours, so that closes the step and nothing
        // else. An address without a fresh confirmation is set up again.
        let mut moved = false;
        let known = (|| {
            self.owner(intent, obs)?;
            self.io.pending(marker, intent.serial)?;
            match (self.check)(self.io, obs, true, intent.action) {
                Err(Error::Stale | Error::InProgress | Error::Rejected) => moved = true,
                other => other?,
            }
            self.io.pending(marker, intent.serial)?;
            // This entry represents only a reservation on the IMS command
            // stream. No network observation was sent down a worker pipe.
            // Compare the entire original marker and serial before allowing
            // Transport to check and retire that marker on disk.
            self.reservations.cancel_unissued(intent.serial, marker)?;
            self.io.settle(marker, intent.serial)
        })();
        known.map_err(|_| {
            self.io.unknown();
            Error::Aborted
        })?;
        // A changed closure witness cannot advance a successor to its next
        // stage, even when the ordinary packet receipt was well formed.
        if moved && (intent.action == Action::Configure || obs.closed.is_some()) {
            return Err(Error::Stale);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    //! The only substitute is the in-memory transport. Work, its serial,
    //! the backend, IMS reservation and transport marker format are real.
    use super::super::Link;
    use super::*;
    use a22x_telephony::subscription::{Line, LineState};
    use std::{cell::RefCell, net::Ipv6Addr, num::NonZeroU32};

    const BINDING: Binding = Binding {
        slot: Slot::Two,
        generation: 1,
    };
    fn setup() -> (Work, Backend, Observation) {
        let mut b = Backend::new(NonZeroU32::new(1).unwrap());
        b.update_line(Line {
            owner: BINDING,
            state: LineState::Home,
        })
        .unwrap();
        let local = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 2);
        let peer = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 3);
        let alias = format!("{local} {peer} {peer}\n");
        let obs = Observation {
            binding: BINDING,
            generation: iface::Generation {
                run_ns: 1,
                epoch: 2,
                card_event: 3,
            },
            sim_ready: true,
            ps: 6,
            ps_act: 33,
            closed: None,
            losses: None,
            link: Some(Link::fixture(Slot::Two, b"2\n", alias.as_bytes(), b"").unwrap()),
        };
        (Work::new(None), b, obs)
    }
    fn request(work: &mut Work, obs: &Observation) -> Intent {
        let mut serial = None;
        let issued = allocate(work, &mut serial).unwrap();
        assert_eq!(serial, Some(issued));
        assert_eq!(allocate(work, &mut serial), Err(Error::InProgress));
        Intent {
            binding: obs.binding,
            serial: issued,
            generation: obs.generation,
            action: Action::Configure,
        }
    }

    #[derive(Debug, Clone, Copy, Eq, PartialEq)]
    enum Event {
        Idle,
        Confirm,
        Check(bool),
        Reserve,
        Pending,
        Settle,
        Unknown,
    }
    use Event::*;
    const CLAIM: [Event; 9] = [
        Idle,
        Confirm,
        Check(false),
        Idle,
        Reserve,
        Confirm,
        Pending,
        Check(false),
        Pending,
    ];
    const FINISH: [Event; 5] = [Confirm, Pending, Check(true), Pending, Settle];

    #[derive(Default)]
    struct TransportStub {
        log: RefCell<Vec<Event>>,
        fail_at: Option<usize>,
        outstanding: Option<Attempt>,
        stopped: bool,
        tag: u64,
        mismatch: bool,
    }
    impl TransportStub {
        fn record(&self, event: Event) -> Result<()> {
            let mut events = self.log.borrow_mut();
            events.push(event);
            if Some(events.len()) == self.fail_at {
                return Err(Error::Stale);
            }
            if self.stopped {
                return Err(Error::InProgress);
            }
            Ok(())
        }
    }
    impl Ledger for TransportStub {
        fn idle(&self) -> Result<()> {
            self.record(Idle)?;
            if self.outstanding.is_some() {
                Err(Error::InProgress)
            } else {
                Ok(())
            }
        }
        fn pending(&mut self, marker: Attempt, serial: u64) -> Result<()> {
            self.record(Pending)?;
            (self.outstanding == Some(marker) && marker.matches_serial(serial))
                .then_some(())
                .ok_or(Error::Stale)
        }
        fn confirm(&self, binding: Binding) -> Result<()> {
            assert!(binding == BINDING);
            self.record(Confirm)
        }
        fn reserve(&mut self, owner: Binding, serial: u64) -> Result<Attempt> {
            assert!(self.outstanding.is_none());
            self.tag += 1;
            let marker = Attempt::fixture(self.tag, owner, serial, 0);
            self.outstanding = Some(marker);
            self.record(Reserve)?;
            Ok(if self.mismatch {
                Attempt::fixture(self.tag, owner, serial, 1)
            } else {
                marker
            })
        }
        fn settle(&mut self, marker: Attempt, serial: u64) -> Result<()> {
            self.record(Settle)?;
            if self.outstanding != Some(marker) || !marker.matches_serial(serial) {
                return Err(Error::Stale);
            }
            self.outstanding = None;
            Ok(())
        }
        fn unknown(&mut self) {
            self.log.get_mut().push(Unknown);
            self.stopped = true;
        }
    }
    fn check(io: &TransportStub, obs: &Observation, finish: bool, _: Action) -> Result<()> {
        assert!(obs.binding == BINDING);
        io.record(Check(finish))
    }
    fn pass<'a, F: FnMut(&TransportStub, &Observation, bool, Action) -> Result<()>>(
        work: &'a mut Work,
        b: &'a Backend,
        io: &'a mut TransportStub,
        validate: &'a mut F,
    ) -> Gate<'a, TransportStub, F> {
        Gate {
            busy: worker_busy(work),
            latest: work.serial,
            backend: b,
            reservations: &mut work.ims_journal,
            io,
            check: validate,
        }
    }

    #[test]
    fn actual_guard_requires_transport_and_keeps_pdn_closed() {
        let (mut work, b, obs) = setup();
        let mut guard = Guard::new(&mut work, &b, |_, _, _, _| panic!("no admission"));
        assert_eq!(guard.serial(), Err(Error::Unsupported));
        for action in [Action::Define, Action::Activate] {
            assert!(!guard.allow_pdn(action, &obs));
            let intent = Intent {
                binding: BINDING,
                generation: obs.generation,
                serial: 1,
                action,
            };
            let marker = Attempt::fixture(1, BINDING, 1, 0);
            let mut p = super::Pending {
                intent,
                marker,
                before: obs.clone(),
                key: None,
                expires: 10,
            };
            let mut machine = iface::Interface::new(BINDING).unwrap();
            assert_eq!(
                guard.submit_pdn(&mut p, &mut machine, 1),
                Err(Error::Unsupported)
            );
            assert_eq!(
                guard.poll_pdn(&p, &mut machine, 2, &obs),
                Err(Error::Unsupported)
            );
        }
        assert_eq!(work.serial, 0);
    }

    #[test]
    fn closed_cid6_stays_blocked_while_either_line_has_a_call() {
        use a22x_telephony::subscription::Selection;
        for slot in Slot::ALL {
            let (mut work, mut b, mut obs) = setup();
            obs.link = None;
            obs.closed = Some(1);
            let allowed = |work: &mut Work, b: &Backend| {
                Guard::new(work, b, |_, _, _, _| Ok(())).may_reopen(&obs)
            };
            b.update_line(Line {
                owner: Binding {
                    slot,
                    generation: 1,
                },
                state: LineState::Home,
            })
            .unwrap();
            assert!(allowed(&mut work, &b));
            b.create_call(Selection::Explicit(slot), String::from('0'))
                .unwrap();
            assert!(!allowed(&mut work, &b));
        }
    }

    #[test]
    fn closed_cid6_changed_at_settlement_cannot_authorize_another_stage() {
        for action in [Action::Define, Action::Activate] {
            let (mut work, b, mut obs) = setup();
            obs.link = None;
            obs.closed = Some(1);
            let mut io = TransportStub::default();
            let mut intent = request(&mut work, &obs);
            intent.action = action;
            let marker = pass(&mut work, &b, &mut io, &mut check)
                .claim(Some(intent.serial), intent, &obs)
                .unwrap();
            let mut changed = |_: &TransportStub, _: &Observation, finish, _| {
                if finish {
                    Err(Error::Stale)
                } else {
                    Ok(())
                }
            };
            assert_eq!(
                pass(&mut work, &b, &mut io, &mut changed).finish(
                    intent,
                    marker,
                    &obs,
                    Outcome::Confirmed
                ),
                Err(Error::Stale)
            );
            assert!(work.ims_journal.idle() && !io.stopped && io.outstanding.is_none());
        }
    }

    #[test]
    fn actual_guard_rechecks_exclusivity_across_callbacks_and_turns() {
        // Change the directory in the first, second or final callback,
        // between turns, or leave it intact for each possible outcome.
        for change in 0..7 {
            let (mut work, b, obs) = setup();
            let (io, root) = Transport::interface_fixture(BINDING);
            work.io = Some(io);
            let other = root.join("pending.other");
            let visits = RefCell::new(Vec::new());
            let mut verify = |io: &Transport, _: &Observation, finish: bool, action: Action| {
                assert_eq!(action, Action::Configure);
                let mut visits = visits.borrow_mut();
                visits.push(finish);
                assert_eq!(io.journal_idle().is_ok(), visits.len() == 1);
                if visits.len() == change {
                    std::fs::write(&other, []).unwrap();
                }
                Ok(())
            };
            let mut guard = Guard::new(&mut work, &b, &mut verify);
            let intent = Intent {
                binding: BINDING,
                serial: guard.serial().unwrap(),
                generation: obs.generation,
                action: Action::Configure,
            };
            let claim = guard.claim(intent, &obs);
            if change == 1 {
                assert!(matches!(claim, Err(Error::InProgress)));
                assert_eq!(*visits.borrow(), [false]);
                assert!(work.ims_journal.idle() && work.io().unwrap().ready().is_ok());
                assert_eq!(root.read_dir().unwrap().count(), 1);
                continue;
            }
            let marker = claim.unwrap();
            assert!(work.ims_journal.holds(BINDING));
            if change == 4 {
                std::fs::write(&other, []).unwrap();
            }
            let mut guard = Guard::new(&mut work, &b, &mut verify);
            let outcome = match change {
                5 => Outcome::Rejected,
                6 => Outcome::Unknown,
                _ => Outcome::Confirmed,
            };
            assert_eq!(guard.finish(intent, marker, &obs, outcome), Ok(()));
            if change == 6 {
                assert_eq!(*visits.borrow(), [false, false]);
            } else {
                assert_eq!(*visits.borrow(), [false, false, true]);
            }
            // Another request which began meanwhile stays as it is, and
            // the other services keep their transport.
            assert!(work.ims_journal.idle());
            work.io().unwrap().ready().unwrap();
            let left = (2..=4).contains(&change);
            assert_eq!(root.read_dir().unwrap().count(), usize::from(left));
            assert_eq!(other.exists(), left);
        }
    }

    #[test]
    fn reservation_survives_guard_reconstruction_and_blocks_parallel_handoff() {
        for outcome in [Outcome::Confirmed, Outcome::Rejected] {
            let (mut work, b, obs) = setup();
            let mut io = TransportStub::default();
            let intent = request(&mut work, &obs);
            let marker = pass(&mut work, &b, &mut io, &mut check)
                .claim(Some(intent.serial), intent, &obs)
                .unwrap();
            assert!(marker.owner == BINDING && marker.matches_serial(intent.serial));
            assert!(work.ims_journal.holds(BINDING));
            assert_eq!(allocate(&mut work, &mut None), Err(Error::InProgress));
            assert!(matches!(
                pass(&mut work, &b, &mut io, &mut check).claim(Some(intent.serial), intent, &obs),
                Err(Error::InProgress)
            ));
            assert_eq!(work.serial, 1);
            assert_eq!(*io.log.borrow(), CLAIM);
            // A different MM operation can advance Work's allocator without
            // becoming the owner of the recorded attempt.
            assert_eq!(work.next_serial(), Ok(2));
            assert_eq!(
                pass(&mut work, &b, &mut io, &mut check).finish(intent, marker, &obs, outcome),
                Ok(())
            );
            assert_eq!(io.log.borrow()[CLAIM.len()..], FINISH);
            assert!(work.ims_journal.idle() && !io.stopped && io.outstanding.is_none());
            assert_eq!(allocate(&mut work, &mut None), Ok(3));
        }
    }

    #[test]
    fn preflight_denies_wrong_action_line_packet_and_unissued_serial() {
        for change in 0..11 {
            let (mut work, mut b, mut obs) = setup();
            let mut io = TransportStub::default();
            let mut intent = request(&mut work, &obs);
            let mut issued = Some(intent.serial);
            match change {
                0 => intent.action = Action::Define,
                1 => intent.action = Action::Activate,
                2 => obs.ps = 0,
                3 => obs.ps_act = 0,
                4 => obs.sim_ready = false,
                5 => obs.generation.card_event += 1,
                6 => obs.link = None,
                7 => issued = None,
                8 => intent.serial += 1,
                9 => b
                    .update_line(Line {
                        owner: Binding {
                            generation: 2,
                            ..BINDING
                        },
                        state: LineState::Home,
                    })
                    .unwrap(),
                _ => {
                    // A transition from Home to Pin cannot reuse a live
                    // generation. Start with a locked line instead.
                    b = Backend::new(NonZeroU32::new(1).unwrap());
                    b.update_line(Line {
                        owner: BINDING,
                        state: LineState::Pin,
                    })
                    .unwrap()
                }
            }
            assert!(pass(&mut work, &b, &mut io, &mut check)
                .claim(issued, intent, &obs)
                .is_err());
            assert!(!io.stopped && io.outstanding.is_none() && work.ims_journal.idle());
            assert!(!io.log.borrow().contains(&Reserve));
        }
    }

    #[test]
    fn existing_durable_or_ims_claim_prevents_reserve_even_after_new_guard() {
        let (mut work, b, obs) = setup();
        let intent = request(&mut work, &obs);
        let marker = Attempt::fixture(8, BINDING, 4, 0);
        let mut io = TransportStub {
            outstanding: Some(marker),
            ..Default::default()
        };
        assert!(matches!(
            pass(&mut work, &b, &mut io, &mut check).claim(Some(intent.serial), intent, &obs),
            Err(Error::InProgress)
        ));
        assert!(io.outstanding == Some(marker) && !io.stopped);
        assert_eq!(*io.log.borrow(), [Idle]);
        let mut separate = TransportStub::default();
        work.ims_journal.bind(4, marker).unwrap();
        assert!(matches!(
            pass(&mut work, &b, &mut separate, &mut check).claim(Some(intent.serial), intent, &obs),
            Err(Error::InProgress)
        ));
        assert!(separate.log.borrow().is_empty());
        assert!(work.ims_journal.holds(BINDING));
    }

    #[test]
    fn every_failure_after_reserve_fences_transport_and_preserves_marker() {
        for failure in 1..=CLAIM.len() + FINISH.len() {
            let (mut work, b, obs) = setup();
            let intent = request(&mut work, &obs);
            let mut io = TransportStub {
                fail_at: Some(failure),
                ..Default::default()
            };
            let claim =
                pass(&mut work, &b, &mut io, &mut check).claim(Some(intent.serial), intent, &obs);
            if failure <= 4 {
                assert!(matches!(claim, Err(Error::Stale)));
                assert!(!io.stopped && io.outstanding.is_none() && work.ims_journal.idle());
                assert_eq!(*io.log.borrow(), CLAIM[..failure]);
                continue;
            }
            if failure <= CLAIM.len() {
                assert!(matches!(claim, Err(Error::Aborted)));
            } else {
                let marker = claim.unwrap();
                let result = pass(&mut work, &b, &mut io, &mut check).finish(
                    intent,
                    marker,
                    &obs,
                    Outcome::Confirmed,
                );
                // Only the radio has moved. The entry is ours and closes.
                if FINISH[failure - CLAIM.len() - 1] == Check(true) {
                    assert_eq!(result, Err(Error::Stale));
                    assert!(!io.stopped && io.outstanding.is_none());
                    assert!(work.ims_journal.idle());
                    continue;
                }
                assert_eq!(result, Err(Error::Aborted));
            }
            assert!(io.stopped && io.outstanding.is_some());
            assert_eq!(io.log.borrow().last(), Some(&Unknown));
            assert_eq!(io.log.borrow().iter().filter(|v| **v == Reserve).count(), 1);
            assert!(pass(&mut work, &b, &mut io, &mut check)
                .claim(Some(intent.serial), intent, &obs)
                .is_err());
            assert_eq!(io.log.borrow().iter().filter(|v| **v == Reserve).count(), 1);
        }
    }

    #[test]
    fn completion_checks_exact_tag_part_owner_serial_original_generation_and_backend() {
        for change in 0..7 {
            let (mut work, mut b, mut obs) = setup();
            let mut io = TransportStub::default();
            let mut intent = request(&mut work, &obs);
            let original = pass(&mut work, &b, &mut io, &mut check)
                .claim(Some(intent.serial), intent, &obs)
                .unwrap();
            let mut received = original;
            match change {
                0 => received = Attempt::fixture(original.tag + 1, BINDING, intent.serial, 0),
                1 => received = Attempt::fixture(original.tag, BINDING, intent.serial, 1),
                2 => {
                    received = Attempt::fixture(
                        original.tag,
                        Binding {
                            slot: Slot::One,
                            ..BINDING
                        },
                        intent.serial,
                        0,
                    )
                }
                3 => intent.serial += 1,
                4 => obs.generation.epoch += 1,
                5 => b
                    .update_line(Line {
                        owner: Binding {
                            generation: 2,
                            ..BINDING
                        },
                        state: LineState::Roaming,
                    })
                    .unwrap(),
                _ => intent.action = Action::Activate,
            }
            assert_eq!(
                pass(&mut work, &b, &mut io, &mut check).finish(
                    intent,
                    received,
                    &obs,
                    Outcome::Rejected
                ),
                Err(Error::Aborted)
            );
            assert!(
                io.stopped && io.outstanding == Some(original) && work.ims_journal.holds(BINDING)
            );
            assert!(!io.log.borrow().contains(&Settle));
        }
    }

    #[test]
    fn malformed_reservation_stops_and_an_unknown_result_closes_its_entry() {
        for mismatch in [false, true] {
            let (mut work, b, obs) = setup();
            let mut io = TransportStub {
                mismatch,
                ..Default::default()
            };
            let intent = request(&mut work, &obs);
            let claim =
                pass(&mut work, &b, &mut io, &mut check).claim(Some(intent.serial), intent, &obs);
            if mismatch {
                assert!(matches!(claim, Err(Error::Aborted)));
            } else {
                assert_eq!(
                    pass(&mut work, &b, &mut io, &mut check).finish(
                        intent,
                        claim.unwrap(),
                        &obs,
                        Outcome::Unknown
                    ),
                    Ok(())
                );
                assert!(work.ims_journal.idle());
                assert!(!io.stopped && io.outstanding.is_none());
                assert_eq!(io.log.borrow().last(), Some(&Settle));
                continue;
            }
            assert!(io.stopped && io.outstanding.is_some());
            assert!(!io.log.borrow().contains(&Settle));
            assert_eq!(io.log.borrow().last(), Some(&Unknown));
        }
    }
}
