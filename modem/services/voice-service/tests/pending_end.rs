//! D18 Modemd.ims_event 6709–6787 and multi_observe 5575–5584.
mod support;
use ims::client::Fallback;
use support::*;

const EPOCH: u64 = 79;

fn ready(owner: Binding) -> Rig {
    let mut r = Rig::new(owner, true);
    r.epoch = Some(EPOCH);
    r.online();
    r
}

fn notice(binding: Binding, event: E) -> ims::Notice {
    ims::Notice {
        binding,
        serial: None,
        operation: None,
        kind: N::Voice(event),
    }
}

fn out(dial: u64, event: CallEvent) -> N {
    N::Voice(E::Outgoing { dial, event })
}

fn leg(owner: Binding, key: LegKey, state: LegState) -> ims::Notice {
    notice(
        owner,
        E::Leg {
            key,
            state,
            detail: (state == LegState::Ended).then(|| "local".into()),
        },
    )
}

fn quiet(u: Update<'_>) {
    assert!(u.intent.is_none() && u.reply.is_none() && u.automatic.is_none());
    assert!(u.candidate.is_none() && u.cancel_tones.is_none() && !u.audio_changed);
    assert!(u.mm_finish.is_none() && u.remote_finish.is_none() && u.hidden.is_none());
    assert_eq!(u.announce, [None; 2]);
}

#[test]
fn crossed_outgoing_active_only_unlocks_group_retirement() {
    for owner in [ONE, TWO] {
        for hide in [false, true] {
            let mut r = ready(owner);
            let (id, dial) = r.dial();
            let op = if hide { R::Delete(id) } else { R::Hangup(id) };
            let release = token(r.req(op).unwrap());
            let _ = r.write(release);
            r.b.drain().for_each(drop);
            let done = notice(owner, E::MultiDone);
            let first = leg(owner, A, LegState::Active);
            let ended = || leg(owner, A, LegState::Ended);
            for serial in [None, Some(release.serial)] {
                quiet(
                    r.worker(Some(id), out(dial, CallEvent::Active), serial)
                        .unwrap(),
                );
            }
            assert_eq!(
                r.worker(Some(id), out(dial + 1, CallEvent::Active), Some(dial))
                    .err(),
                Some(Error::Stale)
            );
            assert_eq!(
                r.worker(Some(id), N::Voice(E::Active), None).err(),
                Some(Error::Stale)
            );
            assert_eq!(r.s.group_target(owner, EPOCH, &done), Err(Error::Stale));
            quiet(
                r.worker(Some(id), out(dial, CallEvent::Active), Some(dial))
                    .unwrap(),
            );
            assert_eq!(r.s.group_target(owner, EPOCH, &ended()), Err(Error::Stale));
            assert_eq!(r.s.group_target(owner, EPOCH, &first), Ok(Some(id)));
            quiet(r.worker(Some(id), first.kind, None).unwrap());
            assert_eq!(r.s.group_target(owner, EPOCH, &ended()), Ok(Some(id)));
            quiet(r.worker(Some(id), ended().kind, None).unwrap());
            assert_eq!(r.s.group_target(owner, EPOCH, &ended()), Err(Error::Stale));
            assert!(!r.s.ims_start_ready(owner).unwrap());
            assert_eq!(r.s.group_target(owner, EPOCH, &done), Ok(Some(id)));
            quiet(r.worker(Some(id), done.kind, None).unwrap());
            assert!(r.s.ims_start_ready(owner).unwrap());
            assert_eq!(r.b.drain().count(), 0);
            assert!(!r.s.owns_ims());
            assert_eq!(r.b.object(id).is_err(), hide);
            if !hide {
                assert_eq!((r.state(id), r.why(id)), (Phase::Ended, Reason::Ended));
            }
            let next = r.send(E::Incoming(None)).announce[0].unwrap();
            assert_ne!(id, next);
            assert!(r.b.object(next).unwrap().number.is_empty());
            let stale = out(dial, CallEvent::Ended("busy".into()));
            assert_eq!(
                r.worker(Some(id), stale, Some(dial)).err(),
                Some(Error::Stale)
            );
            assert_eq!(r.state(next), Phase::Incoming);
        }
    }
}

#[test]
fn retiring_key_never_resolves_the_other_lines_pending_hangup() {
    for (owner, other) in [(ONE, TWO), (TWO, ONE)] {
        let mut r = ready(owner);
        let old = r.active();
        let release = token(r.req(R::Hangup(old)).unwrap());
        let _ = r.write(release);
        r.owner = other;
        r.online();
        let current = r.active();
        let pending = token(r.req(R::Hangup(current)).unwrap());
        r.owner = owner;
        r.b.drain().for_each(drop);
        let first = leg(owner, A, LegState::Active);
        quiet(r.worker(Some(old), first.kind, None).unwrap());
        let ended = || leg(owner, A, LegState::Ended);
        let other_pos = LegKey { position: 2, ..A };
        let newer = LegKey {
            serial: B.serial,
            ..A
        };
        for n in [
            leg(owner, other_pos, LegState::Ended),
            leg(owner, newer, LegState::Ended),
            leg(owner, B, LegState::Active),
            leg(other, A, LegState::Ended),
        ] {
            assert_eq!(r.s.group_target(owner, EPOCH, &n), Err(Error::Stale));
        }
        assert_eq!(
            r.s.group_target(owner, EPOCH + 1, &ended()),
            Err(Error::Stale)
        );
        assert_eq!(
            r.worker(Some(old), ended().kind, Some(release.serial))
                .err(),
            Some(Error::Stale)
        );
        assert_eq!(
            r.worker(Some(current), ended().kind, None).err(),
            Some(Error::Stale)
        );
        quiet(r.worker(Some(old), ended().kind, None).unwrap());
        quiet(r.worker(Some(old), N::Voice(E::MultiDone), None).unwrap());
        assert_eq!(r.s.deadline(), Some((pending.deadline_ns, other)));
        assert_eq!(r.state(current), Phase::Active);
        assert_eq!(r.b.drain().count(), 0);
        r.owner = other;
        let _ = r.write(pending);
        assert_eq!(r.state(current), Phase::Ended);
    }
}

#[test]
fn anonymous_busy_can_only_retire_its_own_worker() {
    for (owner, other) in [(ONE, TWO), (TWO, ONE)] {
        let mut r = ready(other);
        let id = r.active();
        r.owner = owner;
        r.online();
        assert_eq!(r.send(E::Incoming(None)).automatic, Some(Automatic::Busy));
        let busy = token(r.req(Request::Automatic(Automatic::Busy)).unwrap());
        let _ = r.write(busy);
        r.b.drain().for_each(drop);
        let serial = Some(busy.serial);
        let ended = || N::Voice(E::Ended("declined".into()));
        assert_eq!(
            r.worker(Some(id), ended(), serial).err(),
            Some(Error::Stale)
        );
        quiet(r.worker(None, N::Voice(E::Active), serial).unwrap());
        quiet(r.worker(None, ended(), serial).unwrap());
        assert_eq!(r.worker(None, ended(), serial).err(), Some(Error::Stale));
        assert_eq!(r.s.active(&r.b), Some((other, id)));
        assert!(r.s.list(&r.b, owner).unwrap().is_empty());
        assert_eq!(r.b.drain().count(), 0);
    }
}

#[test]
fn pending_end_consumes_only_its_terminal_without_cs_fallback() {
    for owner in [ONE, TWO] {
        for terminal in [
            CallEvent::Ended("busy".into()),
            CallEvent::Fallback(Fallback::NotRegistered),
            CallEvent::Fallback(Fallback::NotFullNumber),
            CallEvent::Fallback(Fallback::IncomingCollision),
        ] {
            let mut r = ready(owner);
            let (id, dial) = r.dial();
            let release = token(r.req(R::Hangup(id)).unwrap());
            let _ = r.write(release);
            r.b.drain().for_each(drop);
            let ended = || N::Voice(E::Ended("busy".into()));
            assert_eq!(r.worker(None, ended(), None).err(), Some(Error::Stale));
            quiet(r.worker(Some(id), ended(), None).unwrap());
            quiet(r.send(E::Incoming(None)));
            quiet(r.worker(Some(id), out(dial, terminal), Some(dial)).unwrap());
            assert_eq!(r.b.drain().count(), 0);
            assert_eq!((r.state(id), r.why(id)), (Phase::Ended, Reason::Ended));
            assert!(r.s.view(&r.b, owner, id).unwrap().mm_finish.is_none());
            assert_ne!(r.incoming(), id);
        }
    }
}

#[test]
fn uncertain_hangup_then_rejection_never_writes_or_replies_twice() {
    for owner in [ONE, TWO] {
        let mut r = ready(owner);
        let (id, dial) = r.dial();
        let release = token(r.req(R::Hangup(id)).unwrap());
        assert!(matches!(r.start(release), ims::Command::Hangup));
        let u = r.finish(release, Outcome::Unknown);
        assert_eq!(u.reply.unwrap().result, Err(Error::Timeout));
        r.b.drain().for_each(drop);
        for e in [CallEvent::Active, CallEvent::Ended("busy".into())] {
            assert_eq!(
                r.worker(Some(id), out(dial, e), Some(dial)).err(),
                Some(Error::InProgress)
            );
        }
        assert_eq!(r.s.uncertain(), Some(release));
        assert!(r.s.take_ims(&r.b, release, r.now).is_err());
        assert!(r.req(R::Hangup(id)).is_err());
        assert_eq!(r.b.drain().count(), 0);
        let late = r.finish(release, Outcome::Rejected);
        assert!(late.reply.is_none() && late.intent.is_none() && late.candidate.is_none());
        assert_eq!(r.s.uncertain(), None);
        assert_eq!(r.state(id), Phase::Dialing);
        let busy = out(dial, CallEvent::Ended("busy".into()));
        let u = r.worker(Some(id), busy, Some(dial)).unwrap();
        assert_eq!(u.mm_finish.unwrap().id, id);
        assert_eq!((r.state(id), r.why(id)), (Phase::Ended, Reason::Declined));
    }
}
