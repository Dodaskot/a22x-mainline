// SPDX-License-Identifier: GPL-2.0-or-later
//! Process-wide, one-way stop request for the standalone Linux owner.
//! No signal mask to inherit in exec'ed helpers and no allocations, locks
//! or device operations from signal context.
use crate::Error;
use std::sync::atomic::{AtomicBool, Ordering};

static REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn request(_: libc::c_int) {
    REQUESTED.store(true, Ordering::Relaxed);
}

/// Install once, in the standalone daemon before it enters the wait loop.
/// The disposition lives until process exit. Never reset a pending stop.
pub struct Termination(());

impl Termination {
    pub fn install() -> Result<Self, Error> {
        // SAFETY: Linux sigaction is plain C data. Each structure is fully
        // initialized before use. The callback has static lifetime and only
        // sets a lock-free atomic flag. No pointer is retained to either local.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(libc::SIGTERM, std::ptr::null(), &mut action) != 0
                || action.sa_sigaction != libc::SIG_DFL
            {
                return Err(Error::WrongState);
            }
            action.sa_sigaction = request as *const () as usize;
            action.sa_flags = libc::SA_RESTART;
            if libc::sigemptyset(&mut action.sa_mask) != 0
                || libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut()) != 0
            {
                return Err(Error::Aborted);
            }
        }
        Ok(Self(()))
    }

    pub fn requested(&self) -> bool {
        REQUESTED.load(Ordering::Relaxed)
    }
}
