use super::*;
use crate::engine::ims_adapter::Completion;
use a22x_ims_runtime::{Binding, Slot};
use std::fs;

fn line(slot: Slot) -> Binding {
    Binding {
        slot,
        generation: 4,
    }
}

fn action(owner: Binding, step: u8) -> cp::Intent {
    cp::Intent {
        outgoing_start: None,
        closes: false,
        sound: None,
        binding: owner,
        token: cp::Token { serial: 71, step },
        command: cp::Command::Activity,
        wait: cp::Wait::Verdict { quick: false },
        data: vec![1],
    }
}

fn report(owner: Binding, step: u8, worker: u64, verdict: cp::Verdict) -> Record {
    Record::Complete(Completion {
        worker_epoch: worker,
        serial: None,
        operation: Operation::Cp {
            key: Key {
                binding: owner,
                serial: 71,
            },
            step,
        },
        result: ResultOf::Control(verdict),
    })
}

#[test]
fn first_rtp_retires_only_the_initial_receive_command() {
    for slot in Slot::ALL {
        for op in [0, 1, 2] {
            let b = line(slot);
            let (mut io, _) = Transport::interface_fixture(b);
            let mut claims = Claims::default();
            let mut intent = action(b, 0);
            if op != 0 {
                intent.command = cp::Command::Media;
                intent.data = vec![op, if slot == Slot::One { 0 } else { 8 }, 3, 1];
            }
            claims
                .issue(&mut io, 5, 10, &mut intent, |_, _, _| Ok(Delivery::Written))
                .unwrap();
            let obs = claims.observe(&report(b, 0, 5, cp::Verdict::FirstRtp));
            if op == 1 {
                obs.unwrap();
                claims.flush(&mut io).unwrap();
                assert!(claims.idle());
                io.journal_idle().unwrap();
            } else {
                assert!(obs.is_err());
                assert!(!claims.idle());
            }
        }
    }
}

#[test]
fn multi_step_report_retires_only_the_original_control_request() {
    for slot in Slot::ALL {
        let b = line(slot);
        let (mut io, _) = Transport::interface_fixture(b);
        let voice = io.reserve(b, 7, 0).unwrap();
        let mut claims = Claims::default();
        // A restart of a running channel is the longest plan.
        let steps = cp::MAX_STEPS as u8;
        assert_eq!(steps, 12);
        for n in 0..steps {
            let mut intent = action(b, n);
            let serial = u64::from(n) + 10;
            assert_eq!(
                claims.issue(&mut io, 5, serial, &mut intent, |t, c, _| {
                    assert!(c.matches_serial(serial));
                    assert_eq!(fs::read(t.marker(c.tag)).unwrap(), c.prefix);
                    Ok(Delivery::Written)
                }),
                Ok(Delivery::Written)
            );
            assert!(claims
                .issue(&mut io, 5, serial, &mut intent, |_, _, _| panic!())
                .is_err());
        }
        let other = line(if slot == Slot::One {
            Slot::Two
        } else {
            Slot::One
        });
        for (binding, worker) in [(other, 5), (Binding { generation: 5, ..b }, 5), (b, 6)] {
            claims
                .observe(&report(binding, 0, worker, cp::Verdict::Accepted))
                .unwrap();
            claims.flush(&mut io).unwrap();
            assert_eq!(claims.held.len(), cp::MAX_STEPS);
        }
        for i in 0..steps {
            let status = if i == 2 {
                cp::Verdict::Refused
            } else {
                cp::Verdict::Accepted
            };
            claims.observe(&report(b, i, 5, status)).unwrap();
        }
        claims.flush(&mut io).unwrap();
        assert!(claims.idle());
        assert_eq!(fs::read(io.marker(voice.tag)).unwrap(), voice.prefix);
        io.settle(voice).unwrap();
        io.journal_idle().unwrap();
    }
}

#[test]
fn claim_and_authority_precede_the_sec_window_on_both_lines() {
    for slot in Slot::ALL {
        let owner = line(slot);
        let (mut io, _) = Transport::interface_fixture(owner);
        let mut claims = Claims::default();
        let mut intent = action(owner, 0);
        let mut checks = 0;
        // A journal-only transport has no SEC reader. Even so, a refused
        // authority check must happen first, with the durable claim present.
        let outcome = claims.submit(&mut io, 5, 6, &mut intent, |io| {
            checks += 1;
            assert!(io.journal_idle().is_err());
            Err(Error::Timeout)
        });
        assert_eq!(checks, 1);
        assert_eq!(outcome, Err(Error::Timeout));
        assert!(claims.idle());
        io.journal_idle().unwrap();
        // A confirmed owner still needs the window. A read failure before
        // entry leaves no pending transmission and no accepted receipt.
        assert_eq!(
            claims.submit(&mut io, 5, 7, &mut intent, |_| Ok(10)),
            Err(Error::Unsupported)
        );
        assert!(claims.idle());
        io.journal_idle().unwrap();
    }
}

/// The end of a channel does not wait for the disk. Its record follows.
#[test]
fn a_stop_is_written_before_its_record() {
    for slot in Slot::ALL {
        let owner = line(slot);
        let (mut io, _) = Transport::interface_fixture(owner);
        let mut claims = Claims::default();
        let mut stop = action(owner, 0);
        stop.command = cp::Command::Media;
        stop.data = vec![2, 0, 3, 1];
        stop.closes = true;
        // Not written: nothing of it is left.
        let refused = claims.issue(&mut io, 5, 6, &mut stop, |t, c, _| {
            assert!(!t.marker(c.tag).exists());
            Err(Error::Timeout)
        });
        assert_eq!(refused, Err(Error::Timeout));
        assert!(claims.idle());
        io.journal_idle().unwrap();
        // Written: the record keeps every other owner away, as before.
        stop.token.serial += 1;
        let mut tag = 0;
        let sent = claims.issue(&mut io, 5, 7, &mut stop, |t, c, _| {
            assert!(!t.marker(c.tag).exists());
            tag = c.tag;
            Ok(Delivery::Written)
        });
        assert_eq!(sent, Ok(Delivery::Written));
        assert!(io.marker(tag).exists() && io.journal_idle().is_err());
        let Record::Complete(mut c) = report(owner, 0, 5, cp::Verdict::Accepted) else {
            unreachable!()
        };
        c.operation = Operation::Cp {
            key: Key {
                binding: owner,
                serial: stop.token.serial,
            },
            step: 0,
        };
        claims.observe(&Record::Complete(c)).unwrap();
        claims.flush(&mut io).unwrap();
        assert!(claims.idle() && !io.marker(tag).exists());
        io.journal_idle().unwrap();
        // Without a record after the write nobody writes any more.
        stop.token.serial += 1;
        let sent = claims.issue(&mut io, 5, 8, &mut stop, |t, c, _| {
            fs::write(t.marker(c.tag), b"of somebody else").unwrap();
            Ok(Delivery::Written)
        });
        assert_eq!(sent, Ok(Delivery::Unknown));
        assert_eq!(io.ready(), Err(Error::InProgress));
    }
}

#[test]
fn a_preentry_denial_is_the_only_error_that_can_release_the_intent_directly() {
    let owner = line(Slot::Two);
    let (mut io, _) = Transport::interface_fixture(owner);
    let mut claims = Claims::default();
    let mut intent = action(owner, 0);
    assert_eq!(
        claims.issue(&mut io, 5, 6, &mut intent, |_, _, _| Err(Error::Timeout)),
        Err(Error::Timeout)
    );
    assert!(claims.idle());
    io.journal_idle().unwrap();
    let mut issued = action(owner, 0);
    issued.token.serial += 1;
    issued.wait = cp::Wait::Delay;
    assert_eq!(
        claims.issue(&mut io, 5, 7, &mut issued, |_, _, _| Ok(Delivery::Written)),
        Ok(Delivery::Written)
    );
    assert!(!claims.idle());
    let Record::Complete(mut c) = report(owner, 0, 5, cp::Verdict::Queued) else {
        unreachable!()
    };
    c.operation = Operation::Cp {
        key: Key {
            binding: owner,
            serial: 72,
        },
        step: 0,
    };
    claims.observe(&Record::Complete(c)).unwrap();
    claims.flush(&mut io).unwrap();
    io.journal_idle().unwrap();
}

#[test]
fn neither_uncertain_delivery_nor_a_missing_verdict_can_clear_the_marker() {
    for slot in Slot::ALL {
        let b = line(slot);
        for outcome in [
            cp::Verdict::SendUnknown,
            cp::Verdict::Timeout,
            cp::Verdict::Queued,
            cp::Verdict::Interrupted,
            cp::Verdict::SendFailed,
        ] {
            let (mut io, _) = Transport::interface_fixture(b);
            let mut claims = Claims::default();
            let delivery = if outcome == cp::Verdict::SendUnknown {
                Delivery::Unknown
            } else {
                Delivery::Written
            };
            let mut intent = action(b, 0);
            assert_eq!(
                claims.issue(&mut io, 7, 8, &mut intent, |_, _, _| Ok(delivery)),
                Ok(delivery)
            );
            let m = claims.held[0].marker.attempt;
            assert!(claims.observe(&report(b, 0, 7, outcome)).is_err());
            assert!(claims.flush(&mut io).is_err());
            assert!(claims
                .observe(&report(b, 0, 7, cp::Verdict::Accepted))
                .is_err());
            assert!(claims
                .issue(&mut io, 7, 9, &mut intent, |_, _, _| panic!())
                .is_err());
            assert_eq!(io.ready(), Err(Error::InProgress));
            assert_eq!(fs::read(io.marker(m.tag)).unwrap(), m.prefix);
        }
    }
}

#[test]
fn a_replaced_prefix_cannot_be_settled_as_the_original() {
    let b = line(Slot::One);
    let (mut io, _) = Transport::interface_fixture(b);
    let mut claims = Claims::default();
    let mut intent = action(b, 0);
    let result = claims.issue(&mut io, 1, 2, &mut intent, |t, c, _| {
        let path = t.marker(c.tag);
        fs::rename(&path, path.with_extension("prior")).unwrap();
        fs::write(&path, c.prefix).unwrap();
        Ok(Delivery::Written)
    });
    assert_eq!(result, Ok(Delivery::Unknown));
    assert!(!claims.idle());
    assert_eq!(io.ready(), Err(Error::InProgress));
}

/// The plan which tells the modem "registered": two commands with their
/// answers, the third refused by the owner right before the write.
fn refused_third(owner: Binding, io: &mut Transport, claims: &mut Claims) {
    for step in 0..2 {
        let mut intent = action(owner, step);
        claims
            .issue(io, 5, 10 + u64::from(step), &mut intent, |_, _, _| {
                Ok(Delivery::Written)
            })
            .unwrap();
    }
    let mut intent = action(owner, 2);
    assert_eq!(
        claims.issue(io, 5, 12, &mut intent, |_, _, _| Err(Error::Stale)),
        Err(Error::Stale)
    );
}

#[test]
fn an_unsent_step_leaves_no_marker_and_blocks_neither_line_nor_a_new_plan() {
    for slot in Slot::ALL {
        let b = line(slot);
        let (mut io, _) = Transport::interface_fixture(b);
        let mut claims = Claims::default();
        refused_third(b, &mut io, &mut claims);
        // Only the two written ones wait for their reports.
        assert_eq!(claims.held.len(), 2);
        for (step, verdict) in [
            (0, cp::Verdict::Accepted),
            (1, cp::Verdict::Accepted),
            (2, cp::Verdict::SendFailed),
        ] {
            claims.observe(&report(b, step, 5, verdict)).unwrap();
        }
        claims.flush(&mut io).unwrap();
        assert!(claims.idle());
        // What a data store, a dial and any request of the other card ask.
        io.journal_idle().unwrap();
        io.ready().unwrap();
        // The next plan has its own serial and starts with its first step.
        let mut again = action(b, 0);
        again.token.serial += 1;
        assert_eq!(
            claims.issue(&mut io, 5, 13, &mut again, |_, _, _| Ok(Delivery::Written)),
            Ok(Delivery::Written)
        );
    }
}

#[test]
fn without_a_complete_proof_no_second_plan_can_reach_the_modem() {
    for slot in Slot::ALL {
        let b = line(slot);
        let next = |claims: &mut Claims, io: &mut Transport| {
            let mut again = action(b, 0);
            again.token.serial += 1;
            claims.issue(io, 5, 13, &mut again, |_, _, _| panic!("written twice"))
        };
        // The marker of the refused step cannot be retired.
        let (mut io, _) = Transport::interface_fixture(b);
        let mut claims = Claims::default();
        let mut intent = action(b, 0);
        assert!(claims
            .issue(&mut io, 5, 10, &mut intent, |t, c, _| {
                let path = t.marker(c.tag);
                fs::rename(&path, path.with_extension("prior")).unwrap();
                Err(Error::Stale)
            })
            .is_err());
        assert!(next(&mut claims, &mut io).is_err());
        assert_eq!(io.ready(), Err(Error::InProgress));
        // An earlier step was written and has no answer.
        let (mut io, _) = Transport::interface_fixture(b);
        let mut claims = Claims::default();
        refused_third(b, &mut io, &mut claims);
        claims
            .observe(&report(b, 0, 5, cp::Verdict::Accepted))
            .unwrap();
        claims.flush(&mut io).unwrap();
        assert!(next(&mut claims, &mut io).is_err());
        assert!(io.journal_idle().is_err());
    }
}

/// A command which was written and never answered blocks its own line until
/// the client has ended. Then its marker goes, and nobody else had to stop.
#[test]
fn an_unanswered_command_ends_with_its_client() {
    for slot in Slot::ALL {
        let b = line(slot);
        let (mut io, _) = Transport::interface_fixture(b);
        let mut claims = Claims::default();
        claims
            .issue(&mut io, 5, 10, &mut action(b, 0), |_, _, _| {
                Ok(Delivery::Written)
            })
            .unwrap();
        assert!(claims
            .observe(&report(b, 0, 5, cp::Verdict::Timeout))
            .is_err());
        io.ready().unwrap();
        assert!(!claims.idle() && io.journal_idle().is_err());
        claims.abandon(&mut io).unwrap();
        assert!(claims.idle());
        io.journal_idle().unwrap();
        // The write itself in doubt is another matter: both SIMs share it.
        claims
            .issue(&mut io, 6, 11, &mut action(b, 0), |_, _, _| {
                Ok(Delivery::Unknown)
            })
            .unwrap();
        assert!(claims.abandon(&mut io).is_err() && io.ready().is_err());
    }
}
