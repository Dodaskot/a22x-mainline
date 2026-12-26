use super::*;
use a22x_ims_channel_native::{
    registration::{EndpointFields, Initial, Leg, Profile},
    ExchangeState, Kind, Path, Registration, Ticket,
};
use std::time::{Duration, Instant};

fn source(id: u64) -> Path {
    Path {
        id,
        peer: "2001:db8::2".parse().unwrap(),
    }
}

fn reply(code: u16, n: u32, lifetime: u32) -> String {
    format!(
        "SIP/2.0 {code} Test\r\n\
        Via: SIP/2.0/UDP [2001:db8::1]:5062;branch=z9hG4bK{n:x};rport=5062\r\n\
        Call-ID: reg@example.invalid\r\nCSeq: {n} REGISTER\r\n\
        Contact: <sip:local@[2001:db8::1]:5062>;expires={lifetime}\r\n\
        P-Associated-URI: <sip:public@example.invalid>\r\n\
        Service-Route: <sip:a.invalid;lr>\r\nContent-Length: 0\r\n\r\n"
    )
}

#[test]
fn stale_binding_and_absent_worker_do_not_enter_registration() {
    for slot in Slot::ALL {
        let (mut work, mut backend, mut port, mut views) = rig();
        let owner = binding(slot);
        let mut reg = Registration::new(owner).unwrap();
        let mut ticket = Ticket {
            owner,
            serial: 1,
            kind: Kind::Initial,
        };
        ticket.owner.generation += 1;
        assert_eq!(
            work.ims_response_reserved(
                &mut backend,
                &mut reg,
                ticket,
                1,
                source(1),
                &reply(200, 1, 60),
                &mut port,
                &mut views
            ),
            Err(Error::Stale)
        );
        assert!(port.trace.borrow().is_empty());
        ticket.owner = owner;
        port.io = Some(());
        assert_eq!(
            work.ims_response_reserved(
                &mut backend,
                &mut reg,
                ticket,
                2,
                source(1),
                &reply(200, 1, 60),
                &mut port,
                &mut views
            ),
            Err(Error::Stale)
        );
        assert_eq!(&*port.trace.borrow(), &[Log::Ports]);
        assert_eq!(reg.state(), ExchangeState::Idle);
        assert!(reg.epoch().is_none());
    }
}

fn config() -> rt::Config {
    let digest = std::env::var("A22X_RESPONSE_SHA256").unwrap();
    assert_eq!(digest.len(), 64);
    let open = |name| File::open(std::env::var_os(name).unwrap()).unwrap();
    rt::Config {
        worker: open("A22X_RESPONSE_WORKER"),
        digest: std::array::from_fn(|i| u8::from_str_radix(&digest[2 * i..2 * i + 2], 16).unwrap()),
        marker_dir: open("A22X_RESPONSE_MARKERS"),
        wake: false,
    }
}

fn now() -> u64 {
    rt::clock().unwrap().boot_ns
}

fn leg(n: u32) -> Leg {
    Leg {
        sequence: n,
        branch: n.into(),
    }
}

struct Pump {
    work: Work,
    backend: Backend,
    port: Port,
    owner: Binding,
    worker: u64,
}

impl Pump {
    fn start(owner: Binding) -> Self {
        let (mut work, backend, mut port, _) = rig();
        port.io = Some(());
        work.voice.seed(owner, 0).unwrap();
        work.voice.registration(owner, true, false, false).unwrap();
        work.ussd.bind(owner).unwrap();
        assert_eq!(
            work.ims_update(&backend, owner, enabled()),
            Ok(rt::Decision::Start)
        );
        let worker = work
            .ims_attach(&backend, owner, config(), &mut port)
            .unwrap();
        Self {
            work,
            backend,
            port,
            owner,
            worker,
        }
    }

    #[track_caller]
    fn wait(&mut self, done: impl Fn(&Self) -> bool) {
        let limit = Instant::now() + Duration::from_secs(3);
        while !done(self) {
            assert!(
                Instant::now() < limit,
                "worker turn timed out, {:?}, {:?}",
                self.work.ims.readiness(self.owner),
                self.work.ims.registration_epoch(self.owner)
            );
            self.work
                .ims_step(&mut self.backend, &mut self.port, &mut Live)
                .unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn action(&mut self) -> Output {
        self.wait(|p| !p.port.pending.is_empty());
        assert_eq!(self.port.pending.len(), 1);
        let event = self.port.pending.pop().unwrap();
        assert_eq!(event.binding, self.owner);
        let NoticeKind::Action(action) = event.kind else {
            panic!("expected registration action")
        };
        action
    }

    fn input(&mut self, input: rt::Input<'_>) {
        self.work
            .ims_input(
                &mut self.backend,
                self.owner,
                input,
                &mut self.port,
                &mut Live,
            )
            .unwrap();
    }

    fn sent(&mut self, reg: &mut Registration) -> Path {
        let sub = reg.submit(&self.action(), now()).unwrap();
        assert_eq!(sub.attempt, 1);
        self.input(
            reg.delivery(sub.key, now(), rt::Outcome::Confirmed)
                .unwrap(),
        );
        assert_eq!(reg.state(), ExchangeState::Watching(sub.ticket));
        sub.path
    }

    fn response(
        &mut self,
        reg: &mut Registration,
        ticket: Ticket,
        path: Path,
        text: &str,
    ) -> Result<()> {
        self.work.ims_response_reserved(
            &mut self.backend,
            reg,
            ticket,
            now(),
            path,
            text,
            &mut self.port,
            &mut Live,
        )
    }

    fn receipts(&self) -> Vec<u64> {
        self.port
            .trace
            .borrow()
            .iter()
            .filter_map(|log| match log {
                Log::Complete(Completion {
                    worker_epoch,
                    operation: Operation::Pipe(key),
                    serial,
                    result,
                }) => {
                    assert_eq!(*worker_epoch, self.worker);
                    assert_eq!(key.binding, self.owner);
                    assert!(serial.is_none());
                    assert_eq!(*result, ResultOf::Pipe(rt::Delivery::Written));
                    Some(key.serial)
                }
                Log::Reject(..) => panic!("unexpected rejection"),
                _ => None,
            })
            .collect()
    }
}

// Build tests/ims_pump/response_worker.rs with rustc and pass its pinned
// digest, path and a private empty 0700 marker directory via config().
#[test]
#[ignore = "requires the explicit local response_worker ELF and SHA-256"]
fn one_turn_per_response_on_both_slots() {
    for slot in Slot::ALL {
        let owner = binding(slot);
        let mut p = Pump::start(owner);
        let mut reg = Registration::new(owner).unwrap();
        let initial = Initial {
            home: "00101",
            profile: Profile {
                owner,
                domain: "ims.mnc001.mcc001.3gppnetwork.org",
                user: "local",
                call_id: "reg@example.invalid",
                policy: Default::default(),
            },
            paths: &[source(1)],
        };
        let open = p.action();
        p.input(reg.prepare(&open, now(), leg(1), Some(initial)).unwrap());
        let first = p.sent(&mut reg);
        let ticket = reg.ticket().unwrap();
        assert_eq!(ticket.owner, owner);
        assert!(reg.epoch().is_none());

        // Wrong transaction or path cannot release another ticket's response.
        let stale = Ticket {
            serial: 8,
            ..ticket
        };
        assert_eq!(
            p.response(&mut reg, stale, first, &reply(401, 1, 0)),
            Err(Error::Stale)
        );
        assert!(p
            .response(&mut reg, ticket, source(99), &reply(401, 1, 0))
            .is_err());
        assert_eq!(reg.state(), ExchangeState::Watching(ticket));
        assert!(p.port.pending.is_empty());

        p.response(&mut reg, ticket, first, &reply(401, 1, 0))
            .unwrap();
        assert!(matches!(reg.state(), ExchangeState::Handoff(t, ..) if t == ticket));
        let next = p.action();
        let fields = EndpointFields {
            client_port: 5061,
            proxy_port: 5100,
            server: "synthetic",
            naming: Default::default(),
        };
        p.input(reg.protected(&next, now(), 2, leg(2), fields).unwrap());
        let path = p.sent(&mut reg);
        assert!(path != first);
        assert!(p.receipts().is_empty());

        let grant = reply(200, 2, 60);
        assert_eq!(
            p.response(&mut reg, ticket, first, &grant),
            Err(Error::Stale)
        );
        // A 200 without a positive lease cannot enter runtime as a grant.
        assert_eq!(
            p.response(&mut reg, ticket, path, &reply(200, 2, 0)),
            Err(Error::Protocol)
        );
        assert_eq!(reg.state(), ExchangeState::Watching(ticket));
        assert!(reg.epoch().is_none());
        assert!(p.receipts().is_empty());
        p.response(&mut reg, ticket, path, &grant).unwrap();
        assert_eq!(reg.epoch(), Some(ticket.serial));
        let before = p.receipts();
        assert_eq!(before.len(), 1);
        // Neither the private receipt nor the snapshot confirms CP readiness.
        let state = p.work.ims.readiness(owner);
        assert!(state.worker && !state.registered && !state.voice);
        assert_eq!(
            p.response(&mut reg, ticket, path, &grant),
            Err(Error::Stale)
        );
        assert_eq!(p.receipts(), before);

        let withdraw = p.action();
        p.input(reg.prepare(&withdraw, now(), leg(3), None).unwrap());
        let last = p.sent(&mut reg);
        let ticket = reg.ticket().unwrap();
        assert_eq!(ticket.kind, Kind::Withdraw);
        p.response(&mut reg, ticket, last, &reply(200, 3, 0))
            .unwrap();
        assert!(reg.epoch().is_none());
        assert_eq!(reg.state(), ExchangeState::Idle);
        p.wait(|p| p.port.feedback_seen);
        let after = p.receipts();
        assert_eq!(after.len(), 2);
        assert!(after[0] < after[1]);
        assert!(p.port.pending.is_empty());
        p.work.ims_shutdown().unwrap();
        p.wait(|p| p.work.ims_drained());
    }
}
