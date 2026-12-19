// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;

#[test]
fn no_reissue_after_a_short_or_interrupted_diagnostic() {
    for n in 0..56 {
        let mut lab = Lab::new();
        lab.port.short = Some(n);
        lab.poll();
        assert!(lab.monitor.status().closed);
        assert!(lab.monitor.wake_ns().is_none());
        assert!(!lab.domains.current(ready().sample(), lab.domain_ctx()));
        lab.advance();
        lab.advance();
        assert_eq!(lab.port.opens, [Endpoint::Request]);
        assert_eq!(lab.port.output.borrow().len(), 1);
    }
    for endpoint in [Endpoint::Request, Endpoint::Response] {
        let mut lab = Lab::new();
        lab.port.fail = Some(endpoint);
        lab.poll();
        lab.advance();
        lab.advance();
        assert!(lab.monitor.status().closed);
        assert_eq!(
            lab.port.output.borrow().len(),
            usize::from(endpoint == Endpoint::Response)
        );
        assert_eq!(lab.port.opens.iter().filter(|&&e| e == endpoint).count(), 1);
    }
}

#[test]
fn strict_metadata_and_binding() {
    for index in 0..3 {
        let e = Opened {
            endpoint: Endpoint::Request,
            handle: (),
            uid: 0,
            mode: 0o100200,
            no_follow: index != 0,
            close_on_exec: index != 1,
        };
        let want = if index == 2 {
            Endpoint::Response
        } else {
            Endpoint::Request
        };
        assert_eq!(e.checked(want), Err(Error::Rejected));
    }
    for bad in [0, u64::MAX] {
        for key in [
            CardKey { run_ns: bad, ..KEY },
            CardKey { epoch: bad, ..KEY },
            CardKey {
                card_event: bad,
                ..KEY
            },
        ] {
            assert!(matches!(
                Monitor::new(BINDING, 8, key),
                Err(Error::InvalidArgs)
            ));
        }
    }
    for binding in [
        Binding {
            generation: 0,
            ..BINDING
        },
        Binding {
            slot: Slot::One,
            ..BINDING
        },
    ] {
        assert!(matches!(
            Monitor::new(binding, 8, KEY),
            Err(Error::InvalidArgs)
        ));
    }
    assert!(matches!(
        Monitor::new(BINDING, 0, KEY),
        Err(Error::InvalidArgs)
    ));
    let mut lab = Lab::new();
    lab.ctx.current = Some(sample("READY", 2, 2));
    assert!(matches!(
        lab.monitor.poll(lab.ctx, 1, &mut lab.port),
        Err(Error::Stale)
    ));
    lab.ctx.current = Some(ready());
    assert!(matches!(
        lab.monitor.poll(lab.ctx, 0, &mut lab.port),
        Err(Error::Stale)
    ));
    lab.port.now = u64::MAX - 1;
    assert!(matches!(
        lab.monitor.poll(lab.ctx, 1, &mut lab.port),
        Err(Error::Protocol)
    ));
    assert!(lab.port.opens.is_empty());
    assert!(!lab.monitor.status().inspected);
}

#[test]
fn opening_a_diagnostic_may_consume_the_submit_window_but_not_extend_it() {
    for (delay, accepted) in [
        (499_999_999, true),
        (500_000_000, false),
        (500_000_001, false),
    ] {
        let mut lab = Lab::new();
        lab.port.delay = delay;
        lab.poll();
        assert_eq!(lab.port.opens, [Endpoint::Request]);
        assert_eq!(lab.port.output.borrow().len(), usize::from(accepted));
        assert_eq!(lab.monitor.status().closed, !accepted);
        assert_eq!(
            lab.monitor.wake_ns(),
            accepted.then_some(START + delay + STEP)
        );
        if !accepted {
            lab.port.delay = 0;
            lab.advance();
            assert_eq!(lab.port.opens, [Endpoint::Request]);
            assert!(lab.port.output.borrow().is_empty());
        }
    }
}

#[test]
fn expiry_is_checked_before_and_after_open_and_does_not_move_on_pending() {
    for endpoint in [Endpoint::Request, Endpoint::Response] {
        let mut lab = Lab::new();
        if endpoint == Endpoint::Response {
            lab.poll();
        }
        lab.port.delay = END - START;
        if endpoint == Endpoint::Response {
            lab.advance();
        } else {
            lab.poll();
        }
        assert!(lab.monitor.status().closed);
        assert_eq!(
            lab.port.output.borrow().len(),
            usize::from(endpoint == Endpoint::Response)
        );
    }
    let mut lab = Lab::new();
    lab.poll();
    lab.port.pending = true;
    for n in 1..=66 {
        lab.port.now = START + n * STEP - 1;
        lab.poll();
        assert_eq!(lab.port.opens.len(), n as usize);
        lab.port.now += 1;
        lab.poll();
        assert_eq!(
            lab.monitor.wake_ns(),
            Some((START + (n + 1) * STEP).min(END))
        );
    }
    lab.port.now = END;
    lab.poll();
    assert!(lab.monitor.status().closed);
    assert_eq!(lab.port.output.borrow().len(), 1);
    assert_eq!(lab.port.opens.len(), 67);
}

#[test]
fn independent_observation_after_read_rejects_moved_card_and_drops_mixed_domains() {
    let mut reversed = Lab::new();
    reversed.poll();
    reversed
        .port
        .checks
        .extend([Some(sample("READY", 1, 2)), Some(ready())]);
    reversed.advance();
    assert!(reversed.monitor.status().closed);
    assert_eq!(reversed.port.output.borrow().len(), 1);
    for n in 0..3 {
        for fresh in [
            None,
            Some(sample("READY", 2, 2)),
            Some(sample("PIN_REQUIRED", 1, 1)),
        ] {
            let mut lab = Lab::new();
            lab.poll();
            for _ in 0..n {
                lab.advance();
            }
            lab.port.checks.extend([Some(ready()), fresh]);
            lab.advance();
            assert!(lab.monitor.status().closed);
            assert!(lab.monitor.facility().is_none());
            assert!(!lab.monitor.may_project_home(KEY));
            assert_eq!(lab.port.output.borrow().len(), n + 1);
            assert!(!lab.domains.current(ready().sample(), lab.domain_ctx()));
        }
    }
    let mut lab = Lab::new();
    lab.poll();
    lab.advance();
    lab.advance();
    lab.port
        .checks
        .extend([Some(ready()), Some(sample("READY", 1, 2))]);
    lab.advance();
    assert_eq!(lab.monitor.facility(), Some(true));
    assert!(!lab.domains.current(ready().sample(), lab.domain_ctx()));
    assert!(lab.monitor.decorate(None, Some(KEY)).is_none());
    assert!(lab
        .monitor
        .decorate(Some(sample("READY", 1, 2).sample()), Some(KEY))
        .is_none());
}

#[test]
fn ps_seen_only_before_a_send_still_prevents_joining_the_old_domains() {
    let ps = Observation::parse(b"version=2 run_ns=9 channel=195 boundary=1 card_event=1 cs_event=0 ps_event=2 epoch=1 events=2 status=READY cs=-1 ps=2 cs_act=-1 ps_act=33\n").unwrap();
    for completed in 0..3 {
        let mut lab = Lab::new();
        if completed == 0 {
            lab.port.checks.push_back(Some(ps));
            lab.poll();
        } else {
            lab.poll();
            for _ in 1..completed {
                lab.advance();
            }
            // Both sides of the read still see the anchor. Only the next
            // pre-send crosscheck witnesses the change.
            lab.port
                .checks
                .extend([Some(ready()), Some(ready()), Some(ps)]);
            lab.advance();
        }
        assert!(lab.port.checks.is_empty());
        assert!(!lab.monitor.status().domains);
        for _ in completed..3 {
            lab.advance();
        }
        assert!(!lab.domains.current(ready().sample(), lab.domain_ctx()));
        assert_eq!(lab.monitor.facility(), Some(true));
        assert_eq!(lab.port.output.borrow().len(), 3);
        assert_eq!(lab.monitor.wake_ns(), None);
    }
}

#[test]
fn the_clock_cannot_roll_back_into_a_completed_send() {
    let mut lab = Lab::new();
    lab.port.delay = 1_000_000;
    lab.poll();
    lab.port.now -= 1;
    lab.poll();
    assert!(lab.monitor.status().closed);
    assert_eq!(lab.monitor.properties(), Properties::default());
    assert_eq!(lab.monitor.wake_ns(), None);
    assert_eq!(lab.port.opens, [Endpoint::Request]);
    assert_eq!(lab.port.output.borrow().len(), 1);
}

#[test]
fn a_clock_reversal_inside_a_passive_exchange_never_reissues_or_completes_it() {
    let mut lab = Lab::new();
    // Opening took a nanosecond, but the write completion went back to START.
    lab.port.ticks.get_mut().push_back((1, START + 1));
    lab.poll();
    assert!(lab.monitor.status().closed);
    assert_eq!(lab.monitor.wake_ns(), None);
    lab.advance();
    assert_eq!(lab.port.opens, [Endpoint::Request]);
    assert_eq!(lab.port.output.borrow().len(), 1);

    for pending in [false, true] {
        for before_open in [false, true] {
            let mut lab = Lab::inspected();
            let update = lab
                .monitor
                .confirm(lab.ctx, 2, Verdict::Expected(false), &mut lab.port)
                .unwrap();
            lab.accept(&update);
            assert!(update.reply.is_none());
            lab.port.pending = pending;
            let count = lab.port.opens.len();
            let now = lab.port.now + STEP;
            let ticks = lab.port.ticks.get_mut();
            if before_open {
                // The callback was due, then the pre-open sample regressed.
                ticks.extend([(count, now), (count, now - 1)]);
            } else {
                // The card check after the read finished earlier than the read.
                ticks.extend([(count + 1, now), (count + 1, now + 1)]);
            }
            let reply = lab.advance().unwrap();
            assert_eq!(reply.serial, 2);
            assert_eq!(reply.result, Err(Failure::Failed));
            assert!(lab.port.ticks.borrow().is_empty());
            assert!(lab.monitor.status().closed);
            assert!(!lab.monitor.awaiting_acknowledgement());
            assert_eq!(lab.monitor.wake_ns(), None);
            assert_eq!(lab.monitor.facility(), None);
            assert!(lab.advance().is_none());
            assert_eq!(lab.port.opens.len(), count + usize::from(!before_open));
            assert_eq!(lab.port.output.borrow().len(), 4);
        }
    }
}

#[test]
fn a_pending_reply_also_requires_an_unfenced_row_and_a_second_witness() {
    for stage in 0..3 {
        for case in 0..4 {
            let mut lab = Lab::new();
            lab.poll();
            for _ in 0..stage {
                lab.advance();
            }
            lab.port.pending = true;
            if case == 3 {
                let op = 3 - stage as u8;
                let row = cases::line(op, lab.port.now, true, false);
                lab.port.raw = Some(row.replace("fenced=0", "fenced=1").into_bytes());
            } else {
                let current = match case {
                    0 => None,
                    1 => Some(sample("READY", 2, 2)),
                    _ => Some(sample("CARD_BLOCKED", 1, 1)),
                };
                lab.port.checks.extend([Some(ready()), current]);
            }
            let writes = lab.port.output.borrow().len();
            assert!(lab.advance().is_none());
            assert!(lab.monitor.status().closed);
            assert!(!lab.monitor.status().pending);
            assert_eq!(lab.monitor.wake_ns(), None);
            assert!(lab.monitor.facility().is_none());
            assert!(!lab.domains.current(ready().sample(), lab.domain_ctx()));
            let opens = lab.port.opens.len();
            assert!(lab.advance().is_none());
            assert_eq!(lab.port.opens.len(), opens);
            assert_eq!(lab.port.output.borrow().len(), writes);
        }
    }
}

#[test]
fn refusal_precedence_never_dispatches_a_read_for_an_unselected_owner() {
    for case in 0..9 {
        let mut lab = Lab::inspected();
        let mut ctx = lab.ctx;
        let mut verdict = Verdict::Expected(false);
        let expected = match case {
            0 => {
                ctx.binding.slot = Slot::One;
                Refusal::WrongState
            }
            1 => {
                ctx.binding.generation += 1;
                Refusal::WrongState
            }
            2 => {
                ctx.owner_epoch += 1;
                verdict = Verdict::Unauthorized;
                Refusal::WrongState
            }
            3 => {
                ctx.published = false;
                Refusal::Failed
            }
            4 => {
                ctx.radio_on = false;
                Refusal::Failed
            }
            5 => {
                ctx.current = Some(sample("READY", 2, 2));
                verdict = Verdict::InvalidArgs;
                Refusal::Failed
            }
            6 => {
                lab.port.fresh = None;
                verdict = Verdict::Unauthorized;
                Refusal::Unauthorized
            }
            7 => {
                verdict = Verdict::InvalidArgs;
                Refusal::InvalidArgs
            }
            _ => {
                verdict = Verdict::Expected(true);
                Refusal::WrongState
            }
        };
        let opens = lab.port.opens.len();
        let writes = lab.port.output.borrow().len();
        let status = lab.monitor.status();
        assert_eq!(
            lab.monitor.confirm(ctx, 2, verdict, &mut lab.port).err(),
            Some(expected)
        );
        assert!(lab.monitor.status() == status);
        assert_eq!(lab.port.opens.len(), opens);
        assert_eq!(lab.port.output.borrow().len(), writes);
    }
}

#[test]
fn only_fresh_matching_evidence_has_one_independent_readback() {
    for outcome in [Outcome::Rejected, Outcome::Unknown, Outcome::Confirmed] {
        for enabled in [true, false] {
            let mut lab = Lab::inspected();
            assert!(matches!(
                lab.monitor
                    .confirm(lab.ctx, 2, Verdict::Expected(true), &mut lab.port),
                Err(Refusal::WrongState)
            ));
            lab.check();
            assert!(matches!(
                lab.monitor
                    .acknowledge(lab.ctx, 3, lab.port.now, outcome, &mut lab.port),
                Err(Error::Stale)
            ));
            assert_eq!(lab.port.output.borrow().len(), 4);
            let external = lab.ack(outcome);
            let result = if outcome == Outcome::Confirmed {
                assert!(external.is_none());
                lab.port.enabled = enabled;
                lab.advance().unwrap()
            } else {
                external.unwrap()
            };
            let ok = outcome == Outcome::Confirmed && !enabled;
            assert_eq!(result.serial, 2);
            assert_eq!(
                result.result,
                if ok { Ok(()) } else { Err(Failure::Failed) }
            );
            assert_eq!(lab.monitor.facility(), ok.then_some(false));
            assert!(matches!(
                lab.monitor
                    .confirm(lab.ctx, 3, Verdict::Expected(true), &mut lab.port),
                Err(Refusal::WrongState)
            ));
            assert!(matches!(
                lab.monitor
                    .acknowledge(lab.ctx, 2, lab.port.now, outcome, &mut lab.port),
                Err(Error::Stale)
            ));
            assert!(lab.advance().is_none());
            assert_eq!(
                lab.port.output.borrow().len(),
                4 + usize::from(outcome == Outcome::Confirmed)
            );
        }
    }
}

#[test]
fn ambient_loss_or_clock_reversal_retires_the_owner_exactly_once() {
    for cause in 0..7 {
        let mut lab = Lab::inspected();
        lab.check();
        match cause {
            0 => lab.ctx.owner_epoch += 1,
            1 => lab.ctx.binding.generation += 1,
            2 => lab.ctx.published = false,
            3 => lab.ctx.radio_on = false,
            4 => lab.ctx.current = None,
            5 => lab.ctx.current = Some(sample("READY", 2, 2)),
            _ => lab.port.now -= 1,
        }
        let reply = lab.poll().unwrap();
        assert_eq!(reply.binding, BINDING);
        assert_eq!(reply.owner_epoch, 8);
        assert_eq!(reply.serial, 2);
        assert_eq!(reply.result, Err(Failure::Aborted));
        assert!(matches!(
            lab.monitor.poll(lab.ctx, 2, &mut lab.port),
            Err(Error::Stale)
        ));
        assert_eq!(lab.monitor.properties(), Properties::default());
        assert_eq!(lab.port.output.borrow().len(), 4);
    }
}

#[test]
fn logs_have_bounded_input_and_cannot_contain_arbitrary_arguments() {
    let mut raw = vec![b' '; 8192];
    raw.extend_from_slice(b"fs_total=9");
    for input in [None, Some(raw.as_slice()), Some(b"fs_total=7 \xff")] {
        assert_eq!(Note::Ready.render(input), "SIM2 control ready 0 -1 -1 -1");
    }
    assert_eq!(
        Note::Start(Kind::Enabled).render(None),
        Note::Start(Kind::Disabled).render(None)
    );
    assert_eq!(
        Note::Reply(Kind::Facility, Some((5, 8))).render(None),
        "SIM2 control reply 1 -1 -1 -1"
    );
}
