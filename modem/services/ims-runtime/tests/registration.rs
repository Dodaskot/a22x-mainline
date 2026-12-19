//! Runtime integration against completely synthetic, in-memory typed ports.
//! The private processes alone are real. No external operation is performed.
use a22x_ims_runtime::*;
use service::dispatch::{cp, reg_event, ussi, Source, Transmission};
use std::collections::VecDeque;
use std::time::{Duration, Instant};
#[allow(dead_code)]
#[rustfmt::skip]
#[path="../../ims-dispatch/tests/support/mod.rs"]
mod synthetic;
#[allow(dead_code)]
#[path = "support/files.rs"]
mod files;
use files::{pair, Fixture};

struct Memory([synthetic::Fake; 2]);
impl Ports for Memory {
    fn endpoint(&self, b: Binding, epoch: u64) -> Option<reg_event::Endpoint<'_>> {
        self.0[b.slot as usize].endpoint(b, epoch)
    }
    fn registration(&self, b: Binding, epoch: u64) -> Option<ussi::Registration<'_>> {
        self.0[b.slot as usize].registration(b, epoch)
    }
    fn entropy(&mut self, b: Binding, dest: &mut [u8]) -> Result<(), Error> {
        self.0[b.slot as usize].entropy(b, dest)
    }
    fn inline(&mut self, k: Key, source: Source, answer: bool, packet: &str) -> Outcome {
        self.0[k.binding.slot as usize].inline(k, source, answer, packet)
    }
    fn ussi_policy(&mut self, b: Binding, e: u64) -> Option<(u64, ussi::wire::Mode)> {
        self.0[b.slot as usize].ussi_policy(b, e)
    }
}

#[test]
#[ignore = "explicit verified local worker and digest"]
fn grant_withdraw_and_unknown_completion_never_cross_slots() {
    for failed in [None, Some(0), Some(1)] {
        let owners = pair(7);
        let mut io = Memory(owners.map(synthetic::Fake::new));
        let dir = Fixture::new();
        let mut r = Runtime::new();
        for b in owners {
            dir.attach(&mut r, b);
        }
        let mut seq = [1; 2];
        let mut cseq = [0; 2];
        let mut ready = [false; 2];
        let mut published = [false; 2];
        let mut ussi = [false; 2];
        let mut withdrawn = [0; 2];
        let mut closing = false;
        let mut operations = vec![];
        let mut unknown = None;
        let mut queue = VecDeque::new();
        let end = Instant::now() + Duration::from_secs(12);
        for _ in 0..1024 {
            assert!(Instant::now() < end);
            if queue.is_empty() {
                if r.all_drained() {
                    break;
                }
                if !closing
                    && (0..2).all(|i| {
                        if Some(i) == failed {
                            r.drained(owners[i])
                        } else {
                            r.usable(owners[i]) && ussi[i] && published[i]
                        }
                    })
                {
                    r.shutdown().unwrap();
                    closing = true;
                }
                queue.extend(
                    r.poll_once(&mut [], Some(Duration::from_millis(100)), &mut io)
                        .unwrap(),
                );
            }
            let Some(n) = queue.pop_front() else {
                continue;
            };
            let b = n.binding;
            let i = b.slot as usize;
            assert_eq!(b, owners[i]);
            if matches!(
                n.kind,
                NoticeKind::Action(
                    Output::Cp(_)
                        | Output::Send { .. }
                        | Output::Prepare { .. }
                        | Output::Protected { .. }
                )
            ) {
                let op = n.operation.unwrap();
                assert!(!operations.contains(&op), "duplicate operation");
                operations.push(op);
            }
            let mut input = |value: Input<'_>| queue.extend(r.input(b, value, &mut io).unwrap());
            match n.kind {
                NoticeKind::Publish(EventKind::Ready) => {
                    assert!(!ready[i]);
                    ready[i] = true;
                    let serial = r.last_serial() + 1;
                    let ns = client::Network {
                        lte: true,
                        session: Some(synthetic::session()),
                    };
                    let receipt = r
                        .observe(b, serial, Observation::Network(ns), |a| {
                            assert_eq!(a.binding, b);
                            Ok(())
                        })
                        .unwrap();
                    assert_eq!(receipt.delivery, Delivery::Written);
                }
                NoticeKind::Publish(EventKind::Registered) => {
                    assert_ne!(failed, Some(i));
                    published[i] = true;
                }
                NoticeKind::Ussi(client::UssiEvent::Ready { .. }) => ussi[i] = true,
                NoticeKind::Withdraw(
                    EventKind::Unregistered(_) | EventKind::Exited { planned: true, .. },
                ) => {}
                NoticeKind::Receipt(rx) => assert_eq!(rx.delivery, Delivery::Written),
                NoticeKind::Action(Output::Cp(intent)) => {
                    assert_eq!(intent.binding, b);
                    let token = intent.token;
                    assert_eq!(
                        n.operation,
                        Some(Operation::Cp {
                            key: Key {
                                binding: b,
                                serial: token.serial
                            },
                            step: token.step
                        })
                    );
                    if failed == Some(i) {
                        assert!(unknown.replace(token.serial).is_none());
                        input(Input::Cp(cp::Event::SendUnknown(token)));
                    } else {
                        input(Input::Cp(cp::Event::Sent {
                            token,
                            before_seq: seq[i],
                        }));
                        if matches!(intent.wait, cp::Wait::Verdict { .. }) {
                            seq[i] += 1;
                            input(Input::Cp(cp::Event::Record {
                                token,
                                line: &synthetic::record(&intent, seq[i], true),
                            }));
                        }
                    }
                }
                NoticeKind::Action(Output::ControlReceipt { report, .. }) => {
                    assert!(report.all_ok())
                }
                NoticeKind::Action(Output::InlineReceipt { outcome, .. }) => {
                    assert_eq!(outcome, Outcome::Confirmed)
                }
                NoticeKind::Action(Output::Prepare {
                    key,
                    ticket,
                    requested,
                    ..
                }) => {
                    assert_ne!(failed, Some(i));
                    let path = if ticket.kind == client::Kind::Initial {
                        1
                    } else {
                        2
                    };
                    if ticket.kind == client::Kind::Withdraw {
                        withdrawn[i] += 1;
                    }
                    cseq[i] += 1;
                    input(Input::Begin {
                        key,
                        paths: &[path],
                        metadata: &synthetic::metadata(cseq[i], requested),
                    });
                }
                NoticeKind::Action(Output::Protected { key, .. }) => {
                    cseq[i] += 1;
                    input(Input::Protected {
                        key,
                        path: 2,
                        metadata: &synthetic::metadata(cseq[i], 7200),
                    });
                }
                NoticeKind::Action(Output::Send {
                    key,
                    transmission:
                        Transmission::Registration {
                            ticket,
                            path,
                            attempt,
                        },
                    ..
                }) => {
                    assert_eq!(attempt, 1);
                    input(Input::Delivery {
                        key,
                        outcome: Outcome::Confirmed,
                    });
                    let message = match (ticket.kind, path) {
                        (client::Kind::Initial, 1) => {
                            synthetic::register("SIP/2.0 401 Challenge", cseq[i], "")
                        }
                        (client::Kind::Initial, 2) => synthetic::final_packet(cseq[i], 600),
                        (client::Kind::Withdraw, 2) => synthetic::final_packet(cseq[i], 0),
                        _ => panic!("unexpected exchange"),
                    };
                    input(synthetic::response(ticket, path, &message));
                }
                NoticeKind::Action(Output::Lease { .. }) => {}
                NoticeKind::Action(Output::Declined(f)) => {
                    assert!(f.uncertain && failed == Some(i))
                }
                NoticeKind::Failed { stage, error } => panic!("slot {i}: {stage:?} {error:?}"),
                _ => panic!("unexpected notice at slot {i}"),
            }
        }
        assert!(closing && r.all_drained() && queue.is_empty());
        for i in 0..2 {
            let b = owners[i];
            if failed == Some(i) {
                let doubt = r.uncertain(b.slot).unwrap();
                assert_eq!(
                    (doubt.space, doubt.key.binding, Some(doubt.key.serial)),
                    (Space::Dispatch, b, unknown)
                );
                assert_eq!(withdrawn[i], 0);
                assert!(!published[i]);
                r.reconcile(b, doubt.space, doubt.key.serial, Outcome::Rejected)
                    .unwrap();
                assert!(r.uncertain(b.slot).is_none());
            } else {
                assert!(published[i] && ussi[i]);
                assert_eq!(withdrawn[i], 1);
                assert!(r.uncertain(b.slot).is_none());
            }
        }
    }
}
