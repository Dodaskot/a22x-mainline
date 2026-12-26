//! A circuit Start that was refused before the driver. In memory only.
mod support;
use support::*;

fn goes_out_once(owner: Binding) {
    let mut r = Rig::new(owner, false);
    let id = r.draft();
    r.b.drain().for_each(drop);
    for _ in 0..3 {
        r.now += 1;
        let t = ticket(r.req(R::Start(id)).unwrap());
        assert!(r.s.pending(id));
        r.s.withdraw_circuit_start(&mut r.b, t).unwrap();
        assert_eq!((r.state(id), r.why(id)), (Phase::Draft, Reason::None));
        assert!(!r.s.pending(id) && !r.s.action_pending(id));
        assert_eq!((r.b.unresolved(), r.s.deadline_ns()), (None, None));
        assert_eq!(r.b.drain().count(), 0, "nobody hears of it");
        // The same word does not count twice.
        assert_eq!(r.s.withdraw_circuit_start(&mut r.b, t), Err(Error::Stale));
    }
    let t = ticket(r.req(R::Start(id)).unwrap());
    let u = r.cs_write(t);
    assert_eq!(u.reply.unwrap().result, Ok(()));
    assert_eq!(r.state(id), Phase::Dialing);
    assert!(r.req(R::Start(id)).unwrap().intent.is_none());
    // Written is written.
    assert_eq!(r.s.withdraw_circuit_start(&mut r.b, t), Err(Error::Stale));
    assert_eq!(r.state(id), Phase::Dialing);
}

#[test]
fn a_circuit_start_refused_before_the_driver_on_sim1_goes_out_once() {
    goes_out_once(ONE);
}

#[test]
fn a_circuit_start_refused_before_the_driver_on_sim2_goes_out_once() {
    goes_out_once(TWO);
}

#[test]
fn a_circuit_start_in_doubt_or_a_hangup_is_never_taken_back() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, false);
        let id = r.draft();
        let t = ticket(r.req(R::Start(id)).unwrap());
        let _ = r
            .event(Event::Cs(cs::Event::Receipt {
                ticket: t,
                outcome: Outcome::Unknown,
            }))
            .unwrap();
        assert_eq!(r.s.withdraw_circuit_start(&mut r.b, t), Err(Error::Stale));
        assert_eq!(r.b.unresolved(), Some(t));

        let mut r = Rig::new(owner, false);
        let id = r.draft();
        let t = ticket(r.req(R::Start(id)).unwrap());
        let _ = r.cs_write(t);
        let bye = ticket(r.req(R::Hangup(id)).unwrap());
        assert_eq!(r.s.withdraw_circuit_start(&mut r.b, bye), Err(Error::Stale));
        assert_eq!(r.b.unresolved(), Some(bye));
    }
}
