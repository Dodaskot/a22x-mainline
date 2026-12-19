//! Reuse the pinned private worker from the MM response tests. Transport
//! tests run locally with two independent AF_UNIX datagram paths.
use super::super::super::{
    ims_pump::Live,
    ims_scheduler::{Scheduler, Transport},
    Backend, Work,
};
use super::*;
use a22x_ims_channel_native::Incoming;
use a22x_telephony::subscription::{Line as BackendLine, LineState};
use std::time::{Duration, Instant};
use std::{fs::File, num::NonZeroU32};

fn now() -> u64 {
    rt::clock().unwrap().boot_ns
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

struct Link {
    driver: Signaling,
    admitted: Scope,
    values: Public,
    feedback: bool,
    issued: u32,
    results: u32,
    receipts: u32,
}

impl Transport for Link {
    fn input(&mut self) -> Result<Option<Feed<'_>>> {
        let next = self
            .driver
            .input(Some(self.admitted), now(), &mut self.values)?;
        if let Some(feed) = &next {
            assert!(matches!(
                feed,
                Feed::Result {
                    input: Input::Begin { .. }
                        | Input::Protected { .. }
                        | Input::Delivery {
                            outcome: Outcome::Confirmed,
                            ..
                        },
                    ..
                }
            ));
            self.results += 1;
        }
        Ok(next)
    }
    fn handoff(&mut self, d: Dispatch) -> Handoff {
        assert!(Signaling::accepts(&d));
        assert_eq!(self.issued, self.results);
        self.issued += 1;
        self.driver.handoff(d, Some(self.admitted), now())
    }
    fn record(&mut self, r: Record) {
        self.driver.observe(&r, now());
        match r {
            Record::Complete(Completion {
                result: ResultOf::Pipe(rt::Delivery::Written),
                ..
            }) => self.receipts += 1,
            Record::Notice(e)
                if matches!(
                    e.notice.kind,
                    NoticeKind::Publish(rt::EventKind::AlarmUnavailable)
                ) =>
            {
                self.feedback = true
            }
            Record::Unknown(_) | Record::Rejected(..) => panic!("unexpected failure"),
            _ => {}
        }
    }
}

#[test]
#[ignore = "requires tests/ims_pump/response_worker.rs as a pinned private ELF"]
fn actual_scheduler_and_reader_round_trip_for_each_line() {
    for slot in Slot::ALL {
        let binding = scope(slot).binding;
        let mut work = Work::new(None);
        let mut backend = Backend::new(NonZeroU32::new(1).unwrap());
        backend
            .update_line(BackendLine {
                owner: binding,
                state: LineState::Home,
            })
            .unwrap();
        work.voice.seed(binding, 0).unwrap();
        work.voice
            .registration(binding, true, false, false)
            .unwrap();
        work.ussd.bind(binding).unwrap();
        let mut scheduler = Scheduler::default();
        let demand = rt::Demand {
            selected: true,
            switch_on: true,
            sim_ready: true,
            sim2_ready: true,
            ..Default::default()
        };
        assert_eq!(
            work.ims_update(&backend, binding, demand),
            Ok(rt::Decision::Start)
        );
        let attach = rt::Attempt {
            binding,
            serial: 1,
            kind: rt::Kind::Attach,
        };
        let marker = crate::transport::Attempt::fixture(0x1_0000_0001, binding, 1, 0);
        scheduler.journal_mut().expect(attach, marker).unwrap();
        let worker = work
            .ims_attach(
                &backend,
                binding,
                config(),
                &mut scheduler.owner(&mut (), [None; 2]),
            )
            .unwrap();
        assert_eq!(worker, attach.serial);
        assert!(scheduler.journal().idle());
        let mut native = Native::new(binding, worker, 1).unwrap();
        let primary = channel(&mut native, 1);
        let second = channel(&mut native, 2);
        let mut link = Link {
            driver: Signaling::new(native).unwrap(),
            admitted: Scope {
                binding,
                worker_epoch: worker,
                registration_epoch: 1,
            },
            values: Public::new(binding),
            feedback: false,
            issued: 0,
            results: 0,
            receipts: 0,
        };
        let limit = Instant::now() + Duration::from_secs(3);
        for (n, code, life, peer) in [
            (1, 401, 0, &primary),
            (2, 200, 60, &second),
            (3, 200, 0, &second),
        ] {
            while link.values.reads < n {
                assert!(Instant::now() < limit);
                scheduler
                    .turn(
                        &mut work,
                        &mut backend,
                        &mut (),
                        [None; 2],
                        now(),
                        &mut link,
                    )
                    .unwrap();
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(link.issued, link.results);
            assert!(!link.driver.pending());
            received_once(peer);
            empty(&primary);
            empty(&second);
            let wire = format!(
                "SIP/2.0 {code} Test\r\n\
                Via: SIP/2.0/UDP [2001:db8::1]:5062;branch=z9hG4bK{n:x};rport=5062\r\n\
                Call-ID: reg@example.invalid\r\nCSeq: {n} REGISTER\r\n\
                Contact: <sip:local@[2001:db8::1]:5062>;expires={life}\r\n\
                P-Associated-URI: <sip:public@example.invalid>\r\n\
                Service-Route: <sip:a.invalid;lr>\r\nContent-Length: 0\r\n\r\n"
            );
            assert_eq!(peer.send(wire.as_bytes()).unwrap(), wire.len());
            let (reg, native) = link.driver.parts_mut();
            let (ticket, path, packet) = if reg.epoch().is_none() {
                let reply = native.read_initial(reg, now()).unwrap().unwrap();
                (reply.ticket, reply.source, reply.packet)
            } else {
                let Some(Incoming::Registration {
                    ticket,
                    source,
                    packet,
                }) = native.read(reg, session(), now()).unwrap()
                else {
                    panic!("expected a registration response")
                };
                (ticket, source, packet)
            };
            work.ims_response_reserved(
                &mut backend,
                reg,
                ticket,
                now(),
                path,
                packet.as_ref(),
                &mut scheduler.owner(&mut (), [None; 2]),
                &mut Live,
            )
            .unwrap();
            assert_eq!(reg.epoch(), (n == 2).then_some(1));
            assert!(!work.ims.readiness(binding).voice);
        }
        while !link.feedback {
            assert!(Instant::now() < limit);
            scheduler
                .turn(
                    &mut work,
                    &mut backend,
                    &mut (),
                    [None; 2],
                    now(),
                    &mut link,
                )
                .unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!((link.issued, link.results, link.receipts), (6, 6, 2));
        work.ims_shutdown().unwrap();
        while !work.ims_drained() {
            assert!(Instant::now() < limit);
            scheduler
                .turn(
                    &mut work,
                    &mut backend,
                    &mut (),
                    [None; 2],
                    now(),
                    &mut link,
                )
                .unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!scheduler.fault());
        assert_eq!(link.driver.uncertain(), None);
    }
}
