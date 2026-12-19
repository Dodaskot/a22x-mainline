//! A driver's registration describes the observation that created its
//! callback. The current backend line can have changed since that turn.
use a22x_mms_service::{Binding, Event, Registration, Slot, State, Unavailable};
use a22x_telephony::subscription::{Line, LineState};

pub(super) fn registered(line: LineState, registration: Registration<'_>) -> bool {
    matches!(
        (line, registration.registration_state),
        (LineState::Home, 1) | (LineState::Roaming, 5)
    )
}

pub(super) fn lost(line: Line, state: &State) -> bool {
    state
        .intent()
        .is_some_and(|request| request.binding() == line.owner)
        && !matches!(
            (line.state, state.roaming()),
            (LineState::Home, Some(false)) | (LineState::Roaming, Some(true))
        )
}

pub(super) fn current(
    line: Line,
    owner: Binding,
    mut event: Event<'_>,
) -> Result<Event<'_>, Unavailable> {
    if owner.slot != Slot::One || owner != line.owner {
        return Err(Unavailable::StaleRequest);
    }
    let registration = match &mut event {
        Event::Confirm { registration, .. }
        | Event::Exported { registration, .. }
        | Event::Check(registration) => registration,
    };
    if !registered(line.state, *registration) {
        // Let State::observe authenticate the request or export token first.
        // A stale callback must never withdraw a newer request on this SIM.
        *registration = Registration::default();
    }
    Ok(event)
}

#[cfg(test)]
mod tests {
    use super::*;
    use a22x_mms_service::{Action, Context, Database, DriverRequest, Family, Intent, Service};
    use a22x_telephony::backend::Backend;
    use std::num::NonZeroU32;

    fn driver(owner: Binding) -> DriverRequest<'static> {
        DriverRequest {
            owner,
            registration: Registration {
                present: true,
                session: true,
                identity_received: true,
                ready: true,
                connected: true,
                modem_connected: true,
                unlock_required: 1,
                primary_slot: 1,
                single_slot: true,
                active: true,
                home: "00101",
                operator: "00101",
                packet_service_state: 2,
                registration_state: 1,
                primary_apn: Some("data.test"),
            },
            providers: Database::Missing,
            apns: Database::Bytes(br#"<apns><apn mcc="001" mnc="01" apn="mms.test" type="mms" mmsc="https://mmsc.test/submit"/></apns>"#),
        }
    }

    fn confirm(request: Intent) -> Event<'static> {
        Event::Confirm {
            registration: driver(request.binding()).registration,
            link: Box::new(Context {
                request,
                slot: Slot::One,
                cid: 4,
                interface: "mms0".into(),
                role: "mms".into(),
                confirmed: true,
                isolated_routes: true,
                apn: "mms.test".into(),
                expires_at_ns: 20,
                v4: Some(Family {
                    address: "192.0.2.41".into(),
                    prefix: 24,
                    ..Default::default()
                }),
                v6: None,
            }),
            internet: "data0",
            ims: "ims0",
            path_in_use: false,
        }
    }

    #[test]
    fn registration_change_during_export_is_local_and_preserves_both_sms_lanes() {
        for changed in Slot::ALL {
            for state in [LineState::Searching, LineState::Roaming] {
                let mut backend = Backend::new(NonZeroU32::MIN);
                let messages = Slot::ALL.map(|slot| {
                    let owner = Binding {
                        slot,
                        generation: 1,
                    };
                    backend
                        .update_line(Line {
                            owner,
                            state: LineState::Home,
                        })
                        .unwrap();
                    let id = backend
                        .incoming(owner, 1, String::new(), Some("offline".into()))
                        .unwrap();
                    (owner, id)
                });
                let mut service = Service::default();
                let owner = messages[0].0;
                let request = service
                    .begin(owner, 1, 10, driver(owner), || Some(vec![]))
                    .unwrap();
                let stage = service.observe(owner, 11, confirm(request)).unwrap();
                let [Action::Export { token, .. }] = stage.as_slice() else {
                    panic!("missing export")
                };
                let changed_owner = backend.line(changed).owner;
                backend
                    .update_line(Line {
                        owner: changed_owner,
                        state,
                    })
                    .unwrap();
                let line = backend.line(Slot::One);
                assert_eq!(lost(line, service.state()), changed == Slot::One);
                let event = current(
                    line,
                    owner,
                    Event::Exported {
                        registration: driver(owner).registration,
                        token: *token,
                        success: true,
                    },
                )
                .unwrap();
                let result = service.observe(owner, 12, event);
                if changed == Slot::One {
                    let refusal = result.err().unwrap();
                    assert_eq!(refusal.reason, Unavailable::SimUnavailable);
                    assert!(refusal.actions.is_empty());
                    assert!(service.state().intent().is_none());
                } else {
                    assert!(matches!(
                        result.unwrap().as_slice(),
                        [Action::Advertise { .. }]
                    ));
                    assert!(service.state().published().is_some());
                }
                for (binding, id) in messages {
                    assert_eq!(backend.object(id).unwrap().owner, binding);
                    if binding.slot != changed {
                        assert!(backend
                            .incoming(binding, 2, String::new(), Some("next".into()))
                            .is_ok());
                    }
                }
            }
        }
    }

    #[test]
    fn old_or_foreign_confirmation_cannot_cancel_the_new_request() {
        let owner = Binding {
            slot: Slot::One,
            generation: 2,
        };
        let line = Line {
            owner,
            state: LineState::Searching,
        };
        let mut service = Service::default();
        let old = service
            .begin(owner, 1, 10, driver(owner), || Some(vec![]))
            .unwrap();
        assert!(service.interrupt(owner).is_empty());
        let next = service
            .begin(owner, 2, 11, driver(owner), || Some(vec![]))
            .unwrap();
        for stale in [
            Binding {
                generation: 1,
                ..owner
            },
            Binding {
                slot: Slot::Two,
                ..owner
            },
        ] {
            assert!(matches!(
                current(line, stale, confirm(old)),
                Err(Unavailable::StaleRequest)
            ));
            assert!(!lost(
                Line {
                    owner: stale,
                    ..line
                },
                service.state()
            ));
        }
        let refusal = service
            .observe(owner, 12, current(line, owner, confirm(old)).unwrap())
            .err()
            .unwrap();
        assert_eq!(refusal.reason, Unavailable::StaleRequest);
        assert!(service.state().intent() == Some(next));
        let refusal = service
            .observe(owner, 13, current(line, owner, confirm(next)).unwrap())
            .err()
            .unwrap();
        assert_eq!(refusal.reason, Unavailable::SimUnavailable);
        assert!(service.state().intent().is_none());
    }
}
