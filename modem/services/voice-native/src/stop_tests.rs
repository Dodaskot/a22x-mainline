// SPDX-License-Identifier: GPL-2.0-or-later
//! No OS child, descriptors, clocks or sleeps.
use super::{child_pid, ErrorKind, Result, Stop, Target};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Action {
    Poll,
    Quit,
    Term,
    Wait(u64),
    Force,
}
use Action::*;

#[derive(Default)]
struct Child {
    seen: Vec<Action>,
    exited: bool,
    exit_on: Option<Action>,
    fail: Option<Action>,
}

impl Child {
    fn step(&mut self, action: Action) -> Result<()> {
        self.seen.push(action);
        self.exited |= self.exit_on == Some(action);
        if self.fail == Some(action) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }

    fn quit(&mut self) {
        self.step(Quit).unwrap();
    }
}

impl Target for Child {
    fn exited(&mut self) -> Result<bool> {
        self.step(Poll)?;
        Ok(self.exited)
    }
    fn wait_for(&mut self, ms: u64) -> Result<bool> {
        self.step(Wait(ms))?;
        Ok(self.exited)
    }
    fn terminate(&mut self) -> Result<()> {
        self.step(Term)
    }
    fn force(&mut self) -> Result<()> {
        self.step(Force)
    }
}

#[test]
fn confirmed_exit_prevents_all_later_signals() {
    for (exit, actions) in [
        (Poll, vec![Poll]),
        (Quit, vec![Poll, Quit, Wait(350)]),
        (Term, vec![Poll, Quit, Wait(350), Term, Wait(350)]),
        (
            Force,
            vec![Poll, Quit, Wait(350), Term, Wait(350), Force, Wait(350)],
        ),
    ] {
        let mut stop = Stop::default();
        let mut child = Child {
            exit_on: Some(exit),
            ..Child::default()
        };
        stop.close(&mut child, 350, Some(Child::quit)).unwrap();
        assert_eq!(child.seen, actions);
        assert!(stop.attempted());
        stop.close(&mut child, 350, Some(Child::quit)).unwrap();
        assert_eq!(&child.seen[actions.len()..], [Poll]);
    }
}

#[test]
fn unknown_exit_keeps_the_handle_until_a_late_observation() {
    for ms in [60, 150] {
        let mut child = Child::default();
        let mut stop = Stop::default();
        assert_eq!(
            stop.close(&mut child, ms, None).unwrap_err().kind(),
            ErrorKind::TimedOut
        );
        assert_eq!(child.seen, [Poll, Term, Wait(ms), Force, Wait(ms)]);
        assert_eq!(
            stop.close(&mut child, ms, None).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
        child.exited = true;
        stop.close(&mut child, ms, None).unwrap();
        assert_eq!(&child.seen[5..], [Poll, Poll]);
    }
}

#[test]
fn denied_or_indeterminate_steps_cannot_authorize_escalation_or_replay() {
    for (fail, actions) in [
        (Poll, vec![Poll]),
        (Term, vec![Poll, Term, Poll]),
        (Wait(150), vec![Poll, Term, Wait(150)]),
        (Force, vec![Poll, Term, Wait(150), Force, Poll]),
    ] {
        let mut child = Child {
            fail: Some(fail),
            ..Child::default()
        };
        let mut stop = Stop::default();
        assert_eq!(
            stop.close(&mut child, 150, None).unwrap_err().kind(),
            ErrorKind::PermissionDenied
        );
        assert_eq!(child.seen, actions);
        child.fail = None;
        assert!(stop.close(&mut child, 150, None).is_err());
        assert_eq!(&child.seen[actions.len()..], [Poll]);
    }
}

#[test]
fn a_natural_exit_racing_term_is_reaped_without_force() {
    let mut child = Child {
        exit_on: Some(Term),
        fail: Some(Term),
        ..Child::default()
    };
    Stop::default().close(&mut child, 150, None).unwrap();
    assert_eq!(child.seen, [Poll, Term, Poll]);
}

#[test]
fn reject_reserved_or_wrapping_process_ids() {
    for id in [0, 1, i32::MAX as u32 + 1, u32::MAX] {
        assert_eq!(child_pid(id).unwrap_err().kind(), ErrorKind::InvalidInput);
    }
    assert_eq!(child_pid(42).unwrap(), 42);
}
