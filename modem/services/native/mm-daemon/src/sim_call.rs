//! Direct MM SIM methods are present in the standard introspection table.
//! The selected profile has no SIM credential transport. After the common
//! signature check, consult only the method, path and published evidence.
//! Never read an argument, allocate a pending operation or infer success
//! from a later READY observation.
use super::{failure, sim, Binding, Line, LineState, Manager, Message, MethodErr, Radio, Slot};
use crate::source::Witness;
use a22x_profile_native::Status;

// MM line generations and card events are independent counters. A lock
// code alone cannot establish either the slot or the type of prompt.
fn evidence(slot: Slot, line: Line, radio: Radio) -> Option<(Binding, Radio)> {
    let owner = line.owner;
    if owner.slot != slot || matches!(owner.generation, 0 | u64::MAX) || line.state != radio.status
    {
        return None;
    }
    let current = match (slot, radio.owner) {
        (Slot::One, Witness::Primary(event)) => !matches!(event, 0 | u32::MAX),
        (Slot::Two, Witness::Secondary(g)) => {
            g.serial != 0
                && !matches!(g.card.run_ns, 0 | u64::MAX)
                && g.card.epoch != 0
                && g.card.card_event >= g.card.epoch
                && g.card.card_event != u64::MAX
        }
        _ => false,
    };
    current.then_some((owner, radio))
}

fn primary_lock(radio: Radio) -> Option<u32> {
    match (radio.card, radio.status, radio.unlock) {
        (Status::Pin, LineState::Pin, 2) | (Status::Puk, LineState::Puk, 4) => Some(radio.unlock),
        _ => None,
    }
}

fn refuse(
    path: &str,
    method: &str,
    selected: bool,
    permitted: impl FnOnce() -> bool,
    current: impl FnOnce() -> bool,
    primary_lock: impl FnOnce() -> Option<u32>,
    secondary_refusal: impl FnOnce() -> MethodErr,
) -> MethodErr {
    // The passive reader has no admission and never queries a sender.
    if !selected {
        return failure("Unsupported");
    }
    if !permitted() {
        return failure("Unauthorized");
    }
    if !current() {
        return failure("WrongState");
    }
    if path == &*sim(Slot::Two) {
        // The secondary line has no direct route to the primary handler.
        return match method {
            "SendPin" | "EnablePin" => secondary_refusal(),
            _ => failure("Unsupported"),
        };
    }
    if path != &*sim(Slot::One) {
        return failure("WrongState");
    }
    let expected = match method {
        "SendPin" => 2,
        "SendPuk" => 4,
        _ => return failure("Unsupported"),
    };
    if primary_lock() != Some(expected) {
        return failure("WrongState");
    }
    // The requested lock is present. That is not an unlock permission.
    failure("Unsupported")
}

impl Manager<'_> {
    pub(super) fn sim_evidence(&self, slot: Slot) -> Option<(Binding, Radio)> {
        evidence(slot, self.backend.line(slot), self.published_radio(slot)?)
    }

    #[cfg(any(not(feature = "service"), feature = "guest"))]
    fn secondary_refusal(&self, _method: &str) -> MethodErr {
        failure("Unsupported")
    }

    pub(super) fn sim_call(&self, request: &Message, path: &str, method: &str) -> MethodErr {
        refuse(
            path,
            method,
            self.policy.is_some(),
            || {
                self.allowed(request, false)
                    && self
                        .policy
                        .is_some_and(|p| p.permit_write(self.connection, None))
            },
            || self.owns_mm(),
            || primary_lock(self.sim_evidence(Slot::One)?.1),
            || self.secondary_refusal(method),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::{methods, modem, validate_with, MM, SIM};
    use dbus::MessageType;

    fn error(error: MethodErr, code: &str) {
        assert_eq!(&**error.errorname(), format!("{MM}.Error.Core.{code}"));
        assert_eq!(error.description(), "operation refused");
    }

    #[test]
    fn only_a_current_primary_prompt_reaches_the_unsupported_boundary() {
        let owner = Binding {
            slot: Slot::One,
            generation: 7,
        };
        for (method, card, state, unlock) in [
            ("SendPin", Status::Pin, LineState::Pin, 2),
            ("SendPuk", Status::Puk, LineState::Puk, 4),
        ] {
            let line = Line { owner, state };
            let current = Radio {
                owner: Witness::Primary(3),
                card,
                status: state,
                unlock,
                registration: 4,
                access: 0,
                packet: 0,
                packet_code: None,
                packet_act: None,
                circuit: false,
                quality: (0, false),
                modem_state: None,
            };
            let check = |line, radio| {
                refuse(
                    &sim(Slot::One),
                    method,
                    true,
                    || true,
                    || true,
                    || primary_lock(evidence(Slot::One, line, radio)?.1),
                    || panic!(),
                )
            };
            error(check(line, current), "Unsupported");
            for change in 0..4 {
                let mut stale = line;
                match change {
                    0 => stale.owner.generation = 0,
                    1 => stale.owner.generation = u64::MAX,
                    2 => stale.owner.slot = Slot::Two,
                    _ => stale.state = LineState::Searching,
                }
                error(check(stale, current), "WrongState");
            }
            for stale in [
                Radio {
                    owner: Witness::Primary(0),
                    ..current
                },
                Radio {
                    owner: Witness::Primary(u32::MAX),
                    ..current
                },
                Radio {
                    card: Status::Locked,
                    ..current
                },
                Radio {
                    card: Status::Blocked,
                    ..current
                },
                Radio {
                    unlock: 0,
                    ..current
                },
            ] {
                error(check(line, stale), "WrongState");
            }
        }
    }

    #[test]
    fn no_profile_no_rights_and_lost_owner_never_query_a_lock() {
        for slot in Slot::ALL {
            for method in ["SendPin", "SendPuk", "ChangePin", "EnablePin"] {
                let path = sim(slot);
                error(
                    refuse(
                        &path,
                        method,
                        false,
                        || panic!(),
                        || panic!(),
                        || panic!(),
                        || panic!(),
                    ),
                    "Unsupported",
                );
                error(
                    refuse(
                        &path,
                        method,
                        true,
                        || false,
                        || panic!(),
                        || panic!(),
                        || panic!(),
                    ),
                    "Unauthorized",
                );
                error(
                    refuse(
                        &path,
                        method,
                        true,
                        || true,
                        || false,
                        || panic!(),
                        || panic!(),
                    ),
                    "WrongState",
                );
                error(
                    refuse(
                        &modem(slot),
                        method,
                        true,
                        || true,
                        || true,
                        || panic!(),
                        || panic!(),
                    ),
                    "WrongState",
                );
            }
        }
    }

    #[test]
    fn only_secondary_methods_with_a_state_guard_reach_the_secondary_refusal() {
        for (method, expected) in [
            ("SendPin", "WrongState"),
            ("EnablePin", "WrongState"),
            ("SendPuk", "Unsupported"),
            ("ChangePin", "Unsupported"),
        ] {
            let denied = refuse(
                &sim(Slot::Two),
                method,
                true,
                || true,
                || true,
                || panic!(),
                || failure("WrongState"),
            );
            error(denied, expected);
        }
    }

    #[test]
    fn signature_checked_without_values_then_exactly_one_local_error() {
        for slot in Slot::ALL {
            for method in ["SendPin", "SendPuk", "ChangePin", "EnablePin"] {
                let path = sim(slot);
                let blank = || Message::new_method_call(MM, path.clone(), SIM, method).unwrap();
                for bad in [blank(), blank().append1(false)] {
                    let invalid = validate_with(&bad, SIM, method, methods).unwrap_err();
                    assert_eq!(
                        &**invalid.errorname(),
                        "org.freedesktop.DBus.Error.InvalidArgs"
                    );
                }
                // Empty placeholders test the schema only. No sample codes.
                let mut m = match method {
                    "SendPin" => blank().append1(""),
                    "EnablePin" => blank().append2("", false),
                    _ => blank().append2("", ""),
                };
                m.set_serial(18);
                validate_with(&m, SIM, method, methods).unwrap();
                for lock in [None, Some(0), Some(1), Some(2), Some(4)] {
                    let expected = match (slot, method) {
                        (Slot::One, "SendPin") if lock != Some(2) => "WrongState",
                        (Slot::One, "SendPuk") if lock != Some(4) => "WrongState",
                        _ => "Unsupported",
                    };
                    let denied = refuse(
                        &path,
                        method,
                        true,
                        || true,
                        || true,
                        || {
                            assert_eq!(slot, Slot::One);
                            assert!(matches!(method, "SendPin" | "SendPuk"));
                            lock
                        },
                        || {
                            assert_eq!(slot, Slot::Two);
                            assert!(matches!(method, "SendPin" | "EnablePin"));
                            failure("Unsupported")
                        },
                    );
                    let reply = denied.to_message(&m);
                    assert_eq!(reply.get_reply_serial(), Some(18));
                    assert_eq!(reply.msg_type(), MessageType::Error);
                    error(denied, expected);
                }
            }
        }
    }
}
