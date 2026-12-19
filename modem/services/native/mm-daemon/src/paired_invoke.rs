//! One D18 invocation under the selected pair. No capability survives this
//! turn or crosses into a completion. The existing peer policy owns all
//! identity, peer process and guard checks.
use super::*;
use crate::api::{Action, Command};
use a22x_telephony::Error;

#[must_use]
pub(super) struct Dispatch<'a>(Option<(&'a Message, [u64; 2])>);

impl Manager<'_> {
    pub(super) fn admit_dispatch<'a>(
        &self,
        m: &'a Message,
    ) -> std::result::Result<Dispatch<'a>, MethodErr> {
        let wrapped = m.interface().as_deref() == Some(EXT);
        if wrapped {
            // Check the MM owner, sender UID and B's paired permit with
            // both generations. A direct API grant never authorizes Invoke.
            self.authority_request(m, true)?;
        } else if !self.allowed(m, false) {
            return Err(failure("Unauthorized"));
        }
        if !wrapped || self.policy.is_none() {
            // Normal MM and the isolated transport keep their existing ABI.
            return Ok(Dispatch(None));
        }
        if cfg!(feature = "guest")
            || m.member().as_deref() != Some("Invoke")
            || m.path().as_deref() != Some(ROOT)
            || m.get_no_reply()
        {
            return Err(failure("Unauthorized"));
        }
        Ok(Dispatch(Some((m, self.generations()))))
    }
}

impl Dispatch<'_> {
    pub(super) fn verify(
        self,
        manager: &Manager<'_>,
        cmd: &Command,
    ) -> std::result::Result<(), MethodErr> {
        if let Some((request, approved)) = self.0 {
            selected(
                request,
                approved,
                manager.generations(),
                &manager.backend,
                cmd,
            )
            .map_err(|error| failure(error.mm()))?;
        }
        Ok(())
    }
}

fn selected(
    message: &Message,
    approved: [u64; 2],
    now: [u64; 2],
    backend: &Backend,
    command: &Command,
) -> std::result::Result<(), Error> {
    // Inspect only the envelope. decode_with_generation is the single decoder of the
    // input variants, including duplicate keys and type checks.
    let (parent, generation, target, method) = message
        .read4::<ObjectPath, u64, ObjectPath, &str>()
        .map_err(|_| Error::InvalidArgs)?;
    let owner = command.owner;
    if approved.contains(&0)
        || approved != now
        // The envelope and both approvals carry the public serial.
        // decode_with_generation already validated it against this exact
        // backend owner. A radio gap may separate the two serials.
        || now[owner.slot as usize] != generation
        || owner.generation == 0
        || parent != modem(owner.slot)
        || backend.line(owner.slot).owner != owner
    {
        return Err(Error::WrongState);
    }
    // An extension of the direct MM API or private lab cannot implicitly
    // become a new method in the paired version of Authority1.
    let (member, id) = match &command.action {
        Action::CreateCall(_) => ("CreateCall", None),
        Action::Start(id) => ("Start", Some(*id)),
        Action::Answer(id) => ("Accept", Some(*id)),
        Action::Hangup(id) => ("Hangup", Some(*id)),
        Action::Create(..) => ("Create", None),
        Action::Send(id) => ("Send", Some(*id)),
        Action::Initiate(_) => ("Initiate", None),
        Action::Respond(_) => ("Respond", None),
        Action::Cancel => ("Cancel", None),
        _ => return Err(Error::Unsupported),
    };
    if member != method {
        return Err(Error::InvalidArgs);
    }
    if let Some(id) = id {
        let object = backend.object(id)?;
        if object.owner != owner {
            return Err(Error::WrongState);
        }
        if target != child(id, object.state) {
            return Err(Error::InvalidArgs);
        }
    } else if target != parent {
        return Err(Error::InvalidArgs);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use a22x_telephony::{backend::SmsOptions, subscription::Selection};
    use dbus::arg::Variant;

    fn envelope(owner: Binding, target: ObjectPath, method: &str) -> Message {
        Message::new_method_call(MM, ROOT, EXT, "Invoke")
            .unwrap()
            .append3(modem(owner.slot), owner.generation, target)
            .append2(method, Vec::<Variant<String>>::new())
    }

    fn two_lines() -> Backend {
        let mut b = Backend::new(NonZeroU32::new(5).unwrap());
        for slot in Slot::ALL {
            b.update_line(Line {
                owner: Binding {
                    slot,
                    generation: 1,
                },
                state: LineState::Home,
            })
            .unwrap();
        }
        b
    }

    #[test]
    fn radio_recovery_accepts_only_the_new_public_epoch_on_the_original_backend_owner() {
        let b = two_lines();
        let mut v = super::super::authority::View::default();
        v.update([1, 1], Some(true), || 0).unwrap();
        v.update([1, 1], Some(false), || 0).unwrap();
        v.update([1, 1], Some(true), || 0).unwrap();
        let current = v.generations();
        assert_eq!(current, [2, 2]);
        for slot in Slot::ALL {
            let original = b.line(slot).owner;
            for generation in [0, 1, 2, 3, u64::MAX] {
                let public = Binding { slot, generation };
                let m = envelope(public, modem(slot), "Cancel");
                let decode = crate::api::decode_with_generation(
                    &b,
                    ROOT,
                    EXT,
                    "Invoke",
                    &m,
                    #[cfg(not(feature = "service"))]
                    false,
                    |owner, epoch| {
                        assert_eq!(owner, original);
                        v.epoch(slot as usize, owner.generation) == Some(epoch)
                    },
                );
                if generation != 2 {
                    assert!(matches!(decode, Err(Error::WrongState)));
                    continue;
                }
                let command = decode.unwrap();
                assert_eq!(command.owner, original);
                assert_eq!(selected(&m, current, current, &b, &command), Ok(()));
                for stale in [[1, 1], [1, 2], [2, 1], [0, 2], [2, 0]] {
                    assert_eq!(
                        selected(&m, stale, current, &b, &command),
                        Err(Error::WrongState)
                    );
                }
                let old = envelope(original, modem(slot), "Cancel");
                assert_eq!(
                    selected(&old, current, current, &b, &command),
                    Err(Error::WrongState)
                );
            }
        }
    }

    #[test]
    fn a_republished_modem_cannot_inherit_an_approved_request_or_a_child() {
        for slot in Slot::ALL {
            let mut backend = two_lines();
            let before = backend.line(slot).owner;
            let id = backend
                .create_sms(
                    Selection::Explicit(slot),
                    "00000001".into(),
                    "fixture".into(),
                )
                .unwrap();
            let target = child(id, backend.object(id).unwrap().state);
            let send = Command {
                owner: before,
                action: Action::Send(id),
            };
            let request = envelope(before, target.clone(), "Send");
            let initial = [1, 1];
            assert_eq!(
                selected(&request, initial, initial, &backend, &send),
                Ok(())
            );
            for (generation, state) in [
                (2, LineState::Pin),
                (3, LineState::Puk),
                (4, LineState::Home),
            ] {
                backend
                    .update_line(Line {
                        owner: Binding { slot, generation },
                        state,
                    })
                    .unwrap();
                // Even an old copy of both snapshots cannot mask a changed backend.
                assert_eq!(
                    selected(&request, initial, initial, &backend, &send),
                    Err(Error::WrongState)
                );
            }
            let after = backend.line(slot).owner;
            let mut current = initial;
            current[slot as usize] = after.generation;
            let send = Command {
                owner: after,
                action: Action::Send(id),
            };
            assert_eq!(
                selected(&request, current, current, &backend, &send),
                Err(Error::WrongState)
            );
            let reissued = envelope(after, target, "Send");
            assert_eq!(
                selected(&reissued, current, current, &backend, &send),
                Err(Error::NotFound)
            );
            let fresh = envelope(after, modem(slot), "Cancel");
            let cancel = Command {
                owner: after,
                action: Action::Cancel,
            };
            assert_eq!(
                selected(&fresh, initial, current, &backend, &cancel),
                Err(Error::WrongState)
            );
            assert_eq!(
                selected(&fresh, current, current, &backend, &cancel),
                Ok(())
            );
        }
    }

    #[test]
    fn nine_inner_actions_and_exact_objects() {
        for slot in Slot::ALL {
            let mut b = two_lines();
            let owner = b.line(slot).owner;
            let number = "00000001".to_string();
            let select = Selection::Explicit(slot);
            let sms = b
                .create_sms(select, number.clone(), "synthetic".into())
                .unwrap();
            let voice = b.create_call(select, number.clone()).unwrap();
            let sibling = if slot == Slot::One {
                Slot::Two
            } else {
                Slot::One
            };
            for (method, action, id) in [
                ("CreateCall", Action::CreateCall(number.clone()), None),
                ("Start", Action::Start(voice), Some(voice)),
                ("Accept", Action::Answer(voice), Some(voice)),
                ("Hangup", Action::Hangup(voice), Some(voice)),
                (
                    "Create",
                    Action::Create(number.clone(), "synthetic".into(), SmsOptions::default()),
                    None,
                ),
                ("Send", Action::Send(sms), Some(sms)),
                ("Initiate", Action::Initiate("*123#".into()), None),
                ("Respond", Action::Respond("1".into()), None),
                ("Cancel", Action::Cancel, None),
            ] {
                let cmd = Command { owner, action };
                let target =
                    id.map_or_else(|| modem(slot), |id| child(id, b.object(id).unwrap().state));
                let valid = envelope(owner, target.clone(), method);
                assert_eq!(selected(&valid, [1, 1], [1, 1], &b, &cmd), Ok(()));
                for fresh in [[0, 1], [1, 0], [1, 2], [2, 1]] {
                    assert_eq!(
                        selected(&valid, [1, 1], fresh, &b, &cmd),
                        Err(Error::WrongState)
                    );
                }
                for invalid in [
                    envelope(owner, modem(sibling), method),
                    envelope(owner, target, "Delete"),
                ] {
                    assert_eq!(
                        selected(&invalid, [1, 1], [1, 1], &b, &cmd),
                        Err(Error::InvalidArgs)
                    );
                }
            }
        }
    }

    #[test]
    fn extensions_and_other_line_cannot_cross_the_paired_gate() {
        let mut b = two_lines();
        let owner = b.line(Slot::One).owner;
        let id = b
            .create_call(Selection::Explicit(Slot::Two), "00000001".into())
            .unwrap();
        let target = child(id, b.object(id).unwrap().state);
        let m = envelope(owner, target, "Start");
        let run = |action| selected(&m, [1, 1], [1, 1], &b, &Command { owner, action });
        assert_eq!(run(Action::Start(id)), Err(Error::WrongState));
        for action in [
            Action::HangupAll,
            Action::Delete(id),
            Action::SetHeld(id, true),
            Action::Manage { release: true },
            Action::SendDtmf(id, "1".into()),
            Action::DeleteCall(id),
            #[cfg(not(feature = "service"))]
            Action::Switch {
                active: id,
                waiting: id,
                release: false,
            },
        ] {
            assert_eq!(run(action), Err(Error::Unsupported));
        }
    }
}
