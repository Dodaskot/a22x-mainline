//! Outgoing progress follows D18 OfMessage.observe. A stored, receiving
//! or received record says nothing about an outstanding submission.
use std::time::Instant;

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Completion {
    Pending,
    Sent,
    Failed,
}

pub(super) fn unrelated(state: Option<u32>) -> bool {
    matches!(state, Some(1..=3))
}

pub(super) fn observe(
    sending: &mut bool,
    signalled: Option<u32>,
    actual: Option<u32>,
    now: Instant,
    deadline: Instant,
) -> Completion {
    if now >= deadline || (*sending && signalled == Some(0)) {
        return Completion::Failed;
    }
    if unrelated(signalled) {
        return Completion::Pending;
    }
    // A State=4 signal can precede a readback that has already cleared.
    *sending |= signalled == Some(4);
    match actual {
        Some(5) => Completion::Sent,
        Some(4) => {
            *sending = true;
            Completion::Pending
        }
        Some(0) if *sending => Completion::Failed,
        // A claimed SENT without an available property is unconfirmed.
        None if signalled == Some(5) => Completion::Failed,
        _ => Completion::Pending,
    }
}

#[test]
fn unrelated_states_preserve_progress_until_zero_five_or_expiry() {
    use std::time::Duration;
    let now = Instant::now();
    for window in [31, 120] {
        let deadline = now + Duration::from_secs(window);
        let last = deadline - Duration::from_nanos(1);
        for code in 1..=3 {
            for started in [false, true] {
                for (hint, state) in [
                    (None, Some(code)),
                    (Some(code), Some(code)),
                    (Some(code), Some(5)),
                ] {
                    let mut sending = false;
                    if started {
                        assert_eq!(
                            observe(&mut sending, None, Some(4), now, deadline),
                            Completion::Pending
                        );
                    }
                    assert_eq!(
                        observe(&mut sending, hint, state, last, deadline),
                        Completion::Pending
                    );
                    assert_eq!(sending, started);
                    let mut cleared = sending;
                    assert_eq!(
                        observe(&mut cleared, Some(0), Some(0), last, deadline),
                        if started {
                            Completion::Failed
                        } else {
                            Completion::Pending
                        }
                    );
                    let mut sent = sending;
                    assert_eq!(
                        observe(&mut sent, Some(5), Some(5), last, deadline),
                        Completion::Sent
                    );
                    assert_eq!(
                        observe(&mut sending, hint, state, deadline, deadline),
                        Completion::Failed
                    );
                    assert_eq!(
                        observe(&mut sending, Some(5), Some(5), deadline, deadline),
                        Completion::Failed
                    );
                }
            }
        }
    }
}
