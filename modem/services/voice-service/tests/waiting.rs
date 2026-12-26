//! An answer hint is scoped to the current bearer and leg. These are
//! synthetic inventory and worker events, with no transport.
mod support;
use ims::client::MultiAction;
use support::*;

const EPOCH: u64 = 74;
const RING: &[u8] = &[2, 2, 3];
const ACTIVE: &[u8] = &[2, 6, 2, 1, 0, 0, 7, 1, 1, 0, 0, 0];
const WAITING: &[u8] = &[2, 6, 2, 2, 0, 0, 7, 1, 1, 0, 0, 0, 0, 0, 8, 0, 6, 0, 0, 0];

fn offer(r: &Rig, id: Id) -> Result<Option<(Id, Phase)>, Error> {
    r.s.waiting_peer(&r.b, r.owner, id, gate(), r.epoch)
}

fn blocked(r: &Rig, peer: Id, waiting: Id) {
    for owner in [
        if r.owner == ONE { TWO } else { ONE },
        Binding {
            generation: r.owner.generation + 1,
            ..r.owner
        },
    ] {
        assert!(r
            .s
            .waiting_peer(&r.b, owner, waiting, gate(), r.epoch)
            .is_err());
    }
    assert!(offer(r, peer).is_err());
    for bad in [
        Gate {
            owns_bus_name: false,
            ..gate()
        },
        Gate {
            present: false,
            ..gate()
        },
        Gate {
            local_audio_ready: false,
            ..gate()
        },
        Gate {
            tone_on: true,
            ..gate()
        },
        Gate {
            blocked: true,
            ..gate()
        },
    ] {
        assert!(r
            .s
            .waiting_peer(&r.b, r.owner, waiting, bad, r.epoch)
            .is_err());
    }
    for epoch in [None, Some(0), Some(EPOCH + 1)] {
        if epoch != r.epoch {
            assert!(r
                .s
                .waiting_peer(&r.b, r.owner, waiting, gate(), epoch)
                .is_err());
        }
    }
}

fn pair(owner: Binding, held: bool) -> (Rig, Id, Id) {
    let mut r = Rig::new(owner, true);
    r.epoch = Some(EPOCH);
    let a = r.group();
    if held {
        let t = token(r.req(R::SetHeld(a, true)).unwrap());
        let _ = r.write(t);
        let _ = r.leg(A, LegState::Held, Some("manual"));
    }
    let b = r.waiting();
    r.b.drain().for_each(drop);
    (r, a, b)
}

fn end(r: &mut Rig, id: Id) {
    let _ = r
        .worker(
            Some(id),
            N::Voice(E::Leg {
                key: A,
                state: LegState::Ended,
                detail: None,
            }),
            None,
        )
        .unwrap();
}

#[test]
fn ims_answer_tracks_the_live_peer_and_does_not_mutate_the_roster() {
    for owner in [ONE, TWO] {
        for held in [false, true] {
            for alone in [false, true] {
                let (mut r, a, b) = pair(owner, held);
                blocked(&r, a, b);
                let before = if held { Phase::Held } else { Phase::Active };
                assert_eq!(offer(&r, b), Ok(Some((a, before))));
                if alone {
                    end(&mut r, a);
                    assert_eq!(offer(&r, b), Ok(None));
                    r.b.drain().for_each(drop);
                }
                let serial = r.serial;
                for _ in 0..3 {
                    assert_eq!(offer(&r, b), Ok((!alone).then_some((a, before))));
                    assert_eq!(r.state(b), Phase::Waiting);
                    assert_eq!(r.b.drain().count(), 0);
                    assert_eq!(r.serial, serial);
                }
                let t = token(r.req(R::Answer(b)).unwrap());
                assert!(offer(&r, b).is_err());
                assert!(matches!(
                    r.start(t),
                    ims::Command::Multi {
                        key: B,
                        action: MultiAction::Accept
                    }
                ));
                let _ = r.finish(t, Outcome::Confirmed);
                assert!(offer(&r, b).is_err());
                assert_eq!(r.state(b), Phase::Waiting);
                if !held && !alone {
                    let _ = r.leg(A, LegState::Held, None);
                    assert!(offer(&r, b).is_err());
                }
                let _ = r.leg(B, LegState::Active, None);
                assert!(offer(&r, b).is_err());
                assert_eq!(r.state(b), Phase::Active);
                assert_eq!(r.state(a), if alone { Phase::Ended } else { Phase::Held });
            }
        }
    }
}

#[test]
fn ims_registration_loss_or_an_in_flight_release_withdraws_the_answer() {
    for owner in [ONE, TWO] {
        let (mut r, _, b) = pair(owner, false);
        assert!(offer(&r, b).is_ok());
        r.s.registration(owner, true, false, false).unwrap();
        assert!(offer(&r, b).is_err());
        for hidden in [false, true] {
            let (mut r, a, b) = pair(owner, false);
            let t = token(
                r.req(if hidden { R::Delete(a) } else { R::Hangup(a) })
                    .unwrap(),
            );
            assert!(offer(&r, b).is_err());
            let _ = r.write(t);
            assert!(offer(&r, b).is_err());
            end(&mut r, a);
            assert_eq!(offer(&r, b), Ok(None));
            assert_eq!(r.state(b), Phase::Waiting);
        }
    }
}

#[test]
fn cs_requires_a_confirmed_pair_and_fresh_inventory() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, false);
        let a = r.draft();
        let start = ticket(r.req(R::Start(a)).unwrap());
        let _ = r.cs_write(start);
        let _ = r.frame(1, ACTIVE).unwrap();
        let _ = r.frame(2, RING).unwrap();
        let b = r.frame(3, WAITING).unwrap().announce[0].unwrap();
        blocked(&r, a, b);
        assert_eq!(offer(&r, b), Ok(Some((a, Phase::Active))));
        let _ = r.frame(4, RING).unwrap();
        assert!(offer(&r, b).is_err());
        let _ = r.frame(5, WAITING).unwrap();
        assert_eq!(offer(&r, b), Ok(Some((a, Phase::Active))));
        let _ = r.frame(6, &[2, 5, 3, 0, 0, 7, 4]).unwrap();
        assert!(offer(&r, b).is_err());
        assert_eq!(r.state(b), Phase::Waiting);
        let _ = r.frame(7, &[2, 6, 2, 1, 0, 0, 8, 0, 5, 0, 0, 0]).unwrap();
        assert_eq!(r.state(b), Phase::Incoming);
        assert!(offer(&r, b).is_err());
        assert!(r.req(R::Answer(b)).is_ok());
    }
}
