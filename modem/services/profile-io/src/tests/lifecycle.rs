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
    prior: bool,
    head: u32,
    late: Option<usize>,
    stale_answer: bool,
    current: bool,
    answers: usize,
    /// Answers to other requests after the one of SIM2.
    newer: u32,
    /// Another card has come into the slot of SIM1.
    swapped: bool,
}
impl Source for Ring {
    fn read(&mut self, n: Node, dst: &mut [u8]) -> home::Result<usize> {
        let swapped = self.swapped;
        let row = |ch| {
            if swapped && ch == 193 {
                return format!("version=1 run_ns={SEC} channel={ch} boundary=6 card_event=6 cs_event=0 ps_event=0 epoch=2 events=6 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1 gaps=0 card_ns={SEC} cs_ns=0 ps_ns=0\n");
            }
            format!("version=1 run_ns={SEC} channel={ch} boundary=1 card_event=3 cs_event=4 ps_event=5 epoch=1 events=5 status=READY cs=2 ps=2 cs_act=3 ps_act=3 gaps=0 card_ns={SEC} cs_ns={SEC} ps_ns={SEC}\n")
        };
        if n == Node::Head {
            if let Some(left) = self.late {
                self.late = left.checked_sub(1);
                if left == 0 {
                    self.head += 1;
                }
            }
        }
        let receipt = |ch, phase| {
            let serial = if self.prior && ch == 195 && matches!(phase, 2 | 3) {
                2
            } else {
                u8::from(phase != 0)
            };
            let event = if phase == 3 {
                self.head + u32::from(!self.stale_answer)
            } else {
                0
            };
            let card = if swapped && ch == 193 {
                "epoch=2 card_event=6"
            } else {
                "epoch=1 card_event=3"
            };
            format!(
                "version=1 run_ns={SEC} channel={ch} {card} serial={} phase={phase} event={}\n",
                serial, event
            )
        };
        let data = match n {
            Node::State => "t_first=1000 error=0 finished=0 blocked=0 stop=0\n".to_string(),
            Node::Head => format!(
                "version=1 run_ns={SEC} control=2 source={} head={} continuous=1\n",
                2 * SEC,
                self.head + u32::from(self.phase == 3) + self.newer
            ),
            Node::Dual => row(193) + &row(195),
            Node::Home => receipt(193, if self.prior { 4 } else { 0 }) + &receipt(195, self.phase),
            Node::Sec => {
                self.answers += 1;
                "10 opaque\n11 19 ipc1 0a02/2 06303031303130\n".replacen(
                    "10 opaque\n11",
                    &format!("{} opaque\n{}", self.head, self.head + 1),
                    1,
                ) + &(2..self.newer + 2)
                    .map(|i| format!("{} opaque\n", self.head + i))
                    .collect::<String>()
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
                prior: false,
                head: 10,
                late: None,
                stale_answer: false,
                current: true,
                answers: 0,
                newer: 0,
                swapped: false,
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
                (&mut self.service, self.obs),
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

/// 23.12., the second start of r7.3: the answer came, the registration of
/// SIM2 moved before its pair was written, and the card stayed without a home
/// network. The looks at 45 s and 75 s found a pair which had left the ring.
#[test]
fn a_registration_which_moves_before_the_pair_does_not_cost_the_home_network() {
    for newer in [0, 7, 8, 20] {
        let mut t = Test::start();
        let begin = t.before_begin();
        assert_eq!(t.begin(begin, Delivery::Written), Outcome::Confirmed);
        assert!(t.poll(2).ticket.is_none());
        let pair = t.poll(3).ticket.unwrap();
        assert!(matches!(pair.effect(), Effect::ClaimPair(p) if p == PAIR));
        let current = Line::parse(b"version=2 run_ns=1000000000 channel=195 boundary=1 card_event=3 cs_event=6 ps_event=5 epoch=1 events=6 status=READY cs=2 ps=2 cs_act=3 ps_act=3\n").unwrap();
        t.obs.current = current;
        t.obs.evidence.crosscheck = Some(current);
        assert!(t.claim(pair).ticket.is_none());
        assert_eq!(t.service.work(), Work::Idle);
        assert!(t.service.home().is_none() && t.f.uncertain().is_none());

        t.ring.newer = newer;
        t.ring.now = t.service.deadline_ns().unwrap();
        let next = t.inspect();
        if newer < 8 {
            // Still in the ring: read back, nothing is asked again.
            assert!(matches!(next.effect(), Effect::Restore(p) if p == PAIR));
            let now = t.ring.clocks();
            let ready = t.f.restore(next, now, &mut t.ring).unwrap();
            let _ = t.service.complete(next, now, ready.result, t.obs).unwrap();
            assert_eq!(t.service.work(), Work::Resolved);
            assert!(t.f.confirmed(OWNER).ok() == t.service.home());
        } else {
            assert!(next.effect() == Effect::ClaimLookup);
            assert!(t.f.confirmed(OWNER).is_err());
            let again = t.claim(next).ticket.unwrap();
            assert!(again.effect() == Effect::Begin);
            assert_eq!(t.begin(again, Delivery::Written), Outcome::Confirmed);
        }
    }
}

fn overlapping_catalogue() -> Test {
    let mut t = Test::start();
    write(
        &t.tree.path("db/serviceproviders.xml"),
        0o644,
        br#"<r><network-id mcc="001" mnc="01"/><network-id mcc="001" mnc="010"/></r>"#,
    );
    t.f = t.tree.files();
    t
}

#[test]
fn exact_home_narrows_both_fresh_and_restored_answers_without_an_extra_begin() {
    for code in ["00101", "001010"] {
        let mut t = overlapping_catalogue();
        let home = Home::new(code).unwrap();
        let begin = t.before_begin();
        assert_eq!(t.begin(begin, Delivery::Written), Outcome::Confirmed);
        assert!(t.poll(2).ticket.is_none());
        t.f.constrain_home(OWNER, KEY, home).unwrap();
        t.f.constrain_home(OWNER, KEY, home).unwrap();
        assert!(t.service.home().is_none());
        let ticket = t.poll(3).ticket.unwrap();
        assert!(matches!(ticket.effect(), Effect::ClaimPair(p) if p == PAIR));
        assert!(t.claim(ticket).ticket.is_none());
        assert!(t.f.confirmed(OWNER).ok() == Some(home));
        assert!(t.service.home() == Some(home));
        assert_eq!(t.ring.answers, 1);
        assert!(t
            .f
            .constrain_home(OWNER, KEY, Home::new("00102").unwrap())
            .is_err());
        assert!(t.f.confirmed(OWNER).ok() == Some(home));
        t.f = t.tree.files();
        t.service = Service::new(true);
        let _ = t.service.bind(OWNER).unwrap();
        let restore = t.inspect();
        assert!(matches!(restore.effect(), Effect::Restore(p) if p == PAIR));
        t.f.constrain_home(OWNER, KEY, home).unwrap();
        let now = t.ring.clocks();
        let ready = t.f.restore(restore, now, &mut t.ring).unwrap();
        let _ = t
            .service
            .complete(restore, now, ready.result, t.obs)
            .unwrap();
        assert!(t.f.confirmed(OWNER).ok() == Some(home));
        assert!(t.service.home() == Some(home));
        assert_eq!(t.ring.answers, 2);
    }
}

#[test]
fn no_guess_with_missing_conflicting_or_unrecognised_evidence() {
    for case in 0..4 {
        let mut t = if case == 3 {
            Test::start()
        } else {
            overlapping_catalogue()
        };
        let begin = t.before_begin();
        assert_eq!(t.begin(begin, Delivery::Written), Outcome::Confirmed);
        let short = Home::new("00101").unwrap();
        let long = Home::new("001010").unwrap();
        match case {
            0 => (),
            1 => {
                t.f.constrain_home(OWNER, KEY, Home::new("00102").unwrap())
                    .unwrap()
            }
            2 => {
                t.f.constrain_home(OWNER, KEY, short).unwrap();
                assert!(t.f.constrain_home(OWNER, KEY, long).is_err());
                assert!(t.f.constrain_home(OWNER, KEY, short).is_err());
            }
            // The longer candidate is absent in the original fixture.
            _ => t.f.constrain_home(OWNER, KEY, long).unwrap(),
        }
        assert!(t.poll(3).ticket.is_none());
        assert!(t.f.uncertain() == Some(begin));
        assert!(t.service.home().is_none());
        assert!(t.f.confirmed(OWNER).is_err());
        assert_eq!(t.ring.answers, 1);
    }
}

#[test]
fn card_home_requires_the_same_slot_generation_and_observed_card() {
    let mut t = overlapping_catalogue();
    let home = Home::new("00101").unwrap();
    let next = Binding {
        generation: 2,
        ..OWNER
    };
    let replacement = CardKey {
        card_event: 4,
        ..KEY
    };
    assert!(t
        .f
        .constrain_home(
            Binding {
                slot: Slot::One,
                ..OWNER
            },
            KEY,
            home
        )
        .is_err());
    assert!(t.f.constrain_home(next, KEY, home).is_err());
    assert!(t.f.constrain_home(OWNER, replacement, home).is_err());
    assert!(matches!(t.f.card_home, CardHome::Unknown));
    t.f.constrain_home(OWNER, KEY, home).unwrap();
    t.f.interrupt(OWNER).unwrap();
    t.f.bind(next).unwrap();
    assert!(t.f.constrain_home(next, KEY, home).is_err());
    t.f.select_card(next, replacement).unwrap();
    assert!(t.f.constrain_home(OWNER, KEY, home).is_err());
    assert!(matches!(t.f.card_home, CardHome::Unknown));
}

/// 23.12., 506 s, on the phone: SIM2 has asked for its network, then another
/// card comes into the slot of SIM1, then the answer of SIM2 arrives. It was
/// refused with "poll: cards" and the service ended for both SIMs.
#[test]
fn a_card_put_into_the_other_slot_does_not_cost_the_answer() {
    for before_the_kernel_took_it in [false, true] {
        let mut t = Test::start();
        let begin = t.before_begin();
        assert_eq!(t.begin(begin, Delivery::Written), Outcome::Confirmed);
        if !before_the_kernel_took_it {
            assert!(t.poll(2).ticket.is_none());
        }
        t.ring.swapped = true;
        assert!(t
            .poll(if before_the_kernel_took_it { 0 } else { 2 })
            .ticket
            .is_none());
        assert!(!t.service.uncertain() && t.f.uncertain().is_none());
        let pair = t.poll(3).ticket.unwrap();
        assert!(matches!(pair.effect(), Effect::ClaimPair(_)));
        assert!(t.claim(pair).ticket.is_none());
        assert_eq!(t.service.home().unwrap().as_str(), "00101");
        assert_eq!(t.ring.answers, 1);
    }
}

#[test]
fn rejected_home_answer_explains_the_failed_check_without_releasing_the_request() {
    for (phase, peer, stale, reason) in [
        (4, true, false, "poll: answer phase"),
        (3, false, true, "poll: answer position"),
        (4, false, false, "poll: answer phase"),
    ] {
        let mut t = Test::start();
        let begin = t.before_begin();
        assert_eq!(t.begin(begin, Delivery::Written), Outcome::Confirmed);
        t.ring.prior = peer;
        t.ring.stale_answer = stale;
        let update = t.poll(phase);
        assert!(update.ticket.is_none());
        assert!(t.f.uncertain() == Some(begin));
        assert!(t.service.uncertain());
        assert_eq!(t.ring.answers, 0);
        assert_eq!(t.f.refusal(), Some(reason));
    }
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
                    (&mut t.service, t.obs),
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

#[test]
fn secondary_begin_identifies_changed_cut_without_opening_or_sending() {
    struct Changed<'a>(&'a mut Ring, &'static str);
    impl Source for Changed<'_> {
        fn clocks(&self) -> Clocks {
            self.0.clocks()
        }

        fn read(&mut self, n: Node, dst: &mut [u8]) -> home::Result<usize> {
            let count = self.0.read(n, dst)?;
            let raw = std::str::from_utf8(&dst[..count]).unwrap();
            let text = match (self.1, n) {
                ("counters: head", Node::Head) => raw.replace("head=10", "head=9"),
                ("counters: secondary witness", Node::Head) => raw.replace("head=10", "head=11"),
                ("counters: source", Node::Head) => {
                    raw.replace("source=2000000000", "source=2100000000")
                }
                ("counters: control", Node::Head) => raw.replace("control=2", "control=3"),
                ("counters: first receipt", Node::Home) => {
                    raw.replacen("serial=0 phase=0", "serial=1 phase=4", 1)
                }
                ("counters: second receipt", Node::Home) => {
                    raw.replace("serial=1 phase=4", "serial=2 phase=4")
                }
                ("counters: PS event", Node::Dual) => raw
                    .replace("ps_event=5", "ps_event=6")
                    .replace("events=5", "events=6"),
                ("counters: PS state", Node::Dual) => raw.replace("cs=2 ps=2", "cs=6 ps=6"),
                _ => return Ok(count),
            };
            dst[..text.len()].copy_from_slice(text.as_bytes());
            Ok(text.len())
        }

        fn current(&self, cut: &Cut) -> bool {
            assert_eq!(self.1, "counters: secondary witness");
            assert!(cut.matches(evidence().current));
            false
        }
    }

    for reason in [
        "counters: head",
        "counters: source",
        "counters: control",
        "counters: first receipt",
        "counters: second receipt",
        "counters: PS state",
        "counters: PS event",
        "counters: secondary witness",
    ] {
        let mut t = Test::start();
        t.ring.phase = 4;
        let begin = t.before_begin();
        let now = t.ring.clocks();
        let mut changed = Changed(&mut t.ring, reason);
        let out =
            t.f.begin_with(
                begin,
                now,
                &mut changed,
                (&mut t.service, t.obs),
                || -> home::Result<()> { panic!("changed observation opened a handle") },
                |_, _| panic!("changed observation sent a lookup"),
            )
            .unwrap();
        assert_eq!(t.f.refusal(), Some(reason));
        assert!(matches!(out.result, Completion::Begun(Outcome::Rejected)));
        let _ = t.service.complete(begin, now, out.result, t.obs).unwrap();
        assert!(t.f.uncertain().is_none() && !t.service.uncertain());
        assert!(t.service.home().is_none() && t.service.apn(OWNER).is_none());
    }
}

#[test]
fn stable_secondary_after_old_invalid_receipt_still_reaches_one_handoff() {
    let mut t = Test::start();
    t.ring.phase = 4;
    let begin = t.before_begin();
    assert_eq!(t.begin(begin, Delivery::Written), Outcome::Confirmed);
    assert!(t.f.refusal().is_none());
}

#[test]
fn submitted_profile_survives_lte_roaming_but_never_a_new_owner_or_a_data_block() {
    let mut t = Test::start();
    let send = t.before_submit();
    let now = t.ring.clocks();
    let ready =
        t.f.submit(send, now, &mut t.service, t.obs, |_| Outcome::Confirmed)
            .unwrap();
    let _ = t.service.complete(send, now, ready.result, t.obs).unwrap();
    let current = Line::parse(b"version=2 run_ns=1000000000 channel=195 boundary=1 card_event=3 cs_event=6 ps_event=7 epoch=1 events=7 status=READY cs=6 ps=6 cs_act=33 ps_act=33\n").unwrap();
    t.obs.current = current;
    t.obs.evidence.crosscheck = Some(current);
    t.obs.evidence.registration_count = Some(2);
    let next = Binding {
        generation: OWNER.generation + 1,
        ..OWNER
    };
    for (enabled, query) in [(true, true), (false, true), (true, false), (true, true)] {
        t.ring.now += SEC;
        t.obs.evidence.legacy.data_enabled = enabled;
        t.obs.evidence.primary_query_done = query;
        let update = t.service.observe(OWNER, t.ring.clocks(), t.obs).unwrap();
        assert!(update.ticket.is_none());
        assert_eq!(t.service.work(), Work::Submitted);
        assert!(t.f.confirmed(OWNER).ok() == t.service.home());
        assert_eq!(t.service.apn(OWNER).is_some(), enabled);
        assert!(t.service.apn(next).is_none());
    }
    let _ = t.service.bind(next).unwrap();
    assert!(t.service.home().is_none());
    assert!(t.service.apn(OWNER).is_none() && t.service.apn(next).is_none());
}

#[test]
fn secondary_moves_the_unsent_boundary_only_before_open_and_uses_the_new_lower_bound() {
    for gap in [1, 8] {
        let mut t = Test::start();
        t.ring.phase = 4;
        t.ring.prior = true;
        let begin = t.before_begin();
        t.ring.head += gap;
        let expected = t.ring.head;
        let now = t.ring.clocks();
        let mut sent = 0;
        let result =
            t.f.begin_with(
                begin,
                now,
                &mut t.ring,
                (&mut t.service, t.obs),
                || Ok(()),
                |(), packet| {
                    sent += 1;
                    let word =
                        |n: usize| u64::from_le_bytes(packet[8 * n..8 * n + 8].try_into().unwrap());
                    assert_eq!(word(5), u64::from(expected));
                    assert_eq!((word(14), word(20)), (1, 1));
                    Delivery::Written
                },
            )
            .unwrap();
        assert_eq!(sent, 1);
        assert!(matches!(
            result.result,
            Completion::Begun(Outcome::Confirmed)
        ));
        let _ = t
            .service
            .complete(begin, now, result.result, t.obs)
            .unwrap();
        assert!(t
            .f
            .begin(begin, now, &mut t.ring, &mut t.service, t.obs, |_| panic!(
                "duplicate"
            ))
            .is_err());
        assert!(t.poll(2).ticket.is_none());
        let ticket = t.poll(3).ticket.unwrap();
        assert!(
            matches!(ticket.effect(), Effect::ClaimPair(pair) if pair.serial == 2 && pair.event == expected + 1)
        );
        assert!(t.claim(ticket).ticket.is_none());
        assert_eq!(t.service.work(), Work::Resolved);
        assert_eq!(t.ring.answers, 1);
        assert!(!t.service.uncertain() && t.f.uncertain().is_none());
    }
}

#[test]
fn after_open_head_change_and_unknown_handoff_never_share_a_retry_path() {
    for unknown in [false, true] {
        let mut t = Test::start();
        t.ring.phase = 4;
        t.ring.prior = true;
        let begin = t.before_begin();
        t.ring.head += 1;
        if !unknown {
            t.ring.late = Some(2);
        }
        let now = t.ring.clocks();
        let (mut opened, mut handed) = (0, 0);
        let done =
            t.f.begin_with(
                begin,
                now,
                &mut t.ring,
                (&mut t.service, t.obs),
                || {
                    opened += 1;
                    Ok(())
                },
                |(), _| {
                    handed += 1;
                    Delivery::Unknown
                },
            )
            .unwrap();
        assert_eq!((opened, handed), (1, usize::from(unknown)));
        let expected = if unknown {
            Outcome::Unknown
        } else {
            Outcome::Rejected
        };
        assert!(matches!(done.result, Completion::Begun(result) if result == expected));
        assert_eq!(
            t.f.refusal(),
            Some(if unknown { "unknown" } else { "late counters" })
        );
        let _ = t.service.complete(begin, now, done.result, t.obs).unwrap();
        assert_eq!(t.f.uncertain().is_some(), unknown);
        assert_eq!(t.service.uncertain(), unknown);
        assert!(t.service.home().is_none());
        assert!(t
            .f
            .begin(begin, now, &mut t.ring, &mut t.service, t.obs, |_| panic!(
                "duplicate"
            ))
            .is_err());
    }
}

#[test]
fn a_receipt_from_before_the_refreshed_head_cannot_complete_this_request() {
    let mut t = Test::start();
    t.ring.prior = true;
    t.ring.phase = 4;
    let begin = t.before_begin();
    t.ring.head += 1;
    assert_eq!(t.begin(begin, Delivery::Written), Outcome::Confirmed);
    t.ring.stale_answer = true;
    assert!(t.poll(3).ticket.is_none());
    assert_eq!(t.ring.answers, 0);
    assert!(t.service.home().is_none());
    assert!(t.f.uncertain().is_some());
}

struct PacketSa(Ring);

impl Source for PacketSa {
    fn read(&mut self, n: Node, dst: &mut [u8]) -> home::Result<usize> {
        let count = self.0.read(n, dst)?;
        if n != Node::Dual {
            return Ok(count);
        }
        let rows = std::str::from_utf8(&dst[..count]).unwrap();
        let (primary, secondary) = rows.split_once('\n').unwrap();
        let changed = secondary
            .replace("ps_act=3 ", "ps_act=36 ")
            .replace("ps_event=5", "ps_event=6")
            .replace("events=5", "events=6");
        assert!(changed.contains("ps_act=36 ") && changed.contains("ps_event=6 "));
        let fresh = format!("{primary}\n{changed}");
        dst[..fresh.len()].copy_from_slice(fresh.as_bytes());
        Ok(fresh.len())
    }
    fn clocks(&self) -> Clocks {
        self.0.clocks()
    }
    fn current(&self, cut: &Cut) -> bool {
        self.0.current(cut)
    }
}

fn standalone() -> Observation {
    let mut obs = evidence();
    obs.current=Line::parse(b"version=2 run_ns=1000000000 channel=195 boundary=1 card_event=3 cs_event=4 ps_event=6 epoch=1 events=6 status=READY cs=2 ps=2 cs_act=3 ps_act=36\n").unwrap();
    obs.evidence.crosscheck = Some(obs.current);
    obs
}

#[test]
fn cold_secondary_sa_preserves_an_existing_pair_without_granting_home_or_attach() {
    for previous in [false, true] {
        let mut t = Test::start();
        if previous {
            t.resolved();
        }
        let mut service = Service::new(true);
        let _ = service.bind(OWNER).unwrap();
        let mut file = t.tree.files();
        let mut source = PacketSa(t.ring);
        let before = source.0.answers;
        for delay in [0, 1, 20, 120] {
            source.0.now = NOW + SEC * (1 + delay);
            let now = source.clocks();
            let mut s = standalone();
            let f = file.snapshot(OWNER, now).unwrap();
            assert_eq!(matches!(f.lookup,Lookup::Existing(p) if p==PAIR), previous);
            f.fill_legacy(&mut s.evidence.legacy);
            let update = service.observe(OWNER, now, s).unwrap();
            assert!(update.ticket.is_none() && update.cancel.is_none());
            assert!(
                service.home().is_none() && service.retained_nr_apn(OWNER, s.current).is_none()
            );
            assert!(file.confirmed(OWNER).is_err());
            assert!(file.uncertain().is_none());
            assert!(home::inspect(&mut source, Slot::Two).is_err());
            assert_eq!(source.0.answers, before);
        }
    }
}
