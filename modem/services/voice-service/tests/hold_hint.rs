//! Exercise the live action separately from D18's structural capability.
mod support;
use support::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Focus {
    Active,
    Held,
    Waiting,
    ActiveWithHeld,
    HeldWithActive,
}

fn cs(owner: Binding, focus: Focus) -> (Rig, Id) {
    let mut r = Rig::new(owner, false);
    let a = r.draft();
    let t = ticket(r.req(R::Start(a)).unwrap());
    let _ = r.cs_write(t);
    let _ = r.frame(1, &[2, 6, 2, 1, 0, 0, 7, 1, 1, 0, 0, 0]).unwrap();
    if focus == Focus::Active {
        return (r, a);
    }
    if focus == Focus::Held {
        let _ = r.frame(2, &[2, 6, 2, 1, 0, 0, 7, 1, 2, 0, 0, 0]).unwrap();
        return (r, a);
    }
    let _ = r.frame(2, &[2, 2, 3]).unwrap();
    let b = r
        .frame(
            3,
            &[2, 6, 2, 2, 0, 0, 7, 1, 1, 0, 0, 0, 0, 0, 8, 0, 6, 0, 0, 0],
        )
        .unwrap()
        .announce[0]
        .unwrap();
    if focus == Focus::Waiting {
        assert!(!r.s.can_change_hold(&r.b, a, true, false));
        return (r, b);
    }
    let _ = r
        .frame(
            4,
            &[2, 6, 2, 2, 0, 0, 7, 1, 2, 0, 0, 0, 0, 0, 8, 0, 1, 0, 0, 0],
        )
        .unwrap();
    (r, if focus == Focus::ActiveWithHeld { b } else { a })
}

fn ims(owner: Binding, focus: Focus) -> (Rig, Id) {
    let mut r = Rig::new(owner, true);
    let a = r.group();
    if focus == Focus::Active {
        return (r, a);
    }
    if focus == Focus::Held {
        let t = token(r.req(R::SetHeld(a, true)).unwrap());
        let _ = r.write(t);
        let _ = r.leg(A, LegState::Held, Some("manual"));
        return (r, a);
    }
    let b = r.waiting();
    if focus == Focus::Waiting {
        assert!(!r.s.can_change_hold(&r.b, a, true, false));
        return (r, b);
    }
    let t = token(r.req(R::Answer(b)).unwrap());
    let _ = r.write(t);
    let _ = r.leg(A, LegState::Held, None);
    let _ = r.leg(B, LegState::Active, None);
    (r, if focus == Focus::ActiveWithHeld { b } else { a })
}

#[test]
fn live_hold_hint_matches_the_next_toggle_on_each_bearer_and_line() {
    for owner in [ONE, TWO] {
        for worker in [false, true] {
            for focus in [
                Focus::Active,
                Focus::Held,
                Focus::Waiting,
                Focus::ActiveWithHeld,
                Focus::HeldWithActive,
            ] {
                for local in [false, true] {
                    for tone in [false, true] {
                        let (mut r, id) = if worker {
                            ims(owner, focus)
                        } else {
                            cs(owner, focus)
                        };
                        let offer = r.s.can_change_hold(&r.b, id, local, tone);
                        let expected = focus != Focus::Waiting
                            && (local || focus == Focus::Active)
                            && (worker || !tone);
                        assert_eq!(
                            offer, expected,
                            "worker {worker} focus {focus:?} audio {local} tone {tone}"
                        );
                        assert_eq!(r.s.can_hold(&r.b, id), focus != Focus::Waiting);
                        r.s.set_gate(Gate {
                            local_audio_ready: local,
                            tone_on: tone,
                            ..gate()
                        });
                        let should_hold = r.state(id) != Phase::Held;
                        let request = r.req(R::SetHeld(id, should_hold));
                        assert_eq!(offer, request.is_ok());
                        if offer {
                            assert!(request.unwrap().intent.is_some());
                            assert!(!r.s.can_change_hold(&r.b, id, true, false));
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn hold_hint_does_not_follow_a_replaced_or_inaccessible_line() {
    for owner in [ONE, TWO] {
        for (mut r, id) in [cs(owner, Focus::Active), ims(owner, Focus::Active)] {
            assert!(r.s.can_change_hold(&r.b, id, true, false));
            r.s.set_gate(Gate {
                present: false,
                ..gate()
            });
            assert!(!r.s.can_change_hold(&r.b, id, true, false));
            r.s.set_gate(gate());
            assert!(r.s.can_change_hold(&r.b, id, true, false));
            let _ = r.s.interrupt(owner);
            let absent = Binding {
                generation: owner.generation + 1,
                ..owner
            };
            r.b.update_line(Line {
                owner: absent,
                state: LineState::Absent,
            })
            .unwrap();
            assert!(!r.s.can_change_hold(&r.b, id, true, false));
            let next = Binding {
                generation: absent.generation + 1,
                ..owner
            };
            r.b.update_line(Line {
                owner: next,
                state: LineState::Home,
            })
            .unwrap();
            r.s.seed(next, 0).unwrap();
            assert!(!r.s.can_change_hold(&r.b, id, true, false));
        }
    }
}
