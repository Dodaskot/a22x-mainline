//! Exercise the real dispatcher and its synthetic, in-memory registration
//! fixture. The test never opens a client, transport, or external service.
#[allow(dead_code)]
#[path = "../../ims-dispatch/tests/support/mod.rs"]
mod setup;
mod support;

use a22x_ims_ports::{
    dispatch::{
        client::{self, Action, EventKind, Kind, SECOND},
        ussi::wire,
        Feedback, Input, Output, Ports as _,
    },
    *,
};
use support::*;

fn worker(binding: Binding, kind: EventKind) -> Input<'static> {
    setup::event(binding, kind)
}

fn step(t: &mut setup::Test, p: &mut Ports<Random, Recorder>, input: Input<'_>) -> Vec<Output> {
    p.advance(t.now).unwrap();
    t.d.step(t.binding, t.now, 1, input, p).unwrap()
}

fn online(binding: Binding) -> (setup::Test, Ports<Random, Recorder>, u64) {
    let mut t = setup::Test::new(binding);
    t.ready();
    t.grant();
    let mut p = Ports::new(Random, Recorder::default());
    p.grant(view(binding, 1, 600 * SECOND), t.now, ready(false), ROWS)
        .unwrap();
    let response = step(
        &mut t,
        &mut p,
        worker(
            binding,
            EventKind::Registration(Action::Subscribe { epoch: 1 }),
        ),
    );
    assert!(matches!(
        response.as_slice(),
        [Output::InlineReceipt {
            source: Source::Subscription,
            outcome: Outcome::Confirmed,
            ..
        }]
    ));
    assert_eq!(p.inline_mut().writes.len(), 1);
    assert!(p.inline_mut().writes[0].4.starts_with("SUBSCRIBE "));
    assert!(p.registration(binding, 1).is_none());
    let ticket = t.ticket(2, Kind::Confirm);
    t.action(Action::Confirm {
        ticket,
        deadline_ns: t.now + 10 * SECOND,
    });
    let receipt = t.cp();
    assert!(receipt.iter().any(|o| matches!(
        o,
        Output::Observe {
            value: Feedback::Complete {
                result: client::ResultOf::Confirmed,
                ..
            },
            ..
        }
    )));
    let response = step(
        &mut t,
        &mut p,
        worker(
            binding,
            EventKind::Registration(Action::Registered { epoch: 1 }),
        ),
    );
    let [Output::Observe {
        value:
            Feedback::Ussi {
                event:
                    wire::Event::Ready {
                        cookie,
                        mode: Mode::Online,
                    },
                ..
            },
        ..
    }] = response.as_slice()
    else {
        panic!("missing readiness");
    };
    p.availability(binding, 1, t.now, ready(true)).unwrap();
    (t, p, *cookie)
}

fn batch(binding: Binding, cookie: u64, now: u64) -> Input<'static> {
    let cmd = wire::Command::Start {
        cookie,
        token: 5,
        deadline_ms: now / 1_000_000 + 30000,
        text: "*00#",
    }
    .encode()
    .unwrap();
    Input::Worker(client::Event {
        binding,
        serial: Some(44),
        kind: EventKind::UssiBatch {
            epoch: 1,
            usable: true,
            voice: false,
            commands: vec![cmd[5..].to_string()],
            serials: vec![44],
        },
    })
}

#[test]
fn subscription_precedes_confirmation_and_ussi_send_is_single_use() {
    for owner in [A, B] {
        let (mut t, mut p, cookie) = online(owner);
        let now = t.now;
        let result = step(&mut t, &mut p, batch(owner, cookie, now));
        assert!(matches!(
            result.as_slice(),
            [Output::InlineReceipt {
                source: Source::Ussi,
                outcome: Outcome::Confirmed,
                ..
            }]
        ));
        assert_eq!(p.inline_mut().writes.len(), 2);
        let (_, epoch, source, answer, packet) = &p.inline_mut().writes[1];
        assert!(*epoch == 1 && *source == Source::Ussi && !answer && packet.starts_with("INVITE "));
        assert!(matches!(
            t.d.step(owner, now, 1, batch(owner, cookie, now), &mut p),
            Err(Error::Stale)
        ));
        assert_eq!(p.inline_mut().writes.len(), 2);
    }
}

#[test]
fn unknown_ussi_never_reenters_the_dispatcher() {
    let (mut t, mut p, cookie) = online(B);
    let now = t.now;
    p.inline_mut().verdict = Outcome::Unknown;
    let result = step(&mut t, &mut p, batch(B, cookie, now));
    let [Output::InlineReceipt {
        key,
        outcome: Outcome::Unknown,
        ..
    }, Output::Declined(failure)] = result.as_slice()
    else {
        panic!("missing fence")
    };
    assert_eq!(failure.key, *key);
    assert_eq!(p.uncertain(B), Some(*key));
    assert_eq!(t.d.uncertain(), Some((key.binding, key.serial)));
    assert!(t.d.stopped());
    assert!(t
        .d
        .step(B, now + 32 * SECOND, 1, Input::Tick, &mut p)
        .is_err());
    assert_eq!(p.inline_mut().writes.len(), 2);
}
