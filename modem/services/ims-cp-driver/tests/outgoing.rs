//! A configured mobile-originated call can prove receive media on its own lane.
mod common;
use a22x_ims_cp_driver::{cp, Error, Output};
use common::*;
use cp::{Command, Verdict};

fn outgoing(owner: cp::Binding, refused: Option<u8>) -> (Link, cp::Intent) {
    let mut t = Link::new(owner);
    let plan = cp::media_start(&profile(owner), LOCAL, PEER, Some(WB), false, false).unwrap();
    let mut i = t.begin(plan);
    for (n, kind) in [
        Command::CallInfo,
        Command::Channel,
        Command::Channel,
        Command::Codec,
        Command::Dtmf,
        Command::Rtcp,
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(i.command, kind);
        assert!(!i.awaits_first_rtp());
        let response = if Some(n as u8) == refused {
            Verdict::Refused
        } else {
            Verdict::Accepted
        };
        i = submit(t.answer(&i, response));
    }
    assert_eq!((i.command, i.token.step), (Command::Media, 6));
    (t, i)
}

#[test]
fn outgoing_media_requires_its_own_first_rtp_after_all_six_setup_receipts() {
    for (owner, own, peer, wrong) in [
        (ONE, "ipc0 1605/3 0600", "ipc1", "ipc0 1605/3 0608"),
        (TWO, "ipc1 1605/3 0608", "ipc0", "ipc1 1605/3 0600"),
    ] {
        let (mut t, i) = outgoing(owner, None);
        assert!(i.awaits_first_rtp());
        let token = i.token;
        assert!(t.sent(token).is_empty());
        let deadline = t.driver.deadline_ns();
        for line in [
            format!("{} 1 {own}", t.seq),
            format!("80 4 {peer} 8001/2 1603030080"),
            format!("81 5 {wrong}"),
            format!("82 6 {own}00"),
        ] {
            assert!(t
                .pump(Some(cp::Event::Record { token, line: &line }))
                .is_empty());
            assert_eq!(t.driver.deadline_ns(), deadline);
        }
        t.now += 32_000_000;
        let line = format!("83 32 {own}");
        let result = report(t.pump(Some(cp::Event::Record { token, line: &line })), 1);
        assert!(result.all_ok());
        assert_eq!(result.results().count(), 7);
        assert_eq!(
            result.results().next_back().unwrap().verdict,
            Verdict::FirstRtp
        );
        assert_eq!(t.driver.uncertain(), None);
        let stop = t.begin(cp::media_stop(&profile(owner), false));
        assert!(!stop.awaits_first_rtp());
        assert!(t.sent(stop.token).is_empty());
        let line = format!("84 33 {own}");
        assert!(t
            .pump(Some(cp::Event::Record {
                token: stop.token,
                line: &line
            }))
            .is_empty());
    }
}

#[test]
fn outgoing_rtp_cannot_hide_a_refusal_or_extend_the_deadline() {
    for (owner, own) in [(ONE, "ipc0 1605/3 0600"), (TWO, "ipc1 1605/3 0608")] {
        let line = format!("83 32 {own}");
        for refused in 0..6 {
            let (mut t, i) = outgoing(owner, Some(refused));
            assert!(!i.awaits_first_rtp());
            let token = i.token;
            assert!(t.sent(token).is_empty());
            assert!(t
                .pump(Some(cp::Event::Record { token, line: &line }))
                .is_empty());
            let r = report(t.receipt(&i, true), 1);
            assert!(!r.all_ok());
            assert_eq!(
                r.results().nth(refused.into()).unwrap().verdict,
                Verdict::Refused
            );
        }
        let (mut t, i) = outgoing(owner, None);
        let r = report(t.answer(&i, Verdict::Refused), 1);
        assert_eq!(r.results().next_back().unwrap().verdict, Verdict::Refused);
        let (mut t, i) = outgoing(owner, None);
        let token = i.token;
        assert!(t.sent(token).is_empty());
        t.now += 1_500_000_000;
        assert!(matches!(
            one(t.pump(Some(cp::Event::Record { token, line: &line }))),
            Output::Failed {
                error: Error::Timeout,
                uncertain: true,
                ..
            }
        ));
        assert_eq!(t.driver.uncertain_step(), Some(token));
    }
}
