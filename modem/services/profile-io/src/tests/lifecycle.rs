// SPDX-License-Identifier: MIT
//! Full profile-service transition tests, with synthetic file and ring observations.
use super::*;
use a22x_profile_home::Node;
use a22x_profile_service::{Cut, Evidence, Observation as Line, Update, Work};

fn evidence() -> Observation {
    let current=Line::parse(b"version=2 run_ns=1000000000 channel=195 boundary=1 card_event=3 cs_event=4 ps_event=5 epoch=1 events=5 status=READY cs=2 ps=2 cs_act=3 ps_act=3\n").unwrap();
    Observation {
        current,
        evidence: Evidence {
            current_line: true,
            no_flight: true,
            same_bus_owned: true,
            awake: true,
            query_idle: true,
            objects: true,
            idle: true,
            primary_query_done: true,
            wake_offset_ns: Some(0),
            quiet_since_monotonic_ns: Some(SEC),
            port_ready: true,
            observed_generation: Some(1),
            line_generation: Some(1),
            registration_count: Some(1),
            lost: Some(0),
            crosscheck: Some(current),
            mms_idle: true,
            legacy: Legacy {
                flags: Some(0),
                d_run: Some(SEC),
                e_run: Some(SEC),
                no_apn_override: true,
                data_enabled: true,
                ims_unregistered: true,
                no_initial_pending: true,
                allowed_modes: 8,
                attach_exists: Some(false),
                device_present: true,
            },
        },
    }
}

struct Ring {
    now: u64,
    phase: u8,
    current: bool,
    answers: usize,
}
impl Source for Ring {
    fn read(&mut self, n: Node, dst: &mut [u8]) -> home::Result<usize> {
        let row = |ch| {
            format!("version=1 run_ns={SEC} channel={ch} boundary=1 card_event=3 cs_event=4 ps_event=5 epoch=1 events=5 status=READY cs=2 ps=2 cs_act=3 ps_act=3 gaps=0 card_ns={SEC} cs_ns={SEC} ps_ns={SEC}\n")
        };
        let receipt = |ch, phase| {
            format!("version=1 run_ns={SEC} channel={ch} epoch=1 card_event=3 serial={} phase={phase} event={}\n",u8::from(phase!=0),if phase==3 {11} else {0})
        };
        let data = match n {
            Node::State => "t_first=1000 error=0 finished=0 blocked=0 stop=0\n".to_string(),
            Node::Head => format!(
                "version=1 run_ns={SEC} control=2 source={} head={} continuous=1\n",
                2 * SEC,
                if self.phase == 3 { 11 } else { 10 }
            ),
            Node::Dual => row(193) + &row(195),
            Node::Home => receipt(193, 0) + &receipt(195, self.phase),
            Node::Sec => {
                self.answers += 1;
                "10 opaque\n11 19 ipc1 0a02/2 06303031303130\n".to_string()
            }
        };
        dst[..data.len()].copy_from_slice(data.as_bytes());
        Ok(data.len())
    }
    fn clocks(&self) -> Clocks {
        clock(self.now)
    }
    fn current(&self, _: &Cut) -> bool {
        self.current
    }
}

struct Test {
    tree: Fixture,
    f: Files,
    service: Service,
    ring: Ring,
    obs: Observation,
}
impl Test {
    fn start() -> Self {
        let tree = Fixture::new();
        let f = tree.files();
        let mut service = Service::new(true);
        let _ = service.bind(OWNER).unwrap();
        Self {
            tree,
            f,
            service,
            ring: Ring {
                now: NOW,
                phase: 0,
                current: true,
                answers: 0,
            },
            obs: evidence(),
        }
    }
    fn track(&mut self) -> Ticket {
        let now = self.ring.clocks();
        self.f
            .snapshot(OWNER, now)
            .unwrap()
            .fill_legacy(&mut self.obs.evidence.legacy);
        self.service
            .observe(OWNER, now, self.obs)
            .unwrap()
            .ticket
            .unwrap()
    }
    fn inspect(&mut self) -> Ticket {
        let t = self.track();
        let now = self.ring.clocks();
        let out = self.f.inspect(t, now, &mut self.ring).unwrap();
        assert!(out.ticket == t);
        assert!(self.f.inspect(t, now, &mut self.ring).is_err());
        self.service
            .complete(t, now, out.result, self.obs)
            .unwrap()
            .ticket
            .unwrap()
    }
    fn claim(&mut self, t: Ticket) -> Update {
        let now = self.ring.clocks();
        assert!(self
            .f
            .apply(OWNER, t.serial() + 1, now, Request::Claim(t))
            .is_err());
        let out = self
            .f
            .apply(OWNER, t.serial(), now, Request::Claim(t))
            .unwrap()
            .unwrap();
        let Completion::Claimed(outcome) = out.result else {
            panic!()
        };
        assert_eq!(outcome, Outcome::Confirmed);
        assert!(self
            .f
            .apply(OWNER, t.serial(), now, Request::Claim(t))
            .is_err());
        self.f
            .snapshot(OWNER, now)
            .unwrap()
            .fill_legacy(&mut self.obs.evidence.legacy);
        self.service
            .complete(t, now, Completion::Claimed(outcome), self.obs)
            .unwrap()
    }
    fn before_begin(&mut self) -> Ticket {
        let t = self.inspect();
        assert!(t.effect() == Effect::ClaimLookup);
        let next = self.claim(t).ticket.unwrap();
        assert!(next.effect() == Effect::Begin);
        next
    }
    fn begin(&mut self, t: Ticket, d: Delivery) -> Outcome {
        let now = self.ring.clocks();
        let out = self
            .f
            .begin_with(
                t,
                now,
                &mut self.ring,
                &mut self.service,
                self.obs,
                || Ok(t.serial()),
                |serial, data| {
                    assert_eq!(serial, t.serial());
                    assert_eq!(data.len(), 168);
                    d
                },
            )
            .unwrap();
        let Completion::Begun(outcome) = out.result else {
            panic!()
        };
        assert!(self
            .f
            .begin(
                t,
                now,
                &mut self.ring,
                &mut self.service,
                self.obs,
                |_| panic!("replay")
            )
            .is_err());
        let _ = self
            .service
            .complete(t, now, Completion::Begun(outcome), self.obs)
            .unwrap();
        outcome
    }
    fn poll(&mut self, phase: u8) -> Update {
        self.ring.phase = phase;
        self.ring.now = self.service.deadline_ns().unwrap();
        let ticket = self.track();
        assert!(ticket.effect() == Effect::Poll);
        let now = self.ring.clocks();
        let ready = self.f.poll_home(ticket, now, &mut self.ring).unwrap();
        self.service
            .complete(ticket, now, ready.result, self.obs)
            .unwrap()
    }
    fn resolved(&mut self) {
        let t = self.before_begin();
        assert_eq!(self.begin(t, Delivery::Written), Outcome::Confirmed);
        assert!(self.poll(2).ticket.is_none());
        let t = self.poll(3).ticket.unwrap();
        assert!(matches!(t.effect(),Effect::ClaimPair(p) if p==PAIR));
        assert!(self.claim(t).ticket.is_none());
        assert_eq!(self.service.work(), Work::Resolved);
        assert_eq!(self.service.home().unwrap().as_str(), "00101");
        assert_eq!(self.ring.answers, 1);
        assert!(self.f.uncertain().is_none());
    }
    fn start_settings(&mut self) -> Ticket {
        self.ring.now += SEC;
        let t = self.track();
        let req = Request::ReadSettings {
            ticket: t,
            device: "a22x-slot2",
            home: self.service.home().unwrap(),
        };
        assert!(self
            .f
            .apply(OWNER, t.serial(), self.ring.clocks(), req)
            .unwrap()
            .is_none());
        assert!(self.f.deadline_ns().is_some());
        t
    }
    fn before_submit(&mut self) -> Ticket {
        self.resolved();
        let t = self.start_settings();
        let now = self.ring.clocks();
        let mut end = None;
        for i in 1..=9 {
            let msg = settings::call(&mut self.f.settings.as_mut().unwrap().1, i, self.ring.now);
            let reply = settings::response(&msg, settings::PIN_TWO, i >= 6);
            end = self.f.dispatch(self.ring.now, &reply);
        }
        let end = end.unwrap();
        assert!(self.f.deadline_ns().is_none());
        assert!(t == end.ticket);
        let build = self
            .service
            .complete(t, now, end.result, self.obs)
            .unwrap()
            .ticket
            .unwrap();
        let req = Request::Build(build);
        let ready = self
            .f
            .apply(OWNER, build.serial(), now, req)
            .unwrap()
            .unwrap();
        let attach = self
            .service
            .complete(build, now, ready.result, self.obs)
            .unwrap()
            .ticket
            .unwrap();
        assert!(attach.effect() == Effect::ClaimAttach);
        let send = self.claim(attach).ticket.unwrap();
        assert!(matches!(send.effect(), Effect::Submit(_)));
        send
    }
}

#[test]
fn secondary_from_inspect_through_settings_and_single_submit() {
    let mut t = Test::start();
    let send = t.before_submit();
    let now = t.ring.clocks();
    let mut writes = 0;
    let ready =
        t.f.submit(send, now, &mut t.service, t.obs, |body| {
            assert_eq!(body.len(), 320);
            writes += 1;
            Outcome::Confirmed
        })
        .unwrap();
    assert_eq!(writes, 1);
    let _ = t.service.complete(send, now, ready.result, t.obs).unwrap();
    assert_eq!(t.service.work(), Work::Submitted);
    assert!(t
        .f
        .submit(send, now, &mut t.service, t.obs, |_| panic!("replay"))
        .is_err());
    assert!(t.f.uncertain().is_none());
}

#[test]
fn shared_index_reaches_the_same_authorized_body() {
    fn submitted(shared: bool) -> [u8; 320] {
        let mut t = Test::start();
        if shared {
            write(&t.tree.path("policy/index"), 0o600, projection::SHARED);
            t.f = t.tree.files();
        }
        let ticket = t.before_submit();
        let now = t.ring.clocks();
        let mut captured = None;
        let ready =
            t.f.submit(ticket, now, &mut t.service, t.obs, |body| {
                assert!(captured.replace(*body).is_none());
                Outcome::Confirmed
            })
            .unwrap();
        let _ = t
            .service
            .complete(ticket, now, ready.result, t.obs)
            .unwrap();
        assert_eq!(t.service.work(), Work::Submitted);
        captured.unwrap()
    }
    assert!(submitted(false) == submitted(true));
}

#[test]
fn confirmation_requires_a_paired_live_binding_without_spending_a_ticket() {
    let mut t = Test::start();
    let next = Binding {
        generation: 2,
        ..OWNER
    };
    assert!(matches!(t.f.confirmed(OWNER), Err(Error::Stale)));
    let begin = t.before_begin();
    assert_eq!(t.begin(begin, Delivery::Written), Outcome::Confirmed);
    assert!(t.poll(2).ticket.is_none());
    let claim = t.poll(3).ticket.unwrap();
    assert!(t.f.resolved.is_some() && t.f.paired.is_none());
    assert!(matches!(t.f.confirmed(OWNER), Err(Error::Stale)));
    assert!(t.claim(claim).ticket.is_none());
    for stale in [
        next,
        Binding {
            slot: Slot::One,
            ..OWNER
        },
    ] {
        assert!(matches!(t.f.confirmed(stale), Err(Error::Stale)));
    }
    let previous = t.f.serial;
    for _ in 0..2 {
        assert!(t.f.confirmed(OWNER).ok() == t.service.home());
        assert_eq!(t.f.serial, previous);
        assert!(t.f.uncertain().is_none());
    }
    let settings = t.start_settings();
    assert!(t.f.confirmed(OWNER).is_ok());
    t.f.cancel(settings).unwrap();
    t.f.interrupt(OWNER).unwrap();
    assert!(matches!(t.f.confirmed(OWNER), Err(Error::Stale)));
    t.f.bind(next).unwrap();
    t.f.select_card(next, KEY).unwrap();
    assert!(matches!(t.f.confirmed(next), Err(Error::Stale)));
}

#[test]
fn confirmation_rejects_replaced_or_missing_markers_and_receipts() {
    for name in ["lookup", "pair"] {
        for suffix in ["", ".owner-v1"] {
            for replace in [false, true] {
                let mut t = Test::start();
                t.resolved();
                assert!(t.f.confirmed(OWNER).is_ok());
                let path = t
                    .tree
                    .path(&format!("run/a22x-secondary-{name}-{SEC}-1-3{suffix}"));
                if replace {
                    let fresh = t.tree.path("run/fresh");
                    write(&fresh, 0o600, &fs::read(&path).unwrap());
                    fs::rename(fresh, path).unwrap();
                } else {
                    fs::remove_file(path).unwrap();
                }
                assert!(matches!(t.f.confirmed(OWNER), Err(Error::Stale)));
            }
        }
    }
}

#[test]
fn confirmation_compares_the_decoded_pair_with_the_resolution() {
    let mut t = Test::start();
    t.resolved();
    let (home, pair) = t.f.resolved.unwrap();
    t.f.resolved = Some((
        home,
        Pair {
            event: pair.event + 1,
            ..pair
        },
    ));
    assert!(matches!(t.f.confirmed(OWNER), Err(Error::Stale)));
    t.f.resolved = Some((home, pair));
    let card = t.f.card.take().unwrap();
    assert!(matches!(t.f.confirmed(OWNER), Err(Error::Stale)));
    t.f.card = Some(CardKey {
        card_event: card.card_event + 1,
        ..card
    });
    assert!(matches!(t.f.confirmed(OWNER), Err(Error::Stale)));
    t.f.card = Some(card);
    assert!(t.f.confirmed(OWNER).ok() == Some(home));
}

#[test]
fn restart_restores_pair_without_a_second_begin() {
    let mut t = Test::start();
    t.resolved();
    t.f = t.tree.files();
    t.service = Service::new(true);
    let _ = t.service.bind(OWNER).unwrap();
    let restore = t.inspect();
    assert!(matches!(t.f.confirmed(OWNER), Err(Error::Stale)));
    assert!(matches!(restore.effect(),Effect::Restore(p) if p==PAIR));
    let now = t.ring.clocks();
    let ready = t.f.restore(restore, now, &mut t.ring).unwrap();
    let _ = t
        .service
        .complete(restore, now, ready.result, t.obs)
        .unwrap();
    assert_eq!(t.service.work(), Work::Resolved);
    assert_eq!(t.ring.answers, 2);
    assert!(t.f.confirmed(OWNER).ok() == t.service.home());
}

#[test]
fn uncertain_write_and_interrupted_reader_are_quarantined() {
    for written in [false, true] {
        let mut t = Test::start();
        let begin = t.before_begin();
        if written {
            assert_eq!(t.begin(begin, Delivery::Written), Outcome::Confirmed);
        } else {
            assert_eq!(t.begin(begin, Delivery::Unknown), Outcome::Unknown);
            assert!(t.service.uncertain());
        }
        t.f.interrupt(OWNER).unwrap();
        assert!(t.f.uncertain() == Some(begin));
        assert!(t.f.reconcile(begin, Outcome::Unknown).is_err());
        t.f.reconcile(begin, Outcome::Rejected).unwrap();
        assert!(t.f.uncertain().is_none());
        let mut restart = t.tree.files();
        assert!(matches!(
            restart.snapshot(OWNER, clock(NOW)).unwrap().lookup,
            Lookup::Unpaired
        ));
    }
}

#[test]
fn admission_and_policy_change_invalidate_the_permit() {
    for case in 0..4 {
        let mut t = Test::start();
        if case < 2 {
            let begin = t.before_begin();
            if case == 0 {
                t.ring.current = false
            } else {
                t.obs.evidence.awake = false
            }
            let ready =
                t.f.begin_with(
                    begin,
                    t.ring.clocks(),
                    &mut t.ring,
                    &mut t.service,
                    t.obs,
                    || -> home::Result<()> { panic!("opened without admission") },
                    |_, _| panic!("stale"),
                )
                .unwrap();
            assert!(matches!(ready.result, Completion::Begun(Outcome::Rejected)));
        } else {
            let send = t.before_submit();
            if case == 2 {
                write(&t.tree.path("policy/apn"), 0o600, b"")
            } else {
                write(&t.tree.path("policy/initial-apns.json"), 0o600, INITIAL)
            }
            let ready =
                t.f.submit(send, t.ring.clocks(), &mut t.service, t.obs, |_| {
                    panic!("stale")
                })
                .unwrap();
            assert!(matches!(
                ready.result,
                Completion::Submitted(Outcome::Rejected)
            ));
        }
        assert!(t.f.uncertain().is_none());
    }
}

#[test]
fn settings_cancel_timeout_and_unknown_submit() {
    for case in 0..3 {
        let mut t = Test::start();
        if case == 2 {
            let send = t.before_submit();
            let ready =
                t.f.submit(send, t.ring.clocks(), &mut t.service, t.obs, |_| {
                    Outcome::Unknown
                })
                .unwrap();
            assert!(matches!(
                ready.result,
                Completion::Submitted(Outcome::Unknown)
            ));
            assert!(t.f.uncertain() == Some(send));
        } else {
            t.resolved();
            let ticket = t.start_settings();
            if case == 0 {
                t.f.cancel(ticket).unwrap();
                assert!(t.f.cancel(ticket).is_err());
            } else {
                let late = t.f.poll(clock(t.f.deadline_ns().unwrap())).unwrap();
                assert!(matches!(late.result,Completion::Settings(d) if !d.allowed()));
            }
            assert!(t.f.deadline_ns().is_none());
        }
    }
}

#[test]
fn replacing_a_witness_with_equal_bytes_revokes_permission() {
    for (name, stage) in [
        ("lookup", false),
        ("lookup", true),
        ("pair", true),
        ("attach", true),
    ] {
        for suffix in ["", ".owner-v1"] {
            let mut t = Test::start();
            let ticket = if stage {
                t.before_submit()
            } else {
                t.before_begin()
            };
            let path = t
                .tree
                .path(&format!("run/a22x-secondary-{name}-{SEC}-1-3{suffix}"));
            let new = t.tree.path("run/new");
            write(&new, 0o600, &fs::read(&path).unwrap());
            fs::rename(new, path).unwrap();
            let now = t.ring.clocks();
            if stage {
                let ready =
                    t.f.submit(ticket, now, &mut t.service, t.obs, |_| panic!("replaced"))
                        .unwrap();
                assert!(matches!(
                    ready.result,
                    Completion::Submitted(Outcome::Rejected)
                ));
            } else {
                let ready =
                    t.f.begin(ticket, now, &mut t.ring, &mut t.service, t.obs, |_| {
                        panic!("replaced")
                    })
                    .unwrap();
                assert!(matches!(ready.result, Completion::Begun(Outcome::Rejected)));
            }
        }
    }
}

#[test]
fn policy_home_must_come_from_the_observed_pair() {
    let mut t = Test::start();
    t.resolved();
    t.ring.now += SEC;
    let ticket = t.track();
    let req = Request::ReadSettings {
        ticket,
        device: "a22x-slot2",
        home: Home::new("00102").unwrap(),
    };
    assert!(matches!(
        t.f.apply(OWNER, ticket.serial(), t.ring.clocks(), req),
        Err(Error::Stale)
    ));
    assert!(t.f.deadline_ns().is_none());
}

#[test]
fn each_settings_turn_belongs_to_the_original_card_and_home() {
    // Two sorted snapshots, each with a matching row and a foreign one.
    // Revoke the selection at every boundary, including the final callback.
    // 10 is the unchanged pair. 11 changes only the foreign SIM1 row.
    for stop in 0..=11 {
        let mut t = Test::start();
        t.resolved();
        let ticket = t.start_settings();
        let mut ready = None;
        let mut calls = 0;
        for turn in 0..=9 {
            let now = clock(t.ring.now + u64::from(turn));
            let observed = t.service.observe(OWNER, now, t.obs).unwrap();
            assert!(observed.cancel.is_none() && observed.ticket.is_none());
            if turn == stop {
                // Simulate a replaced pinned marker, even if its HOME
                // string and the callback's owner are unchanged.
                t.f.paired = None;
            }
            let mut request = None;
            let result =
                t.f.advance_settings_with(now, &t.service, t.obs, ready.take(), |r| {
                    assert!(turn < stop && turn < 9);
                    calls += 1;
                    request = Some(settings::call(r, turn + 1, now.boottime_ns));
                    None
                })
                .unwrap();
            if let Some(done) = result {
                assert!(done.ticket == ticket && request.is_none());
                assert_eq!(calls, stop.min(9));
                assert!(!t.f.needs_step() && t.f.deadline_ns().is_none());
                assert_eq!(matches!(&done.result, Completion::Failed), stop <= 9);
                let out = t.service.complete(ticket, now, done.result, t.obs).unwrap();
                if stop == 10 {
                    assert!(matches!(
                        out.ticket.map(Ticket::effect),
                        Some(Effect::Build)
                    ));
                } else {
                    assert!(out.ticket.is_none() && t.service.pending().is_none());
                    assert_eq!(t.service.work(), Work::Policy);
                }
                assert!(t
                    .f
                    .advance_settings_with(now, &t.service, t.obs, None, |_| {
                        panic!("closed request was restarted")
                    })
                    .unwrap()
                    .is_none());
                break;
            }
            let request = request.unwrap();
            assert!(!t.f.needs_step());
            let case = settings::PIN_TWO | if stop == 11 { 256 } else { 0 };
            let reply = settings::response(&request, case, turn >= 5);
            ready = t.f.dispatch(now.boottime_ns, &reply);
            assert_eq!(ready.is_some(), turn == 8);
            assert_eq!(t.f.needs_step(), turn < 8);
            assert!(t.f.dispatch(now.boottime_ns, &reply).is_none());
        }
        assert!(t.f.deadline_ns().is_none());
        assert!(t.f.uncertain().is_none());
        assert!(
            !t.f.snapshot(OWNER, clock(t.ring.now + 10))
                .unwrap()
                .attach_exists
        );
    }
}

#[test]
fn settings_do_not_rearm_after_clock_loss_changed_card_or_cancellation() {
    for case in 0..7 {
        let mut t = Test::start();
        t.resolved();
        let ticket = t.start_settings();
        let mut now = t.ring.clocks();
        let mut obs = t.obs;
        match case {
            0 => now.boottime_ns -= 1,
            1 => now.monotonic_ns -= 1,
            2 => now.boottime_ns += 100_000_000,
            3 => obs.evidence.crosscheck = None,
            4 => {
                t.f.card = Some(CardKey {
                    card_event: 4,
                    ..KEY
                })
            }
            5 => obs.evidence.legacy.attach_exists = Some(true),
            _ => {
                let stopped = t.service.policy_changed(now).unwrap();
                assert!(stopped.cancel == Some(ticket));
                t.f.cancel(ticket).unwrap();
            }
        }
        let result =
            t.f.advance_settings_with(now, &t.service, obs, None, |_| panic!("unexpected read"))
                .unwrap();
        assert_eq!(result.is_some(), case != 6);
        if let Some(done) = result {
            assert!(ticket == done.ticket && matches!(done.result, Completion::Failed));
        }
        assert!(!t.f.needs_step() && t.f.deadline_ns().is_none());
        assert!(t
            .f
            .advance_settings_with(now, &t.service, obs, None, |_| panic!("retry"))
            .unwrap()
            .is_none());
    }
}

#[test]
fn interrupted_poll_keeps_the_begin_ticket() {
    let mut t = Test::start();
    let ticket = t.before_begin();
    assert_eq!(t.begin(ticket, Delivery::Written), Outcome::Confirmed);
    t.ring.current = false;
    assert!(t.poll(3).ticket.is_none());
    assert!(!t.service.uncertain());
    // The request itself ends at its own deadline.
    t.ring.now += 5 * SEC;
    let (now, obs) = (t.ring.clocks(), t.obs);
    assert!(t.service.observe(OWNER, now, obs).unwrap().ticket.is_none());
    assert!(t.service.uncertain());
    assert!(t.service.unresolved() == Some(ticket));
}
