//! Resolve the request against the public, generation-bound roster before
//! taking a CS event boundary. A worker leg must never use the CS port.
use super::*;

// Legacy D18 can reinterpret Replace as Accept when the active peer
// disappears. The MM action promises to release one specific live peer.
// Check again immediately before handing the prepared pair to the worker.
fn require_active_peer(
    voice: &calls::Service,
    backend: &Backend,
    roster: calls::CurrentCalls,
) -> Result<()> {
    if !roster.multiple()
        || voice.closing()
        || !voice
            .active(backend)
            .is_some_and(|(owner, id)| owner == roster.binding && roster.is_ims_call(id))
    {
        return Err(Error::WrongState);
    }
    Ok(())
}

pub(super) fn check_ims_replace(
    voice: &calls::Service,
    backend: &Backend,
    token: calls::Token,
) -> Result<()> {
    if matches!(
        token.operation,
        calls::Operation::Multi {
            action: calls::ims::client::MultiAction::Replace,
            ..
        }
    ) {
        require_active_peer(voice, backend, voice.current_calls(backend, token.binding)?)?;
    }
    Ok(())
}

pub(super) fn needs_cs_cut(
    voice: &calls::Service,
    backend: &Backend,
    owner: Binding,
    op: &Op,
    wrapped: bool,
) -> Result<bool> {
    let roster = voice.current_calls(backend, owner)?;
    let target = match op {
        Op::Start(id)
        | Op::Answer(id)
        | Op::Hangup(id)
        | Op::DeleteCall(id)
        | Op::Join(id)
        | Op::SetHeld(id, _) => {
            if voice.voice_lane(backend, *id)? != owner {
                return Err(Error::WrongState);
            }
            if !roster.contains(*id) {
                // Ended calls still support Delete and an idempotent Hangup.
                // Neither may inspect or operate on a newer pair of legs.
                return match op {
                    Op::DeleteCall(_) | Op::Hangup(_) => Ok(false),
                    _ => Err(Error::WrongState),
                };
            }
            if matches!(op, Op::Start(_))
                && roster.current != Some(*id)
                && !voice.is_added_draft(owner, *id)
            {
                return Err(Error::WrongState);
            }
            Some(*id)
        }
        Op::HangupAll | Op::Manage { .. } => roster.current,
        _ => return Ok(false),
    };
    if wrapped
        && roster.multiple()
        && matches!(
            op,
            Op::Answer(_) | Op::Hangup(_) | Op::DeleteCall(_) | Op::HangupAll
        )
    {
        // The legacy authority envelope names at most one call.
        return Err(Error::Unsupported);
    }
    if target.is_some_and(|id| roster.is_ims_call(id)) {
        if roster.cs_live().next().is_some() {
            return Err(Error::WrongState);
        }
        if matches!(op, Op::Manage { release: true }) {
            require_active_peer(voice, backend, roster)?;
        }
        return Ok(false);
    }
    Ok(
        matches!(op, Op::Manage { .. } | Op::Join(_) | Op::SetHeld(..))
            || roster.cs_live().nth(1).is_some()
                && matches!(
                    op,
                    Op::Answer(_) | Op::Hangup(_) | Op::DeleteCall(_) | Op::HangupAll
                ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use a22x_telephony::{
        backend::Reason,
        subscription::{Line, LineState, Slot},
    };
    use std::num::NonZeroU32;

    const ONE: Binding = Binding {
        slot: Slot::One,
        generation: 2,
    };
    const TWO: Binding = Binding {
        slot: Slot::Two,
        generation: 3,
    };

    fn ready() -> (Backend, calls::Service) {
        let mut b = Backend::new(NonZeroU32::new(1).unwrap());
        let mut voice = calls::Service::new(true, false);
        voice.set_gate(calls::Gate {
            owns_bus_name: true,
            present: true,
            local_audio_ready: true,
            sec_floor: Some(1),
            ..Default::default()
        });
        for owner in [ONE, TWO] {
            b.update_line(Line {
                owner,
                state: LineState::Home,
            })
            .unwrap();
            voice.seed(owner, 0).unwrap();
            voice.registration(owner, true, false, false).unwrap();
        }
        (b, voice)
    }

    #[test]
    fn cs_cut_is_bound_to_the_exact_public_pair() {
        for (owner, other) in [(ONE, TWO), (TWO, ONE)] {
            let (mut b, mut voice) = ready();
            let old = b.incoming(owner, 1, "0001".into(), None).unwrap();
            b.call_observed(owner, old, CallState::Ended, Reason::Ended)
                .unwrap();
            let first = b.incoming(owner, 2, "0001".into(), None).unwrap();
            b.call_observed(owner, first, CallState::Active, Reason::Accepted)
                .unwrap();
            let second = b.incoming_waiting(owner, 3, "0002".into()).unwrap();
            for op in [
                Op::Answer(second),
                Op::Hangup(first),
                Op::DeleteCall(second),
                Op::HangupAll,
            ] {
                assert_eq!(needs_cs_cut(&voice, &b, owner, &op, false), Ok(true));
                assert_eq!(
                    needs_cs_cut(&voice, &b, owner, &op, true),
                    Err(Error::Unsupported)
                );
            }
            assert_eq!(
                needs_cs_cut(&voice, &b, other, &Op::HangupAll, false),
                Ok(false)
            );
            assert_eq!(
                needs_cs_cut(&voice, &b, other, &Op::Answer(second), false),
                Err(Error::WrongState)
            );
            for op in [Op::Hangup(old), Op::DeleteCall(old)] {
                assert_eq!(needs_cs_cut(&voice, &b, owner, &op, true), Ok(false));
            }
            assert_eq!(
                needs_cs_cut(&voice, &b, owner, &Op::Start(old), false),
                Err(Error::WrongState)
            );
            assert_eq!(voice.interrupt(owner), None);
            assert_eq!(
                needs_cs_cut(&voice, &b, owner, &Op::Answer(second), false),
                Err(Error::Stale)
            );
        }
    }

    #[test]
    fn terminal_frames_retire_pending_probes_without_displacing_a_new_caller() {
        for owner in [ONE, TWO] {
            for deferred in [false, true] {
                let (mut b, service) = ready();
                let mut work = Work::new(None);
                work.voice = service;
                let mut frame = |work: &mut Work, sequence, bytes: &[u8]| {
                    let row = voice::wire::Frame::new(sequence, bytes).unwrap();
                    let event = calls::Event::Cs(voice::Event::Frame(row));
                    let u = work.voice.observe(&mut b, owner, sequence, event).unwrap();
                    work.voice_update(u).unwrap();
                };
                frame(&mut work, 1, &[2, 2, 3]);
                let old = work.inventory.as_ref().unwrap().token;
                let delayed = deferred.then(|| work.inventory.take().unwrap());
                frame(&mut work, 2, &[2, 5, 3, 0, 0, 7, 4]);
                assert!(work.inventory.is_none());
                frame(&mut work, 3, &[2, 2, 3]);
                let current = work.inventory.as_ref().unwrap().token;
                assert_ne!(old, current);
                if let Some(read) = delayed {
                    work.voice_update(calls::Update {
                        intent: Some(calls::Intent::Cs(voice::Intent::Read(read))),
                        ..Default::default()
                    })
                    .unwrap();
                }
                let read = work.inventory.as_ref().unwrap();
                assert_eq!((read.binding, read.token), (owner, current));
                assert!(work.voice.cs().read_deadline(read).is_some());
            }
        }
    }

    #[test]
    fn a_confirmed_worker_dialog_does_not_take_a_cs_boundary() {
        for owner in [ONE, TWO] {
            let (mut b, mut voice) = ready();
            let notice = |kind| calls::ims::Notice {
                binding: owner,
                serial: None,
                operation: None,
                kind,
            };
            for event in [EventKind::Ready, EventKind::Registered] {
                let n = notice(NoticeKind::Publish(event));
                let _ = voice
                    .observe(&mut b, owner, 1, calls::Event::Ims(&n))
                    .unwrap();
            }
            voice.registration(owner, true, true, true).unwrap();
            let n = notice(NoticeKind::Voice(EventKind::Incoming(None)));
            let u = voice
                .observe(&mut b, owner, 1, calls::Event::Ims(&n))
                .unwrap();
            let id = u.announce[0].unwrap();
            for op in [
                Op::SetHeld(id, true),
                Op::Manage { release: false },
                Op::Answer(id),
                Op::Hangup(id),
            ] {
                assert_eq!(needs_cs_cut(&voice, &b, owner, &op, false), Ok(false));
            }
        }
    }
}

#[cfg(test)]
mod replace_tests {
    use super::*;
    use crate::voice_fixture::{token, LegState, Rig, A, B, ONE, R, TWO};
    use calls::ims::client::MultiAction;

    fn replace(r: &Rig) -> Result<bool> {
        needs_cs_cut(&r.s, &r.b, r.owner, &Op::Manage { release: true }, false)
    }

    #[test]
    fn replace_needs_an_active_peer_but_accept_still_targets_the_waiter() {
        for owner in [ONE, TWO] {
            for held in [false, true] {
                let mut r = Rig::new(owner, true);
                let first = r.group();
                if held {
                    let t = token(r.req(R::SetHeld(first, true)).unwrap());
                    let _ = r.write(t);
                    let _ = r.leg(A, LegState::Held, Some("manual"));
                }
                let waiting = r.waiting();
                if !held {
                    let _ = r.leg(A, LegState::Ended, None);
                }
                let survivor = if held {
                    CallState::Held
                } else {
                    CallState::Ended
                };
                assert_eq!(r.state(first), survivor);
                assert_eq!(r.s.active(&r.b), None);
                assert_eq!(r.state(waiting), CallState::Waiting);
                r.b.drain().for_each(drop);
                assert_eq!(replace(&r), Err(Error::WrongState));
                assert!(!r.s.action_pending(waiting));
                assert_eq!(r.b.drain().count(), 0);

                assert_eq!(
                    needs_cs_cut(&r.s, &r.b, owner, &Op::Answer(waiting), false),
                    Ok(false)
                );
                let t = token(r.req(R::Answer(waiting)).unwrap());
                assert_eq!(
                    t.operation,
                    calls::Operation::Multi {
                        key: B,
                        action: MultiAction::Accept
                    }
                );
                let _ = r.write(t);
                assert_eq!(r.state(waiting), CallState::Waiting);
                let _ = r.leg(B, LegState::Active, None);
                assert_eq!(r.s.active(&r.b), Some((owner, waiting)));
                assert_eq!(r.state(first), survivor);
            }
        }
    }

    #[test]
    fn replace_cannot_release_a_hidden_or_retiring_peer() {
        for owner in [ONE, TWO] {
            for hide in [false, true] {
                let mut r = Rig::new(owner, true);
                let first = r.group();
                let waiting = r.waiting();
                assert_eq!(replace(&r), Ok(false));
                let drop = token(
                    r.req(if hide {
                        R::Delete(first)
                    } else {
                        R::Hangup(first)
                    })
                    .unwrap(),
                );
                let _ = r.write(drop);
                assert_eq!(replace(&r), Err(Error::WrongState));
                assert_eq!(r.state(waiting), CallState::Waiting);
            }
        }
    }

    #[test]
    fn a_hold_between_admission_and_dispatch_revokes_replace_without_changing_ids() {
        for owner in [ONE, TWO] {
            let mut r = Rig::new(owner, true);
            let first = r.group();
            let waiting = r.waiting();
            assert_eq!(replace(&r), Ok(false));
            let t = token(r.req(R::HangupAndAccept).unwrap());
            assert_eq!(check_ims_replace(&r.s, &r.b, t), Ok(()));
            let _ = r.leg(A, LegState::Held, Some("manual"));
            assert_eq!(check_ims_replace(&r.s, &r.b, t), Err(Error::WrongState));
            let _ = r.finish(t, Outcome::Rejected);
            assert_eq!(r.state(first), CallState::Held);
            assert_eq!(r.state(waiting), CallState::Waiting);
            assert!(!r.s.action_pending(waiting));
        }
    }

    #[test]
    fn replace_still_needs_both_worker_transitions_in_either_order_of_calls() {
        for owner in [ONE, TWO] {
            for swap in [false, true] {
                let mut r = Rig::new(owner, true);
                let first = r.group();
                let waiting = r.waiting();
                let (active, other, old, target) = if swap {
                    let t = token(r.req(R::Answer(waiting)).unwrap());
                    let _ = r.write(t);
                    let _ = r.leg(A, LegState::Held, None);
                    let _ = r.leg(B, LegState::Active, None);
                    (waiting, first, B, A)
                } else {
                    (first, waiting, A, B)
                };
                assert_eq!(replace(&r), Ok(false));
                let t = token(r.req(R::HangupAndAccept).unwrap());
                assert_eq!(
                    t.operation,
                    calls::Operation::Multi {
                        key: target,
                        action: MultiAction::Replace
                    }
                );
                let _ = r.write(t);
                assert_eq!(r.s.active(&r.b), Some((owner, active)));
                let _ = r.leg(old, LegState::Ended, None);
                assert_eq!(r.s.active(&r.b), None);
                let _ = r.leg(target, LegState::Active, None);
                assert_eq!(r.state(active), CallState::Ended);
                assert_eq!(r.s.active(&r.b), Some((owner, other)));
            }
        }
    }
}
