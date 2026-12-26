// SPDX-License-Identifier: GPL-2.0-or-later
//! One failure of a check at start must not be the last word until the phone
//! is started again: systemd fails every unit behind it, the modem service
//! too. So the whole check is made again, with a new observer, as if the unit
//! were started by hand. A published selection is never touched again, and a
//! rival is refused at once as before.
use super::{Operation, Result};
use a22x_selector::native_r::Action;
use std::path::Path;
use std::time::{Duration, Instant};

/// NetworkManager waits for these units, so there is an end to it.
const LIMIT: Duration = Duration::from_secs(20);
const FEW: u32 = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Kind {
    /// It publishes, so only while nothing is published.
    Select,
    /// It only reads, or repeats what every start does.
    Check,
    /// It hands over to another program, or answers a person.
    Once,
}

impl Kind {
    pub(crate) fn of(operation: Operation) -> Self {
        match operation {
            Operation::Selection(Action::Select) => Self::Select,
            Operation::Prepare | Operation::Module => Self::Check,
            _ => Self::Once,
        }
    }
}

/// Another program owns the modem, or this start has had its selection.
fn settled(reason: &str) -> bool {
    matches!(
        reason,
        "r1-unverified-provider"
            | "r1-names-busy"
            | "r1-mm-running"
            | "early-ofono-owner"
            | "already-selected"
            | "native-unresolved-lock"
            | "native-published-mismatch"
            | "selection-publish"
            | "wrong-platform"
            | "different-entry"
    )
}

/// A file of the release is not what it should be. It hardly changes, but a
/// read can fail once.
fn stored(reason: &str) -> bool {
    reason.starts_with("native-")
        && !matches!(
            reason,
            "native-proof-changed" | "native-input-changed" | "native-choice-changed"
        )
}

pub(crate) trait World {
    fn elapsed(&self) -> Duration;
    fn pause(&mut self, time: Duration);
    /// Neither a selection nor a mark of one.
    fn unpublished(&self) -> bool;
}

pub(crate) struct Boot(Instant);
impl Boot {
    pub(crate) fn new() -> Self {
        Self(Instant::now())
    }
}
impl World for Boot {
    fn elapsed(&self) -> Duration {
        self.0.elapsed()
    }
    fn pause(&mut self, time: Duration) {
        std::thread::sleep(time);
    }
    fn unpublished(&self) -> bool {
        unpublished(Path::new("/run"))
    }
}

fn unpublished(run: &Path) -> bool {
    let missing = |r: &std::io::Result<std::fs::Metadata>| matches!(r, Err(e) if e.kind() == std::io::ErrorKind::NotFound);
    let lock = run.join(a22x_selector::LOCK).symlink_metadata();
    missing(&run.join(a22x_selector::SELECTED).symlink_metadata())
        && (missing(&lock) || lock.is_ok_and(|m| m.is_file() && m.len() == 0))
}

pub(crate) fn persist<T>(
    world: &mut impl World,
    kind: Kind,
    mut attempt: impl FnMut() -> Result<T>,
) -> Result<T> {
    let mut pause = Duration::from_millis(300);
    for n in 1.. {
        let reason = match attempt() {
            Ok(value) => return Ok(value),
            Err(reason) => reason,
        };
        let few = kind == Kind::Check || stored(reason);
        if kind == Kind::Once
            || settled(reason)
            || few && n >= FEW
            || world.elapsed() + pause >= LIMIT
            || kind == Kind::Select && !world.unpublished()
        {
            return Err(reason);
        }
        eprintln!("a22x runtime: not now ({reason}), once more");
        world.pause(pause);
        pause = (pause * 2).min(Duration::from_secs(2));
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Fake {
        now: Duration,
        published: bool,
    }
    impl World for Fake {
        fn elapsed(&self) -> Duration {
            self.now
        }
        fn pause(&mut self, time: Duration) {
            self.now += time;
        }
        fn unpublished(&self) -> bool {
            !self.published
        }
    }
    fn go(kind: Kind, published: bool, fails: u32, reason: &'static str) -> (Result<u32>, u32) {
        let mut world = Fake {
            now: Duration::ZERO,
            published,
        };
        let mut n = 0;
        let result = persist(&mut world, kind, || {
            n += 1;
            if n <= fails { Err(reason) } else { Ok(n) }
        });
        assert!(world.now < LIMIT);
        (result, n)
    }

    #[test]
    fn a_passing_failure_is_not_the_end_of_the_start() {
        for reason in ["provider-arguments", "unit-changed", "native-proof-changed"] {
            assert_eq!(go(Kind::Select, false, 1, reason), (Ok(2), 2));
            assert_eq!(go(Kind::Select, false, 6, reason), (Ok(7), 7));
            // It has an end, and then the reason is told.
            let (result, n) = go(Kind::Select, false, u32::MAX, reason);
            assert!(result == Err(reason) && (8..20).contains(&n), "{n}");
        }
        for kind in [Kind::Select, Kind::Check] {
            assert_eq!(go(kind, false, 2, "native-pins-changed"), (Ok(3), 3));
            let end = go(kind, false, 3, "native-pins-changed");
            assert_eq!(end, (Err("native-pins-changed"), 3));
        }
        assert_eq!(go(Kind::Check, true, 2, "group-command"), (Ok(3), 3));
    }

    #[test]
    fn a_rival_a_selection_and_a_handover_are_final_at_once() {
        for reason in [
            "r1-unverified-provider",
            "r1-names-busy",
            "already-selected",
        ] {
            assert_eq!(go(Kind::Select, false, 9, reason), (Err(reason), 1));
        }
        let late = go(Kind::Select, true, 9, "changed-system-bus");
        assert_eq!(late, (Err("changed-system-bus"), 1));
        let once = go(Kind::Once, false, 9, "provider-arguments");
        assert_eq!(once, (Err("provider-arguments"), 1));
        for (args, kind) in [
            ("select", Kind::Select),
            ("prepare", Kind::Check),
            ("check-module", Kind::Check),
            ("verify", Kind::Once),
            ("status", Kind::Once),
            ("sim2-kick", Kind::Once),
            ("ofono-prepare", Kind::Once),
            ("ofono-retire", Kind::Once),
        ] {
            let operation = super::super::parse(&[super::super::PROGRAM, args]).unwrap();
            assert_eq!(Kind::of(operation), kind, "{args}");
        }
    }

    #[test]
    fn only_an_empty_lock_and_no_selection_allow_another_attempt() {
        let run = std::env::temp_dir().join(format!("a22x-again-{}", std::process::id()));
        let _ = fs::remove_dir_all(&run);
        fs::create_dir(&run).unwrap();
        assert!(unpublished(&run));
        let lock = run.join(a22x_selector::LOCK);
        fs::write(&lock, "").unwrap();
        assert!(unpublished(&run));
        fs::write(&lock, "x").unwrap();
        assert!(!unpublished(&run));
        fs::remove_file(&lock).unwrap();
        fs::create_dir(run.join(a22x_selector::SELECTED)).unwrap();
        assert!(!unpublished(&run));
        fs::remove_dir_all(&run).unwrap();
    }
}
