//! Use the same MM scheduler, one local source, and one real pipe worker.
//! The network peers are anonymous AF_UNIX sockets, with an explicit 401,
//! grant, then withdrawal. No public registration is faked by these peers.
use super::*;
use crate::engine::{
    ims_ingress::{fixture_config, fixture_response},
    Work,
};
use a22x_telephony::{
    backend::Backend,
    subscription::{Line, LineState},
};
use std::{
    num::NonZeroU32,
    time::{Duration, Instant},
};

struct Paired {
    first: Local,
    second: Option<UnixDatagram>,
}

impl Owner for Paired {
    fn begin(&mut self, r: Request, requested: u32) -> Result<Begin> {
        if r.ticket.kind == rt::client::Kind::Withdraw {
            assert_eq!(requested, 0);
            return Ok(Begin {
                request: r,
                requested,
                leg: Leg {
                    sequence: 3,
                    branch: 3,
                },
                offer: None,
            });
        }
        self.first.begin(r, requested)
    }
    fn protected(&mut self, r: Request, p: Path, client: u16) -> Result<Protected> {
        self.first.protected(r, p, client)
    }
    fn datagram(&mut self, r: Request, p: Path, attempt: u8) -> Result<handoff::Record> {
        assert_eq!(attempt, 1);
        if p.id == 1 {
            return self.first.datagram(r, p, attempt);
        }
        assert_eq!(p.id, 2);
        let channel = self.second.take().map(Into::into);
        assert_eq!(
            channel.is_none(),
            r.ticket.kind == rt::client::Kind::Withdraw
        );
        Ok(handoff::Record {
            request: r,
            path: p,
            attempt,
            bytes: Box::from(&b"local fixture"[..]),
            channel,
        })
    }
}

struct Link {
    routes: Routes,
    scheduler: scheduler::Scheduler,
    work: Work,
    backend: Backend,
    ports: Ports,
    owner: Binding,
    worker: u64,
    limit: Instant,
}
impl Link {
    fn open(slot: rt::Slot) -> (Self, [UnixDatagram; 2]) {
        let b = Binding {
            slot,
            generation: 1,
        };
        let [(first, a), (second, b_peer)] = [(); 2].map(|_| UnixDatagram::pair().unwrap());
        for fd in [&a, &b_peer] {
            fd.set_nonblocking(true).unwrap();
        }
        let mut routes = Routes {
            source: Some(Box::new(Paired {
                first: Local {
                    change: Change::None,
                    socket: Some(first),
                },
                second: Some(second),
            })),
            ..Routes::default()
        };
        let mut ports = routes.ports(&Routes::default(), slot).unwrap();
        ports.advance(now()).unwrap();
        let mut backend = Backend::new(NonZeroU32::new(1).unwrap());
        backend
            .update_line(Line {
                owner: b,
                state: LineState::Home,
            })
            .unwrap();
        let mut work = Work::new(None);
        work.voice.seed(b, 0).unwrap();
        work.voice.registration(b, true, false, false).unwrap();
        work.ussd.bind(b).unwrap();
        let demand = rt::Demand {
            selected: true,
            switch_on: true,
            sim_ready: true,
            sim2_ready: true,
            ..Default::default()
        };
        assert_eq!(
            work.ims_update(&backend, b, demand),
            Ok(rt::Decision::Start)
        );
        let mut scheduler = scheduler::Scheduler::default();
        scheduler
            .journal_mut()
            .expect(
                rt::Attempt {
                    binding: b,
                    serial: 1,
                    kind: rt::Kind::Attach,
                },
                crate::transport::Attempt::fixture(0x1_0000_0001, b, 1, 0),
            )
            .unwrap();
        let worker = work
            .ims_attach(
                &backend,
                b,
                fixture_config(),
                &mut scheduler.owner(&mut ports, [None; 2]),
            )
            .unwrap();
        routes.attach(fixture_line(b), worker).unwrap();
        let link = Self {
            routes,
            scheduler,
            work,
            backend,
            ports,
            owner: b,
            worker,
            limit: Instant::now() + Duration::from_secs(8),
        };
        (link, [a, b_peer])
    }
    fn step(&mut self) {
        let at = now();
        assert!(
            Instant::now() < self.limit,
            "timeout awaiting private worker"
        );
        self.ports.advance(at).unwrap();
        let state = self.work.ims_process().unwrap();
        if state.is_some_and(|p| p.accepts(self.owner, self.worker)) {
            observe(&mut self.routes, self.owner, self.worker, at);
        }
        self.routes.advance(at, state).unwrap();
        self.scheduler
            .turn(
                &mut self.work,
                &mut self.backend,
                &mut self.ports,
                [None; 2],
                at,
                &mut self.routes,
            )
            .unwrap_or_else(|e| {
                let summary = |p: Process| (p.phase, p.ready, p.registration);
                let after = self.work.ims_process().ok().flatten().map(summary);
                panic!("scheduler {e:?}, before {:?}, after {after:?}, lane {}, suspended {}, active {}, granted {}",
                    state.map(summary), self.routes.lane.is_some(),
                    self.routes.lane.as_ref().and_then(|l| l.network(at)).is_none(),
                    !self.routes.wire.idle(), self.routes.grant.is_some())
            });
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
        assert!(!self.scheduler.fault());
        assert!(!state.is_some_and(|p| p.registered));
        std::thread::sleep(Duration::from_millis(1));
    }
    fn next(&mut self, peer: &UnixDatagram) {
        let mut bytes = [0; 64];
        loop {
            self.step();
            match peer.recv(&mut bytes) {
                Ok(n) => {
                    assert_eq!(&bytes[..n], b"local fixture");
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                _ => panic!("expected a local record"),
            }
        }
        empty(peer);
    }

    fn check_selected_peer(&mut self) {
        let process = self.work.ims_process().unwrap();
        let b = self.owner;
        let worker = self.worker;
        // A successful network response still has no CP confirmation.
        // Rotate the unselected proxy, then remove and restore the actual
        // selected peer without sending anything to either fixture socket.
        for (pipe, first, second, permitted) in [(2, 3, 2, true), (3, 3, 4, false), (4, 2, 0, true)]
        {
            let at = now();
            self.routes
                .observe(
                    Sample::fixture(b, first, second),
                    worker,
                    "00101",
                    at,
                    |_| Ok(Some(receipt(b, worker, pipe))),
                )
                .unwrap();
            self.routes.advance(at, process).unwrap();
            self.routes.finish(&mut self.ports).unwrap();
            assert_eq!(
                self.routes.wire.with(|a| Ok(a.available(at))).unwrap(),
                Some(permitted)
            );
            assert!(!self.ports.usable(b, 1));
        }
    }
}

#[test]
#[ignore = "requires the pinned private response worker and marker fixture"]
fn worker_and_channel_owner_serve_each_selected_line_without_claiming_cp_success() {
    for slot in rt::Slot::ALL {
        let (mut link, peers) = Link::open(slot);
        for (n, code, life) in [(1, 401, 0), (2, 200, 60), (3, 200, 0)] {
            let peer = &peers[usize::from(n != 1)];
            link.next(peer);
            assert_eq!(link.routes.grant.is_some(), n == 3);
            peer.send(fixture_response(n, code, life).as_bytes())
                .unwrap();
            link.step();
            assert_eq!(link.routes.grant.is_some(), n == 2);
            if n == 2 {
                link.check_selected_peer();
                empty(&peers[0]);
                empty(&peers[1]);
            }
        }
        for _ in 0..4 {
            link.step();
        }
        assert!(link.routes.fds().is_empty());
        link.work.ims_shutdown().unwrap();
        while !link.work.ims_drained() {
            link.step();
        }
        link.routes
            .release(link.owner, link.worker, &mut link.ports)
            .unwrap();
        assert!(link.routes.idle());
    }
}
