//! An actual local worker on private pipes. Only synthetic CP and SIP peers
//! exist here. No hardware connection, host bus or network socket is opened.
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../ims-dispatch/tests/support/mod.rs"]
mod fixture;
use a22x_ims_control::*;
use client::{Kind, SECOND};
use dispatch::Transmission;
use service::{Delivery, EventKind, Observation, Service, Slot};
use std::collections::VecDeque;
use std::fs::{DirBuilder, File};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn boot() -> u64 {
    let mut stamp = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the OS writes only to the initialized, live timespec.
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut stamp) },
        0
    );
    stamp.tv_sec as u64 * SECOND + stamp.tv_nsec as u64
}

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let path = PathBuf::from(std::env::var_os("A22X_CONTROL_TEST_ROOT").unwrap())
            .join(format!("marker-{}-{}", std::process::id(), boot()));
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

struct Link {
    owner: Binding,
    service: Service,
    ports: fixture::Fake,
    control: Control,
    pending: VecDeque<Notice>,
    steps: Vec<Step>,
    signals: Vec<Registration>,
    cseq: u32,
    seq: u64,
    unknown: bool,
    exited: bool,
    _markers: Directory,
}

impl Link {
    fn new(slot: Slot, unknown: bool) -> Self {
        let owner = Binding {
            slot,
            generation: 1,
        };
        let mut service = Service::new();
        let markers = Directory::new();
        service
            .attach(
                owner,
                service::Config {
                    worker: File::open(std::env::var_os("A22X_TEST_WORKER").unwrap()).unwrap(),
                    marker_dir: File::open(&markers.0).unwrap(),
                    wake: false,
                },
                boot(),
            )
            .unwrap();
        Self {
            owner,
            service,
            ports: fixture::Fake::new(owner),
            control: Control::new(owner).unwrap(),
            pending: VecDeque::new(),
            steps: vec![],
            signals: vec![],
            cseq: 0,
            seq: 7,
            unknown,
            exited: false,
            _markers: markers,
        }
    }

    fn feed(&mut self, input: Input<'_>) {
        self.pending.extend(
            self.service
                .input(self.owner, boot(), 5000, input, &mut self.ports)
                .unwrap(),
        );
    }

    fn control_submission(&mut self, r: Reservation) {
        assert!(!self.steps.contains(&r.step));
        self.steps.push(r.step);
        let issue = self
            .control
            .authorize(r.step, boot(), 5000, self.seq)
            .unwrap();
        if self.unknown {
            assert_eq!(self.steps.len(), 1);
            let input = self
                .control
                .submitted(r.step, boot(), Outcome::Unknown)
                .unwrap();
            self.feed(input);
            return;
        }
        let queued = self
            .control
            .submitted(r.step, boot(), Outcome::Confirmed)
            .unwrap();
        self.feed(queued);
        if matches!(issue.intent.wait, cp::Wait::Verdict { .. }) {
            assert_eq!(
                self.control.timer(boot()).unwrap(),
                Some(Timer::Read {
                    step: r.step,
                    after_seq: self.seq
                })
            );
            let stale = fixture::record(&issue.intent, self.seq, false);
            let record = self.control.record(r.step, boot(), &stale).unwrap();
            self.feed(record);
            self.seq += 1;
            let response = fixture::record(&issue.intent, self.seq, true);
            let record = self.control.record(r.step, boot(), &response).unwrap();
            self.feed(record);
        }
    }

    fn forward(&mut self, n: Notice) {
        match n.kind {
            NoticeKind::Publish(EventKind::Ready) => {
                let v = self
                    .service
                    .observe(
                        self.owner,
                        1,
                        boot(),
                        Observation::Network(client::Network {
                            lte: true,
                            session: Some(fixture::session()),
                        }),
                    )
                    .unwrap();
                assert_eq!(v.delivery, Delivery::Written);
            }
            NoticeKind::Publish(EventKind::Registered) => {
                // The public and private worker pipes can be read in either
                // order. Wait for Service::usable before using this line.
                assert!(self.control.registered());
            }
            NoticeKind::Withdraw(EventKind::Exited { .. }) => self.exited = true,
            NoticeKind::Withdraw(EventKind::Unregistered(_)) | NoticeKind::Ussi(_) => {}
            NoticeKind::Receipt(r) => assert_eq!(r.delivery, Delivery::Written),
            NoticeKind::Action(Output::Prepare {
                key,
                ticket,
                requested,
                ..
            }) => {
                self.cseq += 1;
                let path = if ticket.kind == Kind::Initial { 1 } else { 2 };
                self.feed(Input::Begin {
                    key,
                    paths: &[path],
                    metadata: &fixture::metadata(self.cseq, requested),
                });
            }
            NoticeKind::Action(Output::Protected { key, .. }) => {
                self.cseq += 1;
                self.feed(Input::Protected {
                    key,
                    path: 2,
                    metadata: &fixture::metadata(self.cseq, 7200),
                });
            }
            NoticeKind::Action(Output::Send {
                key, transmission, ..
            }) => {
                self.feed(Input::Delivery {
                    key,
                    outcome: Outcome::Confirmed,
                });
                let Transmission::Registration {
                    ticket,
                    path,
                    attempt: 1,
                } = transmission
                else {
                    panic!("unexpected send")
                };
                let response = match (ticket.kind, path) {
                    (Kind::Initial, 1) => fixture::register("SIP/2.0 401 Challenge", self.cseq, ""),
                    (Kind::Initial, 2) => fixture::final_packet(self.cseq, 600),
                    (Kind::Withdraw, 2) => fixture::final_packet(self.cseq, 0),
                    _ => panic!("invalid registration path"),
                };
                self.feed(fixture::response(ticket, path, &response));
            }
            NoticeKind::Action(Output::Declined(f)) if self.unknown => {
                assert!(f.uncertain);
                assert_eq!(self.control.uncertain().unwrap().key, f.key);
            }
            NoticeKind::Action(
                Output::Lease { .. }
                | Output::InlineReceipt {
                    outcome: Outcome::Confirmed,
                    ..
                }
                | Output::Cancel { .. },
            ) => {}
            NoticeKind::Failed { stage, error } => {
                panic!("service failed at {stage:?} with {error:?}")
            }
            _ => panic!("unhandled service event"),
        }
    }

    fn until(&mut self, ready: impl Fn(&Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(15);
        while !ready(self) {
            assert!(Instant::now() < end, "worker timeout");
            self.pending
                .extend(self.service.step(boot(), 5000, &mut self.ports));
            for _ in 0..256 {
                let Some(n) = self.pending.pop_front() else {
                    break;
                };
                match self.control.accept(boot(), n).unwrap() {
                    Effect::Reserve(r) => self.control_submission(r),
                    Effect::Receipt(r) => {
                        assert!(r.report.all_ok());
                        if let Some((kind, verdict)) = r.registration {
                            assert_eq!(verdict, cp::Verdict::Accepted);
                            self.signals.push(kind);
                        }
                    }
                    Effect::Forward(other) => self.forward(other),
                }
            }
            assert!(self.pending.is_empty());
            if !ready(self) {
                let mut fds = self.service.poll_fds().map(|fd| libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                });
                let timeout = self
                    .service
                    .deadline_ns()
                    .unwrap_or(u64::MAX)
                    .saturating_sub(boot())
                    .div_ceil(1_000_000)
                    .min(20);
                // SAFETY: fds has four initialized, writable entries for this call.
                assert!(unsafe { libc::poll(fds.as_mut_ptr(), 4, timeout as i32) } >= 0);
            }
        }
    }
}

#[test]
#[ignore = "explicit offline A22X_TEST_WORKER and private marker directory"]
fn worker_and_service_registration_through_release() {
    for slot in Slot::ALL {
        let mut l = Link::new(slot, false);
        l.until(|l| l.service.usable(l.owner) && l.control.registered());
        assert!(l.service.registered(l.owner));
        assert_eq!(l.signals, [Registration::Start, Registration::Confirm]);
        l.control.stop(l.owner).unwrap();
        l.service.stop(l.owner, boot()).unwrap();
        l.until(|l| l.service.drained(l.owner));
        assert_eq!(
            l.signals,
            [
                Registration::Start,
                Registration::Confirm,
                Registration::Release
            ]
        );
        assert_eq!(l.steps.len(), 11);
        assert!(l.exited && l.control.drained());
        assert!(!l.control.registered());
        assert_eq!(l.service.uncertain(slot), None);
    }
}

#[test]
#[ignore = "explicit offline A22X_TEST_WORKER and private marker directory"]
fn ambiguous_delivery_is_fenced_by_both_owners() {
    for slot in Slot::ALL {
        let mut l = Link::new(slot, true);
        l.until(|l| l.service.drained(l.owner));
        let doubt = l.service.uncertain(slot).unwrap();
        let step = l.control.uncertain().unwrap();
        assert_eq!(doubt.key, step.key);
        assert_eq!(doubt.space, service::Space::Dispatch);
        assert_eq!(l.steps.len(), 1);
        assert!(l.exited);
        l.service
            .reconcile(l.owner, doubt.space, step.key.serial, Outcome::Rejected)
            .unwrap();
        l.control.reconcile(step, Outcome::Rejected).unwrap();
        assert_eq!(l.service.uncertain(slot), None);
        assert!(l.control.drained());
    }
}
