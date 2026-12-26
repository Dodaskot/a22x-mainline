//! QUEUE-19, QUEUE-20 and QUEUE-22 for a circuit-switched pair on either SIM. Rows are
//! synthetic inventories. No command leaves the test.
mod support;
use cs::Manage;
use support::*;

const RING: &[u8] = &[2, 2, 3];

/// One inventory with (index, direction, state). 1 active, 2 held, 5 incoming
/// and 6 waiting.
fn list(rows: &[(u8, u8, u8)]) -> Vec<u8> {
    let mut data = vec![2, 6, 2, rows.len() as u8];
    for (ident, direction, state) in rows {
        data.extend([0, 0, *ident, *direction, *state, 0, 0, 0]);
    }
    data
}

struct Gsm {
    r: Rig,
    seq: u64,
}

impl Gsm {
    fn frame(&mut self, data: &[u8]) -> Update<'static> {
        self.seq += 1;
        self.r.frame(self.seq, data).unwrap()
    }
    fn manage(&mut self, req: R<'static>) -> (u64, Manage) {
        let update = self.r.req(req).unwrap();
        assert!(update.reply.is_none());
        match update.intent {
            Some(Intent::Cs(cs::Intent::Manage(c))) if c.binding == self.r.owner => {
                (c.serial, c.operation)
            }
            _ => panic!("expected one management command"),
        }
    }
    fn written(&mut self, serial: u64) {
        let event = Event::Cs(cs::Event::Management {
            serial,
            outcome: Outcome::Confirmed,
        });
        let _ = self.r.event(event).unwrap();
    }
}

/// An outgoing call (index 7), optionally put on hold.
fn talking(owner: Binding, held: bool) -> (Gsm, Id) {
    let mut r = Rig::with_groups(owner, true, false);
    let a = r.draft();
    let start = ticket(r.req(R::Start(a)).unwrap());
    let _ = r.cs_write(start);
    let mut g = Gsm { r, seq: 0 };
    let _ = g.frame(&list(&[(7, 1, 1)]));
    if held {
        let (serial, op) = g.manage(R::SetHeld(a, true));
        assert_eq!(op, Manage::HoldAndAccept);
        g.written(serial);
        let _ = g.frame(&list(&[(7, 1, 2)]));
    }
    assert_eq!(g.r.state(a), if held { Phase::Held } else { Phase::Active });
    (g, a)
}

/// The same with a second caller (index 8), rows in either order.
fn pair(owner: Binding, swapped: bool) -> (Gsm, Id, Id) {
    let (mut g, a) = talking(owner, false);
    let _ = g.frame(RING);
    let mut rows = [(7, 1, 1), (8, 0, 6)];
    if swapped {
        rows.reverse();
    }
    let b = g.frame(&list(&rows)).announce[0].unwrap();
    assert_eq!(g.r.state(b), Phase::Waiting);
    (g, a, b)
}

fn cases() -> impl Iterator<Item = (Binding, bool)> {
    [ONE, TWO]
        .into_iter()
        .flat_map(|owner| [false, true].map(|swapped| (owner, swapped)))
}

// QUEUE-19: the network state of the addressed call selects the command.
#[test]
fn a_waiting_call_needs_the_swap_and_a_lone_one_the_plain_answer() {
    for (owner, swapped) in cases() {
        for state in [5, 6] {
            let (mut g, a, b) = pair(owner, swapped);
            assert_eq!(g.r.req(R::Answer(a)).err(), Some(Error::WrongState));
            // The conversation ends at the other side. Until the inventory
            // confirms the remaining caller, neither command is right.
            let _ = g.frame(&[2, 5, 3, 0, 0, 7, 4]);
            assert_eq!((g.r.state(a), g.r.state(b)), (Phase::Ended, Phase::Waiting));
            assert!(g.r.req(R::Answer(b)).is_err());
            let _ = g.frame(&list(&[(8, 0, state)]));
            assert_eq!(g.r.state(b), Phase::Incoming);
            let t = ticket(g.r.req(R::Answer(b)).unwrap());
            assert_eq!(t.object(), b);
        }
        let (mut g, a, b) = pair(owner, swapped);
        let (serial, op) = g.manage(R::Answer(b));
        assert_eq!(op, Manage::HoldAndAccept);
        g.written(serial);
        let _ = g.frame(&list(&[(7, 1, 2), (8, 0, 1)]));
        assert_eq!((g.r.state(a), g.r.state(b)), (Phase::Held, Phase::Active));
    }
}

// QUEUE-20: hanging up releases one index and never answers the caller.
#[test]
fn ending_the_conversation_leaves_the_second_caller_ringing() {
    for (owner, swapped) in cases() {
        let (mut g, a, b) = pair(owner, swapped);
        let (serial, op) = g.manage(R::Hangup(a));
        assert_eq!(op, Manage::Release(7));
        g.written(serial);
        let update = g.frame(&list(&[(8, 0, 5)]));
        assert!(update.intent.is_none(), "no automatic answer");
        assert_eq!(
            (g.r.state(a), g.r.state(b)),
            (Phase::Ended, Phase::Incoming)
        );
        // The replacement is a different request with a different command.
        let (mut g, _, _) = pair(owner, swapped);
        assert_eq!(g.manage(R::HangupAndAccept).1, Manage::ReleaseAndAccept);
    }
}

// QUEUE-22: this service places no second GSM call. Each refusal is complete.
#[test]
fn a_second_dial_is_refused_in_every_occupied_state() {
    for (owner, swapped) in cases() {
        for held in [false, true] {
            let (mut g, a) = talking(owner, held);
            let before = g.r.state(a);
            for _ in 0..2 {
                assert_eq!(g.r.req(R::Create("5")).err(), Some(Error::InProgress));
            }
            assert_eq!(g.r.state(a), before);
            assert!(!g.r.s.can_add_call(&g.r.b, owner));
        }
        let (mut g, a, b) = pair(owner, swapped);
        assert_eq!(g.r.req(R::Create("5")).err(), Some(Error::InProgress));
        assert_eq!(
            (g.r.state(a), g.r.state(b)),
            (Phase::Active, Phase::Waiting)
        );
        // While a dial is out, a second tap on it repeats nothing.
        let mut r = Rig::with_groups(owner, true, false);
        let a = r.draft();
        let start = ticket(r.req(R::Start(a)).unwrap());
        assert_eq!(r.req(R::Create("5")).err(), Some(Error::InProgress));
        let _ = r.cs_write(start);
        let again = r.req(R::Start(a)).unwrap();
        assert!(again.intent.is_none() && again.reply.unwrap().result.is_ok());
    }
}
