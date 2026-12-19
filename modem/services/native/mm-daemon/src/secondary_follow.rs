// SPDX-License-Identifier: GPL-2.0-or-later
//! One owner for D18 AutomaticSecond.flight_changed and follow. A clock,
//! rfkill reading, queue delivery or reconciled result cannot arm this timer.
//! The existing MM owner retains the power grant and the journal.
use super::{
    Action, Attempt, Authority, Binding, Controller, Delivery, Due, Effects, Error, Handoff,
    Observation, Outcome, Power, Reason, Request, Result, Slot, Transport, Update, Work,
};
use a22x_radio_service::flight::{port_ready, FOLLOW_MAX_AGE_NS, FOLLOW_NS, SLEEP_NS};
use a22x_telephony::passive::healthy_run;
use std::sync::Arc;

/// Independent primary result, including the driver's full run at the
/// verdict. The owner must use Unknown for any ambiguous operation.
pub(crate) struct Primary {
    pub(crate) attempt: Attempt,
    pub(crate) run_ns: u64,
    pub(crate) obs: Observation,
    pub(crate) outcome: Outcome,
    pub(crate) marker_serial: u64,
}

struct Edge {
    epoch: u32,
    due: Due,
    power: Power,
    confirmed: Observation,
}

/// Callbacks keep this token, never just a timestamp. Equality by allocation
/// prevents a callback from another controller with recycled bus serials.
#[derive(Clone)]
pub(crate) struct Timer(Arc<Edge>);

impl Timer {
    pub(crate) fn at_ns(&self) -> u64 {
        self.0.due.at_ns
    }

    pub(crate) fn monotonic_ns(&self) -> u64 {
        // The core verified that BOOTTIME + FOLLOW_NS fits. MONOTONIC
        // cannot exceed that BOOTTIME sample.
        self.0.confirmed.monotonic_ns + FOLLOW_NS
    }
}

/// One fresh owner observation. No raw state survives the constructor.
/// Authority comes from the independently admitted MM power owner on each
/// check, including the current bus, writer, journal and automatic policy.
pub(crate) struct Check {
    auth: Authority,
    owner: Binding,
    run_ns: u64,
    obs: Observation,
    awake: Option<bool>,
}

impl Check {
    /// Admission proves the live MM writer and bus identity only. The
    /// separate authority for this power operation remains mandatory.
    pub(crate) fn observe(
        ctx: &crate::profiles::Context<'_>,
        io: &Transport,
        auth: Authority,
        switches: impl FnOnce() -> Result<(Observation, Option<bool>)>,
    ) -> Result<Self> {
        let epoch = ctx
            .bus
            .unique_name()
            .strip_prefix(":1.")
            .and_then(|v| v.parse::<u32>().ok())
            .and_then(|v| v.checked_add(1));
        if !auth.owns_name
            || !auth.authorized
            || !auth.journal_clear
            || epoch != Some(auth.epoch)
            || io.owner_epoch() != auth.epoch
            || !ctx.policy.operational()
            || !ctx.bus.channel().is_connected()
            || AutomaticSecond::initial_profile().is_err()
            || !ctx.policy.permit_write(ctx.bus, None)
        {
            return Err(Error::Rejected);
        }
        ctx.policy
            .verify_writer(ctx.bus)
            .map_err(|_| Error::Aborted)?;
        let run_ns = ctx.source.epoch().ok_or(Error::Stale)?;
        let owner = ctx.core.line(Slot::Two).owner;
        let state = ctx.source.nodes.read(crate::nodes::Node::State)?;
        let (obs, awake) = switches()?;
        if !ctx.bus.channel().is_connected() || !ctx.policy.operational() {
            return Err(Error::Aborted);
        }
        Self::checked(auth, owner, run_ns, obs, awake, &state)
    }

    fn checked(
        auth: Authority,
        owner: Binding,
        run_ns: u64,
        obs: Observation,
        awake: Option<bool>,
        state: &[u8],
    ) -> Result<Self> {
        if owner.slot != Slot::Two
            || matches!(owner.generation, 0 | u64::MAX)
            || obs.monotonic_ns < run_ns
        {
            return Err(Error::Stale);
        }
        let checked = a22x_profile_primary::secondary::status(state, run_ns, healthy_run)
            .map_err(|_| Error::Stale)?;
        if !port_ready(|key| checked.flight_value(key)) {
            return Err(Error::WrongState);
        }
        Ok(Self {
            auth,
            owner,
            run_ns,
            obs,
            awake,
        })
    }
}

/// Own this together with the original Controller for exactly one admitted
/// run and bus lifetime. Never move a timer to a replacement service.
pub(crate) struct AutomaticSecond {
    pub(crate) radio: Controller,
    run_ns: u64,
    held: bool,
    timer: Option<Timer>,
    prepared: Option<(Attempt, Timer, Observation)>,
}

impl AutomaticSecond {
    // Admission checks the installed R1 unit against these exact bytes.
    // This selects the profile reducer only. It cannot grant an operation
    // to the transport or to the separate flight controller.
    pub(crate) fn initial_profile() -> Result<bool> {
        profile_mode(include_str!("../profile/a22x-modemd-r1.service.in"))
    }

    pub(crate) fn new(radio: Controller, run_ns: u64) -> Result<Self> {
        if matches!(run_ns, 0 | u64::MAX) || (run_ns / 1_000_000) as u32 == 0 {
            return Err(Error::Stale);
        }
        Ok(Self {
            radio,
            run_ns,
            held: false,
            timer: None,
            prepared: None,
        })
    }

    /// The normal startup path must stay held even on an immediate reversal
    /// that no passive sample could have seen.
    pub(crate) fn flight_run_clear(&self, run_ns: u64) -> bool {
        self.run_ns == run_ns && !self.held
    }

    /// Revoke both halves of a pending callback before surrendering the
    /// owner. The controller still records any unsettled handoff as unknown.
    pub(crate) fn owner_lost(&mut self) -> Update {
        self.timer = None;
        self.prepared = None;
        self.held = true;
        self.radio.owner_lost()
    }

    /// Use in place of Controller::complete for primary Flight only.
    /// interrupt consumes the registration and receiver invalidations in
    /// order, including the old inbox if present. Failure blocks the timer
    /// without hiding the confirmed primary result or its retire effects.
    pub(crate) fn flight_changed(
        &mut self,
        auth: Authority,
        primary: Primary,
        interrupt: impl FnOnce(u64, &Effects) -> bool,
    ) -> Result<Update> {
        let Primary {
            attempt,
            run_ns,
            obs,
            outcome,
            marker_serial,
        } = primary;
        if attempt.reason != Reason::Flight || attempt.owner.slot != Slot::One {
            return Err(Error::Stale);
        }
        let outcome = if run_ns == self.run_ns && run_ns <= obs.monotonic_ns {
            outcome
        } else {
            Outcome::Unknown
        };
        let mut update = self
            .radio
            .complete(auth, attempt, obs, outcome, marker_serial)?;
        // A confirmed primary flight transition ends normal startup even
        // if automatic follow is disabled. Ambiguity never reopens it.
        if update.effects.uncertain.is_some()
            || matches!(
                update.effects.action,
                Action::Settled {
                    outcome: Outcome::Confirmed,
                    ..
                }
            )
        {
            self.held = true;
        }
        if self.timer().is_none() {
            self.timer = None;
        }
        if let Some(due) = update.effects.follow {
            // Only radio-core's FlightChanged with automatic_second set
            // produces this field, after the marker has also been checked.
            if interrupt(run_ns, &update.effects) {
                update.effects.clear_registration = false;
                update.effects.stop_receivers = false;
                self.timer = Some(Timer(Arc::new(Edge {
                    epoch: attempt.epoch,
                    due,
                    power: attempt.power,
                    confirmed: obs,
                })));
            } else {
                self.radio.service.cancel_follow(self.radio.epoch, due);
                update.effects.follow = None;
                update.effects.deadline_ns = self.radio.deadline_ns();
            }
        }
        Ok(update)
    }

    pub(crate) fn timer(&self) -> Option<&Timer> {
        self.timer.as_ref().filter(|t| {
            self.radio.epoch == t.0.epoch && self.radio.service.pending_follow() == Some(t.0.due)
        })
    }

    pub(crate) fn cancel(&mut self, timer: &Timer) -> bool {
        if !self
            .timer
            .as_ref()
            .is_some_and(|t| Arc::ptr_eq(&t.0, &timer.0))
        {
            return false;
        }
        self.timer = None;
        self.radio.service.cancel_follow(timer.0.epoch, timer.0.due)
    }

    fn check(
        &mut self,
        work: &mut Work,
        timer: &Timer,
        observe: impl FnOnce(&Transport) -> Result<Check>,
    ) -> Result<Check> {
        let io = work.io()?;
        io.ready()?;
        let fresh = observe(io)?;
        self.radio.check(fresh.auth)?;
        let edge = &timer.0;
        let obs = fresh.obs;
        let boot = obs
            .boot_ns
            .checked_sub(edge.confirmed.boot_ns)
            .ok_or(Error::Stale)?;
        let mono = obs
            .monotonic_ns
            .checked_sub(edge.confirmed.monotonic_ns)
            .ok_or(Error::Stale)?;
        if boot >= FOLLOW_MAX_AGE_NS {
            return Err(Error::Timeout);
        }
        if fresh.auth.epoch != io.owner_epoch()
            || fresh.auth.epoch != edge.epoch
            || !fresh.auth.journal_clear
            || self.radio.uncertain().is_some()
            || self.radio.mode_uncertain().is_some()
            || self.run_ns != fresh.run_ns
            || self.radio.service.binding(Slot::Two) != Some(fresh.owner)
            || obs.monotonic_ns > obs.boot_ns
            || obs.boot_ns < timer.at_ns()
            || obs.monotonic_ns < timer.monotonic_ns()
            || boot.abs_diff(mono) >= SLEEP_NS
            || fresh.awake != Some(edge.power == Power::On)
        {
            return Err(Error::Stale);
        }
        io.confirm_line(fresh.owner)?;
        Ok(fresh)
    }

    /// Poll the existing deadline, without a second 300 ms delay. An early
    /// poll leaves it armed. After it fires, even a failed read spends it.
    pub(crate) fn follow(
        &mut self,
        work: &mut Work,
        timer: &Timer,
        now_ns: u64,
        observe: impl FnOnce(&Transport) -> Result<Check>,
    ) -> Result<Update> {
        if now_ns < timer.at_ns() || !self.timer().is_some_and(|t| Arc::ptr_eq(&t.0, &timer.0)) {
            return Err(Error::Stale);
        }
        self.timer = None;
        let due = timer.0.due;
        let result = (|| {
            work.io()?.journal_idle()?;
            let fresh = self.check(work, timer, observe)?;
            if fresh.obs.boot_ns < now_ns {
                return Err(Error::Stale);
            }
            let update = self.radio.request(
                fresh.auth,
                fresh.owner,
                work.next_serial()?,
                fresh.obs,
                Request::Follow {
                    edge: due.edge,
                    owns_name: fresh.auth.owns_name,
                    port_ready: true, // Check::checked required the complete port record
                },
            )?;
            if let Action::Switch(attempt) = update.effects.action {
                // A plain dispatch cannot skip the second full observation.
                self.radio.handoff = Handoff::Unavailable;
                self.prepared = Some((attempt, timer.clone(), fresh.obs));
            }
            Ok(update)
        })();
        // On success core already consumed it. On failure it may still be
        // blocking probes even when the owner cannot take another sample.
        self.radio.service.cancel_follow(timer.0.epoch, due);
        result
    }

    /// The owner has reserved its single ticket. Its fresh authority must
    /// attest to that exact reservation, with no other journal entry.
    /// A failed recheck spends the decision without calling submit. Settle
    /// with radio.complete and a fresh authority. Written still needs an
    /// independent verdict. An ambiguous handoff is never retried.
    pub(crate) fn dispatch_follow(
        &mut self,
        work: &mut Work,
        attempt: Attempt,
        observe: impl FnOnce(&Transport) -> Result<Check>,
        submit: impl FnOnce(&mut Transport, Attempt) -> Result<Delivery>,
    ) -> Result<Delivery> {
        let (_, timer, prior) = self
            .prepared
            .take_if(|p| p.0 == attempt)
            .ok_or(Error::Stale)?;
        if self.radio.service.pending() != Some(attempt) {
            return Err(Error::Stale);
        }
        let fresh = self.check(work, &timer, observe)?;
        if fresh.owner != attempt.owner
            || fresh.obs.boot_ns < prior.boot_ns
            || fresh.obs.monotonic_ns < prior.monotonic_ns
        {
            return Err(Error::Stale);
        }
        self.radio.handoff = Handoff::Ready;
        self.radio
            .dispatch(work, fresh.auth, attempt, fresh.obs, submit)
    }
}

fn profile_mode(unit: &str) -> Result<bool> {
    let mut automatic = false;
    let mut initial = None;
    for line in unit.lines() {
        match line {
            "Environment=A22X_SIM2_AUTOMATIC=1" if !automatic => automatic = true,
            "Environment=A22X_SIM2_PROFILES=home" if initial.is_none() => initial = Some(false),
            "Environment=A22X_SIM2_PROFILES=initial" if initial.is_none() => initial = Some(true),
            _ if line.contains("A22X_SIM2_AUTOMATIC") || line.contains("A22X_SIM2_PROFILES") => {
                return Err(Error::Unsupported);
            }
            _ => {}
        }
    }
    initial.filter(|_| automatic).ok_or(Error::Unsupported)
}

#[cfg(test)]
#[allow(dead_code)]
#[path = "../../../profile-primary/tests/second_owner/cases.rs"]
mod d18;

#[cfg(test)]
mod tests {
    use super::super::{File, Ims, Method};
    use super::*;

    #[test]
    fn only_a_single_supported_pinned_profile_selects_the_startup_mode() {
        const AUTOMATIC: &str = "Environment=A22X_SIM2_AUTOMATIC=1";
        const HOME: &str = "Environment=A22X_SIM2_PROFILES=home";
        const INITIAL: &str = "Environment=A22X_SIM2_PROFILES=initial";
        assert!(AutomaticSecond::initial_profile().unwrap());
        assert!(!profile_mode(&format!("{AUTOMATIC}\n{HOME}")).unwrap());
        for unit in [
            String::new(),
            INITIAL.to_owned(),
            AUTOMATIC.to_owned(),
            format!("{AUTOMATIC}\n{AUTOMATIC}\n{INITIAL}"),
            format!("{AUTOMATIC}\n{HOME}\n{INITIAL}"),
            format!("{AUTOMATIC}\n{HOME}\n{HOME}"),
            format!("{AUTOMATIC}\n{INITIAL}x"),
            format!("Environment=A22X_SIM2_AUTOMATIC=0\n{INITIAL}"),
        ] {
            assert!(matches!(profile_mode(&unit), Err(Error::Unsupported)));
        }
    }

    const RUN: u64 = 10_000_123;
    const AUTH: Authority = Authority {
        epoch: 9,
        owns_name: true,
        authorized: true,
        journal_clear: true,
    };
    const A: Binding = Binding {
        slot: Slot::One,
        generation: 1,
    };
    const B: Binding = Binding {
        slot: Slot::Two,
        generation: 1,
    };
    const SECOND: Binding = Binding { generation: 2, ..B };
    const OBS: Observation = Observation {
        boot_ns: 31_000_000_000,
        monotonic_ns: 30_000_000_000,
        blocked: true,
        idle: false,
    };
    const STATUS: &str = concat!(
        "d17d_run=10000123 d17e_run=10000123 t_first=10 d17d_v=1 d17q_v=1 ",
        "blocked=0 stop=0 finished=0 error=0 d17c_ready=1 d17c_uncertain=0 ",
        "d17q_seq1=0 d17q_bad1=0 d17q_seq0=0 d17q_bad0=0 dpm_lost=0 ",
        "irq_rc=0 sms_bad=0 sms_seen=2 sms_acked=2\n",
    );

    fn later(delta: u64) -> Observation {
        Observation {
            boot_ns: OBS.boot_ns + delta,
            monotonic_ns: OBS.monotonic_ns + delta,
            ..OBS
        }
    }

    fn view(auth: Authority, obs: Observation) -> Result<Check> {
        Check::checked(auth, SECOND, RUN, obs, Some(false), STATUS.as_bytes())
    }

    fn decision(update: Update) -> Attempt {
        let Action::Switch(a) = update.effects.action else {
            panic!()
        };
        a
    }

    #[test]
    fn one_bounded_status_must_prove_the_full_run_and_every_port_counter() {
        let obs = later(FOLLOW_NS);
        assert!(view(AUTH, obs).is_ok());
        for raw in [
            STATUS.replace("10000123", "10000124"),
            STATUS.replace("sms_acked=2", "sms_acked=1"),
            STATUS.replace("d17c_uncertain=0", "d17c_uncertain=1"),
            STATUS.replace("d17q_seq1=0 ", ""),
            STATUS.replace("dpm_lost=0", "dpm_lost=0 dpm_lost=0"),
            STATUS.replace("irq_rc=0", "irq_rc=-1"),
            STATUS.replace("t_first=10", "t_first=11"),
            STATUS.replace("sms_seen=2", "sms_seen=2x"),
            STATUS.replace("sms_bad=0", "sms_bad=0 error=0"),
            " ".repeat(4097),
        ] {
            assert!(Check::checked(AUTH, SECOND, RUN, obs, None, raw.as_bytes()).is_err());
        }
    }

    fn primary(automatic: bool, written: bool) -> (AutomaticSecond, Work, Primary) {
        let (io, root) = Transport::interface_fixture(A);
        let mut work = Work::new(Some(io));
        let mut radio = Controller::open(File::open(root).unwrap(), AUTH.epoch).unwrap();
        radio.bind(AUTH, A).unwrap();
        radio.bind(AUTH, B).unwrap();
        let _ = radio
            .sample(
                AUTH,
                A,
                Observation {
                    blocked: false,
                    ..OBS
                },
            )
            .unwrap();
        let _ = radio
            .prepare(
                AUTH,
                A,
                work.next_serial().unwrap(),
                OBS,
                Method::Enable(false),
            )
            .unwrap();
        let attempt = decision(
            radio
                .radio(
                    AUTH,
                    A,
                    work.next_serial().unwrap(),
                    OBS,
                    Ims::Down,
                    automatic,
                )
                .unwrap(),
        );
        if written {
            radio
                .dispatch(&mut work, AUTH, attempt, OBS, |_, _| Ok(Delivery::Written))
                .unwrap();
        }
        let owner = AutomaticSecond::new(radio, RUN).unwrap();
        assert!(owner.timer().is_none() && owner.flight_run_clear(RUN));
        (
            owner,
            work,
            Primary {
                attempt,
                run_ns: RUN,
                obs: OBS,
                outcome: Outcome::Confirmed,
                marker_serial: 2,
            },
        )
    }

    fn armed() -> (AutomaticSecond, Work, Timer) {
        let (mut owner, mut work, p) = primary(true, true);
        let settled = owner
            .flight_changed(AUTH, p, |run, effects| {
                assert_eq!(run, RUN);
                assert!(effects.clear_registration && effects.stop_receivers);
                assert_eq!(effects.retire, [Some(A), Some(B)]);
                true
            })
            .unwrap();
        assert!(!settled.effects.clear_registration && !settled.effects.stop_receivers);
        assert!(settled.effects.disconnect_data);
        assert!(!owner.flight_run_clear(RUN));
        let timer = owner.timer().unwrap().clone();
        assert_eq!(timer.at_ns(), OBS.boot_ns + FOLLOW_NS);
        owner.radio.bind(AUTH, SECOND).unwrap();
        *work.io().unwrap() = Transport::interface_fixture(SECOND).0;
        (owner, work, timer)
    }

    #[test]
    fn only_a_confirmed_primary_transition_can_schedule_or_end_a_lease() {
        for (automatic, written, outcome, run, marker, uncertain) in [
            (true, false, Outcome::Confirmed, RUN, 2, true),
            (true, true, Outcome::Unknown, RUN, 2, true),
            (true, true, Outcome::Confirmed, RUN + 1, 2, true),
            (true, true, Outcome::Confirmed, RUN, 0, true),
            (true, true, Outcome::Rejected, RUN, 2, false),
            (false, true, Outcome::Confirmed, RUN, 2, false),
        ] {
            let (mut owner, _, mut p) = primary(automatic, written);
            p.outcome = outcome;
            p.run_ns = run;
            p.marker_serial = marker;
            let update = owner.flight_changed(AUTH, p, |_, _| panic!()).unwrap();
            assert_eq!(update.effects.uncertain.is_some(), uncertain);
            assert_eq!(owner.flight_run_clear(RUN), outcome == Outcome::Rejected);
            assert!(owner.timer().is_none() && update.effects.follow.is_none());
            assert!(owner.radio.service.pending_follow().is_none());
        }
        let (mut owner, _, p) = primary(true, true);
        let update = owner.flight_changed(AUTH, p, |_, _| false).unwrap();
        assert!(update.effects.clear_registration && update.effects.stop_receivers);
        assert!(update.effects.follow.is_none() && update.effects.deadline_ns.is_none());
        assert!(!owner.flight_run_clear(RUN));
    }

    #[test]
    fn due_once_only_and_ambiguous_handoff_cannot_be_retried() {
        let (mut owner, mut work, timer) = armed();
        let due = timer.at_ns();
        assert!(matches!(
            owner.follow(&mut work, &timer, due - 1, |_| panic!()),
            Err(Error::Stale)
        ));
        let a = decision(
            owner
                .follow(&mut work, &timer, due, |_| view(AUTH, later(FOLLOW_NS)))
                .unwrap(),
        );
        assert_eq!(
            (a.reason, a.owner, a.power),
            (Reason::Follow, SECOND, Power::Off)
        );
        assert!(owner.timer().is_none());
        assert!(owner.follow(&mut work, &timer, due, |_| panic!()).is_err());
        assert!(owner
            .radio
            .dispatch(&mut work, AUTH, a, later(FOLLOW_NS), |_, _| panic!())
            .is_err());
        let again = later(FOLLOW_NS + 1);
        let result = owner
            .dispatch_follow(
                &mut work,
                a,
                |_| view(AUTH, again),
                |_, b| {
                    assert_eq!(a, b);
                    Ok(Delivery::Unknown)
                },
            )
            .unwrap();
        assert!(matches!(result, Delivery::Unknown));
        assert!(owner
            .dispatch_follow(&mut work, a, |_| panic!(), |_, _| panic!())
            .is_err());
        let done = owner
            .radio
            .complete(AUTH, a, again, Outcome::Confirmed, 0)
            .unwrap();
        assert!(done.effects.uncertain.is_some());
        assert!(owner.radio.uncertain().is_some() && owner.timer().is_none());
    }

    #[test]
    fn denial_read_failure_missing_binding_and_age_consume_only_the_due_callback() {
        for denied in 0..10 {
            let (mut owner, mut work, timer) = armed();
            let due = timer.at_ns();
            if denied == 9 {
                let _ = owner.radio.interrupt(SECOND).unwrap();
            }
            let result = owner.follow(&mut work, &timer, due, |_| {
                let obs = later(FOLLOW_NS);
                match denied {
                    0 => view(
                        Authority {
                            authorized: false,
                            ..AUTH
                        },
                        obs,
                    ),
                    1 => view(
                        Authority {
                            journal_clear: false,
                            ..AUTH
                        },
                        obs,
                    ),
                    2 => view(Authority { epoch: 10, ..AUTH }, obs),
                    3 => view(
                        Authority {
                            owns_name: false,
                            ..AUTH
                        },
                        obs,
                    ),
                    4 => Err(Error::Protocol),
                    5 => view(AUTH, later(FOLLOW_MAX_AGE_NS)),
                    6 => view(
                        AUTH,
                        Observation {
                            monotonic_ns: OBS.monotonic_ns,
                            ..obs
                        },
                    ),
                    7 => Check::checked(
                        AUTH,
                        SECOND,
                        RUN + 1,
                        obs,
                        None,
                        STATUS.replace("10000123", "10000124").as_bytes(),
                    ),
                    8 => Check::checked(AUTH, B, RUN, obs, None, STATUS.as_bytes()),
                    _ => panic!(),
                }
            });
            assert!(result.is_err());
            assert!(owner.timer().is_none() && owner.radio.service.pending_follow().is_none());
            assert!(owner.radio.service.pending().is_none() && owner.radio.deadline_ns().is_none());
            assert!(owner.follow(&mut work, &timer, due, |_| panic!()).is_err());
        }
    }

    #[test]
    fn recheck_rejects_bad_port_or_stale_clock_without_handoff() {
        for invalid in 0..5 {
            let (mut owner, mut work, timer) = armed();
            let due = timer.at_ns();
            let obs = later(FOLLOW_NS + 1);
            let a = decision(
                owner
                    .follow(&mut work, &timer, due, |_| view(AUTH, obs))
                    .unwrap(),
            );
            let result = owner.dispatch_follow(
                &mut work,
                a,
                |_| match invalid {
                    0 => view(AUTH, later(FOLLOW_MAX_AGE_NS)),
                    1 => view(AUTH, later(FOLLOW_NS)),
                    2 => view(
                        Authority {
                            journal_clear: false,
                            ..AUTH
                        },
                        obs,
                    ),
                    3 => Check::checked(
                        AUTH,
                        SECOND,
                        RUN,
                        obs,
                        None,
                        STATUS.replace("sms_acked=2", "sms_acked=1").as_bytes(),
                    ),
                    _ => Check::checked(
                        AUTH,
                        SECOND,
                        RUN,
                        obs,
                        None,
                        STATUS.replace("d17c_ready=1", "d17c_ready=0").as_bytes(),
                    ),
                },
                |_, _| panic!(),
            );
            assert!(result.is_err());
            assert!(owner
                .dispatch_follow(&mut work, a, |_| panic!(), |_, _| panic!())
                .is_err());
            let done = owner
                .radio
                .complete(AUTH, a, later(FOLLOW_MAX_AGE_NS), Outcome::Rejected, 0)
                .unwrap();
            assert!(done.effects.uncertain.is_none());
        }
    }

    #[test]
    fn retirement_removes_the_timer_or_prepared_handoff_and_preserves_uncertainty() {
        for prepared in [false, true] {
            let (mut owner, mut work, timer) = armed();
            let deadline = timer.at_ns();
            let pending = prepared.then(|| {
                decision(
                    owner
                        .follow(&mut work, &timer, deadline, |_| {
                            view(AUTH, later(FOLLOW_NS))
                        })
                        .unwrap(),
                )
            });
            let result = owner.owner_lost();
            assert_eq!(result.effects.uncertain.is_some(), prepared);
            assert!(owner.prepared.is_none() && owner.timer.is_none());
            assert!(!owner.flight_run_clear(RUN));
            assert!(owner
                .follow(&mut work, &timer, deadline, |_| panic!())
                .is_err());
            if let Some(attempt) = pending {
                assert!(owner
                    .dispatch_follow(&mut work, attempt, |_| panic!(), |_, _| panic!())
                    .is_err());
            }
        }
    }

    #[test]
    fn stale_repeated_and_foreign_cancellation_do_not_steal_an_edge() {
        let (mut owner, _, timer) = armed();
        let (mut other, _, foreign) = armed();
        assert!(!other.cancel(&timer));
        assert!(other.cancel(&foreign));
        assert!(!other.cancel(&foreign));
        let due = timer.0.due;
        assert!(!owner.radio.service.cancel_follow(10, due));
        assert!(!owner.radio.service.cancel_follow(
            9,
            Due {
                at_ns: due.at_ns + 1,
                ..due
            }
        ));
        assert!(owner.cancel(&timer));
        assert!(!owner.cancel(&timer));
        assert!(!owner.radio.service.cancel_follow(9, due));
        assert!(owner.radio.deadline_ns().is_none());
    }

    fn reverse(owner: &mut AutomaticSecond, work: &mut Work) -> Primary {
        let one = Binding { generation: 2, ..A };
        owner.radio.bind(AUTH, one).unwrap();
        *work.io().unwrap() = Transport::interface_fixture(one).0;
        let obs = later(1);
        let _ = owner
            .radio
            .prepare(
                AUTH,
                one,
                work.next_serial().unwrap(),
                obs,
                Method::Enable(true),
            )
            .unwrap();
        let attempt = decision(
            owner
                .radio
                .radio(AUTH, one, work.next_serial().unwrap(), obs, Ims::Down, true)
                .unwrap(),
        );
        assert_eq!(attempt.power, Power::On);
        owner
            .radio
            .dispatch(work, AUTH, attempt, obs, |_, _| Ok(Delivery::Written))
            .unwrap();
        Primary {
            attempt,
            run_ns: RUN,
            obs,
            outcome: Outcome::Confirmed,
            marker_serial: 4,
        }
    }

    #[test]
    fn fast_reversal_replaces_the_timer_and_requires_fresh_awake_proof() {
        for awake in [None, Some(false), Some(true)] {
            let (mut owner, mut work, old) = armed();
            let event = reverse(&mut owner, &mut work);
            let settled = owner
                .flight_changed(AUTH, event, |_, e| e.clear_registration && e.stop_receivers)
                .unwrap();
            assert!(!settled.effects.disconnect_data && !owner.flight_run_clear(RUN));
            let timer = owner.timer().unwrap().clone();
            assert_eq!(timer.at_ns(), old.at_ns() + 1);
            assert!(!owner.cancel(&old));
            assert!(!owner.radio.service.cancel_follow(AUTH.epoch, old.0.due));
            assert!(owner
                .follow(&mut work, &old, timer.at_ns(), |_| panic!())
                .is_err());
            let two = Binding { generation: 3, ..B };
            owner.radio.bind(AUTH, two).unwrap();
            *work.io().unwrap() = Transport::interface_fixture(two).0;
            let current = later(FOLLOW_NS + 1);
            let observe =
                |_: &Transport| Check::checked(AUTH, two, RUN, current, awake, STATUS.as_bytes());
            let request = owner.follow(&mut work, &timer, timer.at_ns(), observe);
            if awake == Some(true) {
                let a = decision(request.unwrap());
                assert_eq!((a.owner, a.power), (two, Power::On));
                let delivery = owner
                    .dispatch_follow(&mut work, a, observe, |_, _| Ok(Delivery::Written))
                    .unwrap();
                assert!(matches!(delivery, Delivery::Written));
                let done = owner
                    .radio
                    .complete(AUTH, a, current, Outcome::Confirmed, 0)
                    .unwrap();
                assert!(done.effects.clear_registration && done.effects.uncertain.is_none());
            } else {
                assert!(request.is_err());
            }
            assert!(owner.timer().is_none() && owner.radio.deadline_ns().is_none());
        }
    }

    include!("secondary_follow_d18.rs");
}
