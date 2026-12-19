use super::*;
use crate::{dispatch::Ports as _, Slot};
use std::io::{self, ErrorKind};
#[rustfmt::skip]
#[path = "../../../ims-ports/tests/support/mod.rs"]
mod support;

const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const TWO: Binding = Binding {
    slot: Slot::Two,
    generation: 2,
};

struct Source {
    calls: Vec<usize>,
    results: std::vec::IntoIter<Result<usize, ErrorKind>>,
}

impl Source {
    fn new(results: impl Into<Vec<Result<usize, ErrorKind>>>) -> Self {
        Self {
            calls: Vec::new(),
            results: results.into().into_iter(),
        }
    }
}

impl Read for Source {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.calls.push(buf.len());
        let next = self.results.next().expect("unexpected source read");
        // Even a failing reader can have partially filled the destination.
        buf.fill(self.calls.len() as u8);
        next.map_err(io::Error::from)
    }
}

#[test]
fn short_or_interrupted_startup_cannot_publish_the_callback() {
    for result in [
        Ok(0),
        Ok(15),
        Err(ErrorKind::Interrupted),
        Err(ErrorKind::WouldBlock),
        Err(ErrorKind::PermissionDenied),
    ] {
        let mut source = Source::new([result]);
        assert!(matches!(
            LinuxEntropy::from_source(&mut source),
            Err(Error::Aborted)
        ));
        assert_eq!(source.calls, [16]);
    }
}

#[test]
fn one_bounded_read_per_request_and_no_partial_bytes_on_failure() {
    for result in [
        Ok(0),
        Ok(7),
        Err(ErrorKind::Interrupted),
        Err(ErrorKind::WouldBlock),
    ] {
        let source = Source::new([Ok(16), Ok(4), Ok(LIMIT), result]);
        let mut entropy = LinuxEntropy::from_source(source).unwrap();
        assert_eq!(
            entropy.fill(
                Binding {
                    generation: 0,
                    ..ONE
                },
                &mut [0; 8]
            ),
            Err(Error::Stale)
        );
        assert!(entropy.fill(TWO, &mut []).is_ok());
        assert_eq!(entropy.fill(ONE, &mut [0; LIMIT + 1]), Err(Error::TooMany));
        let mut small = [0; 4];
        entropy.fill(ONE, &mut small).unwrap();
        assert_eq!(small, [2; 4]);
        let mut largest = [0; LIMIT];
        entropy.fill(TWO, &mut largest).unwrap();
        assert_eq!(largest, [3; LIMIT]);
        let mut failed = [9; 8];
        assert_eq!(entropy.fill(ONE, &mut failed), Err(Error::Aborted));
        assert_eq!(failed, [0; 8]);
        assert_eq!(entropy.source.calls, [16, 4, LIMIT, 8]);
    }
}

#[test]
fn branch_ids_use_verified_seed_and_continue_across_instances_without_io() {
    let a = Branches::new(&[1; 16]);
    let b = Branches::new(&[2; 16]);
    assert_ne!(a.next(), b.next());
    let initial = LinuxEntropy::from_source(Source::new([Ok(16)])).unwrap();
    let first = initial.fresh_branch();
    let next = LinuxEntropy::from_source(Source::new([Ok(16)])).unwrap();
    let second = next.fresh_branch();
    let mut ids = std::collections::BTreeSet::new();
    for callback in [first, second].into_iter().cycle().take(256) {
        assert!(ids.insert(callback() & 0x0000_ffff_ffff_ffff));
    }
    assert_eq!(initial.source.calls, [16]);
    assert_eq!(next.source.calls, [16]);
}

#[test]
fn policy_source_failure_is_visible_once_per_epoch_and_does_not_spill_to_other_sim() {
    let source = Source::new([Ok(16), Err(ErrorKind::Interrupted), Ok(8)]);
    let entropy = LinuxEntropy::from_source(source).unwrap();
    let branch = entropy.fresh_branch();
    let mut ports = new(entropy, (), Default::default(), normalize_national, branch);
    for binding in [ONE, TWO] {
        let view = support::view(binding, 1, 500);
        ports
            .grant(view, 0, support::ready(true), support::ROWS)
            .unwrap();
    }
    assert!(ports.ussi_policy(ONE, 1).is_none());
    assert_eq!(ports.policy_error(ONE, 1), Some(Error::Aborted));
    assert!(ports.ussi_policy(ONE, 1).is_none());
    assert!(ports.ussi_policy(TWO, 1).is_some());
    assert_eq!(ports.policy_error(TWO, 1), None);
}
