mod common;
use a22x_ims_cp_driver::{cp, Binding, Error, Outcome, Output};
use common::*;

#[derive(PartialEq)]
struct Frame(cp::Token, cp::Command, u8, cp::Wait, Vec<u8>);

fn frame(i: &cp::Intent) -> Frame {
    Frame(i.token, i.command, i.message_type(), i.wait, i.data.clone())
}

fn plan(p: &cp::Profile, case: usize) -> cp::Plan {
    match case {
        0 => cp::ims_state(cp::Registration::ApplicationStart, 0).unwrap(),
        1 => cp::ims_state(cp::Registration::SetRegistered(false), 0).unwrap(),
        2 => cp::ims_state(cp::Registration::SetRegistered(true), 0).unwrap(),
        3 => cp::ims_state(cp::Registration::ApplicationStop { stopped: true }, 0).unwrap(),
        4 => cp::outgoing_prepare(p, LOCAL),
        5 => cp::incoming_prepare(p, LOCAL, true),
        6 => cp::media_start(p, LOCAL, PEER, Some(WB), true, false).unwrap(),
        7 => cp::media_start(p, LOCAL, PEER, Some(NB), false, false).unwrap(),
        8 => cp::media_start(p, LOCAL, PEER, None, false, true).unwrap(),
        9 => cp::media_stop(p, false),
        10 => cp::media_stop(p, true),
        11 => cp::call_list("+000", Some(5), true).unwrap(),
        12 => cp::call_list("", None, true).unwrap(),
        13 => cp::idle(),
        14 => cp::activity(false),
        _ => unreachable!(),
    }
}

fn direct(
    binding: Binding,
    mut result: impl FnMut(&cp::Intent) -> cp::Verdict,
    plan: cp::Plan,
) -> (Vec<Frame>, cp::Report, cp::MediaState) {
    let mut state = cp::State::new(binding);
    let mut current = state.prepare(binding, 1, 0, plan).unwrap();
    let mut frames = vec![];
    let (mut now, mut seq) = (0, 10);
    loop {
        current.stamp(0x0102_0304_0506).unwrap();
        frames.push(frame(&current));
        let token = current.token;
        let verdict = result(&current);
        let mut update = if verdict == cp::Verdict::SendFailed {
            state
                .observe(binding, now, cp::Event::SendFailed(token))
                .unwrap()
        } else {
            state
                .observe(
                    binding,
                    now,
                    cp::Event::Sent {
                        token,
                        before_seq: seq,
                    },
                )
                .unwrap()
        };
        if matches!(update, cp::Update::Pending) {
            if current.wait == cp::Wait::Delay {
                now = state.deadline_ns().unwrap();
                update = state.observe(binding, now, cp::Event::Tick(token)).unwrap();
            } else {
                seq += 1;
                let line = record(&current, seq, verdict == cp::Verdict::Accepted);
                update = state
                    .observe(binding, now, cp::Event::Record { token, line: &line })
                    .unwrap();
            }
        }
        match update {
            cp::Update::Next(i) => current = i,
            cp::Update::Complete(r) => return (frames, r, state.media()),
            cp::Update::Pending => panic!("missing direct result"),
        }
    }
}

const LENGTHS: [u8; 15] = [1, 5, 3, 2, 3, 2, 7, 7, 7, 3, 3, 1, 1, 1, 1];

#[test]
fn direct_and_queued_receipts_agree_for_every_known_result() {
    let mut count = 0;
    for owner in [ONE, TWO] {
        let p = profile(owner);
        for (case, len) in LENGTHS.iter().enumerate() {
            for at in 0..=*len {
                for fault in [cp::Verdict::Refused, cp::Verdict::SendFailed] {
                    if at == *len && fault == cp::Verdict::SendFailed {
                        continue;
                    }
                    let inject = |i: &cp::Intent| {
                        if i.token.step == at {
                            fault
                        } else {
                            cp::Verdict::Accepted
                        }
                    };
                    let (expected, receipts, media) = direct(owner, inject, plan(&p, case));
                    let mut link = Link::new(owner);
                    let mut actual = Vec::new();
                    let out = link.run(plan(&p, case), |intent| {
                        actual.push(frame(intent));
                        inject(intent)
                    });
                    let Output::Complete { serial: 1, report } = out else {
                        panic!("no completion")
                    };
                    assert!(
                        actual == expected,
                        "frame difference in case {case} step {at}"
                    );
                    assert_eq!(report, receipts);
                    assert_eq!(link.driver.media(), media);
                    assert!(link.driver.uncertain().is_none());
                    assert!(link.pump(None).is_empty());
                    if at == *len {
                        assert_eq!(actual.len(), usize::from(*len));
                    }
                    count += 1;
                }
            }
        }
    }
    assert_eq!(
        count,
        2 * (15 + 2 * LENGTHS.iter().map(|n| usize::from(*n)).sum::<usize>())
    );
    println!("Direct cp::State differential PASS, {count} known-result cases");
}

#[test]
fn ambiguous_dispatch_at_each_boundary_never_reissues_a_step() {
    let mut count = 0;
    for owner in [ONE, TWO] {
        let p = profile(owner);
        for (case, len) in LENGTHS.iter().enumerate() {
            for at in 0..*len {
                let mut link = Link::new(owner);
                let mut issued = 0;
                let terminal = link.run(plan(&p, case), |intent| {
                    issued += 1;
                    if intent.token.step == at {
                        cp::Verdict::SendUnknown
                    } else {
                        cp::Verdict::Accepted
                    }
                });
                assert_eq!(issued, at + 1);
                assert!(matches!(
                    terminal,
                    Output::Failed {
                        serial: 1,
                        error: Error::Timeout,
                        uncertain: true
                    }
                ));
                assert_eq!(
                    link.driver.uncertain_step(),
                    Some(cp::Token {
                        serial: 1,
                        step: at
                    })
                );
                assert!(link.pump(None).is_empty());
                link.driver.reconcile(owner, 1, Outcome::Confirmed).unwrap();
                assert!(link.pump(None).is_empty());
                assert_eq!(
                    link.driver.enqueue(owner, 1, link.now, plan(&p, case)),
                    Err(Error::Stale)
                );
                count += 1;
            }
        }
    }
    println!("Uncertain dispatch boundaries PASS, {count} cases");
}

#[test]
fn two_lines_interleave_without_sharing_watermarks_or_codec_state() {
    let (mut left, mut right) = (Link::new(ONE), Link::new(TWO));
    let (mut first, mut second) = (
        left.begin(plan(&profile(ONE), 6)),
        right.begin(plan(&profile(TWO), 7)),
    );
    left.seq = 20_000;
    for step in 0..7 {
        assert_eq!(first.token, second.token);
        assert!(left.sent(first.token).is_empty());
        assert!(right.sent(second.token).is_empty());
        let cross = record(&first, left.seq + 10, true);
        assert!(right
            .pump(Some(cp::Event::Record {
                token: second.token,
                line: &cross
            }))
            .is_empty());
        if step == 2 {
            let stale = record(&second, right.seq, true);
            assert!(right
                .pump(Some(cp::Event::Record {
                    token: second.token,
                    line: &stale
                }))
                .is_empty());
        }
        match (
            one(left.receipt(&first, true)),
            one(right.receipt(&second, true)),
        ) {
            (Output::Submit(a), Output::Submit(b)) if step < 6 => {
                first = a;
                second = b;
            }
            (Output::Complete { report: a, .. }, Output::Complete { report: b, .. })
                if step == 6 =>
            {
                assert!(a.all_ok() && b.all_ok());
            }
            _ => panic!("wrong transition"),
        }
    }
    assert!(matches!(
        left.driver.media(),
        cp::MediaState::Active(Some(cp::Selection { rate: 16000, .. }))
    ));
    assert!(matches!(
        right.driver.media(),
        cp::MediaState::Active(Some(cp::Selection { rate: 8000, .. }))
    ));
    let end = left.run(plan(&profile(ONE), 10), |_| cp::Verdict::Accepted);
    assert!(matches!(end, Output::Complete { serial: 2, .. }));
    assert_eq!(left.driver.media(), cp::MediaState::Idle);
    assert!(matches!(right.driver.media(), cp::MediaState::Active(_)));
}
