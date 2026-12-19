// SPDX-License-Identifier: GPL-2.0-or-later
// Dedicated test executable. Do not change the signal disposition of the
// worker fixtures, of cargo or of the process that invoked this test.
use a22x_ims_runtime::Termination;

#[test]
fn termination_stays_latched_across_another_wait_and_cannot_be_rearmed() {
    let stop = Termination::install().unwrap();
    assert!(!stop.requested());
    for _ in 0..2 {
        // SAFETY: raise delivers SIGTERM to this test's calling thread.
        assert_eq!(unsafe { libc::raise(libc::SIGTERM) }, 0);
        assert!(stop.requested());
        assert!(Termination::install().is_err());
        assert!(stop.requested());
    }
}
