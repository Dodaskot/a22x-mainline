//! The CP plans of a registration when the owner refuses to write one of
//! their steps, and when it cannot tell whether it has written.
mod support;
use a22x_ims_dispatch::*;
use client::{Action, EventKind, Kind, ResultOf, Slot, SECOND};
use support::*;

const PAIR: [Binding; 2] = [
    Binding {
        slot: Slot::One,
        generation: 7,
    },
    Binding {
        slot: Slot::Two,
        generation: 7,
    },
];
const PAUSES: [u64; 4] = [300, 600, 1200, 2400];

fn granted(owner: Binding) -> Test {
    let mut t = Test::new(owner);
    t.ready();
    t.grant();
    let ticket = t.ticket(2, Kind::Confirm);
    t.action(Action::Confirm {
        ticket,
        deadline_ns: t.now + 32 * SECOND,
    });
    t
}
/// Bring the plan to this step and return it, not yet written.
fn until(t: &mut Test, step: u8) -> cp::Intent {
    let mut v = t.take(Input::Tick);
    loop {
        let Some(Output::Cp(i)) = v.pop() else {
            panic!("step")
        };
        if i.token.step == step {
            return i;
        }
        v = t.accept(i);
    }
}
fn verdict(out: &[Output]) -> Option<&ResultOf> {
    out.iter().find_map(|o| match o {
        Output::Observe {
            value: Feedback::Complete { result, .. },
            ..
        } => Some(result),
        _ => None,
    })
}

#[test]
fn a_step_that_was_not_sent_is_sent_later_and_the_line_comes_up() {
    for owner in PAIR {
        for step in 0..3 {
            for refusals in 1..=PAUSES.len() {
                let mut t = granted(owner);
                let mut last = 0;
                for (n, pause) in PAUSES[..refusals].iter().enumerate() {
                    // The answered steps are not sent again.
                    let i = until(&mut t, if n == 0 { step } else { 0 });
                    assert!(i.token.serial > last);
                    last = i.token.serial;
                    let out = t.take(Input::Cp(cp::Event::SendFailed(i.token)));
                    assert!(matches!(out.as_slice(), [Output::ControlReceipt { .. }]));
                    // Nothing is in doubt and nothing leaves before its time.
                    assert!(t.d.active() && t.d.uncertain().is_none());
                    let at = t.now + pause * 1_000_000;
                    assert_eq!(t.d.deadline_ns(), Some(at));
                    t.now = at - 1;
                    assert!(t.take(Input::Tick).is_empty());
                    t.now = at;
                }
                let out = t.cp();
                assert!(matches!(verdict(&out), Some(ResultOf::Confirmed)));
                t.action(Action::Registered { epoch: 1 });
                assert!(t.d.online());
            }
        }
    }
}

#[test]
fn a_radio_that_never_settles_refuses_this_registration_only() {
    let mut other = Test::new(PAIR[0]);
    other.online();
    let mut t = granted(PAIR[1]);
    let mut sent = 0;
    let out = loop {
        let i = until(&mut t, if sent == 0 { 2 } else { 0 });
        sent += 1;
        let out = t.take(Input::Cp(cp::Event::SendFailed(i.token)));
        if verdict(&out).is_some() {
            break out;
        }
        t.now = t.d.deadline_ns().unwrap();
    };
    assert_eq!(sent, 1 + PAUSES.len());
    assert!(matches!(verdict(&out), Some(ResultOf::Refused)));
    // The worker withdraws and registers again, the owner goes on.
    assert!(t.d.active() && t.d.uncertain().is_none() && !t.d.online());
    assert!(!out
        .iter()
        .any(|o| matches!(o, Output::Declined(f) if f.uncertain)));
    assert!(other.d.online());
}

#[test]
fn a_step_that_may_have_been_sent_stays_uncertain_and_is_never_repeated() {
    for owner in PAIR {
        for step in 0..3 {
            let mut t = granted(owner);
            let i = until(&mut t, step);
            let out = t.take(Input::Cp(cp::Event::SendUnknown(i.token)));
            assert!(matches!(verdict(&out), Some(ResultOf::Unknown)));
            assert_eq!(t.d.uncertain(), Some((owner, i.token.serial)));
            assert_eq!(t.d.deadline_ns(), None);
        }
        // Written, and no answer.
        let mut t = granted(owner);
        let i = until(&mut t, 2);
        assert!(t
            .take(Input::Cp(cp::Event::Sent {
                token: i.token,
                before_seq: 100,
            }))
            .is_empty());
        t.now = t.d.deadline_ns().unwrap();
        let out = t.take(Input::Tick);
        assert!(matches!(verdict(&out), Some(ResultOf::Unknown)));
        assert!(t.d.uncertain().is_some());
    }
}

#[test]
fn a_withdrawn_ticket_ends_the_wait() {
    for exit in [false, true] {
        let mut t = granted(PAIR[1]);
        let i = until(&mut t, 0);
        t.take(Input::Cp(cp::Event::SendFailed(i.token)));
        if exit {
            t.worker(EventKind::Exited {
                code: Some(0),
                signal: None,
                planned: true,
            });
        } else {
            let ticket = t.ticket(2, Kind::Confirm);
            t.action(Action::CancelExchange { ticket });
        }
        t.now += SECOND;
        assert!(t.take(Input::Tick).is_empty());
        assert!(t.d.uncertain().is_none());
    }
}

#[test]
fn no_attempt_after_the_deadline_of_the_ticket() {
    let mut t = Test::new(PAIR[1]);
    t.ready();
    t.grant();
    let ticket = t.ticket(2, Kind::Confirm);
    t.action(Action::Confirm {
        ticket,
        deadline_ns: t.now + SECOND / 5,
    });
    let i = until(&mut t, 0);
    let out = t.take(Input::Cp(cp::Event::SendFailed(i.token)));
    assert!(matches!(verdict(&out), Some(ResultOf::Refused)));
    assert!(t.d.active());
}

type Sent = Vec<(cp::Command, Vec<u8>)>;

/// Everything the modem has to hear before the first REGISTER, once.
fn opening() -> Sent {
    use cp::Command::*;
    vec![
        (Registration, vec![0, 0, 0, 0, 6, 32]),
        (Network, vec![1, 0]),
        (Timestamp, vec![]),
        (Activity, vec![0]),
        (Status, vec![1]),
        (Access, vec![1, 255, 4]),
    ]
}
fn opened(owner: Binding) -> Test {
    let mut t = Test::new(owner);
    t.ready();
    t.action(Action::ApplicationStart);
    t.action(Action::ClearRegistered);
    t
}
fn initial(t: &mut Test) {
    let ticket = t.ticket(1, Kind::Initial);
    let out = t.action(Action::Exchange {
        ticket,
        session: session(),
        requested: 7200,
        deadline_ns: t.now + 64 * SECOND,
    });
    assert!(out.is_empty());
}
/// Accept and note every command until this many have been written, then
/// return the next one, not yet written.
fn written(t: &mut Test, sent: &mut Sent, until: usize) -> cp::Intent {
    for _ in 0..20 {
        let mut v = t.take(Input::Tick);
        while let Some(Output::Cp(i)) = v.pop() {
            if sent.len() == until {
                return i;
            }
            let data = if i.command == cp::Command::Timestamp {
                vec![]
            } else {
                i.data.clone()
            };
            sent.push((i.command, data));
            v = t.accept(i);
        }
    }
    panic!("no command {until}")
}
/// Run to the REGISTER of the first exchange.
fn prepared(t: &mut Test, sent: &mut Sent) {
    for _ in 0..20 {
        let mut v = t.take(Input::Tick);
        while let Some(o) = v.pop() {
            match o {
                Output::Cp(i) => {
                    let data = if i.command == cp::Command::Timestamp {
                        vec![]
                    } else {
                        i.data.clone()
                    };
                    sent.push((i.command, data));
                    v = t.accept(i);
                }
                Output::Prepare { ticket, .. } => {
                    assert_eq!(ticket, t.ticket(1, Kind::Initial));
                    return;
                }
                Output::ControlReceipt { .. } => {}
                _ => panic!("output"),
            }
        }
    }
    panic!("no REGISTER")
}

#[test]
fn an_unsent_opening_step_goes_on_where_it_stopped_and_registers() {
    // Live 22.12, r3: the sample was too old for the second plan. The line
    // then waited 30 s for a new attempt.
    for owner in PAIR {
        for step in 0..opening().len() {
            for early in [false, true] {
                let mut t = opened(owner);
                let mut sent = Sent::new();
                let i = written(&mut t, &mut sent, step);
                if early {
                    initial(&mut t);
                }
                let out = t.take(Input::Cp(cp::Event::SendFailed(i.token)));
                assert!(matches!(out.as_slice(), [Output::ControlReceipt { .. }]));
                if !early {
                    initial(&mut t);
                }
                // Neither the plan behind it nor REGISTER overtakes it.
                let at = t.now + 300_000_000;
                assert_eq!(t.d.deadline_ns(), Some(at));
                t.now = at - 1;
                assert!(t.take(Input::Tick).is_empty());
                assert!(t.d.active() && t.d.uncertain().is_none());
                t.now = at;
                prepared(&mut t, &mut sent);
                assert_eq!(sent, opening(), "{owner:?} {step} {early}");
                assert_eq!(t.d.epoch(), Some(1));
            }
        }
    }
}

#[test]
fn every_step_may_wait_once_but_one_step_only_four_times() {
    let mut t = opened(PAIR[1]);
    initial(&mut t);
    let mut sent = Sent::new();
    for step in 0..opening().len() {
        let i = written(&mut t, &mut sent, step);
        t.take(Input::Cp(cp::Event::SendFailed(i.token)));
        assert_eq!(t.d.deadline_ns(), Some(t.now + 300_000_000));
        t.now += 300_000_000;
    }
    prepared(&mut t, &mut sent);
    assert_eq!(sent, opening());

    let mut other = Test::new(PAIR[0]);
    other.online();
    let mut t = opened(PAIR[1]);
    initial(&mut t);
    let mut sent = Sent::new();
    for pause in PAUSES {
        let i = written(&mut t, &mut sent, 1);
        assert_eq!(i.command, cp::Command::Network);
        let out = t.take(Input::Cp(cp::Event::SendFailed(i.token)));
        assert!(verdict(&out).is_none());
        t.now += pause * 1_000_000;
    }
    let i = written(&mut t, &mut sent, 1);
    let out = t.take(Input::Cp(cp::Event::SendFailed(i.token)));
    assert!(matches!(verdict(&out), Some(ResultOf::Refused)));
    assert_eq!(sent, opening()[..1]);
    assert!(t.d.active() && t.d.uncertain().is_none() && other.d.online());
}

#[test]
fn an_opening_step_in_doubt_is_never_repeated() {
    for owner in PAIR {
        for step in 0..opening().len() {
            for unknown in [false, true] {
                let mut t = opened(owner);
                initial(&mut t);
                let mut sent = Sent::new();
                let i = written(&mut t, &mut sent, step);
                if i.command == cp::Command::Status && !unknown {
                    // Queued only: this command has no answer to miss.
                    continue;
                }
                if unknown {
                    t.take(Input::Cp(cp::Event::SendUnknown(i.token)));
                } else {
                    t.take(Input::Cp(cp::Event::Sent {
                        token: i.token,
                        before_seq: 100,
                    }));
                    t.now = t.d.deadline_ns().unwrap();
                    t.take(Input::Tick);
                }
                assert_eq!(t.d.uncertain(), Some((owner, i.token.serial)));
                assert_eq!(t.d.deadline_ns(), None);
            }
        }
    }
}

#[test]
fn a_closed_epoch_drops_its_waiting_opening() {
    let mut t = opened(PAIR[1]);
    initial(&mut t);
    let mut sent = Sent::new();
    let i = written(&mut t, &mut sent, 0);
    t.take(Input::Cp(cp::Event::SendFailed(i.token)));
    let ticket = t.ticket(1, Kind::Initial);
    t.action(Action::CancelExchange { ticket });
    t.action(Action::Close {
        epoch: 1,
        stopped: true,
    });
    let mut v = t.take(Input::Tick);
    let mut left = Vec::new();
    while let Some(Output::Cp(i)) = v.pop() {
        left.push(i.data.clone());
        v = t.accept(i);
    }
    assert_eq!(left, [vec![0, 0, 0, 0, 6, 2], vec![2]]);
    t.now += 10 * SECOND;
    assert!(t.take(Input::Tick).is_empty());
}

#[test]
fn an_unsent_closing_does_not_refuse_the_next_registration() {
    // Live 22.12, r3: the end of the lost registration was refused during a
    // circuit call. The next opening succeeded and was refused for it, and
    // the line waited 120 s more.
    for owner in PAIR {
        for refusals in 1..=5 {
            let mut t = Test::new(owner);
            t.online();
            t.action(Action::Unregistered {
                epoch: 1,
                reason: client::Reason::Error,
            });
            t.action(Action::Close {
                epoch: 1,
                stopped: false,
            });
            for n in 0..refusals {
                let mut v = t.take(Input::Tick);
                let Some(Output::Cp(i)) = v.pop() else {
                    panic!("closing {n}")
                };
                assert_eq!(i.data, [0, 0, 0, 0, 6, 2]);
                t.take(Input::Cp(cp::Event::SendFailed(i.token)));
                t.now += 5 * SECOND;
            }
            t.action(Action::ClearRegistered);
            let ticket = t.ticket(3, Kind::Initial);
            t.action(Action::Exchange {
                ticket,
                session: session(),
                requested: 7200,
                deadline_ns: t.now + 64 * SECOND,
            });
            let mut prepared = false;
            for _ in 0..20 {
                let mut v = t.take(Input::Tick);
                while let Some(o) = v.pop() {
                    match o {
                        Output::Cp(i) => v = t.accept(i),
                        Output::Prepare { ticket: x, .. } => prepared |= x == ticket,
                        _ => (),
                    }
                }
            }
            assert!(prepared, "{owner:?} {refusals}");
        }
    }
}
