//! Direct, in-memory checks of the dormant MM profile callbacks. No
//! descriptor, actual APN control write or Initial submission is used.
use super::*;
use crate::transport::Template;

const OLD: &str =
    "type=0x06 apn=prior.test auth=0x00 user_len=0 pass_len=0 pending=0 set=19 reopen=0\n";
const NEW: &str =
    "type=0x06 apn=data.test auth=0x00 user_len=0 pass_len=0 pending=0 set=20 reopen=0\n";
const LEGACY: &[u8] = b"t_first=1 state=2 act=2 registered=12 pdn=5 blocked=0 stop=0 finished=0 error=0 sms_bad=0 sms_seen=0 sms_acked=0\n";

fn evidence<'a>(peer: &'a profile::Service, row: &str) -> Sample<'a> {
    let mut s = sample(peer);
    s.control = Template::parse(OWNER, RUN, row.as_bytes())
        .ok()
        .map(|t| t.control);
    s.legacy = Some(primary::Legacy::parse(LEGACY).unwrap());
    s.radio.access = 1 << 5;
    s.idle.ims_unregistered = true;
    s.idle.allowed_modes = 8;
    s
}

fn proposed(
    p: &mut Primary,
    peer: &profile::Service,
    time: u64,
    action: primary::Effect,
) -> Ticket {
    let row = if action == primary::Effect::Set {
        OLD
    } else {
        NEW
    };
    let t = p.plan(evidence(peer, row), now(time)).unwrap().unwrap();
    assert!(matches!(t.step, Step::Profile(t) if t.effect() == action));
    assert!(t.mutating() && !t.begin());
    assert_eq!(t.owner(), OWNER);
    t
}

fn set(
    p: &mut Primary,
    peer: &profile::Service,
    data: &mut Synthetic,
    result: Outcome,
) -> Result<()> {
    data.t += STEP;
    let t = proposed(p, peer, data.t, primary::Effect::Set);
    let mut received = 0;
    let done = p.finish(t, now(data.t), evidence(peer, OLD), data, |intent| {
        let Effect::Set { apn, reopen } = intent else {
            panic!("wrong proposal");
        };
        assert_eq!(apn.fields(), ("ipv4v6", "data.test", None));
        assert!(!reopen);
        received += 1;
        result
    });
    assert_eq!(received, 1);
    assert_eq!(
        p.finish(t, now(data.t), evidence(peer, OLD), data, no_write),
        Err(Error::Stale)
    );
    done
}

fn blocked(p: &mut Primary, peer: &profile::Service, data: &mut Synthetic) {
    assert!(p.uncertain());
    assert!(p.confirmed_home(OWNER).is_none());
    data.t += 120_000_000_000;
    assert!(matches!(
        p.plan(evidence(peer, OLD), now(data.t)),
        Err(Error::Aborted)
    ));
    assert!(matches!(
        p.plan(evidence(peer, NEW), now(data.t)),
        Err(Error::Aborted)
    ));
    p.interrupt(OWNER).unwrap();
    assert_eq!(
        p.bind(
            Binding {
                generation: 8,
                ..OWNER
            },
            RUN,
            4
        ),
        Err(Error::InProgress)
    );
}

#[test]
fn no_control_never_sets_and_a_matching_template_never_invents_an_initial() {
    let (mut p, peer, mut data) = resolved();
    for row in [
        "",
        NEW,
        OLD.trim_end(),
        &OLD.replace("pending=0", "pending=1"),
    ] {
        data.t += STEP;
        assert!(p.plan(evidence(&peer, row), now(data.t)).unwrap().is_none());
        assert!(!p.profile.initial_pending());
    }
}

#[test]
fn second_sample_cannot_change_the_identity_configuration_or_call_gate() {
    for case in 0..8 {
        let (mut p, peer, mut data) = resolved();
        data.t += STEP;
        let t = proposed(&mut p, &peer, data.t, primary::Effect::Set);
        let mut fresh = evidence(&peer, OLD);
        match case {
            0 => fresh.key.owner.generation += 1,
            1 => fresh.key.card_event += 1,
            2 => fresh.inputs.override_exists = true,
            3 => fresh.control = evidence(&peer, &OLD.replace("set=19", "set=20")).control,
            4 => fresh.session = true,
            5 => fresh.idle.data_enabled = false,
            6 => {
                fresh.idle.no_call = false;
                fresh.idle.owns_bus_name = false;
            }
            _ => fresh.inputs.data = primary::File::Missing,
        }
        assert!(p
            .finish(t, now(data.t), fresh, &mut data, no_write)
            .is_err());
        assert_eq!(
            p.finish(t, now(data.t), evidence(&peer, OLD), &mut data, no_write),
            Err(Error::Stale)
        );
    }
}

#[test]
fn unknown_set_is_terminal_and_rejection_does_not_authorize_initial() {
    let (mut p, peer, mut data) = resolved();
    assert_eq!(
        set(&mut p, &peer, &mut data, Outcome::Unknown),
        Err(Error::Aborted)
    );
    blocked(&mut p, &peer, &mut data);
    let (mut p, peer, mut data) = resolved();
    set(&mut p, &peer, &mut data, Outcome::Rejected).unwrap();
    data.t += 20_000_000_000;
    assert!(!p.profile.initial_pending());
    assert!(p.plan(evidence(&peer, NEW), now(data.t)).unwrap().is_none());
}

#[test]
fn initial_requires_independent_revision_modes_legacy_and_radio_readiness() {
    for case in 0..9 {
        let (mut p, peer, mut data) = resolved();
        set(&mut p, &peer, &mut data, Outcome::Confirmed).unwrap();
        assert!(p.profile.initial_pending());
        let mut next = evidence(&peer, NEW);
        data.t += 20_000_000_000;
        match case {
            0 => next.control = evidence(&peer, &NEW.replace("set=20", "set=19")).control,
            1 => next.control = evidence(&peer, &NEW.replace("set=20", "set=21")).control,
            2 => next.control = evidence(&peer, &NEW.replace("reopen=0", "reopen=1")).control,
            3 => next.legacy = None,
            4 => next.idle.allowed_modes = 0,
            5 => next.idle.ims_unregistered = false,
            6 => next.idle.no_call = false,
            7 => next.radio.packet = 0,
            _ => data.t -= 20_000_000_000,
        }
        assert!(p.plan(next, now(data.t)).unwrap().is_none(), "case {case}");
    }
}

#[test]
fn initial_matches_the_full_synthetic_record_and_is_never_replayed() {
    for outcome in [Outcome::Confirmed, Outcome::Rejected, Outcome::Unknown] {
        let (mut p, peer, mut data) = resolved();
        set(&mut p, &peer, &mut data, Outcome::Confirmed).unwrap();
        data.t += 20_000_000_000;
        let t = proposed(&mut p, &peer, data.t, primary::Effect::Submit);
        let mut received = 0;
        let result = p.finish(t, now(data.t), evidence(&peer, NEW), &mut data, |intent| {
            let Effect::InitialSubmit(body) = intent else {
                panic!("wrong proposal");
            };
            let mut expected = [0; 320];
            expected[..2].copy_from_slice(&[1, 1]);
            expected[4..13].copy_from_slice(b"data.test");
            expected[105..109].copy_from_slice(&21u32.to_le_bytes());
            expected[109..111].copy_from_slice(&[6, 2]);
            assert_eq!(body.as_slice(), expected);
            received += 1;
            outcome
        });
        assert_eq!(received, 1);
        assert_eq!(
            p.finish(t, now(data.t), evidence(&peer, NEW), &mut data, no_write),
            Err(Error::Stale)
        );
        if outcome == Outcome::Unknown {
            assert_eq!(result, Err(Error::Aborted));
            blocked(&mut p, &peer, &mut data);
        } else {
            result.unwrap();
            data.t += 120_000_000_000;
            assert!(p.plan(evidence(&peer, NEW), now(data.t)).unwrap().is_none());
        }
    }
}
