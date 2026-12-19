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
fn multi_step_report_retires_only_the_original_control_request() {
    for slot in Slot::ALL {
        let b = line(slot);
        let (mut io, _) = Transport::interface_fixture(b);
        let voice = io.reserve(b, 7, 0).unwrap();
        let mut claims = Claims::default();
        for n in 0..7 {
            let mut intent = action(b, n);
            let serial = u64::from(n) + 10;
            assert_eq!(
                claims.issue(&mut io, 5, serial, &mut intent, |t, c, _| {
                    assert!(c.attempt.matches_serial(serial));
                    assert_eq!(fs::read(t.marker(c.attempt.tag)).unwrap(), c.attempt.prefix);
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
            assert_eq!(claims.held.len(), 7);
        }
        for i in 0..7 {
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
        let path = t.marker(c.attempt.tag);
        fs::rename(&path, path.with_extension("prior")).unwrap();
        fs::write(&path, c.attempt.prefix).unwrap();
        Ok(Delivery::Written)
    });
    assert_eq!(result, Ok(Delivery::Unknown));
    assert!(!claims.idle());
    assert_eq!(io.ready(), Err(Error::InProgress));
}
