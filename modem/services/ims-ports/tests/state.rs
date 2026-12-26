mod support;
use a22x_ims_ports::{
    dispatch::{
        adapters::{incoming, incoming_sdp},
        mt, Output, Ports as _,
    },
    *,
};
use std::sync::Arc;
use support::*;

#[test]
fn availability_and_deadlines_are_independent() {
    let mut p = Ports::new(Random, Recorder::default());
    p.grant(view(A, 1, 100), 0, ready(false), ROWS).unwrap();
    p.grant(view(B, 1, 120), 0, ready(true), ROWS).unwrap();
    assert!(p.endpoint(A, 1).is_some());
    assert!(p.registration(A, 1).is_none());
    assert!(p.registration(B, 1).is_some());
    assert!(p.endpoint(C, 1).is_none());
    assert!(p.registration(A, 2).is_none());
    assert_eq!(p.availability(C, 1, 30, ready(true)), Err(Error::Stale));
    let mut next = ready(true);
    next.cs_return_until_ns = Some(5);
    p.availability(A, 1, 1, next).unwrap();
    assert_eq!(p.deadline_ns(A), Some(5));
    assert!(p.usable(A, 1));
    p.advance(5).unwrap();
    assert!(!p.usable(A, 1) && p.usable(B, 1));
    assert_eq!(p.advance(4), Err(Error::Stale));
    p.availability(A, 1, 6, ready(true)).unwrap();
    p.advance(100).unwrap();
    assert!(!p.usable(A, 1) && p.usable(B, 1));
    assert_eq!(
        p.refresh(view(A, 1, 200), 101, ready(true)),
        Err(Error::Timeout)
    );
    assert_eq!(p.close(C, 1), Err(Error::Stale));
    p.close(A, 1).unwrap();
    assert_eq!(
        p.grant(view(A, 1, 300), 101, ready(true), ROWS),
        Err(Error::Stale)
    );
    p.grant(view(C, 1, 300), 101, ready(true), ROWS).unwrap();
    assert!(p.registration(A, 1).is_none());
    p.close(C, 1).unwrap();
    assert_eq!(
        p.grant(view(A, 10, 300), 101, ready(true), ROWS),
        Err(Error::Stale)
    );
}

#[test]
fn failed_refresh_preserves_the_lease_and_success_keeps_cookie() {
    let mut p = Ports::new(Random, ());
    p.grant(view(A, 3, 200), 1, ready(true), ROWS).unwrap();
    assert_eq!(
        p.ussi_policy(A, 3),
        Some((u64::from_be_bytes([1; 8]), Mode::Online))
    );
    let mut next = view(A, 3, 500);
    next.registration.port = 5082;
    next.registration.server = "updated";
    let paths = vec!["<sip:edge.invalid;lr>".to_string()];
    next.registration.routes = &paths;
    let mut mismatch = next;
    mismatch.registration.pcscf = "2001:db8::3";
    assert_eq!(p.refresh(mismatch, 2, ready(true)), Err(Error::Stale));
    assert_eq!(p.deadline_ns(A), Some(200));
    assert_eq!(p.registration(A, 3).unwrap().port, 5070);
    mismatch = next;
    mismatch.registration.server = "malformed\r\nfield";
    assert_eq!(p.refresh(mismatch, 2, ready(true)), Err(Error::InvalidArgs));
    p.refresh(next, 2, ready(true)).unwrap();
    assert_eq!(p.deadline_ns(A), Some(500));
    assert_eq!(p.registration(A, 3).unwrap().port, 5082);
    assert_eq!(p.endpoint(A, 3).unwrap().server, "updated");
    assert_eq!(p.endpoint(A, 3).unwrap().routes, paths);
    assert!(p.ussi_policy(A, 3).is_none());
}

#[test]
fn no_entropy_or_ambiguous_policy_never_invents_readiness() {
    let mut p = Ports::new((), ());
    p.grant(view(A, 1, 100), 0, ready(true), ROWS).unwrap();
    assert!(p.ussi_policy(A, 1).is_none());
    assert_eq!(p.policy_error(A, 1), Some(Error::Unsupported));
    p.grant(
        view(B, 1, 100),
        0,
        ready(true),
        &[(HOME, "online"), (HOME, "exempt")],
    )
    .unwrap();
    assert!(p.ussi_policy(B, 1).is_none());
    assert_eq!(p.policy_error(B, 1), None);
    assert_eq!(p.entropy(C, &mut [0; 8]), Err(Error::Stale));
    assert!(matches!(
        p.outgoing(A, 1, 1, "", false),
        Err(Error::Unsupported)
    ));
}

#[test]
fn unknown_blocks_one_owner_even_across_teardown_until_exact_reconciliation() {
    let mut p = Ports::new(Random, Recorder::default());
    for binding in [A, B] {
        p.grant(view(binding, 1, 200), 0, ready(true), ROWS)
            .unwrap();
    }
    let key = Key {
        binding: A,
        serial: 4,
    };
    p.inline_mut().verdict = Outcome::Unknown;
    assert_eq!(
        p.inline(key, Source::Ussi, false, "packet"),
        Outcome::Unknown
    );
    assert_eq!(p.uncertain(A), Some(key));
    assert_eq!(p.uncertain(B), None);
    assert!(!p.usable(A, 1));
    p.inline_mut().verdict = Outcome::Confirmed;
    for serial in [4, 5] {
        assert_eq!(
            p.inline(Key { binding: A, serial }, Source::Ussi, false, "packet"),
            Outcome::Rejected
        );
    }
    assert_eq!(
        p.inline(
            Key {
                binding: B,
                serial: 4
            },
            Source::Ussi,
            true,
            "answer"
        ),
        Outcome::Confirmed
    );
    assert_eq!(p.inline_mut().writes.len(), 2);
    assert_eq!(p.entropy(A, &mut [0; 4]), Err(Error::Aborted));
    assert_eq!(
        p.reconcile(
            Key {
                binding: B,
                serial: 4
            },
            Outcome::Rejected
        ),
        Err(Error::Stale)
    );
    assert_eq!(p.reconcile(key, Outcome::Unknown), Err(Error::InvalidArgs));
    p.close(A, 1).unwrap();
    assert_eq!(
        p.grant(view(C, 1, 200), 1, ready(true), ROWS),
        Err(Error::Aborted)
    );
    p.reconcile(key, Outcome::Confirmed).unwrap();
    assert_eq!(p.reconcile(key, Outcome::Confirmed), Err(Error::Stale));
    p.grant(view(A, 2, 200), 1, ready(true), ROWS).unwrap();
    assert_eq!(
        p.inline(key, Source::Ussi, false, "packet"),
        Outcome::Rejected
    );
    assert_eq!(p.inline_mut().writes.len(), 2);
}

#[test]
fn inline_keys_are_single_use_and_only_valid_sources_reach_the_owner() {
    let mut p = Ports::new(Random, Recorder::default());
    p.grant(view(A, 8, 90), 0, ready(false), ROWS).unwrap();
    for (serial, source, packet) in [
        (0, Source::Subscription, "pass"),
        (1, Source::Ussi, "pass"),
        (2, Source::Voice(1), "pass"),
        (3, Source::Subscription, ""),
        (4, Source::Subscription, "x\0"),
    ] {
        assert_eq!(
            p.inline(Key { binding: A, serial }, source, false, packet),
            Outcome::Rejected
        );
    }
    assert!(p.inline_mut().writes.is_empty());
    let key = Key {
        binding: A,
        serial: 5,
    };
    p.inline_mut().verdict = Outcome::Rejected;
    assert_eq!(
        p.inline(key, Source::Subscription, false, "SUBSCRIBE"),
        Outcome::Rejected
    );
    p.inline_mut().verdict = Outcome::Confirmed;
    assert_eq!(
        p.inline(key, Source::Subscription, false, "SUBSCRIBE"),
        Outcome::Rejected
    );
    assert_eq!(p.inline_mut().writes.len(), 1);
    p.availability(A, 8, 2, ready(true)).unwrap();
    assert_eq!(
        p.inline(
            Key {
                binding: A,
                serial: 6
            },
            Source::Ussi,
            true,
            "SIP/2.0 200 OK"
        ),
        Outcome::Confirmed
    );
    assert!(matches!(
        p.inline_mut().writes[1],
        (_, 8, Source::Ussi, true, _)
    ));
}

/// An answer to a received SMS goes back on any path that still exists. A
/// message of ours needs a registration which can carry it now.
#[test]
fn an_sms_is_sent_only_on_a_usable_line_and_answered_on_a_reachable_one() {
    let mut p = Ports::new(Random, Recorder::default());
    p.grant(view(A, 8, 90), 0, ready(false), ROWS).unwrap();
    let mut serial = 0;
    let mut put = |p: &mut Ports<Random, Recorder>, answer| {
        serial += 1;
        p.inline(Key { binding: A, serial }, Source::Sms, answer, "packet")
    };
    assert_eq!(put(&mut p, true), Outcome::Confirmed);
    assert_eq!(put(&mut p, false), Outcome::Rejected);
    p.availability(A, 8, 2, ready(true)).unwrap();
    assert_eq!(put(&mut p, false), Outcome::Confirmed);
    p.close(A, 8).unwrap();
    assert_eq!(put(&mut p, true), Outcome::Rejected);
    assert_eq!(p.inline_mut().writes.len(), 2);
}

#[derive(Default)]
struct FakeMt(usize);
impl Incoming for FakeMt {
    fn incoming(
        &mut self,
        c: Context<'_>,
        invite: String,
        multi: bool,
        entropy: &mut dyn Entropy,
    ) -> Result<mt::Config, Error> {
        self.0 += 1;
        entropy.fill(c.binding, &mut [0; 18])?;
        Ok(mt::Config {
            incoming: incoming::Config {
                owner: c.binding,
                session: incoming_sdp::Session {
                    me: c.registration.me.parse().unwrap(),
                    sdp_id: c.sdp_id,
                    sdp_ver: c.sdp_ver,
                },
                tag: "synthetic".into(),
                contact: c.registration.contact.into(),
                ringing_secs: c.policy.ringing.into(),
                multi,
            },
            invite,
            profile: Arc::clone(c.profile),
            pc: c.registration.port,
            security_verify: c.registration.server.into(),
            bye_branch: 8,
            bye_cseq: 90,
        })
    }
}

#[test]
fn sdp_version_is_consumed_once_and_bound_to_the_dialog() {
    let mut p = Ports::with_calls(Random, (), [(), ()], [FakeMt::default(), FakeMt::default()]);
    for owner in [A, B] {
        p.grant(view(owner, 1, 100), 0, ready(true), ROWS).unwrap();
        p.set_voice(owner, 1, templates(), &[]).unwrap();
    }
    let first = p.incoming(A, 1, 1, "test".into(), true).unwrap();
    assert_eq!(first.incoming.session.sdp_ver, 2);
    assert_eq!(
        first.incoming.session.sdp_id,
        u64::from(u32::from_be_bytes([1; 4]))
    );
    assert!(matches!(
        p.incoming(A, 1, 1, "test".into(), false),
        Err(Error::Stale)
    ));
    assert!(matches!(
        p.incoming(A, 1, 2, "test".into(), false),
        Err(Error::InProgress)
    ));
    assert_eq!(p.incoming_mut(Slot::One).0, 1);
    for (binding, dialog, version) in [(C, 1, 4), (A, 2, 4), (A, 1, 1)] {
        assert_eq!(
            p.observe(&Output::SdpVersion {
                binding,
                dialog,
                version
            }),
            Err(Error::Stale)
        );
    }
    let receipt = Output::SdpVersion {
        binding: A,
        dialog: 1,
        version: 4,
    };
    p.observe(&receipt).unwrap();
    assert_eq!(p.observe(&receipt), Err(Error::Stale));
    let second = p.incoming(A, 1, 3, "test".into(), false).unwrap();
    assert_eq!(second.incoming.session.sdp_ver, 4);
    assert_eq!(
        p.incoming(B, 1, 1, "test".into(), false)
            .unwrap()
            .incoming
            .session
            .sdp_ver,
        2
    );
    dispatch::Ports::voice_setup_failed(&mut p, B, 1, 3);
    assert_eq!(dispatch::Ports::outgoing_sdp_version(&p, A, 1, 3), 0);
    dispatch::Ports::voice_setup_failed(&mut p, A, 1, 3);
    assert!(matches!(
        p.incoming(A, 1, 3, "test".into(), false),
        Err(Error::Stale)
    ));
    assert_eq!(
        p.incoming(A, 1, 4, "test".into(), false)
            .unwrap()
            .incoming
            .session
            .sdp_ver,
        4
    );
}

#[test]
fn failed_builder_consumes_the_number_before_entropy() {
    let mut p = Ports::with_calls(
        |_: Binding, b: &mut [u8]| {
            if b.len() == 4 {
                Ok(())
            } else {
                Err(Error::Aborted)
            }
        },
        (),
        [(), ()],
        [FakeMt::default(), FakeMt::default()],
    );
    p.grant(view(A, 1, 100), 0, ready(true), ROWS).unwrap();
    p.set_voice(A, 1, templates(), &[]).unwrap();
    assert!(matches!(
        p.incoming(A, 1, 4, "test".into(), false),
        Err(Error::Aborted)
    ));
    assert!(matches!(
        p.incoming(A, 1, 4, "test".into(), false),
        Err(Error::Stale)
    ));
    assert_eq!(p.incoming_mut(Slot::One).0, 1);
    p.close(A, 1).unwrap();
    p.grant(view(A, 2, 200), 2, ready(true), ROWS).unwrap();
    assert!(matches!(
        p.incoming(A, 2, 4, "test".into(), false),
        Err(Error::Stale)
    ));
    assert_eq!(p.incoming_mut(Slot::One).0, 1);
}

#[test]
#[cfg(all(not(debug_assertions), target_arch = "x86_64"))]
fn release_workload() {
    use std::{hint::black_box, time::Instant};
    let mut p = Ports::new(Random, ());
    let started = Instant::now();
    for epoch in 1..=50_000 {
        for binding in [A, B] {
            p.grant(view(binding, epoch, epoch + 10), epoch, ready(false), ROWS)
                .unwrap();
            assert!(black_box(p.endpoint(binding, epoch)).is_some());
            p.availability(binding, epoch, epoch, ready(true)).unwrap();
            assert!(black_box(p.registration(binding, epoch)).is_some());
            assert!(black_box(p.ussi_policy(binding, epoch)).is_some());
            p.close(binding, epoch).unwrap();
        }
    }
    eprintln!(
        "100000 synthetic grant, CP readiness, USSI policy and close cycles in {:?}",
        started.elapsed()
    );
}
