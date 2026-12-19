//! Explicit opt-in integration with a separately built a22x-ims ELF.
//! Only private anonymous pipes, synthetic values and an ephemeral marker dir.
use a22x_ims_client::*;
use a22x_ims_ussi::wire::Mode;
use std::collections::VecDeque;
use std::fs::{self, File};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn boot() -> u64 {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: local writable initialized timespec, checked result.
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut t) },
        0
    );
    t.tv_sec as u64 * SECOND + t.tv_nsec as u64
}
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
            ".fixture-{}-{}",
            std::process::id(),
            boot()
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
    fn config(&self) -> Config {
        let worker =
            std::env::var_os("A22X_TEST_WORKER").expect("supply the separate a22x-ims ELF");
        Config {
            worker: File::open(worker).unwrap(),
            marker_dir: File::open(&self.0).unwrap(),
            wake: false,
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
struct Peer {
    c: Client,
    messages: VecDeque<Event>,
    serial: u64,
}
impl Peer {
    fn start(dir: &Fixture, slot: Slot) -> Self {
        let c = Client::spawn(
            Binding {
                slot,
                generation: 7,
            },
            boot(),
            dir.config(),
        )
        .unwrap();
        Self {
            c,
            messages: VecDeque::new(),
            serial: 0,
        }
    }
    fn send(&mut self, cmd: Command<'_>) -> u64 {
        self.serial += 1;
        assert_eq!(
            self.c.send(self.c.owner(), self.serial, boot(), cmd),
            Ok(Delivery::Written)
        );
        self.serial
    }
    fn tell(&mut self, event: Observation<'_>) -> u64 {
        self.serial += 1;
        assert_eq!(
            self.c.observe(self.c.owner(), self.serial, boot(), event),
            Ok(Delivery::Written)
        );
        self.serial
    }
    fn next(&mut self) -> Event {
        let limit = Instant::now() + Duration::from_secs(8);
        loop {
            if let Some(event) = self.messages.pop_front() {
                assert_eq!(event.binding, self.c.owner());
                if let EventKind::Fault(reason) = event.kind {
                    panic!("unexpected worker fault {reason:?}")
                }
                return event;
            }
            assert!(Instant::now() < limit, "worker progress timeout");
            self.messages
                .extend(self.c.step(self.c.owner(), boot()).unwrap());
            if !self.messages.is_empty() {
                continue;
            }
            let mut fds = self.c.poll_fds().map(|fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
            let ms = self.c.deadline_ns().map_or(50, |d| {
                d.saturating_sub(boot()).div_ceil(1_000_000).min(50) as i32
            });
            // SAFETY: two owned poll descriptors valid for this call.
            assert!(unsafe { libc::poll(fds.as_mut_ptr(), 2, ms) } >= 0);
        }
    }
    fn register(&mut self) {
        assert!(matches!(self.next().kind, EventKind::Ready));
        assert!(self.c.ready());
        assert_eq!(self.c.deadline_ns(), None);
        let owner = self.c.owner();
        assert_eq!(self.send(Command::EnableMulti), 1);
        assert!(matches!(
            self.next(),
            Event {
                serial: Some(1),
                kind: EventKind::MultiReady,
                ..
            }
        ));
        assert!(self.c.multi_ready());
        let peer = "2001:db8::2".parse().unwrap();
        let session = Session::new("2001:db8::1".parse().unwrap(), peer, None).unwrap();
        self.tell(Observation::Network(Network {
            lte: true,
            session: Some(session),
        }));
        let grant = loop {
            match self.next().kind {
                EventKind::Registration(Action::Exchange {
                    ticket,
                    session: s,
                    requested: 7200,
                    ..
                }) if ticket.kind == Kind::Initial => {
                    assert!(s == session);
                    break ticket;
                }
                EventKind::Registration(
                    Action::ApplicationStart | Action::ClearRegistered | Action::Lease(_),
                ) => {}
                _ => panic!("expected initial grant request"),
            }
        };
        assert_eq!(grant.owner, owner);
        self.tell(Observation::Complete {
            ticket: grant,
            result: ResultOf::Granted(Grant {
                peer,
                lifetime: 7200,
                sole_aor: true,
                subscribe: true,
            }),
        });
        let mut subscribed = false;
        let confirm = loop {
            match self.next().kind {
                EventKind::Registration(Action::Subscribe { epoch }) if epoch == grant.serial => {
                    subscribed = true
                }
                EventKind::Registration(Action::Lease(_)) => {}
                EventKind::Registration(Action::Confirm { ticket, .. }) if subscribed => {
                    break ticket
                }
                _ => panic!("expected subscribe then confirm"),
            }
        };
        assert!(!self.c.registered());
        let receipt = self.tell(Observation::Complete {
            ticket: confirm,
            result: ResultOf::Confirmed,
        });
        let mut registered = false;
        let mut published = false;
        while !registered || !published {
            let msg = self.next();
            match msg.kind {
                EventKind::Registered => {
                    assert_eq!(msg.serial, Some(receipt));
                    registered = true
                }
                EventKind::Registration(Action::Registered { epoch }) => {
                    assert_eq!(msg.serial, Some(receipt));
                    assert_eq!(epoch, grant.serial);
                    published = true
                }
                EventKind::Registration(Action::Lease(_)) => {}
                _ => panic!("expected registration"),
            }
        }
        assert!(self.c.registered());
        assert_eq!(self.c.epoch(), Some(grant.serial));
        assert_eq!(
            self.c.observe(
                owner,
                self.serial + 1,
                boot(),
                Observation::Complete {
                    ticket: confirm,
                    result: ResultOf::Confirmed
                }
            ),
            Err(Error::Stale)
        );
    }
    fn ussi(&mut self) {
        let epoch = self.c.epoch().unwrap();
        self.tell(Observation::Ussi {
            epoch,
            event: &WireUssi::Ready {
                cookie: 42,
                mode: Mode::Online,
            },
        });
        assert!(matches!(
            self.next().kind,
            EventKind::Ussi(UssiEvent::Ready { cookie: 42, .. })
        ));
        let token = 99;
        let serial = self.send(Command::Ussi(UssiCommand::Start {
            cookie: 42,
            token,
            deadline_ms: boot() / 1_000_000 + 30_000,
            text: "*0000000#",
        }));
        let event = self.next();
        assert_eq!(event.serial, Some(serial));
        assert!(
            matches!(event.kind,EventKind::UssiBatch{epoch:e,usable:true,voice:false,commands,serials} if serials==[serial] && e==epoch && commands.len()==1 && a22x_ims_ussi::wire::token(&commands[0])==Some(token))
        );
        self.tell(Observation::Ussi {
            epoch,
            event: &WireUssi::Need {
                token,
                text: "тест".into(),
            },
        });
        assert!(
            matches!(self.next(),Event{serial:Some(s),kind:EventKind::Ussi(UssiEvent::Need{token:99,text}),..} if s==serial && text=="тест")
        );
        let reply = self.send(Command::Ussi(UssiCommand::Reply {
            cookie: 42,
            token,
            deadline_ms: boot() / 1_000_000 + 30_000,
            text: "ok",
        }));
        assert!(
            matches!(self.next(),Event{serial:Some(s),kind:EventKind::UssiBatch{..},..} if s==reply)
        );
        self.tell(Observation::Ussi {
            epoch,
            event: &WireUssi::Result {
                token,
                text: "done".into(),
            },
        });
        assert!(
            matches!(self.next(),Event{serial:Some(s),kind:EventKind::Ussi(UssiEvent::Result{token:99,text}),..} if s==reply && text=="done")
        );
    }
    fn voice(&mut self) {
        let dial = self.send(Command::Dial("100"));
        let event = self.next();
        let EventKind::Voice {
            dialog,
            action: Voice::Dial { multi: true, .. },
        } = event.kind
        else {
            panic!("expected dial")
        };
        assert_eq!(event.serial, Some(dial));
        let permit = self.tell(Observation::Inviting { dialog });
        assert!(
            matches!(self.next(),Event{serial:Some(s),kind:EventKind::Permit{dialog:d},..} if s==permit && d==dialog)
        );
        assert_eq!(
            self.c.observe(
                self.c.owner(),
                self.serial + 1,
                boot(),
                Observation::Voice {
                    dialog,
                    report: Report::Fallback(Fallback::NotRegistered)
                }
            ),
            Err(Error::WrongState)
        );
        self.tell(Observation::Voice {
            dialog,
            report: Report::Active,
        });
        assert!(
            matches!(self.next(),Event{serial:Some(s),kind:EventKind::Outgoing{event:CallEvent::Active,..},..} if s==dial)
        );
        let stop = self.send(Command::Hangup);
        assert!(
            matches!(self.next(),Event{serial:Some(s),kind:EventKind::Voice{action:Voice::Control(_),..},..} if s==stop)
        );
        self.tell(Observation::Voice {
            dialog,
            report: Report::Ended("local"),
        });
        assert!(
            matches!(self.next(),Event{serial:Some(s),kind:EventKind::Outgoing{dial:d,event:CallEvent::Ended(_)},..} if s==stop && d==dial)
        );
        assert!(!self.c.owns_voice());
        let epoch = self.c.epoch().unwrap();
        let request = self.tell(Observation::Incoming { epoch });
        let event = self.next();
        let EventKind::Voice {
            dialog,
            action: Voice::Incoming { multi: true },
        } = event.kind
        else {
            panic!("expected incoming")
        };
        assert_eq!(event.serial, Some(request));
        self.tell(Observation::Voice {
            dialog,
            report: Report::Incoming(None),
        });
        assert!(matches!(self.next().kind, EventKind::Incoming(None)));
        let reject = self.send(Command::Busy);
        assert!(
            matches!(self.next(),Event{serial:Some(s),kind:EventKind::Voice{action:Voice::Control(_),..},..} if s==reject)
        );
        self.tell(Observation::Voice {
            dialog,
            report: Report::Ended("busy"),
        });
        assert!(
            matches!(self.next(),Event{serial:Some(s),kind:EventKind::Ended(_),..} if s==reject)
        );
        assert!(!self.c.owns_voice());
    }
    fn cancel_answer(&mut self) {
        let epoch = self.c.epoch().unwrap();
        self.tell(Observation::Incoming { epoch });
        let EventKind::Voice {
            dialog,
            action: Voice::Incoming { .. },
        } = self.next().kind
        else {
            panic!()
        };
        self.tell(Observation::Voice {
            dialog,
            report: Report::Incoming(None),
        });
        assert!(matches!(self.next().kind, EventKind::Incoming(None)));
        let accept = self.send(Command::Answer);
        let release = self.send(Command::Hangup);
        assert!(release > accept);
        assert_eq!(
            self.c
                .send(self.c.owner(), release + 1, boot(), Command::Hangup),
            Err(Error::WrongState)
        );
        assert!(
            matches!(self.next(),Event{serial:Some(n),kind:EventKind::Voice{action:Voice::Control(_),..},..} if n==release)
        );
        self.tell(Observation::Voice {
            dialog,
            report: Report::Active,
        });
        self.tell(Observation::Voice {
            dialog,
            report: Report::Ended("local"),
        });
        assert!(
            matches!(self.next(),Event{serial:Some(n),kind:EventKind::Ended(_),..} if n==release)
        );
        assert!(!self.c.owns_voice());
    }
    fn stop(&mut self) {
        let binding = self.c.owner();
        self.c.stop(binding, boot()).unwrap();
        self.c.interrupt(binding).unwrap();
        assert!(!self.c.registered());
        assert_eq!(
            self.c
                .send(binding, self.serial + 1, boot(), Command::Dial("100")),
            Err(Error::WrongState)
        );
        let mut withdrawn = false;
        let mut closed = false;
        loop {
            match self.next().kind {
                EventKind::Registration(Action::Exchange {
                    ticket,
                    requested: 0,
                    ..
                }) if ticket.kind == Kind::Withdraw && !withdrawn => {
                    self.tell(Observation::Complete {
                        ticket,
                        result: ResultOf::Withdrawn,
                    });
                    withdrawn = true;
                }
                EventKind::Registration(Action::Close { stopped: true, .. }) if withdrawn => {
                    closed = true
                }
                EventKind::Registration(Action::Lease(_) | Action::Unregistered { .. })
                | EventKind::Voice {
                    action: Voice::Quit,
                    ..
                }
                | EventKind::ResetUssi { .. }
                | EventKind::Unregistered(_) => {}
                EventKind::Exited {
                    planned: true,
                    code: Some(0),
                    signal: None,
                } if closed => break,
                _ => panic!("unexpected shutdown event"),
            }
        }
        assert_eq!(self.c.poll_fds(), [-1, -1]);
        assert!(self.c.stopped());
        assert_eq!(self.c.deadline_ns(), None)
    }
}
#[test]
#[ignore = "explicit separate a22x-ims ELF required"]
fn both_slots_two_generations() {
    let dir = Fixture::new();
    let mut peers = Slot::ALL.map(|slot| Peer::start(&dir, slot));
    for n in 0..2 {
        let wrong = peers[1].c.owner();
        assert!(matches!(peers[0].c.step(wrong, boot()), Err(Error::Stale)));
        assert_eq!(peers[0].c.interrupt(wrong), Err(Error::Stale));
        for p in &mut peers {
            p.register();
        }
        assert_ne!(peers[0].c.poll_fds()[0], peers[1].c.poll_fds()[0]);
        for p in &mut peers {
            p.ussi();
            p.voice();
            p.cancel_answer();
        }
        peers[0].stop();
        assert!(peers[1].c.registered());
        peers[1].stop();
        assert!(peers.iter().all(|p| p.c.uncertain().is_none()));
        if n == 0 {
            for p in &mut peers {
                let old = p.c.owner();
                assert_eq!(p.c.rebind(old, boot(), dir.config()), Err(Error::Stale));
                let new = Binding {
                    slot: old.slot,
                    generation: 8,
                };
                p.c.rebind(new, boot(), dir.config()).unwrap();
                p.serial = 0;
                assert_eq!(
                    p.c.observe(old, 1, boot(), Observation::Network(Network::default())),
                    Err(Error::Stale)
                );
                assert_eq!(
                    p.c.send(old, 2, boot(), Command::EnableMulti),
                    Err(Error::Stale)
                );
            }
        }
    }
}

#[test]
#[ignore = "explicit separate a22x-ims ELF required"]
fn unresolved_operation_fences_generation_change() {
    let dir = Fixture::new();
    let mut p = Peer::start(&dir, Slot::Two);
    let owner = p.c.owner();
    let next = Binding {
        slot: owner.slot,
        generation: owner.generation + 1,
    };
    p.register();
    assert_eq!(
        p.c.rebind(next, boot(), dir.config()),
        Err(Error::InProgress)
    );
    let id = p.send(Command::Dial("100"));
    p.stop();
    assert_eq!(p.c.uncertain(), Some((owner, id)));
    assert_eq!(
        p.c.rebind(next, boot(), dir.config()),
        Err(Error::InProgress)
    );
    assert_eq!(
        p.c.reconcile(next, id, Outcome::Confirmed),
        Err(Error::Stale)
    );
    assert_eq!(
        p.c.reconcile(owner, id, Outcome::Unknown),
        Err(Error::InvalidArgs)
    );
    // The test owner did not submit any external action. A rejected outcome
    // releases the fence but cannot make the stopped child writable again.
    p.c.reconcile(owner, id, Outcome::Rejected).unwrap();
    assert_eq!(
        p.c.send(owner, id + 2, boot(), Command::Dial("100")),
        Err(Error::WrongState)
    );
    p.c.rebind(next, boot(), dir.config()).unwrap();
    p.serial = 0;
    p.register();
    assert!(!p.c.owns_voice());
    p.stop();
}

#[test]
#[ignore = "explicit separate a22x-ims ELF required"]
fn duplicate_worker_cannot_claim_same_slot() {
    let dir = Fixture::new();
    let mut p = Peer::start(&dir, Slot::One);
    p.register();
    let mut other = Peer::start(&dir, Slot::One);
    let limit = Instant::now() + Duration::from_secs(8);
    let mut fault = false;
    let mut exited = false;
    while !other.c.stopped() {
        assert!(Instant::now() < limit);
        for event in other.c.step(other.c.owner(), boot()).unwrap() {
            match event.kind {
                EventKind::Fault(_) => fault = true,
                EventKind::Exited {
                    planned: false,
                    code: Some(1),
                    ..
                } => exited = true,
                _ => panic!("duplicate worker was admitted"),
            }
        }
        if !other.c.stopped() {
            std::thread::sleep(Duration::from_millis(1))
        }
    }
    assert!(fault && exited);
    assert!(p.c.registered());
    p.stop()
}

#[test]
#[ignore = "explicit separate a22x-ims ELF required"]
fn accepts_only_protected_worker_and_marker_descriptors() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Fixture::new();
    let fake = dir.0.join("invalid");
    fs::write(&fake, b"not an executable").unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
    let owner = Binding {
        slot: Slot::One,
        generation: 1,
    };
    let mut cfg = dir.config();
    cfg.worker = File::open(&fake).unwrap();
    assert!(matches!(
        Client::spawn(owner, boot(), cfg),
        Err(Error::Rejected)
    ));
    fs::write(&fake, b"\x7fELF").unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o777)).unwrap();
    let mut cfg = dir.config();
    cfg.worker = File::open(&fake).unwrap();
    assert!(matches!(
        Client::spawn(owner, boot(), cfg),
        Err(Error::Rejected)
    ));
    fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o750)).unwrap();
    assert!(matches!(
        Client::spawn(owner, boot(), dir.config()),
        Err(Error::Rejected)
    ));
}

#[path = "private/mt.rs"]
mod mt;
