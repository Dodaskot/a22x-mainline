//! Minimal external MM adapter exercise. No backend, bus or transport needed.
use a22x_bearer_core::*;

#[test]
fn connect_result_is_bound_to_the_original_invocation() {
    for slot in Slot::ALL {
        let binding = Binding {
            slot,
            generation: 1,
        };
        let snapshot = Snapshot {
            selected: Some(slot),
            owner: Some(slot),
            mobile_enabled: true,
            radio_on: true,
            visible: true,
            present: true,
            peer_idle: true,
            session: Some(Session::parse("test :: v4=192.0.2.1 dns4=192.0.2.53").unwrap()),
            ..Default::default()
        };
        for outcome in [Outcome::Confirmed, Outcome::Rejected, Outcome::Unknown] {
            let mut state = State::default();
            let update = state
                .observe(binding, 0, Event::Snapshot(snapshot))
                .unwrap();
            assert_eq!(update, Update::default());
            assert!(state.available(slot));
            assert!(!state.connected(slot));
            let opts = connection_options(&[("ip-type", Value::U32(1))]).unwrap();
            let intent = state
                .prepare(binding, 1, 0, Request::SimpleConnect(opts))
                .unwrap();
            assert_eq!(
                intent.action,
                Some(Action::Setup {
                    binding,
                    serial: 1,
                    activation: None
                })
            );
            assert!(intent.reply.is_none());
            assert!(!state.config(slot).connected());
            let completion = Event::Completed {
                serial: 1,
                outcome,
                activation: None,
                snapshot,
            };
            let update = state.observe(binding, 1, completion).unwrap();
            let expected = match outcome {
                Outcome::Confirmed => Ok(Success::Path(path(slot))),
                Outcome::Rejected => Err(Error::Rejected),
                Outcome::Unknown => Err(Error::Aborted),
            };
            assert_eq!(
                update.reply,
                Some(Reply {
                    binding,
                    serial: 1,
                    result: expected
                })
            );
            assert_eq!(state.connected(slot), outcome == Outcome::Confirmed);
            assert_eq!(state.observe(binding, 2, completion), Err(Error::Stale));
            if outcome == Outcome::Unknown {
                assert_eq!(state.unresolved(), Some((binding, 1)));
                assert_eq!(
                    state.prepare(binding, 2, 2, Request::BearerConnect),
                    Err(Error::WrongState)
                );
                let reconciled = Event::Reconciled {
                    serial: 1,
                    outcome: Outcome::Confirmed,
                };
                assert_eq!(
                    state.observe(binding, 3, reconciled).unwrap(),
                    Update::default()
                );
                assert_eq!(state.unresolved(), None);
                assert!(!state.connected(slot));
                assert_eq!(
                    state.prepare(binding, 1, 3, Request::BearerConnect),
                    Err(Error::Stale)
                );
            }
        }
    }
}
