//! Exercise the real private process boundary with purely synthetic ports.
use super::*;
use std::collections::VecDeque;
use std::fs::{DirBuilder, File};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn boot() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: local initialized writable timespec, checked return value.
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) },
        0
    );
    ts.tv_sec as u64 * SECOND + ts.tv_nsec as u64
}
struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
            ".private-{}-{}",
            std::process::id(),
            boot()
        ));
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
    fn config(&self) -> client::Config {
        client::Config {
            worker: File::open(std::env::var_os("A22X_TEST_WORKER").unwrap()).unwrap(),
            marker_dir: File::open(&self.0).unwrap(),
            wake: false,
        }
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap()
    }
}
struct Run {
    c: client::Client,
    t: Test,
    serial: u64,
    queue: VecDeque<Output>,
    ussi: bool,
    multi: bool,
    group: bool,
    withdrew: bool,
    exited: bool,
    ready: bool,
    sent: usize,
    cp: usize,
}
impl Run {
    fn new(binding: Binding, dir: &Directory) -> Self {
        Self::attach(
            binding,
            client::Client::spawn(binding, boot(), dir.config()).unwrap(),
        )
    }
    fn attach(binding: Binding, c: client::Client) -> Self {
        Self {
            c,
            t: Test::new(binding),
            serial: 0,
            queue: VecDeque::new(),
            ussi: false,
            multi: false,
            group: false,
            withdrew: false,
            exited: false,
            ready: false,
            sent: 0,
            cp: 0,
        }
    }
    fn feed(&mut self, input: Input<'_>) {
        self.t.now = boot();
        self.queue.extend(self.t.take(input));
    }
    fn observe(&mut self, value: client::Observation<'_>) {
        self.serial += 1;
        assert_eq!(
            self.c.observe(self.t.binding, self.serial, boot(), value),
            Ok(client::Delivery::Written)
        );
    }
    fn command(&mut self, value: client::Command<'_>) {
        self.serial += 1;
        assert_eq!(
            self.c.send(self.t.binding, self.serial, boot(), value),
            Ok(client::Delivery::Written)
        );
    }
    fn handle(&mut self, value: Output) {
        match value {
            Output::Publish(event) => {
                assert_eq!(event.binding, self.t.binding);
                match event.kind {
                    EventKind::Ready => {
                        assert!(!self.ready);
                        self.ready = true;
                        self.observe(client::Observation::Network(client::Network {
                            lte: true,
                            session: Some(session()),
                        }));
                    }
                    EventKind::Ussi(client::UssiEvent::Ready { cookie: 9, .. }) => self.ussi = true,
                    EventKind::MultiReady => self.multi = true,
                    EventKind::Leg {
                        state: client::LegState::Active,
                        ..
                    } => self.group = true,
                    EventKind::MultiDone => self.group = false,
                    EventKind::Exited {
                        planned: true,
                        code: Some(0),
                        ..
                    } => self.exited = true,
                    EventKind::Fault(reason) => panic!("unexpected process fault {reason:?}"),
                    EventKind::Exited { .. } => panic!("unplanned process exit"),
                    _ => {}
                }
            }
            Output::Observe { binding, value } => {
                assert_eq!(binding, self.t.binding);
                if matches!(
                    value,
                    Feedback::Complete {
                        result: client::ResultOf::Withdrawn,
                        ..
                    }
                ) {
                    self.withdrew = true
                }
                self.observe(value.as_observation())
            }
            Output::Prepare {
                key,
                ticket,
                requested,
                ..
            } => {
                let (path, seq) = if ticket.kind == Kind::Withdraw {
                    (2, 3)
                } else {
                    (1, 1)
                };
                self.feed(Input::Begin {
                    key,
                    paths: &[path],
                    metadata: &metadata(seq, requested),
                });
            }
            Output::Protected { key, .. } => self.feed(Input::Protected {
                key,
                path: 2,
                metadata: &metadata(2, 7200),
            }),
            Output::Send {
                key, transmission, ..
            } => {
                self.feed(Input::Delivery {
                    key,
                    outcome: Outcome::Confirmed,
                });
                match transmission {
                    Transmission::Registration {
                        ticket,
                        path,
                        attempt,
                    } => {
                        self.sent += 1;
                        assert_eq!(attempt, 1);
                        let packet = match (ticket.kind, path) {
                            (Kind::Initial, 1) => register("SIP/2.0 401 Challenge", 1, ""),
                            (Kind::Initial, 2) => final_packet(2, 600),
                            (Kind::Withdraw, 2) => final_packet(3, 0),
                            _ => panic!("unexpected registration transmission"),
                        };
                        self.feed(response(ticket, path, &packet))
                    }
                    Transmission::Packet { epoch, text, .. } => {
                        if text.starts_with("INVITE ") {
                            self.feed(Input::Packet {
                                epoch,
                                text: &accepted_invite(&text),
                            })
                        }
                    }
                }
            }
            Output::Cp(intent) => {
                self.cp += 1;
                let seq = self.t.seq;
                self.feed(Input::Cp(cp::Event::Sent {
                    token: intent.token,
                    before_seq: seq,
                }));
                if matches!(intent.wait, cp::Wait::Verdict { .. }) {
                    self.t.seq += 1;
                    self.feed(Input::Cp(cp::Event::Record {
                        token: intent.token,
                        line: &record(&intent, self.t.seq, true),
                    }))
                }
            }
            Output::ControlReceipt { report, .. } => assert!(report.all_ok()),
            Output::InlineReceipt { outcome, .. } => assert_eq!(outcome, Outcome::Confirmed),
            Output::Lease { binding, .. } => assert_eq!(binding, self.t.binding),
            Output::Declined(f) => panic!("unexpected declined action {f:?}"),
            Output::SdpVersion {
                dialog, version, ..
            } => assert!(dialog > 0 && version >= 2),
            Output::Cancel { .. } => panic!("unexpected cancellation"),
            Output::Sms(_) => panic!("no message was offered"),
        }
    }
    fn until(&mut self, predicate: impl Fn(&Self) -> bool) {
        let timeout = Instant::now() + Duration::from_secs(8);
        while !predicate(self) || !self.queue.is_empty() {
            assert!(Instant::now()<timeout,"no progress, ready={} cp={} sent={} multi={} online={} ussi={} group={} withdrawn={} exit={}",self.ready,self.cp,self.sent,self.multi,self.t.d.online(),self.ussi,self.group,self.withdrew,self.exited);
            if let Some(output) = self.queue.pop_front() {
                self.handle(output);
                continue;
            }
            for event in self.c.step(self.t.binding, boot()).unwrap() {
                self.feed(Input::Worker(event))
            }
            if self.t.d.deadline_ns().is_some_and(|t| t <= boot()) {
                self.feed(Input::Tick);
            }
            if self.queue.is_empty() {
                std::thread::sleep(Duration::from_millis(1))
            }
        }
    }
    fn exercise(&mut self) {
        self.until(|p| p.ussi && p.c.registered() && p.t.d.online());
        assert_eq!(self.sent, 2);
        self.command(client::Command::EnableMulti);
        self.until(|p| p.multi);
        self.command(client::Command::Dial("+12025550123"));
        self.until(|p| p.group);
        self.command(client::Command::DropAll);
        self.until(|p| !p.group && !p.c.owns_voice());
        assert_eq!(self.t.port.acquired, 0);
        assert_eq!(self.t.port.released, 1);
    }
    fn close(&mut self) {
        self.c.stop(self.t.binding, boot()).unwrap();
        self.until(|p| p.exited && p.t.d.deadline_ns().is_none());
        assert!(self.withdrew);
        assert!(self.t.d.drained());
        assert_eq!(self.sent, 3);
        assert!(self.c.stopped());
        assert!(self.c.uncertain().is_none());
        assert!(self.t.d.uncertain().is_none());
    }
}

#[test]
#[ignore = "explicit native a22x-ims test ELF required"]
fn two_slots_two_generations_end_to_end() {
    let dir = Directory::new();
    let mut pair = [Run::new(A, &dir), Run::new(B, &dir)];
    for generation in 7..=8 {
        for p in &mut pair {
            assert_eq!(p.t.binding.generation, generation);
            p.exercise();
        }
        pair[0].close();
        assert!(pair[1].c.registered());
        pair[1].close();
        if generation == 7 {
            pair = pair.map(|p| {
                let mut c = p.c;
                let next = Binding {
                    slot: c.owner().slot,
                    generation: 8,
                };
                c.rebind(next, boot(), dir.config()).unwrap();
                Run::attach(next, c)
            });
        }
    }
}
