//! Queue order only. Admission to a live dialog remains a service decision.
mod common;
use a22x_ims_cp_driver::{cp, Error, Outcome, Output};
use common::*;
use cp::{Command, Registration, Verdict, Wait};

fn armed_receive(owner: cp::Binding) -> (Link, cp::Intent) {
    let mut t = Link::new(owner);
    let (setup, activate) = cp::media_start(&profile(owner), LOCAL, PEER, Some(WB), true, true)
        .unwrap()
        .stage_answer()
        .unwrap();
    let Output::Complete { report, .. } = t.run(setup, |_| Verdict::Accepted) else {
        panic!()
    };
    assert!(report.all_ok());
    let i = t.begin(activate);
    assert!(i.awaits_first_rtp());
    assert!(t.sent(i.token).is_empty());
    (t, i)
}

#[test]
fn the_first_rtp_and_both_verdicts_share_the_original_answer_deadline() {
    for (owner, own, peer) in [
        (ONE, "ipc0 1605/3 0600", "ipc1 1605/3 0608"),
        (TWO, "ipc1 1605/3 0608", "ipc0 1605/3 0600"),
    ] {
        // The first packet has 5 s: its voice helper starts with this command.
        for wait in [1_500_000_000, 4_999_999_999, 5_000_000_000, 6_999_999_999] {
            for result in [Verdict::FirstRtp, Verdict::Accepted, Verdict::Refused] {
                let (mut t, i) = armed_receive(owner);
                let token = i.token;
                let until = t.now + 5_000_000_000;
                assert_eq!(t.driver.deadline_ns(), Some(until));
                let foreign = format!("80 123 {peer}");
                let stale = format!("{} 125 {own}", t.seq);
                for line in [&foreign, &stale] {
                    assert!(t.pump(Some(cp::Event::Record { token, line })).is_empty());
                    assert_eq!(t.driver.deadline_ns(), Some(until));
                }
                t.now += wait;
                let out = if result == Verdict::FirstRtp {
                    let line = format!("81 126 {own}");
                    t.pump(Some(cp::Event::Record { token, line: &line }))
                } else {
                    t.receipt(&i, result == Verdict::Accepted)
                };
                if t.now < until {
                    let r = report(out, 2);
                    assert_eq!(r.results().next().unwrap().verdict, result);
                    assert_eq!(r.all_ok(), result != Verdict::Refused);
                    assert_eq!(t.driver.uncertain(), None);
                } else {
                    assert!(matches!(
                        one(out),
                        Output::Failed {
                            serial: 2,
                            error: Error::Timeout,
                            uncertain: true
                        }
                    ));
                    assert_eq!(t.driver.uncertain_step(), Some(token));
                }
            }
        }
        let (mut t, i) = armed_receive(owner);
        assert!(matches!(
            one(t.due()),
            Output::Failed {
                serial: 2,
                error: Error::Timeout,
                uncertain: true
            }
        ));
        assert_eq!(t.driver.uncertain_step(), Some(i.token));
    }
}

fn preceding(p: &cp::Profile) -> [(cp::Plan, u8); 7] {
    [
        (cp::ims_state(Registration::ApplicationStart, 0).unwrap(), 1),
        (
            cp::ims_state(Registration::SetRegistered(false), 0).unwrap(),
            5,
        ),
        (
            cp::ims_state(Registration::SetRegistered(true), 0).unwrap(),
            3,
        ),
        (
            cp::ims_state(Registration::ApplicationStop { stopped: true }, 0).unwrap(),
            2,
        ),
        (cp::outgoing_prepare(p, LOCAL), 3),
        (cp::media_stop(p, true), 3),
        (cp::idle(), 1),
    ]
}

fn finish_incoming(link: &mut Link, previous: cp::Token) {
    let mut out = link.pump(None);
    for (step, command) in [Command::CallInfo, Command::Activity]
        .into_iter()
        .enumerate()
    {
        let i = submit(out);
        assert_eq!(i.binding, link.owner);
        assert_eq!(
            (i.token.serial, i.token.step, i.command),
            (2, step as u8, command)
        );
        assert_eq!(i.wait, Wait::Verdict { quick: true });
        assert!(link.sent(i.token).is_empty());
        let deadline = link.driver.deadline_ns();
        assert!(matches!(
            link.driver.step(
                link.owner,
                link.now,
                0,
                Some(cp::Event::SendFailed(previous))
            ),
            Err(Error::Stale)
        ));
        let wrong_lane = match link.owner {
            ONE => record(&i, link.seq + 1, false).replace("ipc0", "ipc1"),
            _ => record(&i, link.seq + 1, false).replace("ipc1", "ipc0"),
        };
        // Old negative verdicts must not reject an incoming preparation.
        for line in [record(&i, link.seq, false), wrong_lane] {
            assert!(link
                .pump(Some(cp::Event::Record {
                    token: i.token,
                    line: &line
                }))
                .is_empty());
            assert_eq!(link.driver.deadline_ns(), deadline);
        }
        link.now = deadline.unwrap() - 1;
        out = link.receipt(&i, true);
    }
    let mt = report(out, 2);
    assert_eq!(mt.results().count(), 2);
    assert!(mt.all_ok() && mt.failure.is_none());
    let list = submit(link.pump(None));
    assert_eq!(list.command, Command::CallList);
    assert_eq!(list.wait, Wait::Immediate);
    let ringing = report(link.sent(list.token), 3);
    assert_eq!(ringing.results().next().unwrap().verdict, Verdict::Queued);
    assert!(link.pump(None).is_empty());
    assert_eq!(link.driver.uncertain(), None);
    assert_eq!(link.driver.deadline_ns(), None);
}

#[test]
fn incoming_waits_in_fifo_at_every_lifecycle_and_outgoing_boundary() {
    let mut cases = 0;
    for owner in [ONE, TWO] {
        let p = profile(owner);
        for case in 0..preceding(&p).len() {
            for at in 0..preceding(&p)[case].1 {
                for after_send in [false, true] {
                    let mut link = Link::new(owner);
                    let (prior, count) = preceding(&p).into_iter().nth(case).unwrap();
                    let mut i = link.begin(prior);
                    for n in 0..count {
                        assert_eq!((i.token.serial, i.token.step), (1, n));
                        if n == at && after_send {
                            assert!(link.sent(i.token).is_empty());
                        }
                        if n == at {
                            let old_deadline = link.driver.deadline_ns();
                            assert_eq!(link.enqueue(cp::incoming_prepare(&p, LOCAL, false)), 2);
                            assert_eq!(link.enqueue(cp::call_list("", Some(5), true).unwrap()), 3);
                            assert_eq!(link.driver.deadline_ns(), old_deadline);
                            assert!(link.pump(None).is_empty());
                        }
                        let out = if n == at && after_send {
                            match i.wait {
                                Wait::Verdict { .. } => link.receipt(&i, true),
                                Wait::Delay => link.due(),
                                Wait::Immediate => panic!("unexpected immediate predecessor"),
                            }
                        } else {
                            link.answer(&i, Verdict::Accepted)
                        };
                        if n + 1 == count {
                            assert!(report(out, 1).all_ok());
                            finish_incoming(&mut link, i.token);
                            cases += 1;
                            break;
                        }
                        i = submit(out);
                    }
                }
            }
        }
    }
    assert_eq!(cases, 72);
    println!("CP FIFO boundaries passed {cases}");
}

#[test]
fn revoked_queued_incoming_never_reappears_after_resolution() {
    for owner in [ONE, TWO] {
        for sent in [true, false] {
            let mut link = Link::new(owner);
            let first = link.begin(cp::ims_state(Registration::SetRegistered(true), 0).unwrap());
            if sent {
                assert!(link.sent(first.token).is_empty());
            }
            link.enqueue(cp::incoming_prepare(&profile(owner), LOCAL, true));
            let out = link.due();
            assert!(matches!(
                one(out),
                Output::Failed {
                    serial: 1,
                    uncertain: true,
                    error: Error::Timeout
                }
            ));
            assert_eq!(link.driver.uncertain_step(), Some(first.token));
            assert!(link.pump(None).is_empty());
            link.driver.interrupt(owner).unwrap();
            assert!(matches!(
                one(link.pump(None)),
                Output::Failed {
                    serial: 2,
                    uncertain: false,
                    error: Error::Aborted
                }
            ));
            assert!(link.pump(None).is_empty());
            link.driver.reconcile(owner, 1, Outcome::Rejected).unwrap();
            assert!(link.pump(None).is_empty());
            assert!(matches!(
                link.driver.enqueue(
                    owner,
                    2,
                    link.now,
                    cp::incoming_prepare(&profile(owner), LOCAL, true)
                ),
                Err(Error::Stale)
            ));
        }
    }
}
