//! Exercise independent progress of the private and public voice streams.
use super::*;

fn admit(s: &mut State, serial: u64, dialog: u64) {
    assert_eq!(
        s.observe(A, serial, 0, Observation::Incoming { epoch: 1 }, written),
        Ok(Delivery::Written)
    );
    let event = s
        .action(A, 0, &format!("1 7 voice {dialog} incoming 0"))
        .unwrap()
        .unwrap();
    assert_eq!(event.serial, Some(serial));
}

fn report(s: &mut State, serial: u64, dialog: u64, report: Report<'_>) {
    assert_eq!(
        s.observe(A, serial, 0, Observation::Voice { dialog, report }, written),
        Ok(Delivery::Written)
    );
}

fn no_control(s: &mut State, serial: u64) {
    for op in [Command::Answer, Command::Busy, Command::Hangup] {
        assert_eq!(s.send(A, serial, 0, op, forbidden), Err(Error::WrongState));
    }
}

#[test]
fn old_terminals_cannot_unbind_a_later_unread_announcement() {
    for already_visible in [false, true] {
        for already_reported in [false, true] {
            let mut s = confirmed();
            // The first two calls are over at the worker. Delay all public
            // lines except, optionally, the very first announcement.
            for d in 1..=2 {
                admit(&mut s, d * 3, d);
                report(&mut s, d * 3 + 1, d, Report::Incoming(None));
                if already_visible && d == 1 {
                    s.legacy(A, 0, "incoming").unwrap().unwrap();
                }
                report(&mut s, d * 3 + 2, d, Report::Ended("remote"));
                no_control(&mut s, d * 3 + 3);
            }
            admit(&mut s, 9, 3);
            if already_reported {
                report(&mut s, 10, 3, Report::Incoming(Some("0008")));
            }
            for d in 1..=2 {
                if !already_visible || d != 1 {
                    s.legacy(A, 0, "incoming").unwrap().unwrap();
                }
                no_control(&mut s, 11);
                assert!(s.action(A, 0, "1 7 voice 3 hangup").unwrap().is_none());
                assert!(s.legacy(A, 0, "ended remote").unwrap().is_some());
                assert!(s.legacy(A, 0, "ended remote").unwrap().is_none());
                assert!(s.owns_voice());
                assert_eq!(
                    s.observe(
                        A,
                        11,
                        0,
                        Observation::Voice {
                            dialog: d,
                            report: Report::Ended("old")
                        },
                        forbidden
                    ),
                    Err(Error::Stale)
                );
            }
            assert!(s.action(A, 0, "1 7 voice 3 answer").unwrap().is_none());
            assert_eq!(
                s.observe(B, 11, 0, Observation::Unannounced { dialog: 3 }, forbidden),
                Err(Error::Stale)
            );
            assert_eq!(
                s.observe(
                    NEXT,
                    11,
                    0,
                    Observation::Unannounced { dialog: 3 },
                    forbidden
                ),
                Err(Error::Stale)
            );
            if !already_reported {
                report(&mut s, 10, 3, Report::Incoming(Some("0008")));
            }
            s.legacy(A, 0, "incoming 0008").unwrap().unwrap();
            assert_eq!(
                s.send(A, 11, 0, Command::Answer, written),
                Ok(Delivery::Written)
            );
            assert_eq!(
                s.action(A, 0, "1 7 voice 3 answer")
                    .unwrap()
                    .unwrap()
                    .serial,
                Some(11)
            );
            report(&mut s, 12, 3, Report::Active);
            assert_eq!(s.legacy(A, 0, "active").unwrap().unwrap().serial, Some(11));
            report(&mut s, 13, 3, Report::Ended("remote"));
            s.legacy(A, 0, "ended remote").unwrap().unwrap();
            assert!(!s.owns_voice());
        }
    }
}

#[test]
fn delayed_outgoing_fallback_and_multi_done_release_only_their_own_call() {
    for case in ["collision", "fallback", "group"] {
        let mut s = confirmed();
        let (new_dialog, terminal) = match case {
            "collision" => {
                s.send(A, 3, 0, Command::Dial("0008"), written).unwrap();
                (1, "out 3 fallback incoming-collision")
            }
            "fallback" => {
                s.send(A, 3, 0, Command::Dial("0008"), written).unwrap();
                s.action(A, 0, "1 7 voice 1 dial 0 0008").unwrap();
                report(&mut s, 4, 1, Report::Fallback(Fallback::NotFullNumber));
                (2, "out 3 fallback not-a-full-number")
            }
            _ => {
                s.send(A, 3, 0, Command::EnableMulti, written).unwrap();
                s.legacy(A, 0, "multi ready").unwrap().unwrap();
                s.send(A, 4, 0, Command::Dial("0008"), written).unwrap();
                s.action(A, 0, "1 7 voice 1 dial 1 0008").unwrap();
                s.observe(A, 5, 0, Observation::Inviting { dialog: 1 }, written)
                    .unwrap();
                s.action(A, 0, "1 7 permit 1").unwrap();
                report(&mut s, 6, 1, Report::Active);
                s.legacy(A, 0, "out 4 active").unwrap().unwrap();
                report(
                    &mut s,
                    7,
                    1,
                    Report::Leg {
                        key: LegKey {
                            position: 1,
                            serial: 8,
                        },
                        state: LegState::Active,
                        detail: None,
                    },
                );
                s.legacy(A, 0, "multi 1-8 active").unwrap().unwrap();
                report(&mut s, 8, 1, Report::MultiDone);
                (2, "multi done")
            }
        };
        admit(&mut s, 9, new_dialog);
        assert_eq!(
            s.send(A, 10, 0, Command::DropAll, forbidden),
            Err(Error::WrongState)
        );
        no_control(&mut s, 10);
        assert!(s.legacy(A, 0, terminal).unwrap().is_some());
        assert!(s.legacy(A, 0, terminal).unwrap().is_none());
        assert!(s.owns_voice());
        report(&mut s, 10, new_dialog, Report::Incoming(None));
        s.legacy(A, 0, "incoming").unwrap().unwrap();
        report(&mut s, 11, new_dialog, Report::Ended("remote"));
        s.legacy(A, 0, "ended remote").unwrap().unwrap();
        assert!(!s.owns_voice());
    }
}

#[test]
fn superseded_control_and_unknown_report_remain_fenced() {
    let mut s = ringing();
    s.send(A, 5, 0, Command::Answer, written).unwrap();
    report(&mut s, 6, 1, Report::Ended("remote"));
    admit(&mut s, 7, 2);
    assert!(s.action(A, 0, "1 7 voice 2 answer").unwrap().is_none());
    let mut writes = 0;
    let observation = || Observation::Voice {
        dialog: 2,
        report: Report::Incoming(None),
    };
    let delivery = s.observe(A, 8, 0, observation(), |bytes| {
        writes += 1;
        Ok(bytes.len() - 1)
    });
    assert_eq!(delivery, Ok(Delivery::Unknown));
    assert_eq!(s.uncertain_all().collect::<Vec<_>>(), [(A, 8), (A, 5)]);
    assert!(!s.ready() && !s.owns_voice());
    assert!(s.legacy(A, 0, "ended remote").unwrap().is_none());
    assert_eq!(s.reconcile(A, 8, Outcome::Unknown), Err(Error::InvalidArgs));
    assert_eq!(s.reconcile(B, 8, Outcome::Rejected), Err(Error::Stale));
    assert_eq!(s.reconcile(NEXT, 8, Outcome::Confirmed), Err(Error::Stale));
    assert_eq!(
        s.observe(A, 9, 0, observation(), forbidden),
        Err(Error::WrongState)
    );
    s.reconcile(A, 8, Outcome::Rejected).unwrap();
    assert_eq!(s.uncertain(), Some((A, 5)));
    assert_eq!(
        s.observe(A, 10, 0, observation(), forbidden),
        Err(Error::WrongState)
    );
    assert_eq!(writes, 1);
}

#[test]
fn unannounced_offer_does_not_add_a_public_terminal() {
    let mut s = ringing();
    report(&mut s, 5, 1, Report::Ended("remote"));
    admit(&mut s, 6, 2);
    s.observe(A, 7, 0, Observation::Unannounced { dialog: 2 }, written)
        .unwrap();
    admit(&mut s, 8, 3);
    s.legacy(A, 0, "ended remote").unwrap().unwrap();
    report(&mut s, 9, 3, Report::Incoming(None));
    s.legacy(A, 0, "incoming").unwrap().unwrap();
    report(&mut s, 10, 3, Report::Ended("remote"));
    s.legacy(A, 0, "ended remote").unwrap().unwrap();
    assert!(!s.owns_voice());
}
