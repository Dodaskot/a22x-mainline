// SPDX-License-Identifier: GPL-2.0-or-later
//! One stop attempt per owned child. A late observation may reap that child,
//! but cannot authorize another request, signal or wait window.
use std::io::{Error, ErrorKind, Result};

pub(crate) trait Target {
    fn exited(&mut self) -> Result<bool>;
    fn wait_for(&mut self, ms: u64) -> Result<bool>;
    fn terminate(&mut self) -> Result<()>;
    fn force(&mut self) -> Result<()>;
}

pub(crate) fn child_pid(id: u32) -> Result<i32> {
    i32::try_from(id)
        .ok()
        .filter(|&pid| pid > 1)
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "invalid child"))
}

#[derive(Default)]
pub(crate) struct Stop {
    attempted: bool,
}

impl Stop {
    pub(crate) fn attempted(&self) -> bool {
        self.attempted
    }

    pub(crate) fn close<T: Target>(
        &mut self,
        child: &mut T,
        ms: u64,
        quit: Option<fn(&mut T)>,
    ) -> Result<()> {
        let attempted = std::mem::replace(&mut self.attempted, true);
        if child.exited()? {
            return Ok(());
        }
        if attempted {
            return Err(Error::new(ErrorKind::WouldBlock, "child exit unconfirmed"));
        }
        if let Some(request) = quit {
            request(child);
            if child.wait_for(ms)? {
                return Ok(());
            }
        }
        for signal in [T::terminate, T::force] {
            if let Err(error) = signal(child) {
                // A concurrent natural exit can still be reaped. A failed
                // TERM or observation never authorizes escalation.
                return if child.exited()? { Ok(()) } else { Err(error) };
            }
            if child.wait_for(ms)? {
                return Ok(());
            }
        }
        Err(Error::new(ErrorKind::TimedOut, "child exit unconfirmed"))
    }
}

#[cfg(test)]
#[path = "stop_tests.rs"]
mod tests;
