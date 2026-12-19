use super::*;
use bearer::{Request, Slot, Target};

const FIRST: Binding = Binding {
    slot: Slot::One,
    generation: 7,
};
const SECOND: Binding = Binding {
    slot: Slot::Two,
    generation: 9,
};
type Fixture = LinkSlot<Vec<Binding>>;

fn bind(values: &mut Vec<Binding>, owner: Binding) -> Result<()> {
    values.push(owner);
    Ok(())
}

#[test]
fn cold_link_attaches_only_the_current_pair_without_replaying_requests() {
    let mut slot: Fixture = LinkSlot(Ok(None));
    let connect = Request::SimpleConnect(Default::default());
    // Link is missing at the first pre-claim observation. The second SIM
    // changes generation before a complete interface can be supplied.
    for pair in [[Some(FIRST), None], [Some(FIRST), Some(SECOND)]] {
        assert!(!slot
            .attach(pair, || Ok(None::<(u8, _)>), bind, |_| unreachable!())
            .unwrap());
        for req in [connect, Request::BearerConnect] {
            assert_eq!(slot.admit(req), Err(Error::WrongState));
        }
        for req in [
            Request::CreateBearer,
            Request::DeleteBearer(Target::All),
            Request::SimpleDisconnect(Target::All),
            Request::BearerDisconnect,
        ] {
            assert!(slot.admit(req).is_ok());
        }
    }
    let next = Binding {
        generation: SECOND.generation + 1,
        ..SECOND
    };
    let pair = [Some(FIRST), Some(next)];
    let mut accepted = Vec::new();
    assert!(slot
        .attach(
            pair,
            || Ok(Some((21, Vec::new()))),
            bind,
            |fd| {
                accepted.push(fd);
                Ok(())
            }
        )
        .unwrap());
    assert_eq!(slot.active().unwrap(), &[FIRST, next]);
    assert!(slot.admit(connect).is_ok());
    assert!(slot.admit(Request::BearerConnect).is_ok());
    assert!(!slot
        .attach(pair, || unreachable!(), bind, |_: u8| unreachable!())
        .unwrap());
    assert_eq!(accepted, [21]);
}

#[test]
fn an_already_attached_profile_never_probes_again() {
    let mut slot = LinkSlot(Ok(Some(vec![SECOND])));
    assert!(!slot
        .attach(
            [None, Some(SECOND)],
            || unreachable!(),
            bind,
            |_: u8| unreachable!()
        )
        .unwrap());
    assert_eq!(slot.active().unwrap(), &[SECOND]);
}

#[test]
fn an_invalid_owner_or_incomplete_handoff_fails_once() {
    for case in 0..5 {
        let mut slot: Fixture = LinkSlot(Ok(None));
        let mut calls = 0;
        let mut pair = [Some(FIRST), Some(SECOND)];
        if case == 0 {
            pair.swap(0, 1);
        }
        if case == 1 {
            pair[0].as_mut().unwrap().generation = 0;
        }
        let result = slot.attach(
            pair,
            || {
                if case == 2 {
                    return Err(Error::Stale);
                }
                Ok(Some((11, Vec::new())))
            },
            |values, owner| {
                if case == 3 && owner == SECOND {
                    return Err(Error::Stale);
                }
                bind(values, owner)
            },
            |_| {
                calls += 1;
                Err(Error::Stale)
            },
        );
        assert_eq!(result, Err(Error::Stale));
        assert_eq!(calls, usize::from(case == 4));
        assert!(!slot.ready());
        assert_eq!(slot.admit(Request::BearerConnect), Err(Error::Aborted));
        assert_eq!(
            slot.attach(pair, || unreachable!(), bind, |_: u8| unreachable!()),
            Err(Error::Aborted)
        );
    }
}
