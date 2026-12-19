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
