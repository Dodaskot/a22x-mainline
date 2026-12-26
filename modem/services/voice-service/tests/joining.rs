//! QUEUE-14, 15 and 16 at the MM boundary: a held call and the conversation of
//! one line become one conversation at the server of the operator.
mod support;
use ims::client::MultiAction;
use support::*;

const EPOCH: u64 = 20;
const SERVER: LegKey = LegKey {
    position: 3,
    serial: 60,
};

fn deliver(r: &mut Rig, event: E, serial: Option<u64>) -> Update<'static> {
    let n = ims::Notice {
        binding: r.owner,
        serial,
        operation: None,
        kind: N::Voice(event),
    };
    let id = r.s.group_target(r.owner, EPOCH, &n).unwrap();
    r.s.observe_worker(&mut r.b, r.owner, r.now, EPOCH, id, &n)
        .unwrap()
}

fn report(r: &mut Rig, key: LegKey, state: LegState, detail: &str, serial: Option<u64>) {
    let detail = (!detail.is_empty()).then(|| detail.to_owned());
    let _ = deliver(r, E::Leg { key, state, detail }, serial);
    // The sound follows one call of the list it is given, never another one.
    let rows = r.s.audio_snapshot(&r.b).unwrap();
    let calls = rows.calls();
    let listed = |id| calls.list.iter().any(|c| c.id == id);
    assert!(calls.volte_path.is_none_or(listed), "{key:?} {state:?}");
    r.s.current_calls(&r.b, r.owner).unwrap();
}

fn leg(r: &mut Rig, key: LegKey, state: LegState) {
    report(r, key, state, "", None);
}

/// A is held and B is the conversation, on each SIM.
fn rigs() -> impl Iterator<Item = (Rig, Id, Id)> {
    [ONE, TWO].into_iter().map(|owner| {
        let mut r = Rig::new(owner, true);
        r.epoch = Some(EPOCH);
        r.online();
        let a = r.active();
        leg(&mut r, A, LegState::Active);
        assert!(!r.s.can_join(&r.b, a), "a single call");
        let b = r.draft();
        let t = token(r.req(R::Start(b)).unwrap());
        let _ = r.write(t);
        report(&mut r, B, LegState::Dialing, "", Some(t.serial));
        leg(&mut r, A, LegState::Held);
        assert!(!r.s.can_join(&r.b, a), "nobody has answered");
        leg(&mut r, B, LegState::Active);
        (r, a, b)
    })
}

fn joining(r: &mut Rig, a: Id, b: Id) -> u64 {
    assert!(r.s.can_join(&r.b, a) && !r.s.can_join(&r.b, b));
    assert_eq!(r.req(Request::Join(b)).err(), Some(Error::WrongState));
    let t = token(r.req(Request::Join(a)).unwrap());
    assert_eq!(t.operation, Operation::Join { id: a });
    assert_eq!(
        r.s.group_command_target(t, EPOCH).unwrap().map(|v| v.1),
        Some(a)
    );
    assert!(matches!(r.start(t), ims::Command::Join("")));
    let u = r.finish(t, Outcome::Confirmed);
    assert_eq!(u.reply.unwrap().result, Ok(()));
    assert!(r.s.joining(a) && r.s.joining(b));
    t.serial
}

/// The server has the audio and both calls are still their own.
fn called(r: &mut Rig, a: Id, b: Id) {
    let serial = joining(r, a, b);
    report(r, SERVER, LegState::Dialing, "", Some(serial));
    leg(r, B, LegState::Held);
    assert_eq!((r.state(a), r.state(b)), (Phase::Held, Phase::Held));
    for id in [a, b] {
        assert!(!r.s.can_hold(&r.b, id) && !r.s.can_join(&r.b, id));
        assert_eq!(r.req(R::Hangup(id)).err(), Some(Error::InProgress));
    }
    assert!(!r.s.can_add_call(&r.b, r.owner) && r.s.switching());
    leg(r, SERVER, LegState::Alerting);
    leg(r, SERVER, LegState::Active);
    let rows = r.s.audio_snapshot(&r.b).unwrap();
    assert_eq!(rows.calls().multi_pending, Some(a));
}

fn conference(r: &mut Rig, a: Id, b: Id) {
    called(r, a, b);
    leg(r, B, LegState::Joined);
    assert!(r.s.conference_member(b) && !r.s.conference_member(a));
    assert!(r.s.joining(a), "one answer is missing");
    leg(r, A, LegState::Joined);
    assert!(r.s.conference_member(a) && !r.s.joining(a) && !r.s.joining(b));
    assert_eq!((r.state(a), r.state(b)), (Phase::Active, Phase::Active));
}

fn audio(r: &Rig) -> Vec<(Id, audio::Phase, bool)> {
    let rows = r.s.audio_snapshot(&r.b).unwrap();
    let calls = rows.calls().list.iter();
    calls.map(|c| (c.id, c.phase, c.closing)).collect()
}

#[test]
fn two_calls_become_one_conversation_that_holds_and_returns_as_one() {
    for (mut r, a, b) in rigs() {
        conference(&mut r, a, b);
        // One channel, one entry, and digits work from either member.
        assert_eq!(audio(&r).len(), 1);
        let speaker = audio(&r)[0].0;
        for id in [a, b] {
            let request = Request::SendDtmf {
                call: id,
                tones: "1",
            };
            let Some(Intent::Tone { call, .. }) = r.req(request).unwrap().intent else {
                panic!()
            };
            assert_eq!(call, speaker);
            assert!(r.s.can_hold(&r.b, id) && !r.s.can_join(&r.b, id));
        }
        assert!(!r.s.can_add_call(&r.b, r.owner));

        let t = token(r.req(R::SetHeld(a, true)).unwrap());
        let action = MultiAction::Hold;
        assert_eq!(t.operation, Operation::Multi { key: A, action });
        let _ = r.write(t);
        report(&mut r, B, LegState::Held, "manual", None);
        report(&mut r, A, LegState::Held, "manual", Some(t.serial));
        assert_eq!((r.state(a), r.state(b)), (Phase::Held, Phase::Held));
        assert_eq!(audio(&r).len(), 1);
        assert!(!r.s.switching() && r.s.can_hold(&r.b, b));

        let t = token(r.req(R::SetHeld(b, false)).unwrap());
        let action = MultiAction::Accept;
        assert_eq!(t.operation, Operation::Multi { key: B, action });
        let _ = r.write(t);
        report(&mut r, B, LegState::Active, "", Some(t.serial));
        leg(&mut r, A, LegState::Active);
        assert_eq!((r.state(a), r.state(b)), (Phase::Active, Phase::Active));
        assert!(!r.s.switching());
    }
}

#[test]
fn a_hangup_takes_one_member_out_and_the_end_of_the_server_ends_the_rest() {
    for (mut r, a, b) in rigs() {
        conference(&mut r, a, b);
        let t = token(r.req(R::Hangup(b)).unwrap());
        let _ = r.write(t);
        // The other one goes on talking meanwhile.
        assert!(!audio(&r)[0].2);
        // The server can refuse. The member is still there.
        report(&mut r, B, LegState::Failed, "drop", Some(t.serial));
        assert_eq!(r.state(b), Phase::Active);
        let t = token(r.req(R::Hangup(b)).unwrap());
        let _ = r.write(t);
        report(&mut r, B, LegState::Ended, "local", Some(t.serial));
        assert_eq!((r.state(a), r.state(b)), (Phase::Active, Phase::Ended));
        assert!(!r.s.switching() && !r.s.can_add_call(&r.b, r.owner));
        assert_eq!(audio(&r), [(a, audio::Phase::Active, false)]);
        report(&mut r, A, LegState::Ended, "remote", None);
        report(&mut r, SERVER, LegState::Ended, "remote", None);
        let _ = deliver(&mut r, E::MultiDone, None);
        assert!(!r.s.owns_ims() && r.s.active(&r.b).is_none());
    }
}

#[test]
fn a_refused_join_leaves_two_calls() {
    // The worker began nothing.
    for (mut r, a, b) in rigs() {
        let serial = joining(&mut r, a, b);
        let _ = deliver(&mut r, E::MultiRefused("state".into()), Some(serial));
        assert!(!r.s.joining(a) && !r.s.joining(b));
        assert_eq!((r.state(a), r.state(b)), (Phase::Held, Phase::Active));
        assert!(r.s.can_join(&r.b, a));
    }
    // The server did not take the call, and the conversation comes back.
    for (mut r, a, b) in rigs() {
        let serial = joining(&mut r, a, b);
        report(&mut r, SERVER, LegState::Dialing, "", Some(serial));
        leg(&mut r, B, LegState::Held);
        report(&mut r, SERVER, LegState::Ended, "failed:403", None);
        assert!(!r.s.joining(a) && !r.s.joining(b));
        leg(&mut r, B, LegState::Active);
        assert_eq!((r.state(a), r.state(b)), (Phase::Held, Phase::Active));
        assert!(r.s.can_join(&r.b, a), "it can be tried again");
    }
    // The server answered, but took over nobody.
    for (mut r, a, b) in rigs() {
        called(&mut r, a, b);
        report(&mut r, B, LegState::Failed, "join", None);
        assert!(r.s.joining(b), "the other answer is missing");
        report(&mut r, SERVER, LegState::Ended, "failed-join", None);
        leg(&mut r, B, LegState::Active);
        assert!(!r.s.joining(a) && !r.s.conference_member(b));
        assert_eq!((r.state(a), r.state(b)), (Phase::Held, Phase::Active));
    }
}

#[test]
fn a_call_the_server_did_not_take_stays_held_beside_the_conference() {
    for (mut r, a, b) in rigs() {
        called(&mut r, a, b);
        leg(&mut r, B, LegState::Joined);
        report(&mut r, A, LegState::Failed, "join", None);
        assert!(!r.s.joining(a) && r.s.conference_member(b));
        assert!(!r.s.conference_member(a));
        assert_eq!((r.state(a), r.state(b)), (Phase::Held, Phase::Active));
        assert_eq!(audio(&r).len(), 2);
        // The two change places like any two calls.
        let t = token(r.req(R::SetHeld(a, false)).unwrap());
        let _ = r.write(t);
        leg(&mut r, B, LegState::Held);
        report(&mut r, A, LegState::Active, "", Some(t.serial));
        assert_eq!((r.state(a), r.state(b)), (Phase::Active, Phase::Held));
    }
}

#[test]
fn everything_can_end_while_the_server_is_called() {
    for (mut r, a, b) in rigs() {
        let serial = joining(&mut r, a, b);
        assert_eq!(r.req(R::HangupAll).err(), Some(Error::InProgress));
        report(&mut r, SERVER, LegState::Dialing, "", Some(serial));
        let t = token(r.req(R::HangupAll).unwrap());
        assert_eq!(t.operation, Operation::DropAll);
        let _ = r.write(t);
        report(&mut r, SERVER, LegState::Ended, "local", None);
        for key in [A, B] {
            report(&mut r, key, LegState::Ended, "local", None);
        }
        let _ = deliver(&mut r, E::MultiDone, Some(t.serial));
        assert_eq!((r.state(a), r.state(b)), (Phase::Ended, Phase::Ended));
        assert!(!r.s.owns_ims());
    }
}

/// A server that nobody asked for is no part of any call.
#[test]
fn only_the_answer_to_a_request_names_the_server() {
    for (mut r, a, b) in rigs() {
        let event = E::Leg {
            key: SERVER,
            state: LegState::Dialing,
            detail: None,
        };
        let mut n = ims::Notice {
            binding: r.owner,
            serial: None,
            operation: None,
            kind: N::Voice(event),
        };
        assert!(r.s.group_target(r.owner, EPOCH, &n).is_err());
        let serial = joining(&mut r, a, b);
        assert!(r.s.group_target(r.owner, EPOCH, &n).is_err());
        n.serial = Some(serial);
        assert_eq!(r.s.group_target(r.owner, EPOCH, &n), Ok(Some(a)));
    }
}
