//! The production worker, dispatcher, registration and channel owner with
//! the access owner of this SIM, against a registrar in memory. Only the
//! CP verdicts are made up. A22X_ACCESS_WORKER names the a22x-ims binary.
use super::*;
use crate::engine::{ims_scheduler::Action, Work};
use crate::service::ims_live::air;
use a22x_ims_access::{
    lab::{Numbers, Registrar, SimCard},
    Agent, Config,
};
use a22x_telephony::{
    backend::Backend,
    subscription::{Line as Telephony, LineState},
};
use rt::service::dispatch::cp;
use std::{
    collections::VecDeque,
    fs::{DirBuilder, File},
    num::NonZeroU32,
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

/// Accept every CP step, in the two receipts the module would give.
#[derive(Default)]
struct Verdicts {
    lose_observation_on: Option<usize>,
    registration_sends: usize,
    queue: VecDeque<(Action, cp::Token, Option<String>)>,
    line: String,
    registered: Vec<bool>,
    sequence: u64,
}

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Io<'a> {
    routes: &'a mut Routes,
    cp: &'a mut Verdicts,
}

impl Transport for Io<'_> {
    fn needs_observation(&self, work: &Work) -> bool {
        self.routes.needs_observation(work)
    }
    fn occupied(&self) -> [bool; 2] {
        let mut lines = [false; 2];
        if let Some(p) = self.routes.current {
            lines[p.owner.slot as usize] = self.routes.wire.occupied();
        }
        lines
    }
    fn input(&mut self) -> Result<Option<Feed<'_>>> {
        let Some((action, token, line)) = self.cp.queue.pop_front() else {
            return self.routes.input();
        };
        let event = match line {
            None => cp::Event::Sent {
                token,
                before_seq: self.cp.sequence,
            },
            Some(line) => {
                self.cp.line = line;
                cp::Event::Record {
                    token,
                    line: &self.cp.line,
                }
            }
        };
        Ok(Some(Feed::Result {
            action,
            input: rt::Input::Cp(event),
        }))
    }
    fn handoff(&mut self, d: Dispatch) -> Handoff {
        let rt::NoticeKind::Action(rt::Output::Cp(intent)) = &d.notice.kind else {
            if matches!(
                &d.notice.kind,
                rt::NoticeKind::Action(rt::Output::Send {
                    source: a22x_ims_channel_native::Source::Registration,
                    ..
                })
            ) {
                self.cp.registration_sends += 1;
                if self.cp.lose_observation_on == Some(self.cp.registration_sends) {
                    self.routes.suspend();
                    let result = self.routes.handoff(d);
                    assert_eq!(result, Handoff::Rejected);
                    return result;
                }
            }
            return self.routes.handoff(d);
        };
        // A shared writer may dispatch another subscription's command
        // during either client's turn. It must reach that exact lane.
        assert!(self
            .routes
            .lane
            .as_ref()
            .is_some_and(|l| l.owner == intent.binding));
        assert!(d.action.stamp.binding == intent.binding);
        if intent.command == cp::Command::Registration {
            self.cp.registered.push(intent.data[0] == 1);
        }
        self.cp.queue.push_back((d.action, intent.token, None));
        if matches!(intent.wait, cp::Wait::Verdict { .. }) {
            self.cp.sequence += 1;
            let line = format!(
                "{} 1 ipc{} 8001/2 {:04x}030080",
                self.cp.sequence + 1,
                intent.binding.slot as u8,
                intent.command as u16
            );
            self.cp
                .queue
                .push_back((d.action, intent.token, Some(line)));
        }
        Handoff::Submitted
    }
    fn record(&mut self, record: Record) {
        self.routes.record(record);
    }
}

struct Service {
    routes: Routes,
    scheduler: scheduler::Scheduler,
    work: Work,
    backend: Backend,
    ports: Ports,
    owner: Binding,
    worker: u64,
    tag: u64,
    cp: Verdicts,
    sim: SimCard,
    registrar: Registrar,
    peer: u16,
    limit: Instant,
    smsip: bool,
    /// The line runs over Wi-Fi, and these are the orders for its sound.
    air: Option<air::Shared>,
    orders: Vec<air::Order>,
}

impl Service {
    fn marker(&mut self, serial: u64, kind: rt::Kind) {
        self.tag += 1;
        let attempt = rt::Attempt {
            binding: self.owner,
            serial,
            kind,
        };
        let marker = crate::transport::Attempt::fixture(self.tag, self.owner, serial, 0);
        self.scheduler
            .journal_mut()
            .expect(attempt, marker)
            .unwrap();
    }

    fn open(slot: rt::Slot, lifetime: u32) -> Self {
        Self::open_with(slot, lifetime, &Default::default())
    }

    fn open_with(slot: rt::Slot, lifetime: u32, wish: &super::super::super::Wish) -> Self {
        Self::open_in(slot, lifetime, wish, None)
    }

    /// Calls need the journal of the service as well.
    fn open_in(
        slot: rt::Slot,
        lifetime: u32,
        wish: &super::super::super::Wish,
        io: Option<crate::transport::Transport>,
    ) -> Self {
        let owner = Binding {
            slot,
            generation: 1,
        };
        let line = fixture_line(owner);
        let (registrar, net) = Registrar::new(lifetime);
        let agent = Agent::new(
            Config {
                home: "00101".into(),
                domain: line.domain().into(),
                policy: line.policy(),
            },
            net,
            Box::new(Numbers(slot as u64)),
            now(),
        );
        let access = provider::Access::new(owner, agent);
        access.follow(wish);
        let mut backend = Backend::new(NonZeroU32::new(1).unwrap());
        backend
            .update_line(Telephony {
                owner,
                state: LineState::Home,
            })
            .unwrap();
        let calls = io.is_some();
        let mut work = Work::new(io);
        if calls {
            work.enable_ims_groups().unwrap();
        }
        work.voice.seed(owner, 0).unwrap();
        work.voice.registration(owner, true, false, false).unwrap();
        work.ussd.bind(owner).unwrap();
        let demand = rt::Demand {
            selected: true,
            switch_on: true,
            sim_ready: true,
            sim2_ready: true,
            ..Default::default()
        };
        work.ims_update(&backend, owner, demand).unwrap();
        let routes = Routes::default();
        let mut ports = routes.ports(&Routes::default(), slot).unwrap();
        ports.advance(now()).unwrap();
        let mut this = Self {
            routes,
            scheduler: Default::default(),
            work,
            backend,
            ports,
            owner,
            worker: 0,
            tag: 0x1_0000_0000,
            cp: Verdicts::default(),
            sim: lab_sim(),
            registrar,
            peer: 2,
            limit: Instant::now() + Duration::from_secs(25),
            smsip: wish.smsip,
            air: None,
            orders: Vec::new(),
        };
        let path = std::env::var_os("A22X_ACCESS_WORKER").expect("the a22x-ims binary");
        let bytes = std::fs::read(&path).unwrap();
        let digest = crate::sha::digest(&bytes);
        let markers = PathBuf::from(std::env::var_os("TMPDIR").unwrap())
            .join(format!("ims-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
        DirBuilder::new().mode(0o700).create(&markers).unwrap();
        let config = rt::Config {
            worker: File::open(path).unwrap(),
            digest: std::array::from_fn(|i| {
                u8::from_str_radix(&digest[2 * i..2 * i + 2], 16).unwrap()
            }),
            marker_dir: File::open(markers).unwrap(),
            wake: false,
        };
        this.marker(1, rt::Kind::Attach);
        this.worker = this
            .work
            .ims_attach(
                &this.backend,
                owner,
                config,
                &mut this.scheduler.owner(&mut this.ports, [None; 2]),
            )
            .unwrap();
        this.routes.provide(access, this.worker).unwrap();
        this.routes.attach(line, this.worker).unwrap();
        this
    }

    /// Before its first step: the line came here through an ePDG.
    fn move_to_wifi(&mut self) {
        let ip = |n: u16| std::net::Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, n);
        let session = a22x_ims_line_native::Session::new(ip(1), ip(2), None).unwrap();
        let air = air::Air::new(self.owner, session);
        air.borrow_mut().sound = true;
        self.routes.through(Some(air.clone()));
        self.air = Some(air);
    }

    fn drive(&mut self) {
        let process = self.work.ims_process().unwrap();
        let line = self.backend.line(self.owner.slot).owner;
        self.routes.drive(process, line, &mut self.sim).unwrap();
    }

    /// Driver::observe and Driver::pump without D-Bus and the modem port.
    fn step(&mut self) {
        assert!(
            Instant::now() < self.limit,
            "no progress: log {:?} challenges {} cp {:?} ready {} registered {} grant {} wire {:?}",
            self.registrar.log,
            self.registrar.challenges(),
            self.cp.registered,
            self.routes.prepared(),
            self.registered(),
            self.routes.grant.is_some(),
            self.routes.wire.deadline(),
        );
        self.registrar.poll();
        let at = now();
        let state = self.work.ims_process().unwrap();
        let accepts = state.is_some_and(|p| p.accepts(self.owner, self.worker));
        if accepts && self.routes.prepared() && self.scheduler.journal().idle() {
            let serial = self.work.next_serial().unwrap();
            let (work, scheduler, ports) = (&mut self.work, &mut self.scheduler, &mut self.ports);
            let (backend, owner, tag) = (&self.backend, self.owner, &mut self.tag);
            let sample = match &self.air {
                Some(air) => Sample::over_wifi(&air.borrow(), owner, true).unwrap(),
                None => Sample::fixture(owner, self.peer, 0),
            };
            let worker = self.worker;
            let publish = |network| {
                *tag += 1;
                let attempt = rt::Attempt {
                    binding: owner,
                    serial,
                    kind: rt::Kind::Network,
                };
                let marker = crate::transport::Attempt::fixture(*tag, owner, serial, 0);
                scheduler.journal_mut().expect(attempt, marker)?;
                work.ims_observe(
                    backend,
                    owner,
                    serial,
                    rt::Observation::Network(network),
                    &mut scheduler.owner(ports, [None; 2]),
                )
                .map(Some)
            };
            self.routes
                .observe(sample, worker, "00101", at, publish)
                .unwrap();
        }
        self.drive();
        let at = now();
        self.ports.advance(at).unwrap();
        self.routes
            .advance(at, self.work.ims_process().unwrap())
            .unwrap();
        let sms = self.routes.sms();
        let worker = accepts.then_some(self.worker);
        self.work
            .ims_sms_line(self.owner, worker, self.smsip, sms.declared, sms.echoed);
        let (work, backend, ports) = (&mut self.work, &mut self.backend, &mut self.ports);
        let mut io = Io {
            routes: &mut self.routes,
            cp: &mut self.cp,
        };
        let turn = if self.air.is_some() {
            // Its own executor instead of the made up receipts.
            self.scheduler
                .turn(work, backend, ports, [None; 2], at, io.routes)
        } else {
            self.scheduler
                .turn(work, backend, ports, [None; 2], at, &mut io)
        };
        super::super::super::settled(turn).unwrap();
        if let Some(air) = self.air.clone() {
            let state = self.work.ims_process().unwrap();
            self.routes.advance(now(), state).unwrap();
            self.routes.perform(&air).unwrap();
            let mut air = air.borrow_mut();
            while let Some(order) = air.orders.pop_front() {
                // The process has opened the microphone.
                air.verdict = matches!(order, air::Order::Start(_)).then_some(true);
                self.orders.push(order);
            }
        }
        let state = self.work.ims_process().unwrap();
        self.routes.advance(now(), state).unwrap();
        self.routes
            .read_one(
                &mut self.scheduler,
                &mut self.work,
                &mut self.backend,
                &mut self.ports,
                [None; 2],
            )
            .unwrap();
        self.routes.finish(&mut self.ports).unwrap();
        self.drive();
        assert!(!self.scheduler.fault());
        std::thread::sleep(Duration::from_millis(1));
    }

    fn until(&mut self, done: impl Fn(&Self) -> bool) {
        while !done(self) {
            self.step();
        }
    }

    fn registered(&self) -> bool {
        self.work
            .ims_process()
            .unwrap()
            .is_some_and(|p| p.registered)
    }

    fn count(&self, entry: &str) -> usize {
        self.registrar.log.iter().filter(|l| *l == entry).count()
    }

    fn stop(&mut self) {
        let start = Instant::now();
        self.work.ims_shutdown().unwrap();
        while !self.work.ims_drained() {
            self.step();
        }
        eprintln!("drained after {:?}", start.elapsed());
        self.routes
            .release(self.owner, self.worker, &mut self.ports)
            .unwrap();
        // Driver keeps the owner until its own withdrawal has ended.
        let access = self.routes.take_access().unwrap();
        while access.leaving() {
            assert!(Instant::now() < self.limit, "no end");
            self.registrar.poll();
            access.poll(None, &mut self.sim).unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(access.fds().is_empty());
        assert!(self.sim.reports == 2);
    }
}

#[test]
#[ignore = "requires the a22x-ims worker binary and a private TMPDIR"]
fn the_production_worker_registers_refreshes_and_withdraws_on_both_sims() {
    for slot in rt::Slot::ALL {
        let mut s = Service::open(slot, 3);
        // One lost offer costs a retransmission, not the registration.
        s.registrar.lose = u32::from(slot == rt::Slot::One);
        s.until(Service::registered);
        assert_eq!(s.count("REGISTER 7200"), 1);
        s.until(|s| s.count("SUBSCRIBE") == 1);
        let subscribe = &s.registrar.requests[0];
        assert!(subscribe.contains("Security-Verify: ipsec-3gpp;alg=hmac-sha-1-96"));
        assert!(subscribe.contains("\r\nRoute: <sip:route.invalid;lr>\r\n"));
        assert_eq!(s.cp.registered.last(), Some(&true));
        // An application request crosses the same association, both ways.
        s.registrar.request(
            "OPTIONS sip:a SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::2];branch=z9hG4bKlab\r\n\
             From: <sip:n>;tag=1\r\nTo: <sip:a>\r\nCall-ID: lab\r\nCSeq: 1 OPTIONS\r\n\
             Content-Length: 0\r\n\r\n",
        );
        // Half of the lease later the network challenges the refresh.
        s.until(|s| s.count("REGISTER 7200") == 2);
        assert_eq!(s.registrar.challenges(), 2);
        s.until(|s| s.count("REGISTER 7200") == 3);
        assert!(s.registered());
        s.stop();
        assert_eq!(s.count("REGISTER 0"), 1);
        assert_eq!(s.registrar.log.last().unwrap(), "REGISTER 0");
    }
}

/// The worker and the dispatcher do not know that there are no associations.
#[test]
#[ignore = "requires the a22x-ims worker binary and a private TMPDIR"]
fn the_production_worker_registers_without_associations_on_both_sims() {
    let wish = super::super::super::Wish {
        security: a22x_ims_access::Security {
            ipsec: false,
            ..Default::default()
        },
        ..Default::default()
    };
    for slot in rt::Slot::ALL {
        let mut s = Service::open_with(slot, 3, &wish);
        s.registrar.lose = u32::from(slot == rt::Slot::Two);
        s.until(Service::registered);
        s.until(|s| s.count("SUBSCRIBE") == 1);
        let subscribe = &s.registrar.requests[0];
        assert!(!subscribe.contains("Security-Verify") && !subscribe.contains("sec-agree"));
        assert!(subscribe.contains("\r\nRoute: <sip:route.invalid;lr>\r\n"));
        s.registrar.request(
            "OPTIONS sip:a SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::2];branch=z9hG4bKlab\r\n\
             From: <sip:n>;tag=1\r\nTo: <sip:a>\r\nCall-ID: lab\r\nCSeq: 1 OPTIONS\r\n\
             Content-Length: 0\r\n\r\n",
        );
        // Every renewal is challenged and moves on to the next path.
        s.until(|s| s.count("REGISTER 7200") == 3);
        assert!(s.registered() && s.registrar.challenges() == 3);
        s.stop();
        assert_eq!(s.registrar.log.last().unwrap(), "REGISTER 0");
    }
}

#[test]
#[ignore = "requires the a22x-ims worker binary and a private TMPDIR"]
fn a_refusal_or_a_changed_sim_never_ends_the_service() {
    for slot in rt::Slot::ALL {
        let mut s = Service::open(slot, 60);
        s.registrar.refuse = Some(403);
        s.until(|s| s.registrar.refuse.is_none() && s.routes.wire.deadline().is_none());
        for _ in 0..50 {
            s.step();
        }
        assert!(!s.registered() && s.registrar.log.is_empty());
        s.stop();

        let mut s = Service::open(slot, 61);
        s.until(Service::registered);
        s.backend
            .update_line(Telephony {
                owner: Binding {
                    slot,
                    generation: 2,
                },
                state: LineState::Home,
            })
            .unwrap();
        s.routes.interrupt(s.owner).unwrap();
        assert!(s.routes.access_fds().is_empty());
        let process = s.work.ims_process().unwrap();
        let line = s.backend.line(slot).owner;
        s.routes.drive(process, line, &mut s.sim).unwrap();
        assert!(!s.routes.prepared() && s.routes.access_fds().is_empty());
        assert_eq!(s.count("REGISTER 0"), 0);
    }
}

#[test]
#[ignore = "requires the a22x-ims worker binary and a private TMPDIR"]
fn every_failure_of_a_live_registration_ends_in_a_running_service() {
    for slot in rt::Slot::ALL {
        // A refused refresh withdraws the binding and waits for the backoff.
        let mut s = Service::open(slot, 3);
        s.until(Service::registered);
        s.registrar.refuse = Some(503);
        s.until(|s| s.count("REGISTER 0") == 1);
        s.until(|s| !s.registered() && s.cp.queue.is_empty());
        for _ in 0..100 {
            s.step();
        }
        assert!(s.work.ims_process().unwrap().is_some_and(|p| p.ready));
        s.stop();

        // Another P-CSCF set needs a new registration on the same worker.
        let mut s = Service::open(slot, 62);
        s.until(Service::registered);
        s.peer = 3;
        s.until(|s| !s.registered());
        s.until(Service::registered);
        assert_eq!(s.count("REGISTER 7200"), 2);
        s.stop();
        assert_eq!(s.registrar.log.last().unwrap(), "REGISTER 0");
    }
}

#[test]
#[ignore = "requires the a22x-ims worker binary and a private TMPDIR"]
fn a_silent_network_is_a_refusal_and_not_an_unknown_effect() {
    // Drop the reply to the first datagram and invalidate the sampled
    // route immediately before the retransmission. The caller observes a
    // refusal before the second send, not a second loss on the wire.
    let mut stale = Service::open(rt::Slot::One, 63);
    stale.registrar.lose = 1;
    stale.cp.lose_observation_on = Some(2);
    stale.until(|s| s.cp.registration_sends == 2);
    assert!(!stale.registered() && stale.registrar.challenges() == 0);
    stale.limit = Instant::now() + Duration::from_secs(41);
    stale.until(Service::registered);
    assert_eq!(stale.registrar.challenges(), 1);
    stale.stop();

    let mut s = Service::open(rt::Slot::One, 63);
    s.registrar.lose = 3;
    s.until(|s| s.registrar.lose == 0);
    let end = Instant::now() + Duration::from_secs(5);
    s.until(|_| Instant::now() > end);
    assert!(!s.registered() && s.registrar.challenges() == 0);
    assert!(s.work.ims_process().unwrap().is_some_and(|p| p.ready));
    // Let the real worker's first retry interval elapse. A live worker
    // cannot make calls if a previous, definitively failed offer still
    // owns the signaling channel when the next epoch arrives.
    let before = s.registrar.log.len();
    s.limit = Instant::now() + Duration::from_secs(41);
    s.until(Service::registered);
    assert!(s.registrar.log.len() > before);
    assert_eq!(s.registrar.challenges(), 1);
    s.stop();
}

/// What a person reads about the next try is what the real worker does.
#[test]
#[ignore = "requires the a22x-ims worker binary and a private TMPDIR"]
fn a_refusal_tells_the_time_at_which_the_worker_really_tries_again() {
    use super::super::super::history::{History, Why};
    let mut s = Service::open(rt::Slot::Two, 60);
    let mut h = History::default();
    h.follow(Some(s.owner));
    h.worker(s.worker);
    h.state(Some(false), now());
    s.registrar.refuse = Some(403);
    let follow = |s: &mut Service, h: &mut History| {
        s.step();
        for (entry, at) in s.routes.entries() {
            h.entry(entry, at);
        }
    };
    while h.why.is_none() {
        follow(&mut s, &mut h);
    }
    assert_eq!(h.why, Some(Why::Refused));
    let first = h.attempt.unwrap();
    // The removal of the refused binding may still move the time.
    let settled = Instant::now() + Duration::from_secs(3);
    while Instant::now() < settled {
        follow(&mut s, &mut h);
    }
    let promised = h.next(now()).expect("a time for the next try");
    s.limit = Instant::now() + Duration::from_secs(45);
    while h.attempt == Some(first) {
        follow(&mut s, &mut h);
    }
    let late = h.attempt.unwrap().abs_diff(promised);
    // The worker looks at its timers at least every five seconds.
    assert!(late <= 6_000_000_000, "{late} ns");
    while !s.registered() {
        follow(&mut s, &mut h);
    }
    assert_eq!((h.why, h.next(now())), (None, None));
    s.stop();
}

fn network_sms(id: &str, extra: &str, rp: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "MESSAGE sip:a SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::2];branch=z9hG4bK{id}\r\n\
         From: <sip:n@gw.invalid>;tag=1\r\nTo: <sip:a>\r\nCall-ID: {id}\r\nCSeq: 1 MESSAGE\r\n\
         P-Asserted-Identity: <sip:gw.invalid>\r\n{extra}\
         Content-Type: application/vnd.3gpp.sms\r\nContent-Length: {}\r\n\r\n",
        rp.len()
    )
    .into_bytes();
    out.extend_from_slice(rp);
    out
}

/// REGISTER, ESP, the socket pairs and the dispatcher, with every octet of a
/// body which is no text. The registrar speaks for the message centre.
#[test]
#[ignore = "requires the a22x-ims worker binary and a private TMPDIR"]
fn an_sms_passes_the_production_path_in_both_directions_on_both_sims() {
    use rt::service::dispatch::{
        sms::{engine::Event, submit::Act},
        SmsCommand,
    };
    let sc = [0x91, 0x94, 0x71, 0x00, 0x00, 0x00, 0xf0];
    for (slot, ipsec, wifi) in rt::Slot::ALL
        .into_iter()
        .flat_map(|s| [(s, true, false), (s, false, false), (s, true, true)])
    {
        let wish = super::super::super::Wish {
            security: a22x_ims_access::Security {
                ipsec,
                ..Default::default()
            },
            smsip: true,
            ..Default::default()
        };
        let mut s = Service::open_with(slot, 600, &wish);
        if wifi {
            s.move_to_wifi();
        }
        s.until(|s| s.registered() && s.work.ims_sms_path(s.owner) == Some(Some(true)));
        let deliver = [0x04, 0x0b, 0x91, 0xff, 0x80, 0x00, 0xc3, 0x28];
        let mut rp = vec![1, 0xf7, 7];
        rp.extend(sc);
        rp.extend([0, deliver.len() as u8]);
        rp.extend(deliver);
        s.registrar.request_octets(&network_sms("in", "", &rp));
        s.until(|s| s.routes.has_news());
        let Some(Event::Arrived { token, frame }) = s.routes.news().pop() else {
            panic!("no arrival")
        };
        assert!(frame.ends_with(&deliver));
        // Not a word to the network before the inbox has it.
        for _ in 0..200 {
            s.step();
        }
        assert_eq!(s.count("MESSAGE"), 0);
        s.routes.message(SmsCommand::Stored { token, saved: true });
        s.until(|s| s.count("MESSAGE") == 1);
        assert!(s.registrar.octets[0].ends_with(b"\r\nContent-Length: 2\r\n\r\n\x02\xf7"));
        assert!(s
            .registrar
            .requests
            .last()
            .unwrap()
            .contains("In-Reply-To: in\r\n"));

        let epoch = s.work.ims_process().unwrap().unwrap().registration.unwrap();
        s.routes.message(SmsCommand::Submit {
            epoch,
            serial: 41,
            centre: sc.into(),
            tpdu: [&[0x01, 0][..], &[0xff; 20], &[0x80, 0xfe]].concat(),
        });
        s.until(|s| s.count("MESSAGE") == 2);
        let sent = s.registrar.octets[1].clone();
        assert!(sent.ends_with(&[0xff, 0xff, 0x80, 0xfe]));
        let request = s.registrar.requests.last().unwrap().clone();
        let id = a22x_ims_access::sip::header(&request, "Call-ID").to_owned();
        let at = sent.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let reply = format!("In-Reply-To: {id}\r\n");
        s.registrar
            .request_octets(&network_sms("ack", &reply, &[3, sent[at + 1]]));
        s.until(|s| s.routes.has_news());
        assert!(matches!(
            s.routes.news().pop(),
            Some(Event::Settled { serial: 41, act: Act::Done, reference }) if reference == sent[at + 1]
        ));
        // One request each. The answers ended every repetition.
        let end = Instant::now() + Duration::from_millis(700);
        s.until(|_| Instant::now() > end);
        assert_eq!(s.count("MESSAGE"), 2);
        s.stop();
    }
}

/// The offer of a line without the setting is the one of before, and a
/// registrar which drops the tag gets no message of ours.
#[test]
#[ignore = "requires the a22x-ims worker binary and a private TMPDIR"]
fn the_tag_and_the_path_need_the_operator_on_both_sides() {
    for (smsip, forget) in [(false, false), (true, true)] {
        let wish = super::super::super::Wish {
            smsip,
            ..Default::default()
        };
        let mut s = Service::open_with(rt::Slot::Two, 600, &wish);
        s.registrar.forget_sms = forget;
        s.until(Service::registered);
        for _ in 0..100 {
            s.step();
        }
        let sms = s.routes.sms();
        assert_eq!((sms.declared, sms.echoed), (smsip, false));
        let path = if smsip { Some(Some(false)) } else { None };
        assert_eq!(s.work.ims_sms_path(s.owner), path);
        // Still received wherever the network was told so.
        let rp = [1, 1, 1, 0x91, 0, 2, 4, 0xff];
        s.registrar.request_octets(&network_sms("x", "", &rp));
        for _ in 0..100 {
            s.step();
        }
        assert_eq!(s.routes.has_news(), smsip);
        s.stop();
    }
}

/// The calls of a line which came here through an ePDG.
mod calls {
    use super::*;
    use crate::{
        api::{Action as Op, Command},
        audio_fixture::dir,
        engine::Admission,
        transport::Transport as Io,
    };
    use a22x_audio_io::AudioIo;
    use a22x_profile_service::Home;
    use a22x_telephony::backend::{CallState, Id, State};
    use std::sync::Arc;

    const PEER: &str = "v=0\r\no=- 100 1 IN IP6 2001:db8:7::9\r\ns=-\r\n\
        c=IN IP6 2001:db8:7::9\r\nt=0 0\r\nm=audio 4800 RTP/AVP 116 111\r\n\
        a=rtpmap:116 AMR-WB/16000/1\r\na=rtpmap:111 telephone-event/16000\r\n\
        a=fmtp:111 0-15\r\na=ptime:20\r\na=sendrecv\r\n";

    /// The service has its journal here, and no modem at all: a command to
    /// one would be an error of its turn.
    fn over_wifi(slot: rt::Slot) -> Service {
        let owner = Binding {
            slot,
            generation: 1,
        };
        let (io, _) = Io::interface_fixture(owner);
        // A request of more than one datagram needs a stream, which this
        // registrar does not have.
        let wish = super::super::super::super::Wish {
            transport: a22x_ims_access::Transport::Udp,
            ..Default::default()
        };
        let mut s = Service::open_in(slot, 60, &wish, Some(io));
        s.move_to_wifi();
        s.until(Service::registered);
        s.until(|s| s.routes.voice == media::Installation::Installed);
        assert_eq!(s.started().len(), 0);
        s
    }

    impl Service {
        fn ask(&mut self, action: Op) {
            let command = Command {
                owner: self.owner,
                action,
            };
            let done = self.work.perform(&mut self.backend, command, false, true);
            assert!(matches!(done, Ok(Admission::Await(_))), "{:?}", done.err());
        }

        /// The driver's word about the line, once in every turn.
        fn offer(&mut self) {
            let process = self.work.ims_process().unwrap().unwrap();
            let (at, home) = (now(), Home::new("00101").unwrap());
            let plan = Arc::default();
            let radio = Some((self.owner, 33));
            self.work.volte_sample(
                process,
                radio,
                at..at + ACTIVE_NS,
                true,
                (home, &plan),
                None,
            );
        }

        fn call(&self) -> Option<Id> {
            let calls = self.work.voice.list(&self.backend, self.owner).unwrap();
            calls.last().copied()
        }

        fn state(&self, id: Id) -> CallState {
            match self.backend.object(id).unwrap().state {
                State::Call(state, _) => state,
                _ => panic!("no call"),
            }
        }

        fn started(&self) -> Vec<cp::Sound> {
            let starts = self.orders.iter().filter_map(|o| match o {
                air::Order::Start(sound) => Some(*sound),
                air::Order::Stop => None,
            });
            starts.collect()
        }

        /// The call is over on both sides, and so is its sound.
        fn over(&mut self, id: Id) {
            self.until(|s| s.orders.last() == Some(&air::Order::Stop));
            self.until(|s| {
                s.state(id) == CallState::Ended && !s.work.ims_voice_pending(&s.backend)
            });
            assert_eq!(self.started().len(), 1);
            assert!(self.cp.registered.is_empty());
        }
    }

    /// The same worker and dialogs as over the cell. No step of the calls
    /// goes to a modem, and the sound gets everything from both sides'
    /// descriptions.
    #[test]
    #[ignore = "requires the a22x-ims worker binary and a private TMPDIR"]
    fn an_outgoing_call_over_wifi_starts_and_stops_its_own_sound() {
        for slot in rt::Slot::ALL {
            let mut s = over_wifi(slot);
            s.registrar.description = Some(PEER.into());
            let command = Command {
                owner: s.owner,
                action: Op::CreateCall("+4915550000001".into()),
            };
            s.work
                .perform(&mut s.backend, command, false, true)
                .map(drop)
                .unwrap();
            let id = s.call().unwrap();
            s.offer();
            s.ask(Op::Start(id));
            s.until(|s| s.state(id) == CallState::Active);
            assert_eq!(s.count("ACK"), 1);
            let mut requests = s.registrar.requests.iter();
            let invite = requests.find(|r| r.starts_with("INVITE ")).unwrap();
            assert!(invite.contains("\r\nm=audio 1234 RTP/AVP 116 96 111 110\r\n"));
            assert!(invite.contains("\r\nc=IN IP6 2001:db8::1\r\n"));
            let sound = s.started()[0];
            assert_eq!(sound.remote, ("2001:db8:7::9".parse().unwrap(), 4800));
            let codec = sound.codec.unwrap();
            assert_eq!((codec.payload, codec.event), (116, Some(111)));
            s.ask(Op::Hangup(id));
            s.until(|s| s.count("BYE") == 1);
            s.over(id);
            s.stop();
        }
    }

    /// The user holds the call: the microphone is free, and comes back with
    /// a new start. The old sound always ends before the new one begins.
    #[test]
    #[ignore = "requires the a22x-ims worker binary and a private TMPDIR"]
    fn a_call_over_wifi_is_held_and_resumed() {
        for slot in rt::Slot::ALL {
            let mut s = over_wifi(slot);
            // A held call comes back only to a free earpiece.
            let files = dir::Temp::new();
            files.program(b"\x7fELF");
            let audio = AudioIo::open_selected(files.config()).unwrap();
            s.work.audio = Some(crate::audio::Controller::new(audio));
            s.registrar.description = Some(PEER.into());
            let command = Command {
                owner: s.owner,
                action: Op::CreateCall("+4915550000001".into()),
            };
            s.work
                .perform(&mut s.backend, command, false, true)
                .map(drop)
                .unwrap();
            let id = s.call().unwrap();
            s.offer();
            s.ask(Op::Start(id));
            s.until(|s| s.state(id) == CallState::Active);
            // As the button of a call does: only while it is offered.
            let free = |s: &Service| {
                let voice = &s.work.voice;
                voice.can_change_hold(&s.backend, id, true, false)
            };
            let peer = |version: u8, way: &str| {
                let new = format!("o=- 100 {version} ");
                PEER.replace("o=- 100 1 ", &new).replace("sendrecv", way)
            };
            s.registrar.description = Some(peer(2, "recvonly"));
            s.until(free);
            s.ask(Op::SetHeld(id, true));
            s.until(|s| s.state(id) == CallState::Held);
            assert_eq!(s.count("INVITE"), 2);
            assert_eq!(s.orders.last(), Some(&air::Order::Stop));
            s.registrar.description = Some(peer(3, "sendrecv"));
            s.until(free);
            s.ask(Op::SetHeld(id, false));
            s.until(|s| s.state(id) == CallState::Active);
            assert_eq!(s.count("INVITE"), 3);
            let kinds: Vec<_> = s
                .orders
                .iter()
                .map(|o| matches!(o, air::Order::Start(_)))
                .collect();
            assert_eq!(kinds[..3], [true, false, true]);
            assert!(s.started().last().is_some_and(|w| w.send && w.receive));
            s.ask(Op::Hangup(id));
            s.until(|s| s.count("BYE") == 1);
            s.until(|s| s.orders.last() == Some(&air::Order::Stop));
            s.stop();
        }
    }

    fn from_peer(method: &str, sequence: u8, tag: &str, body: &str) -> String {
        let kind = if body.is_empty() {
            ""
        } else {
            "Content-Type: application/sdp\r\n"
        };
        let size = body.len();
        format!(
            "{method} sip:line@example.invalid SIP/2.0\r\n\
             Via: SIP/2.0/UDP [2001:db8::2];branch=z9hG4bKin{method}\r\n\
             From: <sip:+4915550000002@example.invalid>;tag=peer\r\n\
             To: <sip:line@example.invalid>{tag}\r\n\
             Contact: <sip:peer@example.invalid>\r\nCall-ID: in@example.invalid\r\n\
             CSeq: {sequence} {method}\r\nMax-Forwards: 70\r\n{kind}\
             Content-Length: {size}\r\n\r\n{body}"
        )
    }

    #[test]
    #[ignore = "requires the a22x-ims worker binary and a private TMPDIR"]
    fn an_incoming_call_over_wifi_plays_after_the_answer_and_ends_with_the_peer() {
        for slot in rt::Slot::ALL {
            let mut s = over_wifi(slot);
            s.registrar.request(&from_peer("INVITE", 1, "", PEER));
            s.until(|s| {
                s.call()
                    .is_some_and(|id| s.state(id) == CallState::Incoming)
            });
            let id = s.call().unwrap();
            // Nobody has picked up, so nobody is heard.
            assert!(s.started().is_empty());
            s.ask(Op::Answer(id));
            let accepted = |s: &Service| {
                let ok =
                    |r: &&String| r.starts_with("SIP/2.0 200 ") && r.contains("\r\nCSeq: 1 INVITE");
                s.registrar.responses.iter().find(ok).cloned()
            };
            s.until(|s| accepted(s).is_some());
            let answer = accepted(&s).unwrap();
            assert!(
                answer.contains("\r\nm=audio 1234 RTP/AVP 116 111\r\n"),
                "{answer}"
            );
            let to = answer.lines().find(|l| l.starts_with("To: ")).unwrap();
            let tag = to[to.rfind(";tag=").unwrap()..].to_owned();
            s.registrar.request(&from_peer("ACK", 1, &tag, ""));
            s.until(|s| s.state(id) == CallState::Active);
            let sound = s.started()[0];
            assert_eq!(sound.remote, ("2001:db8:7::9".parse().unwrap(), 4800));
            assert!(sound.send && sound.receive);
            s.registrar.request(&from_peer("BYE", 2, &tag, ""));
            s.over(id);
            s.stop();
        }
    }
}

fn lab_sim() -> SimCard {
    SimCard::new("001010123456789")
}

#[path = "ims_dual_tests.rs"]
mod dual;
