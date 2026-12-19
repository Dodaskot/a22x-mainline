//! A confirmed lookup claim is never left behind without a request, and a
//! hold without a home network and without outstanding work is not final.
//! The order of events follows a start of the A22x where SIM2 stayed held.
#[allow(dead_code)]
mod common;

use a22x_profile_auto::*;
use common::*;

const TURN: u64 = 150_000_000;

/// The kernel already accepted a SIM2 HOME request in this modem run, so
/// the receipt is not untouched. Nothing about that request is pending.
fn touched(ps_event: u64) -> Cut {
    let mut c = cut();
    c.receipts[1] = Receipt {
        serial: 1,
        phase: 4,
        event: 0,
    };
    c.ps_event = ps_event;
    c
}

fn busy_primary(mut s: Snapshot) -> Snapshot {
    s.evidence.primary_query_done = false;
    s
}

/// The packet event of SIM2 moved after the inspection.
fn moved() -> Snapshot {
    sample(2, 2, 3, 3, 4, 6)
}

fn inspected(
    state: &mut State,
    t: Ticket,
    at: u64,
    s: Snapshot,
    cut: Cut,
    lookup: Lookup,
) -> Update {
    assert!(t.effect() == Effect::Inspect);
    state
        .complete(t, clock(at), s, Completion::Inspected { cut, lookup })
        .unwrap()
}

#[derive(Clone, Copy, Debug)]
enum Cause {
    /// The SIM2 registration moved between the inspection and the claim.
    Moved,
    /// SIM1 read its own home network while SIM2 claimed the lookup.
    PrimaryBusy,
}

/// boot0-held: inspect, claim-lookup confirmed, gate Next without begin,
/// a PrimaryQuery reason in the pause, a new inspection and then Held for
/// good. The fix begins on the claim this owner still holds.
#[test]
fn a_postponed_claim_begins_on_the_next_inspection_of_a_touched_ring() {
    for cause in [Cause::Moved, Cause::PrimaryBusy] {
        let mut state = State::new(true);
        let mut now = START;
        // SIM2 is ready while SIM1 still reads its own home network.
        let out = state
            .track(CARD, clock(now), busy_primary(ready()))
            .unwrap();
        assert!(out.ticket.is_none(), "{cause:?}");
        assert_eq!(state.gate(), Gate::PrimaryQuery);
        assert!(state.diagnosis() == Some(Diagnosis::Reason(Gate::PrimaryQuery)));

        // profile step inspect ... done; gate Pending None work Idle.
        now += TURN;
        let t = state
            .track(CARD, clock(now), ready())
            .unwrap()
            .ticket
            .unwrap();
        let claim = inspected(&mut state, t, now + 1, ready(), touched(5), Lookup::Absent)
            .ticket
            .unwrap();
        assert!(claim.effect() == Effect::ClaimLookup);
        assert_eq!((state.gate(), state.work()), (Gate::Pending, Work::Idle));

        // error InProgress, data turn deferred, then one more quiet turn.
        for _ in 0..2 {
            now += TURN;
            let out = state.track(CARD, clock(now), ready()).unwrap();
            assert!(out.ticket.is_none() && state.pending() == Some(claim));
            assert_eq!(state.gate(), Gate::Pending);
        }

        // claim-lookup confirmed, but the fresh sample no longer fits the
        // cut: gate Next None work Idle, no begin in this turn.
        now += 1;
        let after = match cause {
            Cause::Moved => moved(),
            Cause::PrimaryBusy => busy_primary(ready()),
        };
        let out = state
            .complete(
                claim,
                clock(now),
                after,
                Completion::Claimed(Outcome::Confirmed),
            )
            .unwrap();
        assert!(out.ticket.is_none() && out.close_reader, "{cause:?}");
        assert_eq!((state.gate(), state.work()), (Gate::Next, Work::Idle));
        let paused = now;

        // SIM1's own lookup ends (Rejected); Next PrimaryQuery, then Next None.
        let current = match cause {
            Cause::Moved => moved(),
            Cause::PrimaryBusy => ready(),
        };
        now += TURN;
        let out = state
            .track(CARD, clock(now), busy_primary(current))
            .unwrap();
        assert!(out.ticket.is_none());
        assert_eq!(state.gate(), Gate::Next);
        assert!(state.diagnosis() == Some(Diagnosis::Reason(Gate::PrimaryQuery)));
        now += TURN;
        assert!(state
            .track(CARD, clock(now), current)
            .unwrap()
            .ticket
            .is_none());
        assert_eq!(state.gate(), Gate::Next);

        // profile step inspect ... done. The marker is this owner's own
        // claim, so the request follows instead of a permanent hold.
        now = paused + SEC;
        let t = state
            .track(CARD, clock(now), current)
            .unwrap()
            .ticket
            .unwrap();
        let origin = touched(current.current.sample().ps().unwrap().event);
        let begin = inspected(&mut state, t, now, current, origin, Lookup::Unpaired)
            .ticket
            .unwrap_or_else(|| panic!("{cause:?}: held as {:?}", state.work()));
        assert!(begin.effect() == Effect::Begin, "{cause:?}");
        assert_ne!(state.work(), Work::Held);
        assert!(state.authorize(begin, clock(now), current, Recheck::Begin(origin)));
        let out = state
            .complete(
                begin,
                clock(now),
                current,
                Completion::Begun(Outcome::Confirmed),
            )
            .unwrap();
        assert!(out.ticket.is_none() && state.unresolved().is_none());
        assert_eq!(state.work(), Work::Reading);
    }
}

/// A Begin refused before the journal could spend the claim leaves the same
/// marker. The next inspection may begin on it again, within BEGIN_TRIES.
#[test]
fn a_refused_begin_keeps_the_claim_for_the_next_inspection() {
    let mut state = State::new(true);
    let t = state
        .track(CARD, clock(START), ready())
        .unwrap()
        .ticket
        .unwrap();
    let claim = inspected(&mut state, t, START, ready(), touched(5), Lookup::Absent)
        .ticket
        .unwrap();
    let begin = state
        .complete(
            claim,
            clock(START),
            ready(),
            Completion::Claimed(Outcome::Confirmed),
        )
        .unwrap()
        .ticket
        .unwrap();
    assert!(begin.effect() == Effect::Begin);
    let out = state
        .complete(
            begin,
            clock(START + 1),
            ready(),
            Completion::Begun(Outcome::Rejected),
        )
        .unwrap();
    assert!(out.ticket.is_none() && state.unresolved().is_none());
    assert_eq!((state.gate(), state.work()), (Gate::Next, Work::Idle));
    let now = START + 1 + SEC;
    let t = state
        .track(CARD, clock(now), ready())
        .unwrap()
        .ticket
        .unwrap();
    let again = inspected(&mut state, t, now, ready(), touched(5), Lookup::Unpaired)
        .ticket
        .unwrap();
    assert!(again.effect() == Effect::Begin);

    // Once a request may have left, the claim is spent: a later marker
    // without a pair on a touched ring is someone else's and is held.
    assert!(state.authorize(again, clock(now), ready(), Recheck::Begin(touched(5))));
    let _ = state
        .complete(
            again,
            clock(now),
            ready(),
            Completion::Begun(Outcome::Confirmed),
        )
        .unwrap();
    let poll = state
        .track(CARD, clock(now + FIRST_POLL_NS), ready())
        .unwrap()
        .ticket
        .unwrap();
    let _ = state
        .complete(
            poll,
            clock(now + FIRST_POLL_NS),
            ready(),
            Completion::Unsent,
        )
        .unwrap();
    let later = now + FIRST_POLL_NS + 3 * SEC;
    let t = state
        .track(CARD, clock(later), ready())
        .unwrap()
        .ticket
        .unwrap();
    let mut spent = touched(5);
    spent.receipts[1].serial = 2;
    let out = inspected(&mut state, t, later, ready(), spent, Lookup::Unpaired);
    assert!(out.ticket.is_none());
    assert_eq!(state.work(), Work::Held);
}

/// boot-1-good: claim-lookup and begin within one turn, then the reply, the
/// pair claim and the home network. The touched ring makes no difference.
#[test]
fn the_good_start_still_claims_begins_polls_and_publishes() {
    let mut state = State::new(true);
    let t = state
        .track(CARD, clock(START), ready())
        .unwrap()
        .ticket
        .unwrap();
    let origin = touched(5);
    let claim = inspected(&mut state, t, START, ready(), origin, Lookup::Absent)
        .ticket
        .unwrap();
    assert!(claim.effect() == Effect::ClaimLookup);
    let begin = state
        .complete(
            claim,
            clock(START),
            ready(),
            Completion::Claimed(Outcome::Confirmed),
        )
        .unwrap()
        .ticket
        .unwrap();
    assert!(begin.effect() == Effect::Begin);
    assert!(state.authorize(begin, clock(START), ready(), Recheck::Begin(origin)));
    let _ = state
        .complete(
            begin,
            clock(START),
            ready(),
            Completion::Begun(Outcome::Confirmed),
        )
        .unwrap();
    assert_eq!((state.gate(), state.work()), (Gate::Pending, Work::Reading));
    let now = START + FIRST_POLL_NS;
    let poll = state
        .track(CARD, clock(now), ready())
        .unwrap()
        .ticket
        .unwrap();
    assert!(poll.effect() == Effect::Poll);
    let mut answer = origin;
    answer.head += 1;
    answer.receipts[1] = Receipt {
        serial: 2,
        phase: 3,
        event: answer.head,
    };
    let pair = state
        .complete(
            poll,
            clock(now),
            ready(),
            Completion::Resolved {
                cut: answer,
                home: home(),
                allowed: true,
            },
        )
        .unwrap()
        .ticket
        .unwrap();
    assert!(matches!(pair.effect(), Effect::ClaimPair(p) if p.serial == 2));
    let out = state
        .complete(
            pair,
            clock(now),
            ready(),
            Completion::Claimed(Outcome::Confirmed),
        )
        .unwrap();
    assert!(out.home == HomeChange::Publish(home()));
    assert_eq!((state.gate(), state.work()), (Gate::Next, Work::Resolved));
}

/// A hold with nothing in flight and no home network plans again after
/// HELD_RETRY_NS with a read-only inspection. Its fallback window stays.
#[test]
fn a_hold_without_home_and_without_work_in_flight_plans_again() {
    let mut state = State::new(true);
    let t = state
        .track(CARD, clock(START), ready())
        .unwrap()
        .ticket
        .unwrap();
    // A marker without a pair that this owner never claimed.
    let out = inspected(&mut state, t, START, ready(), touched(5), Lookup::Unpaired);
    assert!(out.ticket.is_none());
    assert_eq!((state.gate(), state.work()), (Gate::Held, Work::Held));
    let due = START + HELD_RETRY_NS;
    assert_eq!(state.deadline_ns(), Some(due));
    // The paired fallback of the identity owner is still possible at first.
    let mut probe = State::new(true);
    let t2 = probe
        .track(CARD, clock(START), ready())
        .unwrap()
        .ticket
        .unwrap();
    let _ = inspected(&mut probe, t2, START, ready(), touched(5), Lookup::Unpaired);
    assert!(probe
        .accept_fallback(t2, clock(START + SEC), ready(), home())
        .is_ok());

    for at in [START + SEC, due - 1] {
        assert!(state
            .track(CARD, clock(at), ready())
            .unwrap()
            .ticket
            .is_none());
        assert_eq!(state.gate(), Gate::Held);
    }
    let t = state
        .track(CARD, clock(due), ready())
        .unwrap()
        .ticket
        .unwrap();
    assert!(t.effect() == Effect::Inspect);
    assert_eq!(state.work(), Work::Idle);
    // The owner's journal forgets a foreign marker it holds no claim for.
    let claim = inspected(&mut state, t, due, ready(), touched(5), Lookup::Absent)
        .ticket
        .unwrap();
    assert!(claim.effect() == Effect::ClaimLookup);
}

/// An uncertain write keeps its barrier, and a hold with a home network,
/// as for a card attached earlier, stays as it is for data.
#[test]
fn outstanding_or_resolved_holds_do_not_plan_again() {
    let mut state = State::new(true);
    let t = lookup(&mut state);
    let _ = state
        .complete(
            t,
            clock(START),
            ready(),
            Completion::Claimed(Outcome::Unknown),
        )
        .unwrap();
    assert!(state.unresolved() == Some(t));
    let later = START + 2 * HELD_RETRY_NS;
    assert!(state
        .track(CARD, clock(later), ready())
        .unwrap()
        .ticket
        .is_none());
    assert_eq!(
        (state.gate(), state.work()),
        (Gate::Uncertain, Work::Uncertain)
    );

    let mut state = State::new(true);
    restore(&mut state);
    let mut attached = ready();
    attached.evidence.legacy.attach_exists = Some(true);
    let _ = state.track(CARD, clock(START + SEC), attached).unwrap();
    assert_eq!(state.work(), Work::Held);
    assert!(state.home() == Some(home()));
    assert_eq!(state.deadline_ns(), None);
    let out = state.track(CARD, clock(later), attached).unwrap();
    assert!(out.ticket.is_none());
    assert_eq!((state.gate(), state.work()), (Gate::Held, Work::Held));
}
