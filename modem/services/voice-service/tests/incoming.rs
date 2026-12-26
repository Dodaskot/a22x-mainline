//! No bus, external signalling, or device. Both bindings use synthetic events.
mod support;
use a22x_telephony::backend::{Change, Direction};
use ims::client::Fallback;
use support::*;

const EPOCH: u64 = 79;
fn ready(owner: Binding) -> Rig {
    let mut r = Rig::new(owner, false);
    r.epoch = Some(EPOCH);
    r.online();
    r
}

fn notice(binding: Binding, kind: E) -> ims::Notice {
    ims::Notice {
        binding,
        serial: None,
        operation: None,
        kind: N::Voice(kind),
    }
}

fn fallback(r: &mut Rig, reason: Fallback) -> Candidate {
    let (id, serial) = r.dial();
    let proposal = r
        .out(serial, CallEvent::Fallback(reason))
        .candidate
        .unwrap();
    assert_eq!(
        (proposal.binding, proposal.id, proposal.serial),
        (r.owner, id, serial)
    );
    assert_eq!(r.state(id), Phase::Dialing);
    proposal
}

fn reserve(r: &mut Rig, candidate: Candidate) -> Token {
    token(
        r.req(Request::Fallback {
            candidate,
            allowed: true,
        })
        .unwrap(),
    )
}

#[test]
fn ordinary_unattempted_draft_yields_to_an_incoming_call_only_on_its_line() {
    for (line, peer) in [(ONE, TWO), (TWO, ONE)] {
        for number in [None, Some("0008")] {
            let mut r = ready(line);
            let draft = r.draft();
            assert!(!r.s.pending(draft) && !r.s.action_pending(draft));
            r.b.drain().for_each(drop);
            let mut u = r.send(E::Incoming(number.map(str::to_owned)));
            assert!(
                u.intent.is_none() && u.reply.is_none() && u.automatic.is_none() && u.audio_changed
            );
            let id =
                r.s.take_worker_announcement(&r.b, line, EPOCH, &mut u)
                    .unwrap()
                    .unwrap();
            assert_eq!(
                r.s.take_worker_announcement(&r.b, line, EPOCH, &mut u),
                Ok(None)
            );
            assert_ne!(id, draft);
            assert_eq!(r.b.object(id).unwrap().number, number.unwrap_or(""));
            assert_eq!(
                r.b.drain().collect::<Vec<_>>(),
                [
                    Change::State {
                        id: draft,
                        owner: line,
                        old: State::Call(Phase::Draft, Reason::None),
                        new: State::Call(Phase::Ended, Reason::Failed)
                    },
                    Change::Added {
                        id,
                        owner: line,
                        direction: Direction::Incoming,
                        state: State::Call(Phase::Incoming, Reason::Incoming)
                    }
                ]
            );
            assert_eq!(r.s.list(&r.b, line).unwrap(), [draft, id]);
            assert!(r.s.list(&r.b, peer).unwrap().is_empty());
            assert_eq!(r.s.current_call(&r.b, line), Ok(Some(id)));
            assert_eq!(r.req(R::Start(draft)).err(), Some(Error::WrongState));
            assert!(r.req(R::Delete(draft)).unwrap().intent.is_none());
            let a = token(r.req(R::Answer(id)).unwrap());
            assert!(matches!(r.start(a), ims::Command::Answer));
            let _ = r.finish(a, Outcome::Confirmed);
            let _ = r
                .worker(Some(id), N::Voice(E::Active), Some(a.serial))
                .unwrap();
            let h = token(r.req(R::Hangup(id)).unwrap());
            assert!(matches!(r.start(h), ims::Command::Hangup));
            let _ = r.finish(h, Outcome::Confirmed);
            let _ = r
                .worker(Some(id), N::Voice(E::Ended("local".into())), Some(h.serial))
                .unwrap();
            assert!(r.req(R::Delete(id)).unwrap().intent.is_none());
            assert!(r.s.shared_calls(&r.b).is_empty());
            assert_ne!(r.draft(), draft);
            println!(
                "DRAFT|{:?}|{}|Failed|Incoming|Active|Ended|Removed",
                line.slot,
                if number.is_some() {
                    "number"
                } else {
                    "withheld"
                }
            );
        }
    }
}

#[test]
fn foreign_blocked_claimed_or_uncertain_draft_must_not_be_released() {
    use a22x_telephony::backend::{Action, Start};
    for (line, peer) in [(ONE, TWO), (TWO, ONE)] {
        for stage in [
            "peer",
            "blocked",
            "tagged",
            "claimed",
            "uncertain",
            "ims",
            "unregistered",
        ] {
            let mut r = ready(line);
            let draft = r.draft();
            let mut serial = None;
            match stage {
                // An untouched draft of the other line yields, see
                // draft_yields.rs. A claimed one is not released.
                "peer" => {
                    let Start::Submit(_) = r.b.begin(draft, Action::Start, r.now).unwrap() else {
                        panic!()
                    };
                    r.owner = peer;
                    r.online();
                }
                "blocked" => r.s.set_gate(Gate {
                    blocked: true,
                    ..gate()
                }),
                "tagged" => serial = Some(999),
                "unregistered" => r.s.registration(line, true, false, false).unwrap(),
                "claimed" | "uncertain" => {
                    let Start::Submit(t) = r.b.begin(draft, Action::Start, r.now).unwrap() else {
                        panic!()
                    };
                    if stage == "uncertain" {
                        assert_eq!(r.b.finish(t, Outcome::Unknown, r.now), Err(Error::Timeout));
                    }
                }
                "ims" => {
                    let t = token(r.req(R::Start(draft)).unwrap());
                    assert!(matches!(r.start(t), ims::Command::Dial(_)));
                    let _ = r.finish(t, Outcome::Unknown);
                }
                _ => panic!(),
            }
            r.b.drain().for_each(drop);
            let before = r.b.unresolved();
            let previous = r.state(draft);
            let u = r.worker(None, N::Voice(E::Incoming(None)), serial).unwrap();
            assert!(u.announce.iter().all(Option::is_none));
            assert!(u.intent.is_none() && u.reply.is_none());
            assert_eq!(u.automatic, (stage != "ims").then_some(Automatic::Busy));
            assert_eq!(r.s.shared_calls(&r.b), [draft]);
            assert_eq!(r.b.unresolved(), before);
            assert_eq!(r.state(draft), previous);
            assert_eq!(r.b.drain().count(), 0);
            if before.is_some() {
                assert!(r.req(R::Start(draft)).is_err());
            }
        }
    }
}

#[test]
fn incoming_retires_only_unissued_preinvite_proposals_on_its_line() {
    for line in [ONE, TWO] {
        for reason in [
            Fallback::IncomingCollision,
            Fallback::NotFullNumber,
            Fallback::NotRegistered,
        ] {
            for prepared in [false, true] {
                let mut r = ready(line);
                let candidate = fallback(&mut r, reason);
                let prior = prepared.then(|| reserve(&mut r, candidate));
                r.b.drain().for_each(drop);
                let n = notice(line, E::Incoming(Some("+555".into())));
                let target = r.s.incoming_target(line, EPOCH, &n).unwrap();
                assert!(target.is_none());
                let mut u =
                    r.s.observe_worker(&mut r.b, line, r.now, EPOCH, target, &n)
                        .unwrap();
                assert!(u.intent.is_none() && u.automatic.is_none() && u.audio_changed);
                let id =
                    r.s.take_worker_announcement(&r.b, line, EPOCH, &mut u)
                        .unwrap()
                        .unwrap();
                assert_ne!(id, candidate.id);
                assert_eq!(
                    r.s.take_worker_announcement(&r.b, line, EPOCH, &mut u),
                    Ok(None)
                );
                assert_eq!(
                    r.b.drain().collect::<Vec<_>>(),
                    [
                        Change::State {
                            id: candidate.id,
                            owner: line,
                            old: State::Call(Phase::Dialing, Reason::Started),
                            new: State::Call(Phase::Ended, Reason::Failed)
                        },
                        Change::Added {
                            id,
                            owner: line,
                            direction: Direction::Incoming,
                            state: State::Call(Phase::Incoming, Reason::Incoming)
                        }
                    ]
                );
                assert_eq!(r.s.current_call(&r.b, line).unwrap(), Some(id));
                assert_eq!(
                    u.reply,
                    prior.map(|t| cs::Reply {
                        binding: line,
                        serial: t.serial,
                        result: Err(Error::Aborted)
                    })
                );
                if let Some(t) = prior {
                    assert_eq!(r.s.take_fallback(&r.b, t, r.now).err(), Some(Error::Stale));
                    assert_eq!(
                        r.event(Event::Handoff {
                            token: t,
                            outcome: Outcome::Confirmed
                        })
                        .err(),
                        Some(Error::Stale)
                    );
                }
                assert_eq!(
                    r.req(Request::Fallback {
                        candidate,
                        allowed: true
                    })
                    .err(),
                    Some(Error::Stale)
                );
                assert!(r.req(R::Start(candidate.id)).is_err());
                let answer = token(r.req(R::Answer(id)).unwrap());
                assert!(matches!(r.start(answer), ims::Command::Answer));
                let _ = r.finish(answer, Outcome::Confirmed);
                let active = notice(line, E::Active);
                assert_eq!(r.s.incoming_target(line, EPOCH, &active), Ok(Some(id)));
                let _ = r
                    .worker(Some(id), N::Voice(E::Active), Some(answer.serial))
                    .unwrap();
                assert_eq!(r.s.active(&r.b), Some((line, id)));
                assert!(!r.s.action_pending(id));
            }
        }
    }
}

#[test]
fn after_the_cs_handoff_an_incoming_dialog_cannot_replace_the_call() {
    for line in [ONE, TWO] {
        for completion in [None, Some(Outcome::Unknown), Some(Outcome::Confirmed)] {
            let mut r = ready(line);
            let candidate = fallback(&mut r, Fallback::IncomingCollision);
            let t = reserve(&mut r, candidate);
            assert_eq!(r.s.take_fallback(&r.b, t, r.now), Ok("+5555"));
            if let Some(outcome) = completion {
                let _ = r.finish(t, outcome);
            }
            let u = r.send(E::Incoming(Some("+555".into())));
            assert_eq!(u.automatic, Some(Automatic::Busy));
            assert_eq!(u.announce, [None, None]);
            assert_eq!(r.s.list(&r.b, line).unwrap(), vec![candidate.id]);
            assert_eq!(r.state(candidate.id), Phase::Dialing);
            assert_eq!(r.s.take_fallback(&r.b, t, r.now).err(), Some(Error::Stale));
            assert_eq!(
                r.req(Request::Fallback {
                    candidate,
                    allowed: true
                })
                .err(),
                Some(Error::Stale)
            );
            assert!(r.send(E::Incoming(None)).automatic.is_none());
            if completion != Some(Outcome::Confirmed) {
                assert_eq!(
                    r.req(Request::Automatic(Automatic::Busy)).err(),
                    Some(Error::InProgress)
                );
            } else {
                let busy = token(r.req(Request::Automatic(Automatic::Busy)).unwrap());
                assert!(matches!(r.start(busy), ims::Command::Busy));
                assert!(r.send(E::Incoming(None)).automatic.is_none());
                let _ = r.finish(busy, Outcome::Confirmed);
                assert!(r.req(Request::Automatic(Automatic::Busy)).is_err());
            }
        }
    }
}

#[test]
fn other_lane_and_blocked_or_superseded_worker_cannot_revoke_a_proposal() {
    for (line, peer) in [(ONE, TWO), (TWO, ONE)] {
        for stage in ["peer", "blocked", "old", "tagged"] {
            let mut r = ready(line);
            let c = fallback(&mut r, Fallback::IncomingCollision);
            if stage == "peer" {
                r.owner = peer;
                r.online();
            } else if stage == "blocked" {
                r.s.set_gate(Gate {
                    blocked: true,
                    ..gate()
                });
            }
            let mut n = notice(r.owner, E::Incoming(None));
            if stage == "tagged" {
                n.serial = Some(c.serial);
            }
            let epoch = if stage == "old" { EPOCH - 1 } else { EPOCH };
            let result =
                r.s.observe_worker(&mut r.b, r.owner, r.now, epoch, None, &n);
            if stage == "old" {
                assert_eq!(result.err(), Some(Error::Stale));
            } else {
                let u = result.unwrap();
                assert_eq!(u.automatic, Some(Automatic::Busy));
                assert_eq!(u.announce, [None, None]);
            }
            assert_eq!(r.s.shared_calls(&r.b), [c.id]);
            assert_eq!(r.state(c.id), Phase::Dialing);
        }
    }
}

#[test]
fn late_active_or_queued_call_added_cannot_attach_to_a_replacement() {
    for (line, peer) in [(ONE, TWO), (TWO, ONE)] {
        let mut r = ready(line);
        let mut first = r.send(E::Incoming(None));
        let id = first.announce[0].unwrap();
        let active = notice(line, E::Active);
        let target = r.s.incoming_target(line, EPOCH, &active).unwrap();
        assert_eq!(target, Some(id));
        assert_eq!(
            r.s.observe_worker(&mut r.b, line, r.now, EPOCH, None, &active)
                .err(),
            Some(Error::Stale)
        );
        assert_eq!(r.s.incoming_target(peer, EPOCH, &active), Err(Error::Stale));
        assert_eq!(
            r.s.incoming_target(line, EPOCH + 1, &active),
            Err(Error::Stale)
        );
        assert_eq!(
            r.s.take_worker_announcement(&r.b, line, EPOCH + 1, &mut first),
            Err(Error::Stale)
        );
        assert_eq!(
            r.s.take_worker_announcement(&r.b, peer, EPOCH, &mut first),
            Err(Error::Stale)
        );
        let _ = r
            .worker(target, N::Voice(E::Ended("remote".into())), None)
            .unwrap();
        let mut next = r.send(E::Incoming(Some("+555".into())));
        let replacement = next.announce[0].unwrap();
        assert_ne!(replacement, id);
        assert_eq!(
            r.s.take_worker_announcement(&r.b, line, EPOCH, &mut first),
            Err(Error::Stale)
        );
        assert_eq!(
            r.s.observe_worker(&mut r.b, line, r.now, EPOCH, target, &active)
                .err(),
            Some(Error::Stale)
        );
        assert_eq!(r.state(replacement), Phase::Incoming);
        let _ = r.s.interrupt(line);
        assert_eq!(
            r.s.take_worker_announcement(&r.b, line, EPOCH, &mut next),
            Err(Error::Stale)
        );
    }
}

#[test]
fn the_forwarding_mark_belongs_to_one_call_and_never_to_its_number() {
    for (line, peer) in [(ONE, TWO), (TWO, ONE)] {
        for (text, number, forwarded) in [
            (Some("0008"), "0008", false),
            (Some("0008;forwarded"), "0008", true),
            (Some(";forwarded"), "", true),
            (None, "", false),
        ] {
            let mut r = ready(line);
            let u = r.send(E::Incoming(text.map(str::to_owned)));
            let id = u.announce[0].unwrap();
            assert_eq!(u.forwarded, forwarded.then_some(id));
            assert_eq!(r.b.object(id).unwrap().number, number);
            assert!(r.s.list(&r.b, peer).unwrap().is_empty());
            // A second caller of this worker is refused and marks nothing.
            let next = r.send(E::Incoming(Some("0009;forwarded".into())));
            assert_eq!(next.forwarded, None);
        }
    }
}
