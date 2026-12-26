//! Local AF_UNIX streams and datagram pairs. Only the opt-in integration
//! test starts the existing pinned synthetic worker on its private pipes.
use super::super::{
    ims_scheduler::{Dispatch, Handoff, Record, Transport},
    ims_signaling::{Datagram, Values},
};
use super::*;
use a22x_ims_channel_native::{
    registration::{self, EndpointFields, Initial, Leg, Profile},
    Native, Output, Path, Route, Submission,
};
use a22x_telephony::subscription::{Line, LineState, Slot};
use std::fs::File;
use std::io::Write;
use std::num::NonZeroU32;
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::time::{Duration, Instant};

fn scope(slot: Slot) -> Scope {
    Scope {
        binding: Binding {
            slot,
            generation: 1,
        },
        worker_epoch: 1,
        registration_epoch: 1,
    }
}
fn staged(scope: Scope) -> Ingress {
    Ingress {
        now_ns: 10,
        pending: Some(Pending {
            scope,
            until_ns: 15,
        }),
        text: "public".into(),
    }
}

#[test]
fn application_borrow_can_be_issued_once_even_if_consumer_refuses_it() {
    for slot in Slot::ALL {
        let s = scope(slot);
        let mut reader = staged(s);
        let Some(Feed::Packet {
            binding,
            epoch,
            text,
        }) = reader.input(Some(s), 11).unwrap()
        else {
            panic!()
        };
        assert_eq!(
            (binding, epoch, text),
            (s.binding, s.registration_epoch, "public")
        );
        assert!(!reader.pending());
        assert!(reader.input(Some(s), 12).unwrap().is_none());
    }
}

#[test]
fn changing_scope_rollback_or_expiry_consumes_the_old_permit() {
    let s = scope(Slot::Two);
    for (current, at, expected) in [
        (None, 11, Error::Stale),
        (Some(scope(Slot::One)), 11, Error::Stale),
        (
            Some(Scope {
                worker_epoch: 2,
                ..s
            }),
            11,
            Error::Stale,
        ),
        (
            Some(Scope {
                registration_epoch: 2,
                ..s
            }),
            11,
            Error::Stale,
        ),
        (
            Some(Scope {
                binding: Binding {
                    generation: 2,
                    ..s.binding
                },
                ..s
            }),
            11,
            Error::Stale,
        ),
        (Some(s), 9, Error::Stale),
        (Some(s), 15, Error::Timeout),
    ] {
        let mut reader = staged(s);
        assert!(matches!(reader.input(current,at),Err(e) if e==expected));
        assert!(!reader.pending() && reader.text.is_empty());
        assert!(reader.input(Some(s), 16).unwrap().is_none());
    }
}

fn now() -> u64 {
    rt::clock().unwrap().boot_ns
}
fn session() -> Session {
    Session::new(
        "2001:db8::1".parse().unwrap(),
        "2001:db8::2".parse().unwrap(),
        None,
    )
    .unwrap()
}

#[test]
fn idle_registration_does_not_poll_every_attached_descriptor() {
    for slot in Slot::ALL {
        let s = scope(slot);
        let mut native = Native::new(s.binding, 1, 1).unwrap();
        let (reader, _writer) = UnixDatagram::pair().unwrap();
        native.attach(Route::datagram(1), reader.into()).unwrap();
        let mut signal = Signaling::new(native).unwrap();
        let mut ingress = Ingress::default();
        assert!(matches!(
            ingress.interests(&mut signal, None, session(), 5),
            Err(Error::Stale)
        ));
        let idle = ingress
            .interests(&mut signal, Some(s), session(), 6)
            .unwrap();
        assert!(!idle.buffered && idle.fds.is_empty());
    }
}

struct Public {
    path: Path,
    writes: usize,
}
fn leg(n: u32) -> Leg {
    Leg {
        sequence: n,
        branch: n.into(),
    }
}
impl Values for Public {
    fn prepare(&mut self, output: &Output) -> Result<(Leg, Option<Initial<'_>>)> {
        let Output::Prepare { ticket, .. } = output else {
            return Err(Error::Protocol);
        };
        if ticket.kind != Kind::Initial {
            return Ok((leg(3), None));
        }
        Ok((
            leg(1),
            Some(Initial {
                home: "00101",
                paths: std::slice::from_ref(&self.path),
                profile: Profile {
                    owner: ticket.owner,
                    user: "local",
                    call_id: "reg@example.invalid",
                    domain: "ims.mnc001.mcc001.3gppnetwork.org",
                    policy: Default::default(),
                },
            }),
        ))
    }
    fn protected(&mut self, h: registration::Handoff) -> Result<(u64, Leg, EndpointFields<'_>)> {
        Ok((
            2,
            leg(2),
            EndpointFields {
                client_port: h.client_port,
                proxy_port: 5100,
                server: "synthetic",
                naming: Default::default(),
            },
        ))
    }
    fn record(&mut self, _: &Submission) -> Result<Datagram<'_>> {
        self.writes += 1;
        Ok(Datagram {
            bytes: b"synthetic",
            channel: None,
        })
    }
}

struct Driver {
    ingress: Ingress,
    signal: Signaling,
    current: Scope,
    values: Public,
    packets: usize,
    feedback: bool,
}

impl Transport for Driver {
    fn input(&mut self) -> Result<Option<Feed<'_>>> {
        let current = Some(self.current);
        if self.ingress.pending() {
            let item = self.ingress.input(current, now())?;
            assert!(
                matches!(&item,Some(Feed::Packet{binding,epoch,text}) if *binding==self.current.binding
                && *epoch==1 && *text==ordinary(2))
            );
            self.packets += 1;
            return Ok(item);
        }
        self.signal.input(current, now(), &mut self.values)
    }
    fn handoff(&mut self, d: Dispatch) -> Handoff {
        assert!(Signaling::accepts(&d));
        self.signal.handoff(d, Some(self.current), now())
    }
    fn record(&mut self, r: Record) {
        self.signal.observe(&r, now());
        match r {
            Record::Notice(e)
                if matches!(
                    e.notice.kind,
                    rt::NoticeKind::Publish(rt::EventKind::AlarmUnavailable)
                ) =>
            {
                self.feedback = true
            }
            Record::Unknown(_) | Record::Rejected(..) => panic!("unexpected failure"),
            _ => {}
        }
    }
}

pub(crate) fn config() -> rt::Config {
    let digest = std::env::var("A22X_RESPONSE_SHA256").unwrap();
    assert_eq!(digest.len(), 64);
    let open = |name| File::open(std::env::var_os(name).unwrap()).unwrap();
    rt::Config {
        worker: open("A22X_RESPONSE_WORKER"),
        marker_dir: open("A22X_RESPONSE_MARKERS"),
        digest: std::array::from_fn(|i| u8::from_str_radix(&digest[2 * i..2 * i + 2], 16).unwrap()),
        wake: false,
    }
}

fn ordinary(n: u32) -> String {
    format!(
        "ACK sip:local@example.invalid SIP/2.0\r\n\
        Via: SIP/2.0/TCP local.invalid;branch=z9hG4bK{n}\r\n\
        From: <sip:remote@example.invalid>;tag=one\r\nTo: <sip:local@example.invalid>;tag=two\r\n\
        Call-ID: sample@example.invalid\r\nCSeq: {n} ACK\r\nContent-Length: 0\r\n\r\n"
    )
}
pub(crate) fn register(n: usize, code: u16, life: u32) -> String {
    format!(
        "SIP/2.0 {code} Test\r\n\
        Via: SIP/2.0/UDP [2001:db8::1]:5062;branch=z9hG4bK{n:x};rport=5062\r\n\
        Call-ID: reg@example.invalid\r\nCSeq: {n} REGISTER\r\n\
        Contact: <sip:local@[2001:db8::1]:5062>;expires={life}\r\n\
        P-Associated-URI: <sip:public@example.invalid>\r\n\
        Service-Route: <sip:a.invalid;lr>\r\nContent-Length: 0\r\n\r\n"
    )
}

struct Rig {
    driver: Driver,
    scheduler: Scheduler,
    work: Work,
    backend: Backend,
    limit: Instant,
}
impl Rig {
    fn start(s: Scope) -> (Self, [UnixDatagram; 2], UnixStream) {
        let b = s.binding;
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
        let mut scheduler = Scheduler::default();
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
        let epoch = work
            .ims_attach(
                &backend,
                b,
                config(),
                &mut scheduler.owner(&mut (), [None; 2]),
            )
            .unwrap();
        assert_eq!(epoch, s.worker_epoch);
        let mut native = Native::new(b, epoch, 1).unwrap();
        let peers = [1, 2].map(|id| {
            let (fd, peer) = UnixDatagram::pair().unwrap();
            peer.set_nonblocking(true).unwrap();
            native.attach(Route::datagram(id), fd.into()).unwrap();
            peer
        });
        let (fd, stream) = UnixStream::pair().unwrap();
        native
            .attach(
                Route {
                    path: 2,
                    stream: Some(1),
                },
                fd.into(),
            )
            .unwrap();
        let driver = Driver {
            current: s,
            ingress: Ingress::default(),
            signal: Signaling::new(native).unwrap(),
            values: Public {
                path: Path {
                    id: 1,
                    peer: session().primary(),
                },
                writes: 0,
            },
            packets: 0,
            feedback: false,
        };
        (
            Self {
                driver,
                scheduler,
                work,
                backend,
                limit: Instant::now() + Duration::from_secs(3),
            },
            peers,
            stream,
        )
    }
    fn until(&mut self, done: impl Fn(&Self) -> bool) {
        while !done(self) {
            assert!(Instant::now() < self.limit);
            self.scheduler
                .turn(
                    &mut self.work,
                    &mut self.backend,
                    &mut (),
                    [None; 2],
                    now(),
                    &mut self.driver,
                )
                .unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    fn read(&mut self, current: Option<Scope>) -> Result<bool> {
        self.driver.ingress.read(
            &mut self.driver.signal,
            current,
            session(),
            now(),
            &mut self.scheduler,
            &mut self.work,
            &mut self.backend,
            &mut (),
            [None; 2],
        )
    }
    fn stale_line(&mut self) -> Result<bool> {
        let s = self.driver.current;
        let mut changed = Backend::new(NonZeroU32::new(1).unwrap());
        changed
            .update_line(Line {
                owner: Binding {
                    generation: 2,
                    ..s.binding
                },
                state: LineState::Home,
            })
            .unwrap();
        self.driver.ingress.read(
            &mut self.driver.signal,
            Some(s),
            session(),
            now(),
            &mut self.scheduler,
            &mut self.work,
            &mut changed,
            &mut (),
            [None; 2],
        )
    }
    fn interests(&mut self) -> Interests {
        self.driver
            .ingress
            .interests(
                &mut self.driver.signal,
                Some(self.driver.current),
                session(),
                now(),
            )
            .unwrap()
    }
}

#[test]
#[ignore = "requires tests/ims_pump/response_worker.rs as a pinned private ELF"]
fn sole_reader_uses_the_mm_turn_for_both_slots() {
    for slot in Slot::ALL {
        let s = scope(slot);
        let (mut rig, peers, mut stream) = Rig::start(s);
        let current = Some(s);
        for (n, code, life) in [(1, 401, 0), (2, 200, 60), (3, 200, 0)] {
            rig.until(|r| r.driver.values.writes == n);
            let peer = &peers[usize::from(n != 1)];
            assert_eq!(peer.recv(&mut [0; 16]).unwrap(), 9);
            assert_eq!(rig.interests().fds.len(), if n == 3 { 2 } else { 1 });
            if n == 1 {
                peer.send(ordinary(7).as_bytes()).unwrap();
                assert!(rig.read(current).unwrap());
                assert!(!rig.driver.ingress.pending());
            }
            let wire = register(n, code, life);
            peer.send(wire.as_bytes()).unwrap();
            assert_eq!(rig.read(None), Err(Error::Stale));
            assert_eq!(rig.stale_line(), Err(Error::Stale));
            // No descriptor was consumed without authority.
            assert!(rig.read(current).unwrap());
            assert!(!rig.driver.ingress.pending());
            assert_eq!(rig.driver.signal.parts().0.epoch(), (n == 2).then_some(1));
            if n == 2 {
                peer.send(wire.as_bytes()).unwrap();
                assert!(!rig.read(current).unwrap());
                assert!(!rig.driver.ingress.pending());
                peer.send(ordinary(8).as_bytes()).unwrap();
                assert!(rig.read(current).unwrap());
                assert!(rig.driver.ingress.pending());
                assert_eq!(rig.stale_line(), Err(Error::Stale));
                assert!(rig.driver.ingress.input(current, now()).unwrap().is_none());
                peer.send(ordinary(9).as_bytes()).unwrap();
                assert!(rig.read(current).unwrap());
                let changed =
                    Session::new("2001:db8::3".parse().unwrap(), session().primary(), None)
                        .unwrap();
                assert!(rig
                    .driver
                    .ingress
                    .interests(&mut rig.driver.signal, current, changed, now(),)
                    .is_err());
                assert!(!rig.driver.ingress.pending());
                stream
                    .write_all((ordinary(1) + &ordinary(2)).as_bytes())
                    .unwrap();
                assert!(rig.read(current).unwrap());
                assert!(rig.driver.ingress.pending());
                assert!(rig.interests().fds.is_empty());
                assert!(!rig.read(current).unwrap());
                let Some(Feed::Packet { text, .. }) =
                    rig.driver.ingress.input(current, now()).unwrap()
                else {
                    panic!()
                };
                assert_eq!(text, ordinary(1));
                assert!(rig.interests().buffered);
                assert!(rig.read(current).unwrap());
                assert!(rig.driver.ingress.pending());
                // The second packet is delivered to the real Scheduler.
            }
        }
        rig.until(|r| r.driver.feedback);
        assert_eq!(rig.driver.packets, 1);
        assert!(rig.interests().fds.is_empty());
        assert!(!rig.work.ims.readiness(s.binding).voice);
        rig.work.ims_shutdown().unwrap();
        rig.until(|r| r.work.ims_drained());
        assert!(!rig.scheduler.fault());
    }
}
