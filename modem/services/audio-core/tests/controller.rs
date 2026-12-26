use a22x_audio_core::*;
use a22x_telephony::{
    backend::Backend,
    subscription::{Line, LineState, Selection, Slot},
};
use std::num::NonZeroU32;

const OWNER: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};

fn ids(binding: Binding) -> [Id; 2] {
    let mut backend = Backend::new(NonZeroU32::MIN);
    backend
        .update_line(Line {
            owner: binding,
            state: LineState::Home,
        })
        .unwrap();
    [(); 2].map(|()| {
        let id = backend
            .create_call(Selection::Explicit(binding.slot), "0".into())
            .unwrap();
        backend.delete(binding, id).unwrap();
        id
    })
}

fn call(id: Id, bearer: Bearer, phase: Phase) -> Call {
    Call {
        id,
        bearer,
        phase,
        closing: false,
    }
}

fn batch(calls: &[Call]) -> Event<'_> {
    Event::Calls(Calls {
        list: calls,
        volte_path: calls.iter().find(|c| c.bearer != Bearer::Cs).map(|c| c.id),
        ..Calls::default()
    })
}

fn result(state: &mut State, now: u64, ticket: Ticket, outcome: Outcome) -> Update {
    state
        .observe(
            ticket.binding(),
            now,
            Event::Completed {
                ticket,
                outcome,
                status: None,
            },
        )
        .unwrap()
}

fn drain(state: &mut State, now: u64, mut update: Update) -> Vec<Command> {
    let mut actions = vec![];
    while let Some(effect) = update.effect {
        assert!(actions.len() < 8);
        actions.push(effect.command);
        update = result(state, now, effect.ticket, Outcome::Confirmed);
        assert!(update.fault.is_none());
    }
    actions
}

fn observe(state: &mut State, now: u64, event: Event<'_>) -> Vec<Command> {
    let update = state.observe(OWNER, now, event).unwrap();
    drain(state, now, update)
}

fn active(bearer: Bearer) -> (State, Call, Session) {
    let mut state = State::new(OWNER);
    let active = call(ids(OWNER)[0], bearer, Phase::Active);
    let issued = observe(&mut state, 1, batch(&[active]));
    assert!(matches!(
        issued.as_slice(),
        [
            Command::Ringback(false),
            Command::Start(_),
            Command::Start(_)
        ]
    ));
    let session = state.session(Helper::Voice).unwrap();
    (state, active, session)
}

fn pickup(list: &[Call], id: Id) -> Event<'_> {
    Event::PrepareReceive {
        calls: Calls {
            list,
            volte_path: Some(id),
            cs_action: true,
            ..Calls::default()
        },
        call: id,
    }
}

fn receiving(owner: Binding, leg: Call) -> (State, Session) {
    let mut state = State::new(owner);
    let update = state.observe(owner, 1, pickup(&[leg], leg.id)).unwrap();
    let ops = drain(&mut state, 1, update);
    let session = state.session(Helper::Voice).unwrap();
    assert!(
        ops[1]
            == Command::PrepareReceive {
                session,
                call: leg.id
            }
    );
    assert!(!state.local_audio_ready());
    assert!(state.should_probe(1, true).is_none());
    let update = state.observe(owner, 2, pickup(&[leg], leg.id)).unwrap();
    assert!(drain(&mut state, 2, update) == vec![Command::Ringback(false)]);
    (state, session)
}

#[test]
fn a_single_matching_active_receipt_grants_the_original_helper_once() {
    for slot in [Slot::One, Slot::Two] {
        let owner = Binding { slot, ..OWNER };
        let id = ids(owner)[0];
        let (mut state, session) = receiving(owner, call(id, Bearer::Ims, Phase::RingingIn));
        let active = call(id, Bearer::Ims, Phase::Active);
        let other = Binding {
            generation: owner.generation + 1,
            ..owner
        };
        assert_eq!(
            state.observe(other, 3, batch(&[active])).err(),
            Some(Error::Stale)
        );
        let update = state.observe(owner, 3, batch(&[active])).unwrap();
        assert!(
            drain(&mut state, 3, update)
                == vec![Command::Ringback(false), Command::ActivateReceive(session)]
        );
        assert!(state.local_audio_ready());
        let update = state.observe(owner, 4, batch(&[active])).unwrap();
        assert!(drain(&mut state, 4, update) == vec![Command::Ringback(false)]);
    }
}

#[test]
fn a_different_or_withdrawn_ims_leg_cannot_inherit_speech() {
    let [id, other] = ids(OWNER);
    let incoming = call(id, Bearer::Ims, Phase::RingingIn);
    let active = call(id, Bearer::Ims, Phase::Active);
    let wrong = call(other, Bearer::Ims, Phase::Active);
    let mut state = State::new(OWNER);
    for leg in [
        active,
        wrong,
        Call {
            closing: true,
            ..incoming
        },
        call(id, Bearer::Cs, Phase::RingingIn),
        call(id, Bearer::MultiIms, Phase::RingingIn),
    ] {
        assert_eq!(
            state.observe(OWNER, 1, pickup(&[leg], id)).err(),
            Some(Error::WrongState)
        );
    }
    assert_eq!(
        state
            .observe(OWNER, 1, pickup(&[incoming, wrong], id))
            .err(),
        Some(Error::WrongState)
    );
    for roster in [
        Calls {
            list: &[wrong],
            volte_path: Some(other),
            ..Calls::default()
        },
        Calls {
            list: &[active],
            ..Calls::default()
        },
        Calls {
            list: &[active],
            volte_path: Some(id),
            cs_action: true,
            ..Calls::default()
        },
        Calls {
            list: &[active, call(other, Bearer::Ims, Phase::Held)],
            volte_path: Some(id),
            ..Calls::default()
        },
        Calls {
            list: &[incoming],
            volte_path: Some(id),
            ..Calls::default()
        },
        Calls::default(),
    ] {
        let (mut state, session) = receiving(OWNER, incoming);
        let commands = observe(&mut state, 3, Event::Calls(roster));
        assert!(commands
            .iter()
            .any(|op| matches!(*op,Command::Stop{session:s,..} if s==session)));
        assert!(!commands.contains(&Command::ActivateReceive(session)));
        assert!(state.session(Helper::Voice).is_none());
        assert_eq!(
            observe(&mut state, 4, pickup(&[incoming], id))
                .iter()
                .filter(|op| matches!(op, Command::PrepareReceive { .. }))
                .count(),
            0
        );
    }
}

#[test]
fn failed_activation_retires_the_writer_and_cannot_be_replayed() {
    let id = ids(OWNER)[0];
    for outcome in [Outcome::Rejected, Outcome::Unknown] {
        let (mut state, session) = receiving(OWNER, call(id, Bearer::Ims, Phase::RingingIn));
        let first = state
            .observe(OWNER, 3, batch(&[call(id, Bearer::Ims, Phase::Active)]))
            .unwrap()
            .effect
            .unwrap();
        assert!(first.command == Command::Ringback(false));
        let activate = result(&mut state, 3, first.ticket, Outcome::Confirmed)
            .effect
            .unwrap();
        assert!(activate.command == Command::ActivateReceive(session));
        let stop = result(&mut state, 3, activate.ticket, outcome);
        assert!(stop.fault.is_some());
        assert!(matches!(stop.effect.unwrap().command,Command::Stop{session:s,..} if s==session));
        assert!(state
            .observe(
                OWNER,
                4,
                Event::Completed {
                    ticket: activate.ticket,
                    outcome: Outcome::Confirmed,
                    status: None
                }
            )
            .is_err());
    }
}

fn bluetooth(token: u64) -> Request<'static> {
    Request::SetBluetooth {
        on: token != 0,
        monotonic_ns: token,
    }
}

fn control(
    state: &mut State,
    now: u64,
    serial: u64,
    request: Request<'_>,
    outcome: Outcome,
) -> Ticket {
    let intent = state.prepare(OWNER, serial, now, request).unwrap();
    assert!(intent.reply.is_none());
    let effect = intent.effect.unwrap();
    assert_eq!(effect.serial, Some(serial));
    assert!(matches!(effect.command, Command::Control(_)));
    let update = result(state, now, effect.ticket, outcome);
    assert!(update.effect.is_none());
    assert_eq!(
        update.reply,
        Some(Reply {
            binding: OWNER,
            serial,
            accepted: outcome == Outcome::Confirmed
        })
    );
    effect.ticket
}

#[test]
fn confirmed_rejected_unknown_and_independent_reconciliation() {
    let (mut state, _, _) = active(Bearer::Cs);
    let intent = state
        .prepare(OWNER, 1, 2, Request::SetSpeaker(true))
        .unwrap();
    assert_eq!(state.properties(), Properties::default());
    let effect = intent.effect.unwrap();
    assert!(matches!(
        effect.command,
        Command::Control(Some(Control {
            route: Route::Speaker,
            ..
        }))
    ));
    assert!(matches!(
        state.prepare(OWNER, 2, 2, Request::SetMute(true)),
        Err(Error::InProgress)
    ));
    assert!(
        result(&mut state, 3, effect.ticket, Outcome::Confirmed)
            .reply
            .unwrap()
            .accepted
    );
    assert!(state.properties().speaker);
    let old = state.properties();
    let rejected = control(&mut state, 4, 2, bluetooth(4), Outcome::Rejected);
    assert_eq!(state.properties(), old);
    assert!(matches!(
        state.prepare(OWNER, 2, 5, Request::SetMute(true)),
        Err(Error::Stale)
    ));
    let uncertain = control(&mut state, 5, 3, bluetooth(5), Outcome::Unknown);
    assert_eq!(state.properties(), old);
    assert!(state.uncertain() && !state.local_audio_ready());
    assert!(matches!(
        state.prepare(OWNER, 4, 6, bluetooth(6)),
        Err(Error::InProgress)
    ));
    assert!(matches!(
        state.observe(
            OWNER,
            6,
            Event::Reconciled {
                ticket: rejected,
                applied: true
            }
        ),
        Err(Error::Stale)
    ));
    let done = state
        .observe(
            OWNER,
            6,
            Event::Reconciled {
                ticket: uncertain,
                applied: true,
            },
        )
        .unwrap();
    assert!(done.effect.is_none() && done.reply.is_none() && !state.uncertain());
    assert!(state.properties().bluetooth_requested);
    assert!(!state.properties().speaker);
    assert!(matches!(
        state.observe(
            OWNER,
            7,
            Event::Completed {
                ticket: uncertain,
                outcome: Outcome::Confirmed,
                status: None
            }
        ),
        Err(Error::Stale)
    ));
}

#[test]
fn session_token_and_two_clock_domains() {
    let (mut state, _, session) = active(Bearer::Ims);
    let now = 90_000_000_000;
    control(&mut state, now, 1, bluetooth(45), Outcome::Confirmed);
    assert_eq!(
        state.control().unwrap().to_string(),
        "route=bluetooth\nmute=0\nbt=45\n"
    );
    assert_eq!(state.deadline_ns(), Some(now + 20_000_000_001));
    for status in [
        "045 active",
        "45  active",
        "45 ACTIVE",
        "45 active\n45 reverted",
        "46 reverted",
        "+45 active",
    ] {
        assert!(observe(
            &mut state,
            now,
            Event::BluetoothPoll {
                session,
                status: Some(status)
            }
        )
        .is_empty());
        assert!(!state.properties().bluetooth_active);
    }
    observe(
        &mut state,
        now,
        Event::BluetoothPoll {
            session,
            status: Some("45 active\n"),
        },
    );
    assert!(state.properties().bluetooth_active);
    assert_eq!(state.deadline_ns(), None);
    let no_change = state.prepare(OWNER, 2, now, bluetooth(50)).unwrap();
    assert!(no_change.effect.is_none() && no_change.reply.unwrap().accepted);
    control(
        &mut state,
        now,
        3,
        Request::SetSpeaker(true),
        Outcome::Rejected,
    );
    assert!(state.properties().bluetooth_active);
    control(
        &mut state,
        now,
        4,
        Request::SetSpeaker(true),
        Outcome::Confirmed,
    );
    assert!(!state.properties().bluetooth_requested);
    assert!(state.require_local_audio().is_err());
    let first = state
        .observe(
            OWNER,
            now,
            Event::BluetoothPoll {
                session,
                status: None,
            },
        )
        .unwrap()
        .effect
        .unwrap();
    assert!(matches!(
        first.command,
        Command::Control(Some(Control {
            bt_release: Some(45),
            ..
        }))
    ));
    assert!(result(&mut state, now, first.ticket, Outcome::Rejected)
        .fault
        .is_some());
    let again = observe(
        &mut state,
        now,
        Event::BluetoothPoll {
            session,
            status: None,
        },
    );
    assert!(again.len() == 1 && again[0] == first.command);
    assert_eq!(
        state.control().unwrap().to_string(),
        "route=speaker\nmute=0\nbt_release=45\n"
    );
    assert!(observe(
        &mut state,
        now,
        Event::BluetoothPoll {
            session,
            status: Some("45 active")
        }
    )
    .is_empty());
    assert!(!state.local_audio_ready());
    observe(
        &mut state,
        now,
        Event::BluetoothPoll {
            session,
            status: Some("45 reverted"),
        },
    );
    assert!(state.local_audio_ready() && state.properties().speaker);
    assert!(matches!(
        state.prepare(OWNER, 5, now, bluetooth(45)),
        Err(Error::Stale)
    ));
    assert!(matches!(
        state.prepare(OWNER, 6, now, bluetooth(now + 1)),
        Err(Error::Stale)
    ));
}

#[test]
fn timeouts_close_the_blocked_owner_once() {
    let (mut state, active, session) = active(Bearer::Cs);
    control(&mut state, 10, 1, bluetooth(10), Outcome::Confirmed);
    assert!(observe(&mut state, 20_000_000_010, Event::Tick).is_empty());
    assert!(state.properties().bluetooth_requested);
    let actions = observe(&mut state, 20_000_000_011, Event::Tick);
    assert!(matches!(
        actions.as_slice(),
        [Command::Control(Some(Control {
            bt_release: Some(10),
            route: Route::Earpiece,
            ..
        }))]
    ));
    assert_eq!(state.deadline_ns(), Some(40_000_000_012));
    assert!(observe(&mut state, 40_000_000_011, Event::Tick).is_empty());
    let actions = observe(&mut state, 40_000_000_012, Event::Tick);
    assert!(
        matches!(actions.as_slice(), [Command::Control(None), Command::Stop { session: s, grace_ms: HFP_STOP_MS }] if *s == session)
    );
    assert!(state.properties().bluetooth_blocked);
    assert!(state.session(Helper::Voice).is_none());
    // The next helper has the voice at the phone.
    assert!(matches!(
        observe(&mut state, 40_000_000_013, batch(&[active])).as_slice(),
        [Command::Ringback(false), Command::Start(s)] if *s != session
    ));
    observe(&mut state, 40_000_000_014, batch(&[]));
    assert!(state.local_audio_ready());
}

/// The roster does not change when a helper ends by itself. Before, the call
/// went on without any voice, and no headset could take it either.
#[test]
fn a_voice_that_ends_by_itself_starts_again_in_the_same_call() {
    let exit = |session| Event::Exited {
        session,
        status: None,
    };
    let id = ids(OWNER)[0];
    let leg = call(id, Bearer::Ims, Phase::Active);
    // Also the helper which was ready before the call was active.
    let (mut state, first) = receiving(OWNER, call(id, Bearer::Ims, Phase::RingingIn));
    let update = state.observe(OWNER, 3, batch(&[leg])).unwrap();
    assert!(drain(&mut state, 3, update).contains(&Command::ActivateReceive(first)));
    let mut session = first;
    let mut now = 3;
    for n in 1..=12 {
        now += 1;
        let mut ops = observe(&mut state, now, exit(session));
        if n > 1 {
            // At once only the first time. Then with pauses.
            assert!(ops.is_empty());
            assert_eq!(state.should_probe(now, true), None);
            assert_eq!(state.headset_refusal(), Some("no voice helper runs"));
            let due = state.deadline_ns().unwrap();
            assert_eq!(due - now, if n == 2 { 500_000_000 } else { 1_000_000_000 });
            assert!(observe(&mut state, due - 1, Event::Tick).is_empty());
            now = due;
            ops = observe(&mut state, now, Event::Tick);
        }
        let next = state.session(Helper::Voice).unwrap();
        assert!(next != session && ops == [Command::Start(next)]);
        assert_eq!(state.revivals(), n);
        assert_eq!(state.should_probe(now, true), Some((next, id)));
        assert_eq!(state.headset_refusal(), None);
        session = next;
    }
    // One which has worked for a while starts at once again.
    now += 10_000_000_000;
    let ops = observe(&mut state, now, exit(session));
    assert!(matches!(ops[..], [Command::Start(_)]));
    assert_eq!(state.revivals(), 1);
    observe(&mut state, now + 1, batch(&[]));
    assert_eq!(state.deadline_ns(), None);
    observe(&mut state, now + 2, batch(&[leg]));
    assert_eq!(state.revivals(), 0);

    // Also while the other side still has to answer the pickup: the media
    // waits for a helper which is ready.
    let (mut state, session) = receiving(OWNER, call(id, Bearer::Ims, Phase::RingingIn));
    let ops = observe(&mut state, 3, exit(session));
    let session = state.session(Helper::Voice).unwrap();
    assert!(ops == [Command::PrepareReceive { session, call: id }]);
    let ops = observe(&mut state, 4, batch(&[leg]));
    assert!(ops.contains(&Command::ActivateReceive(session)));
    // Not for a pickup which was withdrawn.
    let ringing = call(id, Bearer::Ims, Phase::RingingIn);
    let (mut state, session) = receiving(OWNER, ringing);
    observe(&mut state, 3, batch(&[ringing]));
    assert!(state.session(Helper::Voice) != Some(session));
    assert_eq!(state.deadline_ns(), None);

    // An outgoing call, before anybody has answered it.
    let mut state = State::new(OWNER);
    let leg = call(id, Bearer::Cs, Phase::RingingOut);
    observe(&mut state, 1, batch(&[leg]));
    let session = state.session(Helper::Voice).unwrap();
    let ops = observe(&mut state, 2, exit(session));
    assert!(matches!(ops[..], [Command::Start(s)] if s != session));

    // A headset which did not give the voice back keeps its route blocked,
    // but not the voice: the next helper has it at the phone.
    let (mut state, active, session) = active(Bearer::Cs);
    control(&mut state, 20, 1, bluetooth(20), Outcome::Confirmed);
    let ops = observe(&mut state, 21, exit(session));
    let next = state.session(Helper::Voice).unwrap();
    assert!(ops == [Command::Control(None), Command::Start(next)] && next != session);
    assert_eq!(state.headset_refusal(), Some("the route is blocked"));
    assert_eq!(state.should_probe(22, true), None);
    let poll = |status| Event::BluetoothPoll {
        session: next,
        status,
    };
    for word in [
        None,
        Some("20 active"),
        Some("20 blocked"),
        Some("19 reverted"),
    ] {
        observe(&mut state, 23, poll(word));
        assert!(state.properties().bluetooth_blocked && state.talking(active.id));
    }
    // It has cleaned up. The headset gets another chance.
    observe(&mut state, 24, poll(Some("20 reverted")));
    assert!(state.local_audio_ready() && state.talking(active.id));
    let later = 24 + HFP_RESCAN_NS;
    assert_eq!(state.should_probe(later, true), Some((next, active.id)));
}

/// Also when the service itself has stopped the helper which was ready before
/// the call was active, or could not start one: nothing else asks for it.
#[test]
fn a_conversation_never_stays_without_a_voice() {
    const WAIT: u64 = 500_000_000;
    let id = ids(OWNER)[0];
    let leg = call(id, Bearer::Ims, Phase::Active);
    let list = [leg];
    let busy = Calls {
        list: &list,
        volte_path: Some(id),
        cs_action: true,
        ..Calls::default()
    };
    let (mut state, staged) = receiving(OWNER, call(id, Bearer::Ims, Phase::RingingIn));
    let ops = observe(&mut state, 3, Event::Calls(busy));
    assert!(matches!(ops.last(), Some(Command::Stop { session, .. }) if *session == staged));
    assert!(state.session(Helper::Voice).is_none());
    assert_eq!(state.deadline_ns(), Some(3 + WAIT));
    assert!(observe(&mut state, 2 + WAIT, Event::Tick).is_empty());
    let ops = observe(&mut state, 3 + WAIT, Event::Tick);
    let session = state.session(Helper::Voice).unwrap();
    assert!(session != staged && ops == [Command::Start(session)]);
    assert_eq!(state.deadline_ns(), None);
    // The usual next list changes nothing any more.
    let ops = observe(&mut state, 4 + WAIT, batch(&list));
    assert!(ops == [Command::Ringback(false)]);

    // Every start is refused: the attempts go on with the call, with pauses.
    let mut state = State::new(OWNER);
    let mut now = 1;
    let mut update = state.observe(OWNER, now, batch(&list)).unwrap();
    let mut starts = 0;
    loop {
        while let Some(effect) = update.effect {
            let voice = matches!(effect.command, Command::Start(s) if s.helper == Helper::Voice);
            starts += u8::from(voice);
            let outcome = if voice {
                Outcome::Rejected
            } else {
                Outcome::Confirmed
            };
            update = result(&mut state, now, effect.ticket, outcome);
        }
        now = state.deadline_ns().unwrap();
        if now > 60_000_000_000 {
            break;
        }
        update = state.observe(OWNER, now, Event::Tick).unwrap();
    }
    assert_eq!(starts, 1 + 2 + 58);
    assert_eq!(state.headset_refusal(), Some("no voice helper runs"));
    observe(&mut state, now, batch(&[]));
    assert_eq!(state.deadline_ns(), None);
    // Ringing, or after the end, there is nothing to wait for.
    let mut state = State::new(OWNER);
    observe(
        &mut state,
        1,
        batch(&[call(id, Bearer::Ims, Phase::RingingIn)]),
    );
    assert_eq!(state.deadline_ns(), None);
}

#[test]
fn final_ack_must_match_the_exiting_session() {
    for status in [
        None,
        Some("20 active"),
        Some("20 blocked"),
        Some("19 reverted"),
        Some("20 reverted"),
    ] {
        let (mut state, active, session) = active(Bearer::Cs);
        control(&mut state, 20, 1, bluetooth(20), Outcome::Confirmed);
        observe(&mut state, 21, Event::Exited { session, status });
        assert_eq!(state.local_audio_ready(), status == Some("20 reverted"));
        observe(&mut state, 22, batch(&[active]));
        // The voice in any case, and never of the old helper.
        assert!(state.session(Helper::Voice).is_some_and(|s| s != session));
        assert!(matches!(
            state.observe(OWNER, 23, Event::Exited { session, status }),
            Err(Error::Stale)
        ));
    }
}

#[test]
fn generation_and_slot_ownership_survive_late_completions() {
    let other = Binding {
        slot: Slot::Two,
        ..OWNER
    };
    let replaced = Binding {
        generation: 2,
        ..OWNER
    };
    let mut state = State::new(OWNER);
    let mut second = State::new(other);
    let a = state
        .prepare(OWNER, 1, 50, Request::SetMute(true))
        .unwrap()
        .effect
        .unwrap();
    let b = second
        .prepare(other, 1, 50, Request::SetSpeaker(true))
        .unwrap()
        .effect
        .unwrap();
    assert_ne!(a.ticket, b.ticket);
    for wrong in [other, replaced] {
        assert!(matches!(state.interrupt(wrong), Err(Error::Stale)));
        assert!(matches!(
            state.prepare(wrong, 2, 50, Request::SetMute(false)),
            Err(Error::Stale)
        ));
    }
    assert!(matches!(
        state.observe(
            OWNER,
            51,
            Event::Completed {
                ticket: b.ticket,
                outcome: Outcome::Confirmed,
                status: None
            }
        ),
        Err(Error::Stale)
    ));
    assert!(matches!(
        state.observe(OWNER, 49, Event::Tick),
        Err(Error::Stale)
    ));
    assert!(state.interrupt(OWNER).unwrap().effect.is_none());
    assert!(!state.released());
    let retired = result(&mut state, 52, a.ticket, Outcome::Confirmed);
    assert!(!retired.reply.unwrap().accepted);
    drain(&mut state, 52, retired);
    assert!(state.released());
    assert!(
        result(&mut second, 53, b.ticket, Outcome::Confirmed)
            .reply
            .unwrap()
            .accepted
    );
    assert!(second.properties().speaker);
    assert_eq!(state.properties(), Properties::default());
}

#[test]
fn one_session_and_uncertain_stop() {
    let (mut state, active, session) = active(Bearer::Cs);
    let actions = observe(&mut state, 2, batch(&[active]));
    assert!(matches!(actions.as_slice(), [Command::Ringback(false)]));
    let held = Call {
        phase: Phase::Held,
        ..active
    };
    let edit = state
        .observe(OWNER, 3, batch(&[held]))
        .unwrap()
        .effect
        .unwrap();
    let stop = result(&mut state, 3, edit.ticket, Outcome::Confirmed)
        .effect
        .unwrap();
    assert!(
        matches!(stop.command, Command::Stop { session: s, grace_ms: VOICE_STOP_MS } if s == session)
    );
    assert!(result(&mut state, 4, stop.ticket, Outcome::Unknown)
        .fault
        .is_some());
    assert!(state.uncertain());
    assert!(matches!(
        observe(&mut state, 5, batch(&[active])).as_slice(),
        [Command::Ringback(false)]
    ));
    let update = state.interrupt(OWNER).unwrap();
    let actions = drain(&mut state, 6, update);
    assert!(matches!(
        actions.last(),
        Some(Command::Stop {
            session: Session {
                helper: Helper::Inhibit,
                ..
            },
            grace_ms: WAKE_STOP_MS
        })
    ));
    assert!(!state.released());
    observe(
        &mut state,
        7,
        Event::Exited {
            session,
            status: None,
        },
    );
    assert!(state.released());
}

#[path = "support/differential.rs"]
mod differential;

fn enqueue(
    state: &mut State,
    now: u64,
    serial: u64,
    call: Id,
    tones: &str,
) -> Result<Update, Error> {
    state.prepare(OWNER, serial, now, Request::SendDtmf { call, tones })
}

#[test]
fn ims_keypad_is_one_event_per_key_with_no_cs_stop() {
    let (mut state, active, _) = active(Bearer::Ims);
    let mut due = 10;
    let mut update = enqueue(&mut state, due, 1, active.id, "0123456789*#abcd").unwrap();
    for (event, key) in b"0123456789*#ABCD".iter().copied().enumerate() {
        let event = event as u8;
        let effect = update.effect.unwrap();
        assert!(
            matches!(effect.command, Command::Dtmf { call, signal: Signal::Ims { event: value } }
            if call == active.id && value == event)
        );
        assert_eq!(Signal::ims_key(event), Ok(key));
        let done = result(&mut state, due, effect.ticket, Outcome::Confirmed);
        assert_eq!(done.reply.map(|r| r.accepted), (event == 0).then_some(true));
        assert!(done.effect.is_none());
        due += ON_NS;
        assert!(observe(&mut state, due - 1, Event::Tick).is_empty());
        assert!(state.tone_on());
        assert!(observe(&mut state, due, Event::Tick).is_empty());
        assert!(!state.tone_on());
        due += GAP_NS;
        assert!(observe(&mut state, due - 1, Event::Tick).is_empty());
        update = state.observe(OWNER, due, Event::Tick).unwrap();
    }
    assert!(update.effect.is_none() && state.deadline_ns().is_none());
    for event in 16..=u8::MAX {
        assert_eq!(Signal::ims_key(event), Err(Error::InvalidArgs));
    }
}

#[test]
fn cancellation_or_bearer_change_with_the_same_path_never_retargets_queued_keys() {
    for bearer in [Bearer::Cs, Bearer::Ims] {
        for cancel in [true, false] {
            let (mut state, mut leg, _) = active(bearer);
            let first = enqueue(&mut state, 10, 1, leg.id, "12")
                .unwrap()
                .effect
                .unwrap();
            let _ = result(&mut state, 10, first.ticket, Outcome::Confirmed);
            if cancel {
                // A hold and resume may be coalesced into an unchanged roster.
                state.cancel_tones(leg.id);
                state.cancel_tones(leg.id);
            } else {
                leg.bearer = if bearer == Bearer::Cs {
                    Bearer::Ims
                } else {
                    Bearer::Cs
                };
            }
            observe(&mut state, 11, batch(&[leg]));
            let stop = observe(&mut state, 10 + ON_NS, Event::Tick);
            if bearer == Bearer::Cs {
                assert!(
                    matches!(stop.as_slice(), [Command::Dtmf { call, signal: Signal::CsStop }] if *call == leg.id)
                );
            } else {
                assert!(stop.is_empty());
            }
            assert!(observe(&mut state, 10 + ON_NS, Event::Tick).is_empty());
            assert!(observe(&mut state, 10 + ON_NS + GAP_NS, Event::Tick).is_empty());
            assert!(!state.tone_on() && state.deadline_ns().is_none());
        }
    }
}

#[test]
fn foreign_cancel_preserves_the_gap_and_exact_cancel_does_not_replay() {
    let (mut state, leg, _) = active(Bearer::Ims);
    let start = enqueue(&mut state, 10, 1, leg.id, "12")
        .unwrap()
        .effect
        .unwrap();
    let _ = result(&mut state, 10, start.ticket, Outcome::Confirmed);
    let on = 10 + ON_NS;
    assert!(observe(&mut state, on, Event::Tick).is_empty());
    state.cancel_tones(ids(OWNER)[1]);
    assert_eq!(state.deadline_ns(), Some(on + GAP_NS));
    state.cancel_tones(leg.id);
    assert_eq!(state.deadline_ns(), None);
    let fresh = enqueue(&mut state, on + 1, 2, leg.id, "#")
        .unwrap()
        .effect
        .unwrap();
    assert!(matches!(
        fresh.command,
        Command::Dtmf {
            signal: Signal::Ims { event: 11 },
            ..
        }
    ));
    let _ = result(&mut state, on + 1, fresh.ticket, Outcome::Confirmed);
    assert!(observe(&mut state, on + GAP_NS, Event::Tick).is_empty());
    assert!(state.tone_on());
    assert!(observe(&mut state, on + 1 + ON_NS, Event::Tick).is_empty());
    assert!(!state.tone_on());
}

#[test]
fn queued_keys_retain_request_serial_and_do_not_cross_calls() {
    let (mut state, active, _) = active(Bearer::Cs);
    let first = enqueue(&mut state, 10, 1, active.id, "1")
        .unwrap()
        .effect
        .unwrap();
    assert!(matches!(
        first.command,
        Command::Dtmf {
            signal: Signal::CsStart { ascii: b'1' },
            ..
        }
    ));
    assert_eq!(first.serial, Some(1));
    assert!(
        result(&mut state, 20, first.ticket, Outcome::Confirmed)
            .reply
            .unwrap()
            .accepted
    );
    let queued = enqueue(&mut state, 30, 2, active.id, "a#").unwrap();
    assert!(queued.reply.unwrap().accepted && queued.effect.is_none());
    assert_eq!(state.deadline_ns(), Some(20 + ON_NS));
    assert!(observe(&mut state, 19 + ON_NS, Event::Tick).is_empty());
    let stop = state
        .observe(OWNER, 20 + ON_NS, Event::Tick)
        .unwrap()
        .effect
        .unwrap();
    assert!(matches!(
        stop.command,
        Command::Dtmf {
            signal: Signal::CsStop,
            ..
        }
    ));
    assert_eq!(stop.serial, Some(1));
    assert!(
        result(&mut state, 20 + ON_NS, stop.ticket, Outcome::Confirmed)
            .reply
            .is_none()
    );
    let due = 20 + ON_NS + GAP_NS;
    assert_eq!(state.deadline_ns(), Some(due));
    let second = state
        .observe(OWNER, due, Event::Tick)
        .unwrap()
        .effect
        .unwrap();
    assert_eq!(second.serial, Some(2));
    assert!(matches!(
        second.command,
        Command::Dtmf {
            signal: Signal::CsStart { ascii: b'A' },
            ..
        }
    ));
    assert!(result(&mut state, due, second.ticket, Outcome::Confirmed)
        .reply
        .is_none());
    let next = Call {
        id: ids(OWNER)[1],
        ..active
    };
    observe(&mut state, due + 1, batch(&[next]));
    assert!(state.tone_on());
    let last = observe(&mut state, due + ON_NS, Event::Tick);
    assert!(
        matches!(last.as_slice(), [Command::Dtmf { call, signal: Signal::CsStop }] if *call == active.id)
    );
    assert!(state.deadline_ns().is_none() && !state.tone_on());
    assert!(observe(&mut state, due + ON_NS + GAP_NS, Event::Tick).is_empty());
}

#[test]
fn bounded_tones_switches_and_ims_self_termination() {
    let (mut state, active, _) = active(Bearer::MultiIms);
    for (serial, invalid) in ["", "!", "1\n", "é", "Ｅ"].into_iter().enumerate() {
        assert!(matches!(
            enqueue(&mut state, 2, serial as u64 + 1, active.id, invalid),
            Err(Error::InvalidArgs)
        ));
    }
    assert!(matches!(
        enqueue(&mut state, 3, 6, active.id, &"1".repeat(MAX_TONES + 1)),
        Err(Error::TooMany)
    ));
    assert!(matches!(
        enqueue(&mut state, 4, 7, ids(OWNER)[1], "1"),
        Err(Error::WrongState)
    ));
    let cmd = enqueue(&mut state, 5, 8, active.id, "cd")
        .unwrap()
        .effect
        .unwrap();
    assert!(matches!(
        cmd.command,
        Command::Dtmf {
            signal: Signal::Ims { event: 14 },
            ..
        }
    ));
    assert!(
        result(&mut state, 5, cmd.ticket, Outcome::Confirmed)
            .reply
            .unwrap()
            .accepted
    );
    observe(
        &mut state,
        6,
        Event::Calls(Calls {
            list: &[active],
            multi_pending: Some(active.id),
            ..Calls::default()
        }),
    );
    assert!(matches!(
        enqueue(&mut state, 7, 9, active.id, "1"),
        Err(Error::InProgress)
    ));
    assert!(observe(&mut state, 5 + ON_NS, Event::Tick).is_empty());
    assert!(state.deadline_ns().is_none() && !state.tone_on());
}

#[test]
fn disputed_tone_gets_one_stop_and_never_replays_start() {
    let (mut state, active, _) = active(Bearer::Cs);
    let first = enqueue(&mut state, 10, 1, active.id, "12")
        .unwrap()
        .effect
        .unwrap();
    assert!(
        !result(&mut state, 10, first.ticket, Outcome::Unknown)
            .reply
            .unwrap()
            .accepted
    );
    assert!(state.uncertain());
    assert!(matches!(
        enqueue(&mut state, 20, 2, active.id, "12"),
        Err(Error::InProgress)
    ));
    let stop = state
        .observe(OWNER, 10 + ON_NS, Event::Tick)
        .unwrap()
        .effect
        .unwrap();
    assert!(matches!(
        stop.command,
        Command::Dtmf {
            signal: Signal::CsStop,
            ..
        }
    ));
    assert!(
        result(&mut state, 10 + ON_NS, stop.ticket, Outcome::Unknown)
            .reply
            .is_none()
    );
    assert!(observe(&mut state, 10 + ON_NS + GAP_NS, Event::Tick).is_empty());
    assert!(state.uncertain());
    assert!(matches!(
        state.observe(
            OWNER,
            1_000_000_000,
            Event::ToneIdle {
                ticket: first.ticket
            }
        ),
        Err(Error::Stale)
    ));
    observe(
        &mut state,
        1_000_000_000,
        Event::ToneIdle {
            ticket: stop.ticket,
        },
    );
    assert!(!state.uncertain() && !state.tone_on());
}

#[test]
fn interrupt_stops_cs_even_during_disputed_publication() {
    let (mut state, active, _) = active(Bearer::Cs);
    let tone = enqueue(&mut state, 10, 1, active.id, "#1")
        .unwrap()
        .effect
        .unwrap();
    assert!(
        result(&mut state, 10, tone.ticket, Outcome::Confirmed)
            .reply
            .unwrap()
            .accepted
    );
    let ctl = state
        .prepare(OWNER, 2, 20, Request::SetMute(true))
        .unwrap()
        .effect
        .unwrap();
    assert!(state.interrupt(OWNER).unwrap().effect.is_none());
    let unresolved = result(&mut state, 30, ctl.ticket, Outcome::Unknown);
    assert!(!unresolved.reply.unwrap().accepted);
    let stop = unresolved.effect.unwrap();
    assert!(matches!(
        stop.command,
        Command::Dtmf {
            signal: Signal::CsStop,
            ..
        }
    ));
    let cleanup = result(&mut state, 31, stop.ticket, Outcome::Confirmed);
    let stopped = drain(&mut state, 31, cleanup);
    assert!(matches!(
        stopped.as_slice(),
        [
            Command::Stop {
                grace_ms: VOICE_STOP_MS,
                ..
            },
            Command::Stop {
                grace_ms: WAKE_STOP_MS,
                ..
            }
        ]
    ));
    assert!(!state.released());
    let actions = observe(
        &mut state,
        32,
        Event::Reconciled {
            ticket: ctl.ticket,
            applied: false,
        },
    );
    assert!(!actions.iter().any(|c| matches!(c, Command::Dtmf { .. })));
    assert!(state.released());
}

#[test]
fn simultaneous_and_ambiguous_calls_cannot_inherit_bluetooth() {
    let (mut state, active, session) = active(Bearer::Cs);
    control(&mut state, 10, 1, bluetooth(10), Outcome::Confirmed);
    let other = Call {
        id: ids(OWNER)[1],
        ..active
    };
    assert!(matches!(
        state.observe(OWNER, 11, batch(&[active, other])),
        Err(Error::Protocol)
    ));
    assert!(matches!(
        state.observe(OWNER, 11, batch(&[active, active])),
        Err(Error::Protocol)
    ));
    assert!(state.properties().bluetooth_requested);
    let calls = [
        active,
        Call {
            phase: Phase::Waiting,
            ..other
        },
    ];
    observe(&mut state, 12, batch(&calls));
    assert!(!state.properties().bluetooth_requested && !state.local_audio_ready());
    observe(
        &mut state,
        13,
        Event::BluetoothPoll {
            session,
            status: Some("10 reverted"),
        },
    );
    assert!(state.local_audio_ready());
    assert!(
        !state
            .prepare(OWNER, 2, 14, bluetooth(14))
            .unwrap()
            .reply
            .unwrap()
            .accepted
    );
    assert!(state.should_probe(14, true).is_none());
    observe(&mut state, 15, batch(&[active]));
    control(&mut state, 16, 3, bluetooth(16), Outcome::Confirmed);
    observe(&mut state, 17, batch(&[other]));
    assert!(state.require_local_audio().is_err());
    observe(
        &mut state,
        18,
        Event::BluetoothPoll {
            session,
            status: Some("10 reverted"),
        },
    );
    assert!(!state.local_audio_ready());
    observe(
        &mut state,
        19,
        Event::BluetoothPoll {
            session,
            status: Some("16 reverted"),
        },
    );
    assert!(state.local_audio_ready());
    assert!(!state.quiescent());
    observe(&mut state, 20, batch(&[]));
    assert!(state.quiescent() && !state.released());
}

#[test]
fn headset_detection_is_opt_in_for_the_runtime_and_bound_to_the_probe() {
    assert!(hands_free(true, &[&HFP_HF.to_ascii_uppercase()]));
    assert!(!hands_free(false, &[HFP_HF]));
    assert!(!hands_free(true, &["", "0000111e"]));
    let (mut state, active, session) = active(Bearer::Ims);
    assert!(state.should_probe(2, false).is_none());
    assert_eq!(state.should_probe(2, true), Some((session, active.id)));
    assert!(matches!(
        state.observe(
            OWNER,
            3,
            Event::Headset {
                session,
                call: ids(OWNER)[1],
                connected: true,
                monotonic_ns: 3
            }
        ),
        Err(Error::Stale)
    ));
    observe(
        &mut state,
        3,
        Event::Headset {
            session,
            call: active.id,
            connected: false,
            monotonic_ns: 3,
        },
    );
    assert!(state.should_probe(3_000_000_002, true).is_none());
    assert!(state.should_probe(3_000_000_003, true).is_some());
}

#[test]
fn clearing_twice_preserves_the_original_token_and_release_deadline() {
    let (mut state, call, session) = active(Bearer::Cs);
    observe(
        &mut state,
        8,
        Event::Headset {
            session,
            call: call.id,
            connected: true,
            monotonic_ns: 7,
        },
    );
    observe(
        &mut state,
        9,
        Event::BluetoothPoll {
            session,
            status: Some("7 active"),
        },
    );
    assert!(state.properties().bluetooth_active);
    control(&mut state, 10, 1, bluetooth(0), Outcome::Confirmed);
    assert_eq!(state.properties(), Properties::default());
    assert!(state.control().is_none() && !state.local_audio_ready());
    let deadline = state.deadline_ns().unwrap();
    assert_eq!(deadline, 20_000_000_011);
    let confirm = observe(
        &mut state,
        11,
        Event::BluetoothPoll {
            session,
            status: None,
        },
    );
    assert!(matches!(
        confirm.as_slice(),
        [Command::Control(Some(Control {
            route: Route::Earpiece,
            bt: None,
            bt_release: Some(7),
            ..
        }))]
    ));
    control(&mut state, 12, 2, bluetooth(0), Outcome::Confirmed);
    assert_eq!(state.deadline_ns(), Some(deadline));
    assert_eq!(state.control().unwrap().bt_release, Some(7));
    for ack in [None, Some("7 active"), Some("8 reverted")] {
        assert!(observe(
            &mut state,
            13,
            Event::BluetoothPoll {
                session,
                status: ack
            }
        )
        .is_empty());
        assert!(!state.local_audio_ready());
    }
    observe(
        &mut state,
        deadline,
        Event::BluetoothPoll {
            session,
            status: Some("7 reverted"),
        },
    );
    assert!(state.local_audio_ready() && state.control().is_none());
    assert!(state.should_probe(deadline, true).is_none());
}

#[test]
fn final_clear_removes_confirmation_but_keeps_blocked_until_call_end() {
    let (mut state, _, session) = active(Bearer::Cs);
    control(&mut state, 10, 1, bluetooth(10), Outcome::Confirmed);
    control(
        &mut state,
        11,
        2,
        Request::SetSpeaker(true),
        Outcome::Confirmed,
    );
    observe(
        &mut state,
        12,
        Event::BluetoothPoll {
            session,
            status: None,
        },
    );
    assert_eq!(state.control().unwrap().bt_release, Some(10));
    observe(
        &mut state,
        13,
        Event::Exited {
            session,
            status: Some("11 reverted"),
        },
    );
    let props = state.properties();
    assert!(props.speaker && props.bluetooth_blocked);
    assert!(!props.bluetooth_active && !props.bluetooth_requested);
    assert_eq!(state.control().unwrap().bt_release, None);
    assert!(!state.local_audio_ready());
    observe(&mut state, 14, batch(&[]));
    assert_eq!(state.properties(), Properties::default());
    assert!(state.control().is_none());
}

#[test]
fn unknown_voice_start_is_quarantined_until_observed_exit() {
    let mut state = State::new(OWNER);
    let active = call(ids(OWNER)[0], Bearer::Cs, Phase::Active);
    let tone = state
        .observe(OWNER, 1, batch(&[active]))
        .unwrap()
        .effect
        .unwrap();
    let start = result(&mut state, 1, tone.ticket, Outcome::Confirmed)
        .effect
        .unwrap();
    let Command::Start(session) = start.command else {
        panic!("expected voice start")
    };
    let failed = result(&mut state, 2, start.ticket, Outcome::Unknown);
    assert_eq!(failed.fault, Some(Error::Aborted));
    drain(&mut state, 2, failed);
    assert!(state.uncertain());
    assert!(matches!(
        observe(&mut state, 3, batch(&[active])).as_slice(),
        [Command::Ringback(false)]
    ));
    assert!(matches!(
        state.prepare(OWNER, 1, 4, bluetooth(4)),
        Err(Error::InProgress)
    ));
    observe(
        &mut state,
        5,
        Event::Exited {
            session,
            status: None,
        },
    );
    assert!(!state.uncertain());
    observe(&mut state, 6, batch(&[active]));
    assert_ne!(state.session(Helper::Voice), Some(session));
}

#[test]
fn fixed_state_size() {
    use std::mem::size_of;
    println!(
        "state_bytes={} effect_bytes={} update_bytes={}",
        size_of::<State>(),
        size_of::<Effect>(),
        size_of::<Update>()
    );
    assert!(size_of::<State>() < 2048);
}

#[test]
fn terminal_route_shutdown_is_independent_of_control_publication() {
    let (mut state, _, session) = active(Bearer::Cs);
    control(&mut state, 10, 1, bluetooth(10), Outcome::Confirmed);
    let clear = state
        .observe(
            OWNER,
            11,
            Event::BluetoothPoll {
                session,
                status: Some("10 blocked"),
            },
        )
        .unwrap()
        .effect
        .unwrap();
    let stop = result(&mut state, 12, clear.ticket, Outcome::Unknown)
        .effect
        .unwrap();
    assert!(
        matches!(stop.command, Command::Stop { session: s, grace_ms: HFP_STOP_MS } if s == session)
    );
    assert!(result(&mut state, 13, stop.ticket, Outcome::Confirmed)
        .effect
        .is_none());
    assert!(state.uncertain() && state.properties().bluetooth_blocked);
    assert!(observe(
        &mut state,
        14,
        Event::Reconciled {
            ticket: clear.ticket,
            applied: true
        }
    )
    .is_empty());
    assert!(state.properties().bluetooth_blocked);
    assert!(state.session(Helper::Voice).is_none());
}

#[test]
fn interrupted_disputed_bluetooth_request_uses_full_shutdown_grace() {
    let (mut state, _, session) = active(Bearer::Cs);
    let disputed = control(&mut state, 10, 1, bluetooth(10), Outcome::Unknown);
    let interrupted = state.interrupt(OWNER).unwrap();
    let cmds = drain(&mut state, 11, interrupted);
    assert!(
        matches!(cmds.as_slice(), [Command::Stop { session: s, grace_ms: HFP_STOP_MS }, Command::Stop { grace_ms: WAKE_STOP_MS, .. }] if *s == session)
    );
    assert!(!state.released());
    let cleanup = observe(
        &mut state,
        12,
        Event::Reconciled {
            ticket: disputed,
            applied: true,
        },
    );
    assert!(matches!(
        cleanup.as_slice(),
        [Command::Control(None), Command::Ringback(false)]
    ));
    assert!(state.released());
}

#[test]
fn rejected_retirement_cannot_be_reported_as_release() {
    let (mut state, _, _) = active(Bearer::Cs);
    let cleanup = state.interrupt(OWNER).unwrap().effect.unwrap();
    let rejected = result(&mut state, 10, cleanup.ticket, Outcome::Rejected);
    drain(&mut state, 10, rejected);
    assert!(!state.released() && state.uncertain());
    assert!(matches!(
        state.observe(
            OWNER,
            11,
            Event::Reconciled {
                ticket: cleanup.ticket,
                applied: false
            }
        ),
        Err(Error::WrongState)
    ));
    observe(
        &mut state,
        12,
        Event::Reconciled {
            ticket: cleanup.ticket,
            applied: true,
        },
    );
    assert!(state.released());
}

#[test]
fn failed_end_of_call_unlink_blocks_cross_sim_handoff() {
    let (mut state, _, _) = active(Bearer::Ims);
    control(
        &mut state,
        10,
        1,
        Request::SetMute(true),
        Outcome::Confirmed,
    );
    let cleanup = state
        .observe(OWNER, 11, batch(&[]))
        .unwrap()
        .effect
        .unwrap();
    let rejected = result(&mut state, 12, cleanup.ticket, Outcome::Rejected);
    let stops = drain(&mut state, 12, rejected);
    assert!(matches!(
        stops.as_slice(),
        [Command::Stop { .. }, Command::Stop { .. }]
    ));
    assert!(!state.quiescent() && state.uncertain());
    assert!(matches!(
        state.observe(
            OWNER,
            13,
            Event::Reconciled {
                ticket: cleanup.ticket,
                applied: false
            }
        ),
        Err(Error::WrongState)
    ));
    observe(
        &mut state,
        14,
        Event::Reconciled {
            ticket: cleanup.ticket,
            applied: true,
        },
    );
    assert!(state.quiescent());
}

fn with_peer(call: &Call, holds: bool) -> Event<'_> {
    Event::Calls(Calls {
        list: std::slice::from_ref(call),
        volte_path: Some(call.id),
        peer_hold: holds,
        ..Calls::default()
    })
}

fn files(commands: &[Command]) -> Vec<Option<String>> {
    let file = |c: &Command| match c {
        Command::Control(c) => Some(c.map(|c| c.to_string())),
        Command::Start(_) | Command::Stop { .. } => panic!("the helper keeps running"),
        _ => None,
    };
    commands.iter().filter_map(file).collect()
}

/// The user's own mute comes back exactly as it was, whatever happened to it
/// while the other side held the call.
#[test]
fn a_holding_peer_silences_the_microphone_and_leaves_the_choice_of_the_user() {
    for before in [false, true] {
        for during in [None, Some(false), Some(true)] {
            let (mut s, leg, _) = active(Bearer::Ims);
            if before {
                control(&mut s, 2, 1, Request::SetMute(true), Outcome::Confirmed);
            }
            let held = files(&observe(&mut s, 3, with_peer(&leg, true)));
            assert_eq!(held, [Some("route=earpiece\nmute=1\n".to_owned())]);
            assert_eq!(
                s.properties().mute,
                before,
                "only the user moves the button"
            );
            assert_eq!(s.peer_hold_due(), None);
            // The same roster again needs no second write.
            assert!(files(&observe(&mut s, 4, with_peer(&leg, true))).is_empty());
            if let Some(on) = during {
                control(&mut s, 5, 2, Request::SetMute(on), Outcome::Confirmed);
                assert!(s.control().unwrap().mute);
                assert_eq!(s.properties().mute, on);
            }
            let user = during.unwrap_or(before);
            let back = files(&observe(&mut s, 6, with_peer(&leg, false)));
            let file = user.then(|| "route=earpiece\nmute=1\n".to_owned());
            assert_eq!(back, [file]);
            assert_eq!(s.properties().mute, user);
        }
    }
}

#[test]
fn a_hold_keeps_the_route_and_ends_with_the_call() {
    let (mut s, leg, _) = active(Bearer::Ims);
    control(&mut s, 2, 1, Request::SetSpeaker(true), Outcome::Confirmed);
    let held = files(&observe(&mut s, 3, with_peer(&leg, true)));
    assert_eq!(held, [Some("route=speaker\nmute=1\n".to_owned())]);
    let back = files(&observe(&mut s, 4, with_peer(&leg, false)));
    assert_eq!(back, [Some("route=speaker\nmute=0\n".to_owned())]);
    observe(&mut s, 5, with_peer(&leg, true));
    let end = observe(&mut s, 6, Event::Calls(Calls::default()));
    assert!(end[0] == Command::Control(None));
    assert!(s.quiescent() && s.control().is_none() && !s.properties().mute);
    // The next call starts with an open microphone.
    let next = observe(&mut s, 7, batch(&[leg]));
    assert!(!next.iter().any(|c| matches!(c, Command::Control(_))));
}

#[test]
fn a_refused_microphone_change_is_repeated_and_the_call_goes_on() {
    for holds in [true, false] {
        let (mut s, leg, session) = active(Bearer::Ims);
        if !holds {
            observe(&mut s, 2, with_peer(&leg, true));
        }
        let mut now = 3;
        let first = s.observe(OWNER, now, with_peer(&leg, holds)).unwrap();
        let mut effect = first.effect.unwrap();
        for _ in 0..3 {
            let u = result(&mut s, now, effect.ticket, Outcome::Rejected);
            assert_eq!(u.fault, Some(Error::Rejected));
            drain(&mut s, now, u_without_fault(u));
            assert_eq!(s.peer_hold_due(), Some(holds));
            assert!(!s.uncertain() && s.session(Helper::Voice) == Some(session));
            let at = s.deadline_ns().unwrap();
            assert_eq!(at, now + 1_000_000_000);
            assert!(s
                .observe(OWNER, at - 1, Event::Tick)
                .unwrap()
                .effect
                .is_none());
            effect = s.observe(OWNER, at, Event::Tick).unwrap().effect.unwrap();
            assert!(matches!(effect.command, Command::Control(c) if c.is_some() == holds));
            now = at;
        }
        assert!(result(&mut s, now, effect.ticket, Outcome::Confirmed)
            .effect
            .is_none());
        assert_eq!((s.peer_hold_due(), s.deadline_ns()), (None, None));
    }
}

fn u_without_fault(u: Update) -> Update {
    Update { fault: None, ..u }
}

fn found(session: Session, call: Id, at: u64) -> Event<'static> {
    Event::Headset {
        session,
        call,
        connected: true,
        monotonic_ns: at,
    }
}

/// 25.12.2026: the voice came to the headset 1.5 s after the answer. The way
/// there begins with the first tone, and nothing is left to do later.
#[test]
fn the_headset_has_a_dialed_call_before_its_answer() {
    for bearer in [Bearer::Ims, Bearer::Cs] {
        let id = ids(OWNER)[0];
        let mut state = State::new(OWNER);
        observe(&mut state, 1, batch(&[call(id, bearer, Phase::Dialing)]));
        assert_eq!(state.should_probe(2, true), None);
        let rings = call(id, bearer, Phase::RingingOut);
        observe(&mut state, 3, batch(&[rings]));
        let session = state.session(Helper::Voice).unwrap();
        assert_eq!(state.should_probe(4, true), Some((session, id)));
        let ops = observe(&mut state, 5, found(session, id, 5));
        assert!(matches!(
            ops[..],
            [Command::Control(Some(Control { bt: Some(5), .. }))]
        ));
        let status = Some("5 active");
        observe(&mut state, 6, Event::BluetoothPoll { session, status });
        // The answer is no step of the route, and the helper stays the same.
        let ops = observe(&mut state, 7, batch(&[call(id, bearer, Phase::Active)]));
        assert!(ops == [Command::Ringback(false)]);
        assert!(state.properties().bluetooth_active && state.talking(id));
        assert_eq!(state.session(Helper::Voice), Some(session));
    }
}

/// Busy, no answer or given up: the headset gets its music back at once.
#[test]
fn a_call_without_an_answer_leaves_the_headset() {
    for active in [false, true] {
        let id = ids(OWNER)[0];
        let mut state = State::new(OWNER);
        observe(
            &mut state,
            1,
            batch(&[call(id, Bearer::Ims, Phase::RingingOut)]),
        );
        let session = state.session(Helper::Voice).unwrap();
        observe(&mut state, 2, found(session, id, 2));
        if active {
            let status = Some("2 active");
            observe(&mut state, 3, Event::BluetoothPoll { session, status });
        }
        let ops = observe(&mut state, 4, batch(&[]));
        assert!(
            ops[..3]
                == [
                    Command::Control(None),
                    Command::Ringback(false),
                    Command::Stop {
                        session,
                        grace_ms: HFP_STOP_MS
                    }
                ]
        );
        assert!(state.quiescent());
    }
}

/// One attempt while it rings. It takes nothing from the conversation, and
/// the choice of the person counts for both.
#[test]
fn what_fails_while_it_rings_is_tried_again_with_the_answer() {
    for declined in [false, true] {
        let id = ids(OWNER)[0];
        let rings = call(id, Bearer::Ims, Phase::RingingOut);
        let mut state = State::new(OWNER);
        observe(&mut state, 1, batch(&[rings]));
        let session = state.session(Helper::Voice).unwrap();
        observe(&mut state, 2, found(session, id, 2));
        if declined {
            let off = Request::SetBluetooth {
                on: false,
                monotonic_ns: 0,
            };
            let update = state.prepare(OWNER, 1, 3, off).unwrap();
            drain(&mut state, 3, update);
        }
        let status = Some("2 reverted");
        observe(&mut state, 4, Event::BluetoothPoll { session, status });
        assert!(state.local_audio_ready());
        assert_eq!(state.should_probe(60_000_000_000, true), None);
        let now = 60_000_000_001;
        observe(
            &mut state,
            now,
            batch(&[call(id, Bearer::Ims, Phase::Active)]),
        );
        let next = (!declined).then_some((session, id));
        assert_eq!(state.should_probe(now, true), next);
        assert_eq!(state.headset_failures(), 0);
    }
}

/// Another call beside the ringing one takes the voice back to the phone.
#[test]
fn a_second_call_ends_the_way_of_a_ringing_one() {
    let [id, other] = ids(OWNER);
    let rings = call(id, Bearer::Cs, Phase::RingingOut);
    let mut state = State::new(OWNER);
    observe(&mut state, 1, batch(&[rings]));
    let session = state.session(Helper::Voice).unwrap();
    observe(&mut state, 2, found(session, id, 2));
    observe(
        &mut state,
        3,
        batch(&[rings, call(other, Bearer::Cs, Phase::Waiting)]),
    );
    assert!(!state.properties().bluetooth_requested);
    assert_eq!(state.should_probe(4, true), None);
}
