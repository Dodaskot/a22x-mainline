mod common;
use a22x_profile_policy::*;
use common::*;

const OWNER: &str = ":1.9";
const A: &str = "/org/freedesktop/NetworkManager/Settings/2";
const B: &str = "/org/freedesktop/NetworkManager/Settings/10";
const C: &str = "/org/freedesktop/NetworkManager/Settings/3";

const OP: Operation = Operation {
    binding: Binding {
        slot: Slot::Two,
        generation: 2,
    },
    serial: 1,
};
type Reader = ReadSettings<u32>;
fn start() -> Reader {
    Reader::start(OP, 10, POLICY).unwrap()
}

fn step(r: &mut Reader, reply: Reply<'_, u32>) -> Option<Decision> {
    let c = r.effect().unwrap();
    let sender = if matches!(c.effect, Effect::GetNameOwner) {
        DBUS
    } else {
        OWNER
    };
    r.advance(c.ticket, 11, Source::SameBus(sender), reply)
        .unwrap()
}

fn owner(r: &mut Reader) -> Option<Decision> {
    step(r, Reply::Owner(OWNER))
}
fn paths(r: &mut Reader, p: &[&str]) -> Option<Decision> {
    step(r, Reply::Paths(p))
}
fn settings(r: &mut Reader, path: &str, profile: Profile<'_>, stamp: u32) -> Option<Decision> {
    let Effect::GetSettings { owner, path: got } = r.effect().unwrap().effect else {
        panic!()
    };
    assert_eq!((owner, got), (OWNER, path));
    step(
        r,
        Reply::Settings {
            profile: &profile,
            stamp,
        },
    )
}

fn first_pass() -> Reader {
    let mut r = start();
    assert!(owner(&mut r).is_none());
    assert!(matches!(
        r.effect().unwrap().effect,
        Effect::ListConnections { owner: OWNER }
    ));
    assert!(paths(&mut r, &[A, B]).is_none());
    assert!(settings(&mut r, B, reserved(), 11).is_none());
    assert!(settings(&mut r, A, operator(), 22).is_none());
    assert!(owner(&mut r).is_none());
    r
}

#[test]
fn two_matching_snapshots_against_one_owner() {
    let mut r = first_pass();
    assert!(paths(&mut r, &[B, A]).is_none());
    assert!(settings(&mut r, B, reserved(), 11).is_none());
    assert!(settings(&mut r, A, operator(), 22).is_none());
    let last = r.effect().unwrap().ticket;
    assert_eq!(last.operation(), OP);
    let done = owner(&mut r).unwrap();
    assert!(done.allowed());
    assert_eq!(done.op, OP);
    let accepted = done.result.unwrap();
    assert_eq!(&*accepted.owner, OWNER);
    assert_eq!(accepted.choice.kind, Kind::Operator);
    assert_eq!(&*accepted.choice.path, A);
    assert!(r.effect().is_none() && r.deadline_ns().is_none());
    assert_eq!(
        r.advance(last, 12, Source::SameBus(DBUS), Reply::Owner(OWNER))
            .err(),
        Some(Error::Stale)
    );
}

#[test]
fn adding_non_gsm_is_ignored_when_full_gsm_snapshots_match() {
    let mut r = first_pass();
    paths(&mut r, &[C, B, A]);
    settings(&mut r, B, reserved(), 11);
    settings(&mut r, A, operator(), 22);
    let mut other = operator();
    other.connection.kind = Some("ethernet");
    settings(&mut r, C, other, 999);
    assert!(owner(&mut r).unwrap().allowed());
}

#[test]
fn changed_stamp_on_unselected_gsm_or_changed_path_fails() {
    let mut r = first_pass();
    paths(&mut r, &[A, B]);
    assert!(settings(&mut r, B, reserved(), 33).is_none());
    assert!(settings(&mut r, A, operator(), 22).is_none());
    assert_eq!(owner(&mut r).unwrap().result.err(), Some(Error::Stale));
    let mut r = first_pass();
    paths(&mut r, &[A]);
    assert!(settings(&mut r, A, operator(), 22).is_none());
    assert_eq!(owner(&mut r).unwrap().result.err(), Some(Error::Stale));
    let mut r = first_pass();
    paths(&mut r, &[B]);
    settings(&mut r, B, reserved(), 11);
    assert_eq!(owner(&mut r).unwrap().result.err(), Some(Error::Stale));
}

#[test]
fn same_stamp_cannot_override_a_changed_choice() {
    let mut r = first_pass();
    paths(&mut r, &[A, B]);
    settings(&mut r, B, reserved(), 11);
    let mut v = operator();
    v.gsm.home_only = true;
    settings(&mut r, A, v, 22);
    assert_eq!(owner(&mut r).unwrap().result.err(), Some(Error::Stale));
}

#[test]
fn owner_checks_before_between_and_after() {
    assert_eq!(
        step(&mut start(), Reply::Owner(NM)).unwrap().result.err(),
        Some(Error::Protocol)
    );
    for final_pass in [false, true] {
        let mut r = if final_pass {
            first_pass()
        } else {
            let mut r = start();
            owner(&mut r);
            r
        };
        paths(&mut r, &[A, B]);
        settings(&mut r, B, reserved(), 11);
        settings(&mut r, A, operator(), 22);
        let done = step(&mut r, Reply::Owner(":1.10")).unwrap();
        assert_eq!(done.result.err(), Some(Error::Stale));
        assert!(r.effect().is_none());
    }
}

#[test]
fn requires_connection_type_and_a_positive_first_snapshot() {
    let mut r = start();
    owner(&mut r);
    paths(&mut r, &[A]);
    assert_eq!(
        settings(&mut r, A, Profile::default(), 0)
            .unwrap()
            .result
            .err(),
        Some(Error::Protocol)
    );
    let mut r = start();
    owner(&mut r);
    paths(&mut r, &[A]);
    let mut v = operator();
    v.connection.kind = Some("wifi");
    settings(&mut r, A, v, 0);
    assert_eq!(owner(&mut r).unwrap().result.err(), Some(Error::Rejected));
    assert!(r.effect().is_none());
}

#[test]
fn malformed_duplicate_and_unbounded_lists_fail() {
    for invalid in [
        vec![],
        vec![A, A],
        vec!["/Settings/2"],
        vec![SETTINGS],
        vec!["/org/freedesktop/NetworkManager/Settings/"],
        vec!["/org/freedesktop/NetworkManager/Settings/2x"],
        vec!["/org/freedesktop/NetworkManager/Settings/５"],
        vec![A; 129],
    ] {
        let mut r = start();
        owner(&mut r);
        assert!(!paths(&mut r, &invalid).unwrap().allowed());
        assert!(r.effect().is_none());
    }
}

#[test]
fn maximum_list_reads_all_128_rows_twice_in_sorted_order() {
    let mut r = start();
    let mut sorted: Vec<_> = (0..128).map(|id| format!("{SETTINGS}/{id}")).collect();
    owner(&mut r);
    for _ in 0..2 {
        let list: Vec<_> = sorted.iter().map(String::as_str).collect();
        paths(&mut r, &list);
        sorted.sort_unstable();
        for (i, p) in sorted.iter().enumerate() {
            let mut v = operator();
            v.connection.priority = i as i32;
            assert!(settings(&mut r, p, v, i as u32).is_none());
        }
        if let Some(done) = owner(&mut r) {
            assert_eq!(done.result.unwrap().choice.path.as_ref(), sorted[127]);
        }
    }
    assert!(r.effect().is_none());
}

#[test]
fn reverse_time_and_per_call_deadline_are_terminal() {
    let mut r = start();
    assert_eq!(r.deadline_ns(), Some(10 + CALL_NS));
    assert!(r.expire(10 + CALL_NS - 1).is_none());
    assert_eq!(
        r.expire(10 + CALL_NS).unwrap().result.err(),
        Some(Error::Timeout)
    );
    assert!(r.expire(10 + CALL_NS).is_none());
    assert_eq!(start().expire(9).unwrap().result.err(), Some(Error::Stale));
    assert!(Reader::start(OP, u64::MAX, POLICY).is_err());
    let mut r = start();
    let t = r.effect().unwrap().ticket;
    assert_eq!(
        r.advance(t, 10 + CALL_NS, Source::SameBus(DBUS), Reply::Owner(OWNER))
            .unwrap()
            .unwrap()
            .result
            .err(),
        Some(Error::Timeout)
    );
}

#[test]
fn overall_deadline_truncates_final_call() {
    let mut r = start();
    let mut now = 10;
    for _ in 0..6 {
        let c = r.effect().unwrap();
        let (sender, reply) = match c.effect {
            Effect::GetNameOwner => (DBUS, Reply::Owner(OWNER)),
            Effect::ListConnections { .. } => (OWNER, Reply::Paths(&[A])),
            Effect::GetSettings { .. } => (
                OWNER,
                Reply::Settings {
                    profile: &operator(),
                    stamp: 2,
                },
            ),
        };
        now += CALL_NS - 1;
        assert!(r
            .advance(c.ticket, now, Source::SameBus(sender), reply)
            .unwrap()
            .is_none());
    }
    assert_eq!(r.deadline_ns(), Some(10 + READ_NS));
    assert_eq!(
        r.expire(10 + READ_NS).unwrap().result.err(),
        Some(Error::Timeout)
    );
}

#[test]
fn rejects_other_bus_foreign_sender_wrong_method_and_failed_reads() {
    for (src, reply, expected) in [
        (Source::DifferentBus, Reply::Owner(OWNER), Error::Stale),
        (Source::SameBus(OWNER), Reply::Owner(OWNER), Error::Stale),
        (Source::SameBus(DBUS), Reply::Paths(&[A]), Error::Protocol),
        (
            Source::SameBus(DBUS),
            Reply::Failed(Error::Aborted),
            Error::Aborted,
        ),
    ] {
        let mut r = start();
        let t = r.effect().unwrap().ticket;
        assert_eq!(
            r.advance(t, 10, src, reply).unwrap().unwrap().result.err(),
            Some(expected)
        );
        assert!(r.effect().is_none());
    }
    let mut r = start();
    owner(&mut r);
    let t = r.effect().unwrap().ticket;
    assert_eq!(
        r.advance(t, 11, Source::SameBus(":1.10"), Reply::Paths(&[A]))
            .unwrap()
            .unwrap()
            .result
            .err(),
        Some(Error::Stale)
    );
}

#[test]
fn stale_callbacks_and_interrupts_cannot_reopen_or_cancel_new_reads() {
    let mut r = start();
    let initial = r.effect().unwrap().ticket;
    owner(&mut r);
    let pending = r.effect().unwrap().ticket;
    let other = Reader::start(Operation { serial: 2, ..OP }, 10, POLICY).unwrap();
    for stale in [initial, other.effect().unwrap().ticket] {
        assert_eq!(
            r.advance(
                stale,
                READ_NS,
                Source::DifferentBus,
                Reply::Failed(Error::Aborted)
            )
            .err(),
            Some(Error::Stale)
        );
        assert_eq!(r.effect().unwrap().ticket, pending);
    }
    r.interrupt(Binding {
        slot: Slot::One,
        ..OP.binding
    });
    assert_eq!(r.effect().unwrap().ticket, pending);
    r.interrupt(OP.binding);
    assert!(r.effect().is_none() && r.expire(READ_NS).is_none());
    assert_eq!(
        r.advance(pending, 11, Source::SameBus(OWNER), Reply::Paths(&[A]))
            .err(),
        Some(Error::Stale)
    );
    r.close();
    assert!(Reader::start(Operation { serial: 0, ..OP }, 10, POLICY).is_err());
}
