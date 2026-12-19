#[allow(dead_code)]
mod common;
use a22x_ims_registration::dispatch::{client::Kind, Error};
use common::*;
#[test]
fn closing_the_last_live_resource_is_owner_checked_and_one_shot() {
    for owner in [A, B] {
        let mut s = Sim::new(owner);
        s.reg.close_ims(owner, 0, |_, _| panic!()).unwrap();
        s.grant(240);
        assert_eq!(
            s.reg.close_ims(owner, 2, |_, _| panic!()),
            Err(Error::Stale)
        );
        assert_eq!(
            s.reg
                .close_ims(if owner == A { B } else { A }, 1, |_, _| panic!()),
            Err(Error::Stale)
        );
        let mut paths = vec![];
        s.reg
            .close_ims(owner, 1, |b, p| {
                assert_eq!(b, owner);
                paths.push(p);
                Ok(())
            })
            .unwrap();
        s.reg.close_ims(owner, 1, |_, _| panic!()).unwrap();
        assert_eq!(paths, [2]);
        assert!(s.reg.epoch().is_none());
    }
}
#[test]
fn successful_withdrawal_hides_profile_before_closing_old_then_new() {
    for owner in [A, B] {
        for replace in [false, true] {
            let mut s = Sim::new(owner);
            s.grant(240);
            s.confirm();
            let send = s.start(3, Kind::Withdraw);
            let first = s.confirm_send(&send);
            assert_eq!(
                s.reg.close_ims(owner, 1, |_, _| panic!()),
                Err(Error::InProgress)
            );
            let (last, n) = if replace {
                (s.handoff(first.path, 3, 7, 5071), 4)
            } else {
                (first, 3)
            };
            let _ = s.receive(last.path, &response(200, n, 0));
            assert!(s.reg.epoch().is_none());
            assert_eq!(
                s.reg.close_ims(owner, 2, |_, _| panic!()),
                Err(Error::Stale)
            );
            let mut ids = Vec::new();
            s.reg
                .close_ims(owner, 1, |_, id| {
                    ids.push(id);
                    Ok(())
                })
                .unwrap();
            assert_eq!(ids, if replace { vec![2, 7] } else { vec![2] });
            s.reg.close_ims(owner, 1, |_, _| panic!()).unwrap();
        }
    }
}
#[test]
fn failed_close_fences_the_owner_and_is_not_replayed() {
    let mut s = Sim::new(A);
    s.grant(90);
    assert_eq!(
        s.reg.close_ims(A, 1, |_, id| {
            assert_eq!(id, 2);
            Err(Error::Protocol)
        }),
        Err(Error::Protocol)
    );
    assert!(s.reg.stopped());
    assert_eq!(s.reg.close_ims(A, 1, |_, _| panic!()), Err(Error::Aborted));
}
