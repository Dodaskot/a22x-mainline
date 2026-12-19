//! Resolve the request against the public, generation-bound roster before
//! taking a CS event boundary. A worker leg must never use the CS port.
use super::*;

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
            if matches!(op, Op::Start(_)) && roster.current != Some(*id) {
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
        return Ok(false);
    }
    Ok(matches!(op, Op::Manage { .. } | Op::SetHeld(..))
        || roster.cs_live().nth(1).is_some()
            && matches!(
                op,
                Op::Answer(_) | Op::Hangup(_) | Op::DeleteCall(_) | Op::HangupAll
            ))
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
