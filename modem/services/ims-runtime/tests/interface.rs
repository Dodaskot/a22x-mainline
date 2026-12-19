use a22x_ims_runtime::{iface::*, Binding, Error, Outcome, Slot};
const OWNER: Binding = Binding {
    slot: Slot::Two,
    generation: 7,
};
const OTHER: Binding = Binding {
    slot: Slot::One,
    generation: 7,
};
const NEXT: Binding = Binding {
    slot: Slot::Two,
    generation: 8,
};
const S: u64 = 1_000_000_000;
const SAMPLE: Sample = Sample {
    generation: Generation {
        run_ns: 3,
        epoch: 1,
        card_event: 2,
    },
    link: Link::Missing,
    sim_ready: true,
    ps: 6,
    ps_act: 33,
    helper_running: false,
};

#[test]
fn one_owner_one_stage_no_retry_even_when_time_advances() {
    assert!(matches!(Interface::new(OTHER), Err(Error::InvalidArgs)));
    for action in [Action::Define, Action::Activate, Action::Configure] {
        let mut m = Interface::new(OWNER).unwrap();
        let sample = if action == Action::Configure {
            Sample {
                link: Link::Alias,
                ..SAMPLE
            }
        } else {
            SAMPLE
        };
        if action == Action::Activate {
            let i = m.issue(OWNER, 1, S, sample, Action::Define).unwrap();
            m.complete(i, Outcome::Confirmed).unwrap();
        }
        let i = m.issue(OWNER, 2, S, sample, action).unwrap();
        assert_eq!(m.plan(OWNER, 2 * S, Some(sample)), Ok(Plan::Blocked));
        assert_eq!(
            m.issue(OWNER, 3, 2 * S, sample, action),
            Err(Error::WrongState)
        );
        m.complete(i, Outcome::Unknown).unwrap();
        assert_eq!(m.uncertain(), Some(i));
        assert_eq!(m.complete(i, Outcome::Confirmed), Err(Error::Stale));
        assert_eq!(m.plan(OWNER, 10000 * S, Some(sample)), Ok(Plan::Blocked));
        assert_eq!(
            m.reconcile(
                Intent {
                    binding: OTHER,
                    ..i
                },
                Outcome::Confirmed
            ),
            Err(Error::Stale)
        );
        assert_eq!(m.reconcile(i, Outcome::Unknown), Err(Error::InvalidArgs));
        m.interrupt(OWNER).unwrap();
        assert_eq!(m.rebind(NEXT), Err(Error::InProgress));
        m.reconcile(i, Outcome::Confirmed).unwrap();
        assert_eq!(m.reconcile(i, Outcome::Rejected), Err(Error::Stale));
        m.rebind(NEXT).unwrap();
        assert_eq!(
            m.issue(NEXT, 2, 10000 * S, sample, action),
            Err(Error::Stale)
        );
        assert_eq!(m.plan(NEXT, S, Some(sample)), Err(Error::Stale));
        assert_eq!(m.plan(OWNER, 10000 * S, Some(sample)), Err(Error::Stale));
        assert_ne!(
            m.plan(NEXT, 10000 * S, Some(sample)),
            Ok(Plan::Request(Action::Activate))
        );
    }
}
#[test]
fn invalidation_and_known_rejection_cannot_activate() {
    let changed = Sample {
        generation: Generation {
            card_event: 4,
            ..SAMPLE.generation
        },
        ..SAMPLE
    };
    for interim in [
        None,
        Some(changed),
        Some(Sample {
            sim_ready: false,
            ..SAMPLE
        }),
        Some(Sample {
            link: Link::Alias,
            ..SAMPLE
        }),
    ] {
        let mut m = Interface::new(OWNER).unwrap();
        let i = m.issue(OWNER, 1, 0, SAMPLE, Action::Define).unwrap();
        assert_eq!(m.plan(OWNER, S, interim), Ok(Plan::Blocked));
        m.complete(i, Outcome::Confirmed).unwrap();
        assert_eq!(m.plan(OWNER, 2 * S, Some(SAMPLE)), Ok(Plan::Until(60 * S)));
        let x = m.issue(OWNER, 2, 2 * S, changed, Action::Define).unwrap();
        m.complete(x, Outcome::Rejected).unwrap();
        assert_eq!(
            m.issue(OWNER, 3, 3 * S, changed, Action::Activate),
            Err(Error::WrongState)
        );
        assert_eq!(m.plan(OWNER, 3 * S, Some(changed)), Ok(Plan::Until(62 * S)));
    }
}
#[test]
fn interrupted_pending_operation_survives_generation_change() {
    let mut m = Interface::new(OWNER).unwrap();
    let i = m.issue(OWNER, 1, 0, SAMPLE, Action::Define).unwrap();
    m.interrupt(OWNER).unwrap();
    assert_eq!(m.uncertain(), Some(i));
    assert_eq!(m.rebind(NEXT), Err(Error::InProgress));
    m.reconcile(i, Outcome::Rejected).unwrap();
    m.rebind(NEXT).unwrap();
    assert_eq!(m.plan(NEXT, 59 * S, Some(SAMPLE)), Ok(Plan::Until(60 * S)));
}
