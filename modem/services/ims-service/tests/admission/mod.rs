//! Two independent receipt streams with a real client state, dispatcher and CP
//! engine. No executable, connection, sleeping, or I/O is needed.
use super::*;
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../../ims-dispatch/tests/support/mod.rs"]
mod fixture;

const INVITE: &str = "INVITE sip:test@ims.invalid SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=z9hG4bK1\r\nFrom: <sip:test@peer.invalid>;tag=peer\r\nTo: <sip:test@ims.invalid>\r\nCall-ID: mt@ims.invalid\r\nCSeq: 0 INVITE\r\nContent-Length: 0\r\n\r\n";

struct Paired {
    client: client::State,
    backend: fixture::Test,
    activation: Option<Activation>,
    packet: Packet,
}
impl Paired {
    fn new(slot: Slot) -> Self {
        let owner = Binding {
            slot,
            generation: 7,
        };
        let prefix = format!("{} 7", slot.number());
        let mut backend = fixture::Test::new(owner);
        let mut client = client::State::new(owner, 0).unwrap();
        backend.ready();
        backend.grant();
        client
            .action(owner, 0, &format!("{prefix} ready 1"))
            .unwrap();
        client
            .action(
                owner,
                0,
                &format!("{prefix} exchange 1 initial 7200 60000000000 2001:db8::1 2001:db8::2 -"),
            )
            .unwrap();
        let initial = backend.ticket(1, Kind::Initial);
        let grant = client::Grant {
            lifetime: 600,
            peer: fixture::PEER.parse().unwrap(),
            sole_aor: true,
            subscribe: true,
        };
        assert_eq!(
            client.observe(
                owner,
                1,
                0,
                Observation::Complete {
                    ticket: initial,
                    result: ResultOf::Granted(grant)
                },
                |bytes| Ok(bytes.len())
            ),
            Ok(Delivery::Written)
        );
        let confirm = client
            .action(owner, 0, &format!("{prefix} confirm 2 10000000000"))
            .unwrap()
            .unwrap();
        assert!(backend.take(Input::Worker(confirm)).is_empty());
        let mut activation = None;
        for value in backend.cp() {
            if let Output::Observe { value, .. } = value {
                assert_eq!(
                    client.observe(owner, 2, backend.now, value.as_observation(), |bytes| Ok(
                        bytes.len()
                    )),
                    Ok(Delivery::Written)
                );
                activation =
                    Activation::written(&value, backend.d.epoch(), backend.now, 600 * SECOND);
            }
        }
        assert!(activation.is_some());
        assert!(!backend.d.online() && !client.registered());
        let packet = Packet {
            epoch: 1,
            text: INVITE.into(),
            queued: backend.now,
            due: backend.now,
        };
        Self {
            client,
            backend,
            activation,
            packet,
        }
    }
    fn publish(&mut self, public: bool) {
        let owner = self.backend.binding;
        let event = if public {
            self.client.legacy(owner, self.backend.now, "registered")
        } else {
            self.client.action(
                owner,
                self.backend.now,
                &format!("{} 7 registered 1", owner.slot.number()),
            )
        }
        .unwrap()
        .unwrap();
        assert!(!Activation::revoked(&event.kind));
        let effects = self.backend.take(Input::Worker(event));
        assert!(effects.iter().all(|e| matches!(
            e,
            Output::Observe {
                value: Feedback::Ussi { .. },
                ..
            } | Output::Publish(_)
        )));
    }
    fn plan(&self) -> ReadPlan {
        let online = self.backend.d.online();
        self.packet.plan(
            self.activation.as_ref(),
            online,
            online && self.client.registered(),
        )
    }
    fn deliver(&mut self) -> Vec<Output> {
        let plan = self.plan();
        assert!(plan.due <= self.backend.now && plan.failure.is_none());
        self.backend.take(Input::Packet {
            epoch: self.packet.epoch,
            text: &self.packet.text,
        })
    }
}

#[test]
fn positive_receipt_waits_for_both_edges_in_either_order_then_one_incoming() {
    for slot in Slot::ALL {
        for public_first in [true, false] {
            let mut pair = Paired::new(slot);
            let deadline = pair.backend.now + 5 * SECOND;
            assert_eq!(pair.plan().due, deadline);
            pair.publish(public_first);
            assert_eq!(pair.plan().due, deadline);
            pair.backend.now = deadline - 1;
            assert_eq!(pair.plan().due, deadline);
            pair.publish(!public_first);
            assert!(matches!(
                pair.deliver().as_slice(),
                [Output::Observe {
                    value: Feedback::Incoming { epoch: 1 },
                    ..
                }]
            ));
        }
    }
}

#[test]
fn crossing_the_first_receipt_deadline_only_expires_the_waiting_invite() {
    for slot in Slot::ALL {
        for public_first in [true, false] {
            for gap in [0, 1, 120 * SECOND] {
                let mut pair = Paired::new(slot);
                let deadline = pair.plan().due;
                pair.publish(public_first);
                pair.backend.now = deadline + gap;
                // A fresh radio observation in the same turn can update due.
                // It cannot make the already buffered packet a fresh one.
                pair.packet.due = pair.backend.now;
                pair.publish(!public_first);
                assert!(pair.backend.d.online() && pair.client.registered());
                let mut queued = Some(pair.packet);
                let activation = pair.activation.take().unwrap();
                assert!(activation.finish(pair.backend.now, &mut queued));
                assert!(queued.is_none());
                pair.packet = Packet {
                    epoch: 1,
                    text: INVITE.into(),
                    queued: pair.backend.now,
                    due: pair.backend.now,
                };
                assert!(matches!(
                    pair.deliver().as_slice(),
                    [Output::Observe {
                        value: Feedback::Incoming { epoch: 1 },
                        ..
                    }]
                ));
            }
        }
    }
}

#[test]
fn valid_first_replies_and_unrelated_packets_survive_activation() {
    for slot in Slot::ALL {
        for case in 0..4 {
            let pair = Paired::new(slot);
            let wait = pair.activation.unwrap();
            let mut packet = pair.packet;
            let mut now = wait.deadline;
            match case {
                0 => now -= 1,
                1 => packet.queued = wait.deadline,
                2 => packet.epoch += 1,
                _ => packet.text = "CANCEL sip:test@ims.invalid SIP/2.0\r\n".into(),
            }
            let mut queued = Some(packet);
            assert!(!wait.finish(now, &mut queued));
            assert!(queued.is_some());
        }
    }
}

#[test]
fn missing_private_receipt_yields_480_but_missing_public_cannot_enter_online_dispatch() {
    for slot in Slot::ALL {
        for public in [true, false] {
            let mut pair = Paired::new(slot);
            pair.publish(public);
            pair.backend.now = pair.plan().due;
            if public {
                let out = pair.deliver();
                assert!(matches!(out.as_slice(), [Output::Send {
                    transmission:dispatch::Transmission::Packet{text,answer:true,..}, ..
                }] if sip::status(text)==480));
            } else {
                assert!(pair.backend.d.online());
                assert_eq!(pair.plan().failure, Some(Error::Timeout));
                pair.activation = None;
                assert_eq!(pair.plan().failure, Some(Error::Stale));
            }
        }
    }
}

#[test]
fn deadline_is_capped_and_never_arms_on_a_negative_control_result_or_another_epoch() {
    for slot in Slot::ALL {
        let mut pair = Paired::new(slot);
        let ticket = pair.backend.ticket(2, Kind::Confirm);
        for result in [ResultOf::Refused, ResultOf::Unknown] {
            let feedback = Feedback::Complete { ticket, result };
            assert!(Activation::written(&feedback, Some(1), 5, 7).is_none());
        }
        let receipt = Feedback::Complete {
            ticket,
            result: ResultOf::Confirmed,
        };
        assert!(Activation::written(&receipt, None, 5, 7).is_none());
        assert!(Activation::written(&receipt, Some(1), 7, 7).is_none());
        assert_eq!(
            Activation::written(&receipt, Some(1), 5, 7)
                .unwrap()
                .deadline,
            7
        );
        pair.packet.epoch = 2;
        assert_eq!(pair.plan().due, pair.packet.due);
        pair.packet.epoch = 1;
        for method in ["NOTIFY", "OPTIONS", "ACK", "CANCEL", "MESSAGE", "INVITEX"] {
            pair.packet.text = format!("{method} sip:test@ims.invalid SIP/2.0\r\n");
            assert_eq!(pair.plan().due, pair.packet.due);
        }
        for event in [
            E::Unregistered(client::Reason::Expired),
            E::Registration(Action::Unregistered {
                epoch: 1,
                reason: client::Reason::Expired,
            }),
            E::Registration(Action::Close {
                epoch: 1,
                stopped: false,
            }),
            E::Registration(Action::CancelExchange { ticket }),
            E::ResetUssi {
                epoch: 1,
                withdraw: true,
            },
        ] {
            assert!(Activation::revoked(&event));
        }
    }
}

impl Paired {
    fn private_ready(&mut self) -> Feedback {
        let owner = self.backend.binding;
        let action = self
            .client
            .action(
                owner,
                self.backend.now,
                &format!("{} 7 registered 1", owner.slot.number()),
            )
            .unwrap()
            .unwrap();
        let mut outputs = self.backend.take(Input::Worker(action));
        let Output::Observe {
            value:
                ready @ Feedback::Ussi {
                    event: client::WireUssi::Ready { .. },
                    ..
                },
            ..
        } = outputs.pop().unwrap()
        else {
            panic!("no Ready")
        };
        assert!(outputs.is_empty() && self.backend.d.online() && !self.client.registered());
        ready
    }
}

#[test]
fn private_ready_waits_for_status_then_exactly_one_write_even_on_unknown() {
    for slot in Slot::ALL {
        for ambiguous in [false, true] {
            let mut pair = Paired::new(slot);
            let owner = pair.backend.binding;
            let event = pair.private_ready();
            let wait = pair.activation.as_mut().unwrap();
            let deadline = wait.deadline;
            assert_eq!(
                wait.defer_ready(pair.backend.now, Some(12), &event),
                Ok(true)
            );
            assert_eq!(wait.ready_deadline(), Some(deadline));
            assert_eq!(
                wait.defer_ready(pair.backend.now, Some(13), &event),
                Err(Error::Stale)
            );
            pair.backend.now = deadline - 1;
            assert!(wait.take_ready(pair.backend.now, false).is_none());
            assert_eq!(wait.ready_deadline(), Some(deadline));
            pair.publish(true);
            let registered = pair.client.registered() && pair.backend.d.online();
            let wait = pair.activation.as_mut().unwrap();
            let (serial, ready) = wait.take_ready(pair.backend.now, registered).unwrap();
            assert_eq!(serial, Some(12));
            assert_eq!(wait.ready_deadline(), None);
            let mut calls = 0;
            let result = pair.client.observe(
                owner,
                3,
                pair.backend.now,
                ready.unwrap().as_observation(),
                |bytes| {
                    calls += 1;
                    let expected = format!(
                        "{} 7 ussi 1 ussi ready 0000000000000009 online\n",
                        slot.number()
                    );
                    assert_eq!(bytes, expected.as_bytes());
                    Ok(bytes.len() - usize::from(ambiguous))
                },
            );
            assert_eq!(
                result,
                Ok(if ambiguous {
                    Delivery::Unknown
                } else {
                    Delivery::Written
                })
            );
            assert_eq!(pair.client.uncertain(), ambiguous.then_some((owner, 3)));
            assert!(wait.take_ready(pair.backend.now, true).is_none());
            assert!(wait.take_ready(deadline + 60 * SECOND, true).is_none());
            assert_eq!(calls, 1);
        }
    }
}

#[test]
fn early_ready_cannot_extend_the_activation_or_survive_loss() {
    for slot in Slot::ALL {
        for late in [0, 60 * SECOND] {
            for registered in [true, false] {
                let mut pair = Paired::new(slot);
                let event = pair.private_ready();
                let wait = pair.activation.as_mut().unwrap();
                let deadline = wait.deadline;
                assert_eq!(wait.defer_ready(deadline - 1, None, &event), Ok(true));
                assert_eq!(wait.ready_deadline(), Some(deadline));
                assert!(matches!(
                    wait.take_ready(deadline + late, registered),
                    Some((None, Err(Error::Timeout)))
                ));
                assert_eq!(wait.ready_deadline(), None);
                assert!(wait.take_ready(deadline + late, true).is_none());
                assert_eq!(
                    wait.defer_ready(deadline + late, None, &event),
                    Err(Error::Timeout)
                );
            }
        }
        let mut pair = Paired::new(slot);
        let event = pair.private_ready();
        let wait = pair.activation.as_mut().unwrap();
        let other = Feedback::Ussi {
            epoch: 2,
            event: client::WireUssi::Ready {
                cookie: 42,
                mode: dispatch::ussi::wire::Mode::Online,
            },
        };
        assert_eq!(
            wait.defer_ready(pair.backend.now, None, &other),
            Err(Error::Stale)
        );
        assert_eq!(
            wait.defer_ready(pair.backend.now, None, &Feedback::Incoming { epoch: 1 }),
            Ok(false)
        );
        assert_eq!(wait.ready_deadline(), None);
        assert_eq!(wait.defer_ready(pair.backend.now, None, &event), Ok(true));
        let lost = E::Registration(Action::Unregistered {
            epoch: 1,
            reason: client::Reason::Expired,
        });
        if Activation::revoked(&lost) {
            pair.activation = None;
        }
        assert!(pair.activation.is_none());
        let next = Activation::written(
            &Feedback::Complete {
                ticket: pair.backend.ticket(5, Kind::Confirm),
                result: ResultOf::Confirmed,
            },
            Some(4),
            0,
            100,
        )
        .unwrap();
        assert_eq!(next.ready_deadline(), None);
    }
}
