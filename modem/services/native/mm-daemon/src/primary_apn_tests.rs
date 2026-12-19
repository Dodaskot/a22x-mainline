//! Synthetic observations of the profile owner. No descriptor or bus is used.
use super::*;
use std::cell::Cell;
use std::sync::Arc;

const OLD: &str =
    "type=0x06 apn=prior.test auth=0x00 user_len=0 pass_len=0 pending=0 set=19 reopen=0\n";
const CURRENT: &str =
    "type=0x02 apn=manual.test auth=0x00 user_len=0 pass_len=0 pending=0 set=20 reopen=0\n";

fn pair(card: u64) -> sim::PrimaryPair {
    let mut source = Synthetic {
        peer_event: card,
        ..Default::default()
    };
    let mut raw = [0; 1600];
    let n = home::Source::read(&mut source, home::Node::Dual, &mut raw).unwrap();
    sim::PrimaryPair::from_dual(3, RUN, now(NOW).monotonic_ns, &raw[..n]).unwrap()
}

fn manual<'a>(peer: &'a profile::Service, rev: &'a Arc<()>, session: bool) -> Sample<'a> {
    let mut s = sample(peer);
    s.proof = Some(pair(3));
    s.idle.ims_unregistered = true;
    s.idle.allowed_modes = 8;
    s.inputs.override_exists = true;
    s.inputs.initial = primary::File::ObservedInitial {
        bytes: None,
        revision: rev,
    };
    s.session = session;
    s
}

fn read(row: &str) -> Option<Template> {
    Template::parse(OWNER, RUN, row.as_bytes()).ok()
}

#[derive(Default)]
struct Mock {
    calls: Cell<u32>,
    allow: bool,
    reopen: bool,
}

impl SessionGrant for Mock {
    fn approves(&self, t: primary::Ticket, set: u32, apn: &Apn<'_>, reopen: bool) -> bool {
        self.calls.set(self.calls.get() + 1);
        assert_eq!(t.binding(), OWNER);
        assert_eq!(
            (t.run_ns(), t.card_event(), t.effect()),
            (RUN, 3, primary::Effect::Set)
        );
        assert_eq!(set, 19);
        assert!(apn.fields() == ("ip", "manual.test", None));
        assert_eq!(reopen, self.reopen);
        self.allow
    }
}

#[test]
fn ordinary_selection_and_home_never_probe_the_manual_policy() {
    let rev = Arc::new(());
    let (mut p, peer, data) = resolved();
    let t = now(data.t + STEP);
    for grant in [false, true] {
        let mut automatic = manual(&peer, &rev, false);
        automatic.inputs.override_exists = false;
        assert!(p.advance(automatic, t, true, grant).unwrap().is_none());
        assert!(p.checked(OWNER, RUN, INPUTS, true).is_some());
        assert!(p.pending.is_none());
    }
    let mut p = Primary::default();
    p.bind(OWNER, RUN, 3).unwrap();
    assert!(p
        .advance(manual(&peer, &rev, false), t, true, true)
        .unwrap()
        .is_none());
    assert!(matches!(p.pending.unwrap().step, Step::Home(_)));
    for case in 0..8 {
        let (mut p, peer, _) = resolved();
        let mut s = manual(&peer, &rev, false);
        match case {
            0 => s.proof = None,
            1 => s.inputs.initial = primary::File::Missing,
            2 => s.idle.data_enabled = false,
            3 => s.idle.owns_bus_name = false,
            4 => s.idle.mms_idle = false,
            5 => s.idle.radio_on = false,
            6 => s.radio.packet = 1,
            _ => {}
        }
        assert!(p.advance(s, t, case != 7, true).unwrap().is_none());
        assert!(p.pending.is_none() && p.apn(OWNER).is_none());
    }
}

#[test]
fn match_is_read_only_and_an_unchanged_policy_does_not_poll() {
    for (row, matched) in [
        (CURRENT, Some(20)),
        (OLD, None),
        ("bad", None),
        (&CURRENT.replace("set=20", "set=4294967295"), Some(u32::MAX)),
        (&CURRENT.replace("0x02", "0x06"), None),
        (&CURRENT.replace("pending=0", "pending=1"), None),
    ] {
        let (mut p, peer, data) = resolved();
        let t = now(data.t + STEP);
        let rev = Arc::new(());
        let weak = Arc::downgrade(&rev);
        let s = manual(&peer, &rev, false);
        let inputs = s.inputs;
        let c = p.advance(s, t, true, false).unwrap().unwrap();
        let mut reads = 0;
        let value = p
            .compare(
                c,
                t,
                Some((inputs, true)),
                Some((2, "manual.test", &weak)),
                || {
                    reads += 1;
                    read(row)
                },
                None,
            )
            .unwrap();
        assert_eq!((value, reads), (matched, 1));
        assert!(p.pending.is_none() && p.profile.pending().is_none());
        assert!(p.apn(OWNER).is_none() && p.checked(OWNER, RUN, inputs, true).is_none());
        assert!(p.confirmed_home(OWNER).is_some());
        assert!(p
            .advance(manual(&peer, &rev, false), t, true, false)
            .unwrap()
            .is_none());
        let newer = Arc::new(());
        assert!(p
            .advance(manual(&peer, &newer, false), t, true, false)
            .unwrap()
            .is_some());
    }
}

#[test]
fn matching_readback_plus_a_mock_is_still_not_a_set_or_a_selection() {
    let (mut p, peer, data) = resolved();
    let rev = Arc::new(());
    let weak = Arc::downgrade(&rev);
    let grant = Mock {
        allow: true,
        ..Default::default()
    };
    let t = now(data.t + STEP);
    let s = manual(&peer, &rev, false);
    let inputs = s.inputs;
    let c = p.advance(s, t, true, true).unwrap().unwrap();
    assert_eq!(
        p.compare(
            c,
            t,
            Some((inputs, true)),
            Some((2, "manual.test", &weak)),
            || read(CURRENT),
            Some(&grant)
        )
        .unwrap(),
        Some(20)
    );
    assert!(p
        .advance(manual(&peer, &rev, false), t, true, true)
        .unwrap()
        .is_none());
    assert_eq!(grant.calls.get(), 0);
    assert!(p.pending.is_none() && p.apn(OWNER).is_none() && !p.profile.initial_pending());
}

#[test]
fn explicit_spelling_is_compared_literally_without_enabling_a_set() {
    for (name, observed, kind, granted, expected) in [
        ("Manual.test", "Manual.test", 2, false, Some(20)),
        ("Manual.test", "manual.test", 2, false, None),
        ("Manual.test", "Manual.test", 2, true, Some(20)),
        ("Manual.test", "manual.test", 2, true, None),
        ("manual.test", "Manual.test", 2, true, None),
        ("Manual.test", "Manual.test", 6, true, None),
    ] {
        let (mut p, peer, data) = resolved();
        let t = now(data.t + STEP);
        let rev = Arc::new(());
        let weak = Arc::downgrade(&rev);
        let grant = Mock {
            allow: true,
            ..Default::default()
        };
        let s = manual(&peer, &rev, false);
        let inputs = s.inputs;
        let candidate = p.advance(s, t, true, granted).unwrap().unwrap();
        let row = CURRENT.replace("manual.test", observed);
        let mut reads = 0;
        let result = p
            .compare(
                candidate,
                t,
                Some((inputs, true)),
                Some((kind, name, &weak)),
                || {
                    reads += 1;
                    let first = read(&row).unwrap();
                    first.confirm(read(&row).unwrap()).ok()
                },
                granted.then_some(&grant as &dyn SessionGrant),
            )
            .unwrap();
        assert_eq!((reads, result), (1, expected));
        assert!(p.pending.is_none() && p.profile.pending().is_none());
        assert!(p.apn(OWNER).is_none() && !p.profile.initial_pending());
        assert_eq!(grant.calls.get(), 0);
    }
    let mixed = CURRENT.replace("manual.test", "Manual.test");
    assert!(read(CURRENT)
        .unwrap()
        .confirm(read(&mixed).unwrap())
        .is_err());
}

#[test]
fn invalid_policy_or_replaced_revision_stops_before_reading_control() {
    let rev = Arc::new(());
    let other = Arc::new(());
    let weak = Arc::downgrade(&rev);
    let different = Arc::downgrade(&other);
    for case in 0..7 {
        let (mut p, peer, data) = resolved();
        let t = now(data.t + STEP);
        let s = manual(&peer, &rev, false);
        let mut inputs = s.inputs;
        let c = p.advance(s, t, true, true).unwrap().unwrap();
        let mut policy = Some((2, "manual.test", &weak));
        match case {
            0 => policy = None,
            1 => policy = Some((2, "Manual..test", &weak)),
            2 => policy = Some((7, "manual.test", &weak)),
            3 => policy = Some((2, "manual.test", &different)),
            4 => inputs.override_exists = false,
            5 => inputs = manual(&peer, &other, false).inputs,
            _ => {}
        }
        assert_eq!(
            p.compare(
                c,
                t,
                Some((inputs, case != 6)),
                policy,
                || panic!("unexpected control read"),
                Some(&Mock::default())
            )
            .unwrap(),
            None
        );
        assert!(p.pending.is_none() && p.profile.pending().is_none() && p.apn(OWNER).is_none());
    }
}

fn propose(p: &mut Primary, s: Sample<'_>, t: Clocks, rev: &Weak<()>, grant: &Mock) -> Ticket {
    let inputs = s.inputs;
    let candidate = p.advance(s, t, true, true).unwrap().unwrap();
    assert_eq!(
        p.compare(
            candidate,
            t,
            Some((inputs, true)),
            Some((2, "manual.test", rev)),
            || read(OLD),
            Some(grant)
        )
        .unwrap(),
        None
    );
    let ticket = p.pending.unwrap();
    assert!(matches!(ticket.step, Step::Explicit(..)) && ticket.mutating() && !ticket.begin());
    assert_eq!(grant.calls.get(), 0);
    ticket
}

fn verify<'a>(
    s: &Sample<'_>,
    revision: &'a Weak<()>,
    row: &str,
    grant: &'a Mock,
) -> Option<Verification<'a>> {
    let manual = Manual::read(s.key, s.inputs, (2, "manual.test", revision), || read(row))?;
    Some(Verification { manual, grant })
}

#[test]
fn only_the_exact_verified_mock_can_receive_one_set_and_never_initial() {
    for outcome in [Outcome::Rejected, Outcome::Confirmed, Outcome::Unknown] {
        for session in [false, true] {
            let (mut p, peer, mut data) = resolved();
            let t = now(data.t + STEP);
            let rev = Arc::new(());
            let weak = Arc::downgrade(&rev);
            let grant = Mock {
                allow: true,
                reopen: session,
                ..Default::default()
            };
            let frame = || manual(&peer, &rev, session);
            let ticket = propose(&mut p, frame(), t, &weak, &grant);
            let mut effects = 0;
            let checked = verify(&frame(), &weak, OLD, &grant);
            let result = p.finish_checked(ticket, t, frame(), checked, &mut data, |intent| {
                let Effect::Set { apn, reopen } = intent else {
                    panic!("unexpected effect")
                };
                assert!(apn.fields() == ("ip", "manual.test", None) && reopen == session);
                effects += 1;
                outcome
            });
            assert_eq!(
                result,
                if outcome == Outcome::Unknown {
                    Err(Error::Aborted)
                } else {
                    Ok(())
                }
            );
            assert_eq!((grant.calls.get(), effects), (1, 1));
            assert_eq!(
                p.finish(ticket, t, frame(), &mut data, no_write),
                Err(Error::Stale)
            );
            assert!(p.apn(OWNER).is_none() && !p.profile.initial_pending());
            if outcome == Outcome::Unknown {
                assert!(matches!(
                    p.advance(frame(), now(data.t + 120_000_000_000), true, true),
                    Err(Error::Aborted)
                ));
            }
        }
    }
}

#[test]
fn lost_grant_or_drift_cannot_dispatch_or_reuse_a_ticket() {
    let rev = Arc::new(());
    let weak = Arc::downgrade(&rev);
    let replacement = Arc::new(());
    for case in 0..11 {
        let (mut p, peer, mut data) = resolved();
        let t = now(data.t + STEP);
        let grant = Mock::default();
        let mut s = manual(&peer, &rev, false);
        let ticket = propose(&mut p, manual(&peer, &rev, false), t, &weak, &grant);
        let mut row = OLD.to_owned();
        match case {
            0 | 1 => {}
            2 => s.epoch += 1,
            3 => s.proof = Some(pair(5)),
            4 => s.inputs = manual(&peer, &replacement, false).inputs,
            5 => row = row.replace("set=19", "set=20"),
            6 => row = row.replace("prior.test", "other.test"),
            7 => s.key.owner.generation += 1,
            8 => s.idle.data_enabled = false,
            9 => s.session = true,
            _ => s.idle.no_call = false,
        }
        let checked = if case == 0 {
            None
        } else {
            verify(&s, &weak, &row, &grant)
        };
        assert!(p
            .finish_checked(ticket, t, s, checked, &mut data, no_write)
            .is_err());
        assert_eq!(grant.calls.get(), u32::from(case == 1));
        assert_eq!(
            p.finish(ticket, t, manual(&peer, &rev, false), &mut data, no_write),
            Err(Error::Stale)
        );
        assert!(!p.uncertain());
    }
}
