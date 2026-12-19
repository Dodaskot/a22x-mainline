//! The production worker, dispatcher, registration and channel owner with
//! the access owner of this SIM, against a registrar in memory. Only the
//! CP verdicts are made up. A22X_ACCESS_WORKER names the a22x-ims binary.
use super::*;
use crate::engine::{ims_scheduler::Action, Work};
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
            return self.routes.handoff(d);
        };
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
        let mut backend = Backend::new(NonZeroU32::new(1).unwrap());
        backend
            .update_line(Telephony {
                owner,
                state: LineState::Home,
            })
            .unwrap();
        let mut work = Work::new(None);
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
        let mut ports = routes.ports().unwrap();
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
            sim: SimCard::new("001010123456789"),
            registrar,
            peer: 2,
            limit: Instant::now() + Duration::from_secs(25),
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
        this.routes
            .provide(provider::Access::new(owner, agent), this.worker)
            .unwrap();
        this.routes.attach(line, this.worker).unwrap();
        this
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
            let (sample, worker) = (Sample::fixture(owner, self.peer, 0), self.worker);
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
        let turn = self.scheduler.turn(
            &mut self.work,
            &mut self.backend,
            &mut self.ports,
            [None; 2],
            at,
            &mut Io {
                routes: &mut self.routes,
                cp: &mut self.cp,
            },
        );
        super::super::super::settled(turn).unwrap();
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
    let mut s = Service::open(rt::Slot::One, 63);
    s.registrar.lose = 3;
    s.until(|s| s.registrar.lose == 0);
    let end = Instant::now() + Duration::from_secs(5);
    s.until(|_| Instant::now() > end);
    assert!(!s.registered() && s.registrar.challenges() == 0);
    assert!(s.work.ims_process().unwrap().is_some_and(|p| p.ready));
    s.stop();
}
