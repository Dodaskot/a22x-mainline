use super::*;
use a22x_profile_service::Evidence;

const EVENT: &[u8] = b"version=2 run_ns=8000000 channel=195 boundary=1 card_event=2 cs_event=0 ps_event=0 epoch=1 events=2 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1\n";

#[test]
fn flight_edge_before_inspection_fences_every_card_in_the_same_run() {
    let mut flight = Flight::default();
    assert!(!flight.record(7, None));
    assert!(flight.record(7, Some(true)));
    assert!(!flight.record(7, Some(false)));
    assert!(!flight.record(7, Some(true)));
    assert!(!flight.record(5, Some(false)));
    assert!(!flight.record(7, Some(true)));
    assert!(flight.record(8, Some(true)));
    assert!(!flight.record(0, Some(true)));
    assert!(!flight.record(u64::MAX, Some(true)));
}
const STATE: &str = "d17d_v=1 d17q_v=1 d17d_run=8000000 d17e_run=8000000 t_first=8 d17q_reg1=0 d17d_lost=0 d17c_ready=1 d17c_uncertain=0 blocked=0 stop=0 finished=0 error=0 d17q_seq1=0 d17q_bad1=0 d17q_seq0=0 d17q_bad0=0 dpm_lost=0 irq_rc=0 sms_bad=0 sms_seen=2 sms_acked=2\n";

#[test]
fn secondary_port_is_a_fresh_non_registered_run_only() {
    let check = super::super::secondary_port;
    assert!(check(STATE.as_bytes(), 8_000_000));
    assert!(!check(STATE.as_bytes(), 8_000_001));
    for field in STATE.split_whitespace() {
        let (key, value) = field.split_once('=').unwrap();
        let other = if value == "0" { 1 } else { 0 };
        // Any number of deep sleeps will do, see `port_ready`.
        if key == "dpm_lost" {
            continue;
        }
        for corrupt in [
            STATE.replace(field, &format!("{key}={other}")),
            STATE.replace(field, ""),
            format!("{field} {STATE}"),
        ] {
            assert!(!check(corrupt.as_bytes(), 8_000_000), "{key}");
        }
    }
}

struct TestPort {
    busy: bool,
    contact: Contact,
    snapshot: Snapshot,
    now: u64,
    claims: Vec<(u64, Option<u64>)>,
    issued: Vec<Option<u8>>,
    reserves: usize,
    last: Option<Query>,
    response: Vec<u8>,
    observations: usize,
    replace_during_read: bool,
    change_at: usize,
    drift: fn(&mut Tick),
    refuse: Option<usize>,
    unknown: Option<usize>,
    /// Readings of the result which the kernel defers (EAGAIN).
    deferred_reads: u8,
}

impl TestPort {
    fn new() -> Self {
        Self::with_event(EVENT)
    }

    fn with_event(event: &[u8]) -> Self {
        let current = Observation::parse(event).unwrap();
        let owner = Binding {
            slot: Slot::Two,
            generation: 7,
        };
        let contact = Contact {
            owner,
            primary: PrimaryWitness {
                owner: Binding {
                    slot: Slot::One,
                    generation: 1,
                },
                event: 1,
            },
            epoch: 3,
            current,
            selected_at: at(30_000_000_000),
            wake: 0,
            quiet: 10_000_000_000,
        };
        let evidence = Evidence {
            current_line: true,
            no_flight: true,
            same_bus_owned: true,
            awake: true,
            query_idle: true,
            objects: true,
            idle: true,
            mms_idle: true,
            port_ready: true,
            observed_generation: Some(8),
            line_generation: Some(8),
            registration_count: Some(0),
            lost: Some(0),
            crosscheck: Some(current),
            ..Default::default()
        };
        Self {
            busy: false,
            contact,
            snapshot: Snapshot { current, evidence },
            now: 30_000_000_000,
            claims: vec![],
            issued: vec![],
            reserves: 0,
            last: None,
            response: vec![],
            observations: 0,
            replace_during_read: false,
            change_at: usize::MAX,
            drift: |_| {},
            refuse: None,
            unknown: None,
            deferred_reads: 0,
        }
    }

    fn line(&self) -> Line {
        Line {
            selection: self.contact.current.key(),
            last: Some(self.contact.current),
            closed: false,
            contact: false,
            spent: false,
            dormant: None,
        }
    }
    fn begin(&mut self) -> Result<Inspection> {
        let line = self.line();
        let c = self.contact;
        Inspection::open(self, line, c, 11, false)
    }
    fn reply(&mut self, reg: i16, act: i16, en: i16) {
        self.now += 60_000_001;
        let q = self.last.unwrap();
        let key = self.contact.current.key();
        self.response = format!(
            "version=1 channel=195 run_ns={} epoch={} card_event={} issued={} op={} phase=2 observed={} enabled={en} reg={reg} act={act} fenced=0\n",
            key.run_ns, key.epoch, key.card_event, q.issued_ns, q.op().unwrap(), q.issued_ns+1
        ).into_bytes();
    }
    fn finish_reads(
        &mut self,
        job: &mut Inspection,
        normal: &mut Normal,
        enabled: i16,
    ) -> Result<bool> {
        for _ in 0..2 {
            self.reply(1, 255, -1);
            if !job.advance(self, normal)? {
                return Ok(false);
            }
        }
        self.reply(-1, -1, enabled);
        job.advance(self, normal)
    }
}

impl Port for TestPort {
    type Record = usize;
    fn busy(&mut self) -> bool {
        self.busy
    }
    fn switched(&self) -> bool {
        self.claims.iter().any(|(_, epoch)| epoch.is_none())
    }
    fn observe(&mut self, _: bool) -> Result<Tick> {
        self.observations += 1;
        let mut tick = Tick {
            snapshot: self.snapshot,
            now: Clocks {
                monotonic_ns: self.now,
                boottime_ns: self.now,
            },
            epoch: self.contact.epoch,
            owner: self.contact.owner,
            primary: self.contact.primary,
        };
        if self.reserves >= self.change_at {
            (self.drift)(&mut tick);
        }
        Ok(tick)
    }
    fn claim(&mut self, key: (u64, Option<u64>)) -> Result<()> {
        if self.claims.contains(&key) {
            return Err(Error::InProgress);
        }
        self.claims.push(key);
        Ok(())
    }
    fn receive(&mut self) -> Result<Vec<u8>> {
        if self.deferred_reads > 0 {
            self.deferred_reads -= 1;
            return Err(Error::InProgress);
        }
        if self.replace_during_read {
            self.snapshot.evidence.crosscheck = Some(Observation::parse(READY_NO_DOMAINS).unwrap());
        }
        Ok(std::mem::take(&mut self.response))
    }
    fn reserve(&mut self) -> Result<usize> {
        assert_eq!(self.issued.len(), self.reserves);
        self.reserves += 1;
        Ok(self.reserves)
    }
    fn finish(&mut self, id: usize, cmd: Option<Secondary>) -> Result<bool> {
        assert_eq!(self.issued.len() + 1, id);
        let op = match cmd {
            Some(Secondary::Inspect(r, event)) => {
                assert!(event == self.contact.current);
                assert_eq!(r.query.binding, self.contact.owner);
                assert_eq!(r.query.owner_epoch, self.contact.epoch);
                assert_eq!(r.query.issued_ns, self.now);
                self.last = Some(r.query);
                r.query.op()
            }
            Some(Secondary::Normal(g, event)) => {
                assert!(event == self.contact.current);
                assert_eq!(g.key, event.key());
                assert_eq!(
                    (g.binding, g.owner_epoch, g.generation),
                    (self.contact.owner, 3, 8)
                );
                assert_eq!(g.observed_at_ns, self.now);
                Some(0)
            }
            None => None,
        };
        self.issued.push(op);
        if self.unknown == Some(id) {
            return Err(Error::Aborted);
        }
        Ok(op.is_some() && self.refuse != Some(id))
    }
    fn check(&mut self) -> Result<()> {
        Ok(())
    }
}

#[test]
fn one_normal_after_both_negative_domains_and_fresh_facility_even_across_restart() {
    for enabled in [0, 1] {
        let mut port = TestPort::new();
        let mut normal = Normal::default();
        let mut job = port.begin().unwrap();
        let q = port.last.unwrap();
        port.now += 60_000_001;
        port.response=format!("version=1 channel=195 run_ns=8000000 epoch=1 card_event=2 issued={} op=3 phase=1 observed=0 enabled=-1 reg=-1 act=-1 fenced=0\n",q.issued_ns).into_bytes();
        assert!(job.advance(&mut port, &mut normal).unwrap());
        assert_eq!(port.issued, [Some(3)]);
        assert!(!port.finish_reads(&mut job, &mut normal, enabled).unwrap());
        assert_eq!(port.claims, [(8_000_000, Some(1)), (8_000_000, None)]);
        assert!(port.begin().is_err());
        assert_eq!(port.issued, [Some(3), Some(2), Some(1), Some(0)]);
    }
}

#[test]
fn registration_or_bad_receipt_never_produces_a_power_grant() {
    for stage in 0..3 {
        for case in 0..6 {
            let mut p = TestPort::new();
            let mut j = p.begin().unwrap();
            let mut normal = Normal::default();
            for index in 0..3 {
                if index == 2 {
                    p.reply(-1, -1, 0)
                } else {
                    p.reply(1, 255, -1)
                }
                if stage == index {
                    let raw = String::from_utf8(std::mem::take(&mut p.response)).unwrap();
                    p.response = match case {
                        0 => raw.replace("fenced=0", "fenced=1"),
                        1 => raw.replace("epoch=1", "epoch=2"),
                        2 => raw.replace("card_event=2", "card_event=3"),
                        3 => {
                            p.now += 4_000_000_000;
                            raw
                        }
                        4 => String::new(),
                        _ if index == 2 => raw.replace("enabled=0", "enabled=2"),
                        _ => raw.replace("reg=1 act=255", "reg=2 act=7"),
                    }
                    .into_bytes();
                }
                if !matches!(j.advance(&mut p, &mut normal), Ok(true)) {
                    break;
                }
            }
            assert!(!p.issued.contains(&Some(0)), "{stage} {case}");
            assert!(p.begin().is_err());
        }
    }
}

#[test]
fn revalidate_after_every_reservation_and_settle_without_a_command_on_drift() {
    let changes: [fn(&mut Tick); 17] = [
        |t| t.owner.generation += 1,
        |t| t.primary.owner.generation += 1,
        |t| t.primary.event += 1,
        |t| t.epoch += 1,
        |t| t.now.boottime_ns += 100_000_000,
        |t| t.snapshot.evidence.current_line = false,
        |t| t.snapshot.evidence.crosscheck = None,
        |t| t.snapshot.evidence.registration_count = Some(1),
        |t| t.snapshot.evidence.lost = None,
        |t| t.snapshot.evidence.objects = false,
        |t| t.snapshot.evidence.no_flight = false,
        |t| t.snapshot.evidence.query_idle = false,
        |t| t.snapshot.evidence.awake = false,
        |t| t.snapshot.evidence.observed_generation = Some(9),
        |t| t.snapshot.evidence.port_ready = false,
        |t| t.snapshot.evidence.same_bus_owned = false,
        |t| t.snapshot.evidence.mms_idle = false,
    ];
    for stage in 0..=4 {
        for change in changes {
            let mut p = TestPort::new();
            p.drift = change;
            p.change_at = stage;
            if let Ok(mut j) = p.begin() {
                let _ = p.finish_reads(&mut j, &mut Normal::default(), 0);
            }
            assert_eq!(p.reserves, stage);
            assert_eq!(p.issued.len(), stage);
            if stage == 0 {
                assert!(p.claims.is_empty())
            } else {
                assert_eq!(p.issued.last(), Some(&None))
            }
            assert!(!p.issued.contains(&Some(0)));
        }
    }
}

#[test]
fn local_failure_or_indeterminate_delivery_spends_each_claim_once() {
    for stage in 1..=4 {
        for unknown in [false, true] {
            let mut p = TestPort::new();
            if unknown {
                p.unknown = Some(stage)
            } else {
                p.refuse = Some(stage)
            }
            let result = p
                .begin()
                .and_then(|mut j| p.finish_reads(&mut j, &mut Normal::default(), 1));
            let cause = result.expect_err("an unsuccessful handoff cannot complete");
            let terminal = stopped(&mut p, cause);
            if unknown {
                assert!(matches!(terminal, Err(Error::Aborted)));
            } else {
                assert!(terminal.is_ok());
            }
            assert!(p.begin().is_err());
            assert_eq!((p.reserves, p.issued.len()), (stage, stage));
        }
    }
}

#[test]
fn closing_a_contact_never_converts_an_unknown_handoff_into_a_passive_success() {
    // The first request opened the contact. Every subsequent transport
    // handoff, including Normal, must surface an unresolved result to MM.
    for unknown in 2..=4 {
        let (mut primary, service, contact, snapshot) = contact_tests::ready();
        let mut port = TestPort::new();
        port.contact = contact;
        port.snapshot = snapshot;
        port.unknown = Some(unknown);
        let mut startup = Startup::default();
        assert!(startup.admit(contact, |_| Ok(())).unwrap());
        let mut job = port.begin().unwrap();
        contact
            .report(&mut primary, &service, Settings::Started)
            .unwrap();
        for stage in 2..=unknown {
            if stage == 4 {
                port.reply(-1, -1, 0);
            } else {
                port.reply(1, 255, -1);
            }
            let result = job.poll(
                at(port.now),
                &mut port,
                &mut startup.normal,
                &mut primary,
                &service,
            );
            if stage == unknown {
                assert_eq!(result, Err(Error::Aborted));
            } else {
                assert_eq!(result, Ok(true));
            }
        }
        let line = primary.secondary_line(&service).unwrap();
        assert!(line.closed && line.contact && line.dormant.is_none());
        assert!(job.start.into_facility().is_none());
        assert!(!startup.admit(contact, |_| panic!("spent contact")).unwrap());
        assert_eq!(port.issued.len(), unknown);
        assert_eq!(port.reserves, unknown);
        assert!(service.pending().is_none() && service.home().is_none());
    }
}

#[test]
fn pending_reply_is_not_opened_before_wake_or_after_its_own_deadline() {
    for late in [false, true] {
        let mut p = TestPort::new();
        let mut job = p.begin().unwrap();
        let query = p.last.unwrap();
        p.reply(1, 255, -1);
        p.now = if late {
            query.deadline_ns
        } else {
            job.start.wake_ns().unwrap() - 1
        };
        let raw = p.response.clone();
        assert!(job.advance(&mut p, &mut Normal::default()).is_err());
        assert_eq!(p.response, raw);
        assert!(job.pending.is_none());
        assert!(p.begin().is_err());
        assert_eq!(p.issued, [Some(3)]);
    }
}

#[test]
fn another_open_request_postpones_the_read_and_only_time_ends_the_wait() {
    let (mut primary, service, contact, snapshot) = contact_tests::ready();
    let mut port = TestPort::new();
    port.contact = contact;
    port.snapshot = snapshot;
    let mut job = port.begin().unwrap();
    contact
        .report(&mut primary, &service, Settings::Started)
        .unwrap();
    let mut normal = Normal::default();
    port.reply(1, 255, -1);
    let (seen, deadline) = (port.observations, port.last.unwrap().deadline_ns);
    port.busy = true;
    for _ in 0..3 {
        assert!(job
            .poll(at(port.now), &mut port, &mut normal, &mut primary, &service)
            .unwrap());
        assert_eq!(port.observations, seen);
        assert!(!port.response.is_empty() && !job.ended);
    }
    port.busy = false;
    assert!(job
        .poll(at(port.now), &mut port, &mut normal, &mut primary, &service)
        .unwrap());
    assert!(port.response.is_empty());
    // The next read of the same exchange never gets its turn.
    port.reply(1, 255, -1);
    port.busy = true;
    let last = port.last.unwrap().deadline_ns.max(deadline);
    port.now = last;
    assert!(!job
        .poll(at(last), &mut port, &mut normal, &mut primary, &service)
        .unwrap());
    assert!(port.issued.iter().all(|op| *op == Some(3)) || port.issued.len() == 2);
}

#[test]
fn each_reply_window_stops_once_on_rollback_timeout_or_mid_read_card_change() {
    for completed in 0..3 {
        for fault in 0..3 {
            let (mut primary, service, contact, snapshot) = contact_tests::ready();
            let mut port = TestPort::new();
            port.contact = contact;
            port.snapshot = snapshot;
            let mut job = port.begin().unwrap();
            contact
                .report(&mut primary, &service, Settings::Started)
                .unwrap();
            let mut normal = Normal::default();
            for _ in 0..completed {
                port.reply(1, 255, -1);
                assert!(job
                    .poll(at(port.now), &mut port, &mut normal, &mut primary, &service)
                    .unwrap());
            }
            if completed == 2 {
                port.reply(-1, -1, 0);
            } else {
                port.reply(1, 255, -1);
            }
            let count = port.observations;
            let wake = job.start.wake_ns().unwrap();
            assert!(job
                .poll(at(wake - 1), &mut port, &mut normal, &mut primary, &service)
                .unwrap());
            assert_eq!(port.observations, count);
            assert_eq!(job.start.wake_ns(), Some(wake));
            let now = match fault {
                0 => wake - 2,
                1 => port.last.unwrap().deadline_ns,
                _ => {
                    port.replace_during_read = true;
                    port.now
                }
            };
            assert!(!job
                .poll(at(now), &mut port, &mut normal, &mut primary, &service)
                .unwrap());
            assert_eq!(port.observations, count + if fault == 2 { 2 } else { 0 });
            assert_eq!(port.response.is_empty(), fault == 2);
            assert_eq!(port.reserves, completed + 1);
            assert_eq!(port.issued.len(), completed + 1);
            assert_eq!(port.claims, [(8_000_000, Some(1))]);
            // Only clocks that ran backwards are no plain interruption. The
            // same line stays open for one more contact otherwise.
            let line = primary.secondary_line(&service).unwrap();
            assert_eq!(job.ended, !line.closed);
            assert!(!job.ended || !line.contact && !line.spent);
            assert!(job.ended || fault == 0);
            if job.ended {
                contact
                    .report(&mut primary, &service, Settings::Started)
                    .unwrap();
            }
            assert_eq!(job.start.wake_ns(), None);
            assert!(job.start.into_facility().is_none());
        }
    }
}

#[test]
fn ready_without_domains_cannot_repeat_an_inspection_after_a_restart() {
    for unknown in 1..=4 {
        let mut p = TestPort::new();
        assert!(p.contact.current.sample().cs().is_none());
        assert!(p.contact.current.sample().ps().is_none());
        p.unknown = Some(unknown);
        let mut normal = Normal::default();
        let result = p
            .begin()
            .and_then(|mut j| p.finish_reads(&mut j, &mut normal, 0));
        assert!(result.is_err());
        // An entirely new owner sees only the persistent claims.
        let mut replacement = TestPort::new();
        replacement.claims = p.claims;
        replacement.contact.epoch += 1;
        replacement.contact.owner.generation += 1;
        assert!(replacement.begin().is_err());
        assert_eq!(replacement.reserves, 0);
        assert!(replacement.issued.is_empty());
    }
}

#[test]
fn completed_facility_is_scoped_to_the_current_line_and_closed_on_radio_loss() {
    for enabled in [0, 1] {
        let mut p = TestPort::new();
        let mut job = p.begin().unwrap();
        let contact = job.contact;
        assert!(!p
            .finish_reads(&mut job, &mut Normal::default(), enabled)
            .unwrap());
        let mut startup = Startup {
            facility: job.start.into_facility(),
            ..Default::default()
        };
        let observe =
            |startup: &Startup| startup.facility(contact.owner, contact.epoch, contact.current);
        assert_eq!(observe(&startup), Some(enabled as u32));
        assert!(startup
            .facility(contact.owner, contact.epoch + 1, contact.current)
            .is_none());
        let other = Binding {
            generation: contact.owner.generation + 1,
            ..contact.owner
        };
        assert!(startup
            .facility(other, contact.epoch, contact.current)
            .is_none());
        startup
            .radio_boundary(
                &mut Primary::default(),
                &Service::new(true),
                Some(contact.current.key().run_ns),
            )
            .unwrap();
        assert!(observe(&startup).is_none());
    }
}

// Public shape of W31 with a synthetic run and MM owners. No startup timer,
// registration event, profile decision or data-selection request is supplied.
const READY_NO_DOMAINS: &[u8] = b"version=2 run_ns=8000000 channel=195 boundary=3 card_event=5 cs_event=0 ps_event=0 epoch=3 events=5 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1\n";

fn at(ns: u64) -> Clocks {
    Clocks {
        boottime_ns: ns,
        monotonic_ns: ns,
    }
}

#[test]
fn both_clocks_are_pinned_before_the_first_inspection_claim() {
    const BASE: u64 = 30_000_000_000;
    for (offset, rollback, allowed) in [
        (49_999_999, false, false),  // BOOTTIME went back one tick
        (50_000_000, true, false),   // MONOTONIC went back one tick
        (149_999_999, false, true),  // still within the original awake interval
        (150_000_000, false, false), // 100 ms since selection, 50 ms from wake
    ] {
        let mut p = TestPort::with_event(READY_NO_DOMAINS);
        let (mut startup, _) = Startup::configured().unwrap();
        let mut s = p.snapshot;
        s.evidence.wake_offset_ns = Some(100_000_000);
        s.evidence.quiet_since_monotonic_ns = Some(p.contact.quiet);
        let contact = Contact::first(
            p.contact.owner,
            Some(p.contact.primary),
            p.contact.epoch,
            Clocks {
                boottime_ns: BASE + 50_000_000,
                monotonic_ns: BASE,
            },
            s,
            p.line(),
        )
        .unwrap();
        assert!(startup.admit(contact, |_| Ok(())).unwrap());
        p.contact = contact;
        p.now = BASE + offset;
        p.change_at = 0;
        p.drift = if rollback {
            |t| t.now.monotonic_ns = BASE - 1
        } else {
            |t| t.now.monotonic_ns = BASE
        };
        if allowed {
            let _job = p.begin().unwrap();
            assert_eq!(p.claims, [(8_000_000, Some(3))]);
            assert_eq!(p.issued, [Some(3)]);
        } else {
            assert!(matches!(p.begin(), Err(Error::Stale)));
            assert!(p.claims.is_empty() && p.issued.is_empty());
            assert_eq!(p.reserves, 0);
        }
        assert!(!startup.admit(contact, |_| panic!("already spent")).unwrap());
    }

    let mut p = TestPort::new();
    p.now = u64::MAX;
    assert!(matches!(p.begin(), Err(Error::Stale)));
    assert!(p.claims.is_empty() && p.issued.is_empty());
}

#[test]
fn a_new_card_after_restart_cannot_reuse_a_spent_normal_for_the_run() {
    let (mut startup, _) = Startup::configured().unwrap();
    let mut p = TestPort::with_event(READY_NO_DOMAINS);
    // The old MM process left no receipt. Only its persistent claims survive.
    p.claims = vec![(8_000_000, Some(1)), (8_000_000, None)];
    assert!(startup.admit(p.contact, |_| Ok(())).unwrap());
    let mut job = p.begin().unwrap();
    assert_eq!(
        p.finish_reads(&mut job, &mut startup.normal, 0),
        Err(Error::InProgress)
    );
    assert_eq!(p.claims.last(), Some(&(8_000_000, Some(3))));
    assert_eq!(p.reserves, 3);
    assert_eq!(p.issued, [Some(3), Some(2), Some(1)]);
    assert!(!startup
        .admit(p.contact, |_| panic!("already spent"))
        .unwrap());
}

#[test]
fn published_pair_waits_for_both_transport_bindings_before_its_only_attempt() {
    for late_slot in Slot::ALL {
        let mut p = TestPort::with_event(READY_NO_DOMAINS);
        let (mut startup, mut service) = Startup::configured().unwrap();
        let owner = p.contact.owner;
        let mut primary = Primary::default();
        let _ = service.bind(owner).unwrap();
        let _ = primary
            .advance_secondary(&mut service, owner, at(683_000_000_000), Some(p.snapshot))
            .unwrap();
        for (now, both) in [(685_000_000_000, false), (1_527_000_000_000, true)] {
            p.now = now;
            let update = primary
                .advance_secondary(&mut service, owner, at(now), Some(p.snapshot))
                .unwrap();
            let line = primary.secondary_line(&service).unwrap();
            let contact = Contact::first(
                owner,
                Some(p.contact.primary),
                p.contact.epoch,
                at(now),
                update.after.track.unwrap(),
                line,
            )
            .unwrap();
            let mut observed = vec![];
            let admitted = startup
                .admit(contact, |binding| {
                    observed.push(binding);
                    if !both && binding.slot == late_slot {
                        return Err(Error::Stale);
                    }
                    Ok(())
                })
                .unwrap();
            assert_eq!(admitted, both);
            assert!(service.pending().is_none() && service.home().is_none());
            assert!(p.claims.is_empty() && p.issued.is_empty());
            if !both {
                assert!(startup.spent.is_none());
                assert_eq!(observed.last().unwrap().slot, late_slot);
                continue;
            }
            assert_eq!(observed, [contact.primary.owner, contact.owner]);
            p.unknown = Some(1);
            assert!(matches!(
                Inspection::open(&mut p, line, contact, 11, false),
                Err(Error::Aborted)
            ));
            assert!(!startup.admit(contact, |_| panic!("already spent")).unwrap());
            assert_eq!(p.claims, [(8_000_000, Some(3))]);
            assert_eq!(p.issued, [Some(3)]);
        }
    }
}

#[test]
fn inventory_failure_cannot_be_reclassified_as_a_late_peer() {
    for error in [
        Error::Aborted,
        Error::Rejected,
        Error::Protocol,
        Error::InProgress,
    ] {
        let (mut startup, _) = Startup::configured().unwrap();
        let c = TestPort::with_event(READY_NO_DOMAINS).contact;
        assert_eq!(startup.admit(c, |_| Err(error)), Err(error));
        assert!(!startup.admit(c, |_| panic!("already spent")).unwrap());
        assert_eq!(startup.spent, Some((8_000_000, 3)));
    }
}

#[test]
fn cold_ready_pair_before_primary_ps_needs_fresh_health_and_an_actual_first_reply() {
    use a22x_profile_primary::secondary::Poll;

    // BOOT JG. events includes reports beyond the last card transition.
    // Neither this record nor the absence of gaps supplies health counters.
    const RUN: u64 = 23_515_032_077;
    const READY: u64 = 27_363_347_462;
    // The card is quiet before the module has finished its start commands.
    const FIRST: u64 = RUN + a22x_profile_primary::secondary::BOOT_NS;
    let mut p = TestPort::with_event(b"version=2 run_ns=23515032077 channel=195 boundary=5 card_event=5 cs_event=0 ps_event=0 epoch=3 events=7 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1\n");
    let (mut startup, mut service) = Startup::configured().unwrap();
    let mut primary = Primary::default();
    let owner = p.contact.owner;
    let _ = service.bind(owner).unwrap();
    // Model a fully verified, idle transport and stable owners separately.
    p.snapshot.evidence.observed_generation = Some(23_515);
    p.snapshot.evidence.line_generation = Some(23_515);
    for (time, poll) in [(READY, Poll::Wait), (FIRST - 1, Poll::Passive)] {
        let out = primary
            .advance_secondary(&mut service, owner, at(time), Some(p.snapshot))
            .unwrap();
        assert_eq!(out.plan.poll, poll);
        assert!(out.profile.ticket.is_none());
    }
    p.now = FIRST;
    let out = primary
        .advance_secondary(&mut service, owner, at(FIRST), Some(p.snapshot))
        .unwrap();
    assert_eq!(out.plan.poll, Poll::Settings);
    assert!(service.home().is_none() && service.pending().is_none());
    let line = primary.secondary_line(&service).unwrap();
    let s = out.after.track.unwrap();
    // A missing live pair also means no PrimaryWitness::observed. Even
    // at this later gate the card and healthy port cannot replace it.
    assert!(Contact::first(owner, None, p.contact.epoch, at(FIRST), s, line).is_none());
    assert!(startup.spent.is_none() && p.claims.is_empty() && p.issued.is_empty());
    let select = |snapshot| {
        Contact::first(
            owner,
            Some(p.contact.primary),
            p.contact.epoch,
            at(FIRST),
            snapshot,
            line,
        )
    };
    for missing in 0..4 {
        let mut incomplete = s;
        match missing {
            0 => incomplete.evidence.registration_count = None,
            1 => incomplete.evidence.lost = None,
            2 => incomplete.evidence.port_ready = false,
            _ => incomplete.evidence.observed_generation = None,
        }
        assert!(select(incomplete).is_none());
    }
    let contact = select(s).unwrap();
    assert!(startup.admit(contact, |_| Ok(())).unwrap());
    let mut job = Inspection::open(&mut p, line, contact, 11, false).unwrap();
    contact
        .report(&mut primary, &service, Settings::Started)
        .unwrap();
    // The presence of READY is never a negative-domain receipt. Even
    // reaching SIM1 PS later cannot replace a missing SIM2 reply.
    p.now = 64_478_281_849;
    assert!(!job
        .poll(
            at(p.now),
            &mut p,
            &mut startup.normal,
            &mut primary,
            &service
        )
        .unwrap());
    assert!(job.start.into_facility().is_none());
    assert!(!startup.admit(contact, |_| panic!("already spent")).unwrap());
    assert_eq!(p.claims, [(RUN, Some(3))]);
    assert_eq!(p.issued, [Some(3)]);
}

#[test]
fn late_mm_start_waits_for_the_pair_then_spends_one_inspection_without_registration() {
    use a22x_profile_primary::secondary::Poll;
    use a22x_profile_service::Registration;

    let mut p = TestPort::with_event(READY_NO_DOMAINS);
    let (mut startup, mut service) = Startup::configured().unwrap();
    let mut primary = Primary::default();
    let owner = p.contact.owner;
    let _ = service.bind(owner).unwrap();
    let late = 600_000_000_000;
    const QUIET: u64 = 500_000_000;
    for t in [late, late + QUIET - 1] {
        let out = primary
            .advance_secondary(&mut service, owner, at(t), Some(p.snapshot))
            .unwrap();
        assert_eq!(out.plan.poll, Poll::Wait);
        assert!(out.after.track.is_none() && out.profile.ticket.is_none());
        assert_eq!(primary.secondary_deadline_ns(), Some(late + QUIET));
    }
    p.now = late + QUIET;
    let out = primary
        .advance_secondary(&mut service, owner, at(p.now), Some(p.snapshot))
        .unwrap();
    assert_eq!(out.plan.poll, Poll::Settings);
    let s = out.after.track.unwrap();
    let line = primary.secondary_line(&service).unwrap();
    assert!(Contact::first(owner, None, p.contact.epoch, at(p.now), s, line).is_none());
    assert!(p.claims.is_empty() && p.issued.is_empty());
    assert!(out.profile.ticket.is_none() && service.pending().is_none());

    p.now += 150_000_000;
    let next = primary
        .advance_secondary(&mut service, owner, at(p.now), Some(p.snapshot))
        .unwrap();
    let line = primary.secondary_line(&service).unwrap();
    let contact = Contact::first(
        owner,
        Some(p.contact.primary),
        p.contact.epoch,
        at(p.now),
        next.after.track.unwrap(),
        line,
    )
    .unwrap();
    assert!(startup.admit(contact, |_| Ok(())).unwrap());
    let mut job = Inspection::open(&mut p, line, contact, 11, false).unwrap();
    contact
        .report(&mut primary, &service, Settings::Started)
        .unwrap();
    assert!(contact.selected(&primary, &service));
    assert!(!p.finish_reads(&mut job, &mut startup.normal, 0).unwrap());
    contact
        .report(&mut primary, &service, Settings::Complete)
        .unwrap();
    assert_eq!(p.claims, [(8_000_000, Some(3)), (8_000_000, None)]);
    assert_eq!(p.issued, [Some(3), Some(2), Some(1), Some(0)]);
    let out = primary
        .advance_secondary(&mut service, owner, at(p.now), Some(p.snapshot))
        .unwrap();
    assert_eq!(service.registration(), Registration::Wait);
    assert!(service.home().is_none() && out.profile.ticket.is_none());
    assert!(Contact::first(
        owner,
        Some(p.contact.primary),
        p.contact.epoch,
        at(p.now),
        out.after.track.unwrap(),
        primary.secondary_line(&service).unwrap()
    )
    .is_none());
    assert_eq!(p.reserves, 4);
}

#[test]
fn changed_initial_generation_cannot_finish_the_first_quiet_window() {
    use a22x_profile_primary::secondary::Poll;
    for generation in [None, Some(0), Some(9)] {
        let p = TestPort::with_event(READY_NO_DOMAINS);
        let mut primary = Primary::default();
        let (_, mut service) = Startup::configured().unwrap();
        let owner = p.contact.owner;
        let _ = service.bind(owner).unwrap();
        let first = primary
            .advance_secondary(&mut service, owner, at(p.now), Some(p.snapshot))
            .unwrap();
        assert_eq!(first.plan.poll, Poll::Wait);
        let mut changed = p.snapshot;
        changed.evidence.observed_generation = generation;
        changed.evidence.line_generation = generation;
        let next = primary
            .advance_secondary(
                &mut service,
                owner,
                at(p.now + 2_000_000_000),
                Some(changed),
            )
            .unwrap();
        assert!(next.plan.detach && next.after.track.is_none() && next.profile.ticket.is_none());
        assert!(service.binding().is_none() && primary.secondary_line(&service).is_none());
        assert!(p.claims.is_empty() && p.issued.is_empty());
    }
}

#[test]
fn replacing_the_primary_during_a_passive_wait_never_reads_or_emits_again() {
    for completed in 0..3 {
        let mut p = TestPort::with_event(READY_NO_DOMAINS);
        let mut job = p.begin().unwrap();
        let mut normal = Normal::default();
        for _ in 0..completed {
            p.reply(1, 255, -1);
            assert!(job.advance(&mut p, &mut normal).unwrap());
        }
        p.reply(1, 255, -1);
        p.contact.primary.owner.generation += 1;
        let raw = p.response.clone();
        assert!(matches!(
            job.advance(&mut p, &mut normal),
            Err(Error::Stale)
        ));
        assert_eq!(p.response, raw);
        assert_eq!(p.reserves, completed + 1);
        assert_eq!(p.claims, [(8_000_000, Some(3))]);
        assert!(!p.issued.contains(&Some(0)));
    }
}

/// The start of image ej: SIM2's reply is there, but the kernel defers the
/// reading (EAGAIN) while it updates the record. The start is put off and
/// reported as postponed; MM goes on instead of ending with exit 73. A
/// lost handoff (unknown result) still ends it, as before.
#[test]
fn a_deferred_reading_of_the_reply_puts_the_start_off_and_never_ends_mm() {
    let (mut primary, service, contact, snapshot) = contact_tests::ready();
    let mut port = TestPort::new();
    port.contact = contact;
    port.snapshot = snapshot;
    let mut startup = Startup::default();
    assert!(startup.admit(contact, |_| Ok(())).unwrap());
    let mut job = port.begin().unwrap();
    contact
        .report(&mut primary, &service, Settings::Started)
        .unwrap();
    port.reply(1, 255, -1);
    port.deferred_reads = 1;
    let result = job.poll(
        at(port.now),
        &mut port,
        &mut startup.normal,
        &mut primary,
        &service,
    );
    assert_eq!(result, Ok(false));
    assert!(job.ended, "a deferred reading postpones the start");
    // The same turn: a deferred reading is no cause to end MM.
    assert!(stopped(&mut port, Error::InProgress).is_ok());
    assert!(stopped(&mut port, Error::Aborted).is_err());
}

/// 24.12. in the morning: SIM2 on LTE, and its closed IMS session could not be
/// opened again since 04:40. This one count was all that differed from the
/// evening before: 40 deep sleeps of the phone.
#[test]
fn the_deep_sleep_of_the_phone_leaves_the_port_of_sim2_usable() {
    const RUN: u64 = 8_000_000;
    let ready = |text: &str| crate::profiles::working_port(text.as_bytes(), RUN);
    assert!(ready(STATE));
    assert!(STATE.contains("dpm_lost=0 "));
    assert!(ready(&STATE.replace("dpm_lost=0 ", "dpm_lost=40 ")));
    for fault in ["d17q_seq1", "d17q_bad0", "sms_bad", "d17d_lost"] {
        let text = STATE.replace(&format!("{fault}=0 "), &format!("{fault}=1 "));
        assert_ne!(text, STATE, "{fault}");
        assert!(!ready(&text), "{fault}");
    }
}
