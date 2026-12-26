//! Both endpoints stay in memory. BOOTTIME advances only at the tested edge.
mod support;
use ims::client::{Fallback, Fault};
use support::*;

fn receipt(t: Token, delivery: ims::Delivery) -> ims::Receipt {
    ims::Receipt {
        key: ims::Key {
            binding: t.binding,
            serial: t.serial + 100,
        },
        serial: Some(t.serial),
        delivery,
    }
}

#[test]
fn sleep_in_dial_reports_timeout_and_removes_only_the_preinvite_offer() {
    for owner in [ONE, TWO] {
        for before in [true, false] {
            let mut r = Rig::new(owner, false);
            r.online();
            let id = r.draft();
            let t = token(r.req(R::Start(id)).unwrap());
            let at = t.deadline_ns - u64::from(before);
            let sent = std::cell::Cell::new(false);
            let u =
                r.s.dispatch_ims_timed(
                    &mut r.b,
                    t,
                    r.now,
                    || {
                        assert!(sent.get());
                        Ok(at)
                    },
                    |binding, serial, command| {
                        assert_eq!((binding, serial), (owner, t.serial));
                        assert!(matches!(command, ims::Command::Dial("+5555")));
                        assert!(!sent.replace(true));
                        Ok(receipt(t, ims::Delivery::Written))
                    },
                )
                .unwrap();
            assert_eq!(
                u.reply.unwrap().result,
                if before { Ok(()) } else { Err(Error::Timeout) }
            );
            assert_eq!(r.state(id), Phase::Dialing);
            assert!(r.s.uncertain().is_none() && r.b.unresolved().is_none());
            r.now = at;
            assert!(r.req(R::Start(id)).unwrap().intent.is_none());
            let result = r.out(t.serial, CallEvent::Fallback(Fallback::NotRegistered));
            assert_eq!(result.candidate.is_some(), before);
            assert!(result.intent.is_none() && result.reply.is_none());
            if !before {
                assert_eq!(r.state(id), Phase::Ended);
            }
        }
    }
}

#[test]
fn invalid_completion_time_or_uncertain_pipe_survives_timer_and_worker_loss() {
    for owner in [ONE, TWO] {
        for (stamp, delivery) in [
            (Err(Error::Protocol), ims::Delivery::Written),
            (Ok(0), ims::Delivery::Written),
            (Ok(8), ims::Delivery::Unknown),
        ] {
            let mut r = Rig::new(owner, false);
            r.online();
            let id = r.draft();
            let t = token(r.req(R::Start(id)).unwrap());
            let u =
                r.s.dispatch_ims_timed(
                    &mut r.b,
                    t,
                    r.now,
                    || stamp,
                    |_, _, command| {
                        assert!(matches!(command, ims::Command::Dial(_)));
                        Ok(receipt(t, delivery))
                    },
                )
                .unwrap();
            assert_eq!(u.reply.unwrap().result, Err(Error::Timeout));
            assert_eq!(r.s.uncertain(), Some(t));
            assert!(r.s.deadline_ns().is_none());
            r.now = t.deadline_ns + 1;
            let tick = r.event(Event::Tick).unwrap();
            assert!(tick.intent.is_none() && tick.reply.is_none());
            let lost = r
                .notice(N::Withdraw(E::Fault(Fault::WorkerCrash)), None)
                .unwrap();
            assert!(lost.intent.is_none() && lost.candidate.is_none() && lost.reply.is_none());
            assert_eq!(r.s.uncertain(), Some(t));
            assert_eq!(r.b.unresolved().unwrap().object(), id);
            assert!(r.req(R::Start(id)).is_err());
            assert!(r.s.take_ims(&r.b, t, r.now).is_err());
        }
    }
}

#[test]
fn answer_crossing_deadline_waits_for_exact_active_without_a_second_write() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, false);
        let mut client = ims::client::State::new(owner, 0).unwrap();
        let line = format!("{} {} ready 1", owner.slot.number(), owner.generation);
        let ready = client.action(owner, 1, &line).unwrap().unwrap();
        let _ = r.notice(N::Publish(ready.kind), ready.serial).unwrap();
        let ring = client.legacy(owner, 1, "incoming +555").unwrap().unwrap();
        let id = r.notice(N::Voice(ring.kind), ring.serial).unwrap().announce[0].unwrap();
        let t = token(r.req(R::Answer(id)).unwrap());
        let mut writes = 0;
        let u =
            r.s.dispatch_ims_timed(
                &mut r.b,
                t,
                r.now,
                || Ok(t.deadline_ns),
                |binding, _, cmd| {
                    let mut out = receipt(t, ims::Delivery::Unknown);
                    out.delivery = client.send(binding, out.key.serial, 1, cmd, |bytes| {
                        writes += 1;
                        assert_eq!(bytes, b"answer\n");
                        Ok(bytes.len())
                    })?;
                    Ok(out)
                },
            )
            .unwrap();
        assert_eq!(u.reply.unwrap().result, Err(Error::Timeout));
        assert_eq!(r.state(id), Phase::Incoming);
        assert_eq!(r.s.uncertain(), Some(t));
        r.now = t.deadline_ns + 1;
        assert!(r.event(Event::Tick).unwrap().reply.is_none());
        assert!(r.s.take_ims(&r.b, t, r.now).is_err());
        let active = client.legacy(owner, r.now, "active").unwrap().unwrap();
        assert_eq!(active.serial, Some(t.serial + 100));
        let final_update = r.notice(N::Voice(active.kind), Some(t.serial)).unwrap();
        assert!(final_update.reply.is_none() && final_update.intent.is_none());
        assert_eq!(r.state(id), Phase::Active);
        assert!(r.s.uncertain().is_none() && r.b.unresolved().is_none());
        assert_eq!(writes, 1);
    }
}

fn group_handoff(r: &mut Rig, client: &mut ims::client::State, t: Token) -> u64 {
    let mut writes = 0;
    let u =
        r.s.dispatch_ims(&mut r.b, t, r.now, |owner, serial, cmd| {
            assert_eq!((owner, serial), (t.binding, t.serial));
            let mut out = receipt(t, ims::Delivery::Unknown);
            out.delivery = client.send(owner, out.key.serial, 1, cmd, |bytes| {
                writes += 1;
                Ok(bytes.len())
            })?;
            Ok(out)
        })
        .unwrap();
    assert_eq!(u.reply.unwrap().result, Ok(()));
    assert_eq!(writes, 1);
    receipt(t, ims::Delivery::Written).key.serial
}

fn established_leg(owner: Binding, held: bool) -> (Rig, ims::client::State, Id) {
    let mut r = Rig::new(owner, true);
    let mut client = ims::client::State::new(owner, 0).unwrap();
    let line = format!("{} {} ready 1", owner.slot.number(), owner.generation);
    let ready = client.action(owner, 1, &line).unwrap().unwrap();
    let multi = r
        .notice(N::Publish(ready.kind), ready.serial)
        .unwrap()
        .automatic
        .unwrap();
    assert_eq!(multi, Automatic::EnableMulti);
    let enable = token(r.req(Request::Automatic(multi)).unwrap());
    let key = group_handoff(&mut r, &mut client, enable);
    let enabled = client.legacy(owner, 1, "multi ready").unwrap().unwrap();
    assert_eq!(enabled.serial, Some(key));
    let _ = r
        .notice(N::Publish(enabled.kind), Some(enable.serial))
        .unwrap();
    let ring = client.legacy(owner, 1, "incoming").unwrap().unwrap();
    let id = r.notice(N::Voice(ring.kind), ring.serial).unwrap().announce[0].unwrap();
    let answer = token(r.req(R::Answer(id)).unwrap());
    let key = group_handoff(&mut r, &mut client, answer);
    let active = client.legacy(owner, 1, "active").unwrap().unwrap();
    assert_eq!(active.serial, Some(key));
    let _ = r
        .notice(N::Voice(active.kind), Some(answer.serial))
        .unwrap();
    let leg = client
        .legacy(owner, 1, "multi 1-8 active")
        .unwrap()
        .unwrap();
    let _ = r.notice(N::Voice(leg.kind), leg.serial).unwrap();
    assert_eq!(r.state(id), Phase::Active);

    if held {
        let leg = client
            .legacy(owner, 1, "multi 1-8 held manual")
            .unwrap()
            .unwrap();
        let _ = r.notice(N::Voice(leg.kind), leg.serial).unwrap();
        assert_eq!(r.state(id), Phase::Held);
    }
    (r, client, id)
}

// The client assigns the pending command serial by leg and state.
// An end labelled "remote" can settle that command just like "local".
#[test]
fn remote_group_end_is_not_a_drop_confirmation() {
    for owner in [ONE, TWO] {
        for held in [false, true] {
            for pending in [false, true] {
                for (detail, why) in [
                    ("remote", Reason::Ended),
                    ("local", Reason::Ended),
                    ("failed-session", Reason::Failed),
                ] {
                    let (mut r, mut client, id) = established_leg(owner, held);
                    let command = pending.then(|| {
                        let t = token(r.req(R::Hangup(id)).unwrap());
                        let pipe = group_handoff(&mut r, &mut client, t);
                        assert_eq!(r.state(id), if held { Phase::Held } else { Phase::Active });
                        assert!(r.s.closing());
                        (pipe, t.serial)
                    });
                    assert!(client
                        .legacy(owner, 1, "multi 1-7 ended remote")
                        .unwrap()
                        .is_none());
                    let line = format!("multi 1-8 ended {detail}");
                    let event = client.legacy(owner, 1, &line).unwrap().unwrap();
                    assert_eq!(event.binding, owner);
                    assert_eq!(event.serial, command.map(|c| c.0));
                    assert!(
                        matches!(&event.kind,E::Leg{key,state:LegState::Ended,detail:Some(cause)} if key.position==1 && key.serial==8 && cause==detail)
                    );
                    let u = r
                        .notice(N::Voice(event.kind), command.map(|c| c.1))
                        .unwrap();
                    assert!(u.intent.is_none() && u.reply.is_none());
                    assert_eq!(r.state(id), Phase::Ended);
                    assert_eq!(r.why(id), why);
                    assert!(client.legacy(owner, 1, &line).unwrap().is_none());
                }
            }
        }
    }
}

#[test]
fn failed_group_action_can_take_the_drop_serial_without_a_terminal_state() {
    for owner in [ONE, TWO] {
        let (mut r, mut client, id) = established_leg(owner, false);
        let t = token(r.req(R::Hangup(id)).unwrap());
        let pipe = group_handoff(&mut r, &mut client, t);
        let failed = client
            .legacy(owner, 1, "multi 1-8 failed hold")
            .unwrap()
            .unwrap();
        assert_eq!(failed.serial, Some(pipe));
        let _ = r.notice(N::Voice(failed.kind), Some(t.serial)).unwrap();
        assert_eq!(r.state(id), Phase::Active);
        let end = client
            .legacy(owner, 1, "multi 1-8 ended remote")
            .unwrap()
            .unwrap();
        assert_eq!(end.serial, None);
        let _ = r.notice(N::Voice(end.kind), end.serial).unwrap();
        assert_eq!(r.state(id), Phase::Ended);
        assert_eq!(r.why(id), Reason::Ended);
    }
}
