mod common;
use a22x_profile_primary::*;
use common::*;

#[test]
fn readback_matches_only_the_exact_anonymous_profile() {
    for kind in [2, 5, 6] {
        let row = NEW.replace("0x06", &format!("0x{kind:02x}"));
        let control = Control::parse(row.as_bytes()).unwrap();
        for expected in [2, 5, 6] {
            for name in ["data.test", "Data.test", "other.test"] {
                for (u, p) in [("", ""), ("u", ""), ("", "p"), ("u", "p")] {
                    let wanted = Apn::new(expected, name, u, p).unwrap();
                    assert_eq!(
                        control.matches_apn(&wanted),
                        kind == expected && name == "data.test" && u.is_empty() && p.is_empty()
                    );
                }
            }
        }
    }
}

#[test]
fn pending_malformed_or_extended_readbacks_cannot_confirm_the_local_template() {
    let selected = Apn::new(6, "data.test", "", "").unwrap();
    let matches = |row: &str| {
        Control::parse(row.as_bytes()).is_ok_and(|control| control.matches_apn(&selected))
    };
    assert!(matches(&NEW.replace("set=9", "set=4294967295")));
    for (from, to) in [
        ("pending=0", "pending=1"),
        ("auth=0x00", "auth=0x03"),
        ("auth=0x00", ""),
        ("reopen=0", "reopen=1"),
        ("user_len=0", "user_len=1"),
        ("pass_len=0", "pass_len=01"),
        ("0x06", "6"),
        ("set=9", "set=09"),
        ("set=9", "set=4294967296"),
        ("set=9", "epoch=9"),
        ("set=9", "set=9 epoch=0"),
        ("set=9", "set=9 set=9"),
    ] {
        assert!(!matches(&NEW.replace(from, to)));
    }
}

fn queued() -> Service {
    let mut svc = start();
    let s = active();
    let t = build(&mut svc, s, now(2 * SEC), POLICY, OLD).unwrap();
    assert!(matches!(
        svc.authorize(t, now(2 * SEC), s, recheck(POLICY, OLD)),
        Ok(Permit::Set { reopen: false, .. })
    ));
    let _ = svc
        .complete(t, now(2 * SEC), Completion::Set(Outcome::Confirmed), s)
        .unwrap();
    assert!(svc.initial_pending());
    svc
}
fn legacy(svc: &mut Service) -> Ticket {
    build(svc, active(), now(17 * SEC), POLICY, NEW).unwrap()
}

#[test]
fn primary_never_carries_a_decision_over_a_policy_rollback() {
    let first = std::sync::Arc::new(());
    let restored = std::sync::Arc::new(());
    let original = Inputs {
        initial: File::ObservedInitial {
            bytes: None,
            revision: &first,
        },
        ..POLICY
    };
    let rollback = Inputs {
        initial: File::ObservedInitial {
            bytes: None,
            revision: &restored,
        },
        ..POLICY
    };
    assert_eq!(
        original.select("00101", true).body,
        rollback.select("00101", true).body
    );
    for stop in 0..=3 {
        let mut svc = start();
        let s = active();
        let at = now(2 * SEC);
        let set = build(&mut svc, s, at, original, OLD).unwrap();
        if stop == 0 {
            assert!(svc.authorize(set, at, s, recheck(rollback, OLD)).is_err());
            assert!(svc.authorize(set, at, s, recheck(original, OLD)).is_err());
            continue;
        }
        let _ = svc.authorize(set, at, s, recheck(original, OLD)).unwrap();
        let _ = svc
            .complete(set, at, Completion::Set(Outcome::Confirmed), s)
            .unwrap();
        assert!(svc.initial_pending());
        let at = now(17 * SEC);
        if stop == 1 {
            assert!(build(&mut svc, s, at, rollback, NEW).is_none());
            assert!(!svc.initial_pending());
            continue;
        }
        let submit = build(&mut svc, s, at, original, NEW).unwrap();
        let current = if stop == 2 { rollback } else { original };
        let result = svc.authorize(submit, at, s, recheck(current, NEW));
        assert_eq!(matches!(result, Ok(Permit::Submit(_))), stop == 3);
        assert!(svc
            .authorize(submit, at, s, recheck(original, NEW))
            .is_err());
    }
}

#[test]
fn rejects_stale_identity_and_wrong_slot() {
    let mut svc = start();
    let mut s = active();
    assert!(svc
        .bind(
            Binding {
                slot: Slot::Two,
                generation: 2
            },
            SEC,
            3
        )
        .is_err());
    assert!(svc.bind(OWNER, SEC, 4).is_err());
    s.ready = false;
    assert!(svc.observe(OWNER, now(SEC), s).unwrap().ticket.is_none());
    s.ready = true;
    s.received = false;
    assert!(svc.observe(OWNER, now(SEC), s).unwrap().ticket.is_none());
    let t = svc
        .observe(OWNER, now(SEC), active())
        .unwrap()
        .ticket
        .unwrap();
    let out = svc
        .observe(
            OWNER,
            now(SEC),
            Snapshot {
                card_event: 4,
                ..active()
            },
        )
        .unwrap();
    assert!(out.cancel == Some(t) && svc.binding().is_none());
    assert!(svc.bind(OWNER, SEC, 3).is_err());
    assert!(svc
        .complete(t, now(SEC), Completion::Failed, active())
        .is_err())
}

#[test]
fn confirmed_legacy_change_submits_once_only_after_boot_delay() {
    let mut svc = queued();
    let c = Clocks {
        boottime_ns: 21 * SEC - 1,
        monotonic_ns: 17 * SEC - 1,
    };
    assert!(build(&mut svc, active(), c, POLICY, NEW).is_none());
    assert_eq!(svc.deadline_ns(), Some(21 * SEC));
    let c = Clocks {
        boottime_ns: 21 * SEC,
        monotonic_ns: 17 * SEC,
    };
    let t = build(&mut svc, active(), c, POLICY, NEW).unwrap();
    assert_eq!(t.effect(), Effect::Submit);
    let Permit::Submit(body) = svc.authorize(t, c, active(), recheck(POLICY, NEW)).unwrap() else {
        panic!()
    };
    assert_eq!(body.len(), 320);
    assert_eq!(&body[4..13], b"data.test");
    assert!(!svc.initial_pending());
    assert!(svc.authorize(t, c, active(), recheck(POLICY, NEW)).is_err());
    let _ = svc
        .complete(t, c, Completion::Submitted(Outcome::Rejected), active())
        .unwrap();
    assert!(build(&mut svc, active(), c, POLICY, NEW).is_none());
}
#[test]
fn rejected_set_has_no_initial_and_only_the_same_line_is_throttled() {
    let mut svc = start();
    let t = build(&mut svc, active(), now(SEC), POLICY, OLD).unwrap();
    let _ = svc
        .authorize(t, now(SEC), active(), recheck(POLICY, OLD))
        .unwrap();
    let _ = svc
        .complete(t, now(SEC), Completion::Set(Outcome::Rejected), active())
        .unwrap();
    assert!(!svc.initial_pending());
    assert!(build(&mut svc, active(), now(61 * SEC - 1), POLICY, OLD).is_none());
    assert_eq!(svc.deadline_ns(), Some(61 * SEC));
    let s = Snapshot {
        session: true,
        ..active()
    };
    let t = build(&mut svc, s, now(61 * SEC - 1), POLICY, OLD).unwrap();
    assert!(matches!(
        svc.authorize(t, now(61 * SEC - 1), s, recheck(POLICY, OLD)),
        Ok(Permit::Set { reopen: true, .. })
    ));
}

#[test]
fn complete_wrong_phase_or_without_permit_preserves_operation() {
    let mut svc = start();
    let c = now(SEC);
    let t = build(&mut svc, active(), c, POLICY, OLD).unwrap();
    assert!(svc
        .complete(t, c, Completion::Set(Outcome::Confirmed), active())
        .is_err());
    let _ = svc.authorize(t, c, active(), recheck(POLICY, OLD)).unwrap();
    assert!(svc
        .complete(t, c, Completion::Submitted(Outcome::Confirmed), active())
        .is_err());
    assert!(svc.pending() == Some(t));
    let _ = svc.complete(t, c, Completion::Failed, active()).unwrap();
    assert!(svc.uncertain())
}

#[test]
fn uncertain_write_survives_rebind_and_needs_exact_receipt() {
    let mut svc = queued();
    let t = legacy(&mut svc);
    let _ = svc
        .authorize(t, now(17 * SEC), active(), recheck(POLICY, NEW))
        .unwrap();
    let next = Binding {
        generation: 2,
        ..OWNER
    };
    assert!(svc.bind(next, SEC, 4).unwrap().cancel == Some(t));
    assert!(svc.uncertain());
    assert!(svc.reconcile(t, Outcome::Unknown).is_err());
    let s = Snapshot {
        card_event: 4,
        ..active()
    };
    assert!(svc
        .observe(next, now(18 * SEC), s)
        .unwrap()
        .ticket
        .is_none());
    svc.reconcile(t, Outcome::Confirmed).unwrap();
    assert!(!svc.uncertain() && !svc.initial_pending());
    assert!(svc
        .observe(next, now(18 * SEC), s)
        .unwrap()
        .ticket
        .is_some());
    assert!(svc.reconcile(t, Outcome::Rejected).is_err());
}

#[test]
fn changed_control_or_initial_policy_spends_authorization() {
    for mode in 0..4 {
        let mut svc = queued();
        let t = legacy(&mut svc);
        let mut inputs = POLICY;
        let mut ctl = NEW.to_owned();
        match mode {
            0 => ctl.push_str(" extra=1"),
            1 => inputs.override_exists = true,
            2 => inputs.initial = File::Invalid,
            _ => inputs.data = File::Invalid,
        }
        assert!(svc
            .authorize(t, now(17 * SEC), active(), recheck(inputs, &ctl))
            .is_err());
        assert!(!svc.initial_pending() && svc.pending().is_none());
        assert!(svc
            .authorize(t, now(17 * SEC), active(), recheck(POLICY, NEW))
            .is_err());
    }
}

#[test]
fn exact_fields_and_control_order() {
    let mut svc = queued();
    let t = legacy(&mut svc);
    let reordered = NEW
        .split_ascii_whitespace()
        .rev()
        .collect::<Vec<_>>()
        .join(" ");
    let _ = svc
        .authorize(t, now(17 * SEC), active(), recheck(POLICY, &reordered))
        .unwrap();
    assert!(Control::parse(format!("{NEW} pending=0").as_bytes()).is_err());
    assert!(Control::parse(format!("{NEW} stray").as_bytes()).is_err());
    assert!(Control::parse(&[b'x'; 8193]).is_err());
    assert!(Control::parse(b"apn=").is_err());
    assert!(Legacy::parse(format!("{STATE} stop=0").as_bytes()).is_err());
    assert!(Legacy::parse(b"state=2").is_err());
}

#[test]
fn busy_recheck_waits_and_lte_clears_the_candidate() {
    let mut svc = queued();
    let t = legacy(&mut svc);
    let mut s = active();
    s.idle.no_call = false;
    assert!(svc
        .authorize(t, now(17 * SEC), s, recheck(POLICY, NEW))
        .is_err());
    assert!(svc.initial_pending());
    let mut s = active();
    s.legacy = Some(Legacy::parse(STATE.replace("act=3", "act=33").as_bytes()).unwrap());
    assert!(build(&mut svc, s, now(17 * SEC), POLICY, NEW).is_none());
    assert!(!svc.initial_pending())
}

#[test]
fn old_interface_overflow_and_epoch_do_not_arm_submit() {
    for count in [
        "",
        "set=4294967295",
        "set=8 epoch=1",
        "set=00000000008",
        "set=-1",
    ] {
        let ctl = OLD.replace("set=8", count);
        let mut svc = start();
        let c = now(SEC);
        let t = build(&mut svc, active(), c, POLICY, &ctl).unwrap();
        let _ = svc
            .authorize(t, c, active(), recheck(POLICY, &ctl))
            .unwrap();
        let _ = svc
            .complete(t, c, Completion::Set(Outcome::Confirmed), active())
            .unwrap();
        assert!(!svc.initial_pending());
    }
}
