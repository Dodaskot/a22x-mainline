// SPDX-License-Identifier: GPL-2.0-or-later
//! Pure control flow. The sole owner supplies fresh observations, monotonic
//! time, and single-attempt actions. This crate has no operating-system I/O.
#![no_std]
#![forbid(unsafe_code)]

use core::time::Duration;

pub mod observation;

pub const PERIOD: Duration = Duration::from_secs(2);
pub const FINISH_LIMIT: Duration = Duration::from_secs(15);
pub const STABLE: Duration = Duration::from_secs(90);

pub type Result<T> = core::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// An absent, malformed, contradictory or otherwise unverified observation.
    Unknown,
    Mode,
    Count,
    Limit,
    Consent,
    CountChanged,
    Clock,
    Links,
    Unfinished,
    Power,
    /// Unexpected completion after READY, even if parking succeeded.
    Finished,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Normal0,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Runtime {
    Primary,
    Reserve,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// An explicit stop owns cleanup. Do not issue another stop or park.
    ExecStop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Link {
    pub ifindex: u32,
    pub up: bool,
}

/// Fixed positions in the adapter's complete map. None means proven absence.
/// The adapter must reject additional links or an incomplete inventory.
pub type Links<const N: usize = 2> = [Option<Link>; N];

/// All effects are single attempts. A failed operation may already have taken
/// effect. Never transparently retry a callback or substitute a default value.
pub trait Ports<const N: usize = 2> {
    /// Validate the owner's launch conditions on this invocation.
    fn preflight(&mut self) -> Result<()>;
    fn mode(&mut self) -> Result<Mode>;
    /// Read a fresh complete value using parse_count.
    fn count(&mut self) -> Result<u8>;
    /// Write only the single byte returned by encode_count.
    fn write_count(&mut self, value: u8) -> Result<()>;
    fn sync(&mut self) -> Result<()>;
    fn prepare(&mut self) -> Result<()>;
    fn activate(&mut self, choice: Runtime) -> Result<()>;
    fn ready(&mut self) -> Result<()>;
    /// Wait one period and report the total monotonic time since READY.
    fn tick(&mut self, period: Duration) -> Result<Duration>;
    /// A known false means running. An error is never evidence of completion.
    fn finished(&mut self) -> Result<bool>;
    /// Observe the explicit stop marker independently of stop availability.
    fn stopping(&mut self) -> Result<bool>;
    fn fs_ready(&mut self) -> Result<bool>;
    fn mark_stopping(&mut self) -> Result<()>;
    fn links(&mut self) -> Result<Links<N>>;
    /// Refuse a stale mapping. Slots are zero based.
    fn down(&mut self, slot: usize, ifindex: u32) -> Result<()>;
    /// Whether a stop can be requested. A failed check is not absence.
    fn stop_available(&mut self) -> Result<bool>;
    fn request_stop(&mut self) -> Result<()>;
    /// Succeed only on proven completion within the supplied interval.
    fn wait_finished(&mut self, limit: Duration) -> Result<()>;
    fn parked(&mut self) -> Result<bool>;
    fn power_off(&mut self) -> Result<bool>;
    fn park(&mut self) -> Result<()>;
}

/// Exactly one ASCII digit, optionally terminated by a single LF.
pub fn parse_count(input: &[u8]) -> Result<u8> {
    match input {
        [digit @ b'0'..=b'3'] | [digit @ b'0'..=b'3', b'\n'] => Ok(*digit - b'0'),
        _ => Err(Error::Count),
    }
}

pub fn encode_count(value: u8) -> Result<[u8; 1]> {
    match value {
        0..=3 => Ok([b'0' + value]),
        _ => Err(Error::Count),
    }
}

fn runtime(count: u8, reserve: bool) -> Result<Runtime> {
    match (count, reserve) {
        // The old reserve module lacks what the native owners need, so a
        // failed start is repeated with the same one, at most twice.
        (0..=2, false) => Ok(Runtime::Primary),
        (1 | 2, true) => Ok(Runtime::Reserve),
        (0, true) => Err(Error::Consent),
        (3, _) => Err(Error::Limit),
        _ => Err(Error::Count),
    }
}

fn update_count<const N: usize, P: Ports<N> + ?Sized>(
    ports: &mut P,
    expected: u8,
    next: u8,
) -> Result<()> {
    if ports.count()? != expected {
        return Err(Error::CountChanged);
    }
    ports.write_count(next)?;
    if ports.count()? != next {
        return Err(Error::CountChanged);
    }
    Ok(())
}

fn inventory<const N: usize, P: Ports<N> + ?Sized>(ports: &mut P) -> Result<Links<N>> {
    let links = ports.links()?;
    for (slot, entry) in links.iter().enumerate() {
        let Some(link) = entry else { continue };
        if link.ifindex == 0
            || links[..slot]
                .iter()
                .flatten()
                .any(|prior| prior.ifindex == link.ifindex)
        {
            return Err(Error::Links);
        }
    }
    Ok(links)
}

fn completed<const N: usize, P: Ports<N> + ?Sized>(ports: &mut P) -> Result<()> {
    ports.wait_finished(FINISH_LIMIT)?;
    if !ports.finished()? {
        return Err(Error::Unfinished);
    }
    Ok(())
}

/// Mark stopping before any observation. Recheck the entire map after each
/// down. A disappearance is acceptable only after completion, and never
/// authorizes acting on a replacement at any position.
pub fn stop<const N: usize, P: Ports<N> + ?Sized>(ports: &mut P) -> Result<()> {
    ports.mark_stopping()?;
    let mut expected = inventory(ports)?;
    if !ports.finished()? {
        let mut changed = false;
        for slot in 0..expected.len() {
            if let Some(link) = expected[slot].as_mut().filter(|link| link.up) {
                ports.down(slot, link.ifindex)?;
                link.up = false;
                changed = true;
                if inventory(ports)? != expected {
                    return Err(Error::Links);
                }
            }
        }
        if !changed && inventory(ports)? != expected {
            return Err(Error::Links);
        }
        if ports.stop_available()? {
            ports.request_stop()?;
        }
        completed(ports)?;
    }
    let final_links = inventory(ports)?;
    for (before, after) in expected.into_iter().zip(final_links) {
        if after.is_some_and(|link| link.up || before != Some(link)) {
            return Err(Error::Links);
        }
    }
    if !ports.parked()? {
        return ports.park();
    }
    if !ports.power_off()? {
        return Err(Error::Power);
    }
    Ok(())
}

// The activation attempt may have taken effect even when its callback failed.
fn failed<const N: usize, P: Ports<N> + ?Sized>(ports: &mut P, cause: Error) -> Result<Exit> {
    stop(ports)?;
    Err(cause)
}

fn retire<const N: usize, P: Ports<N> + ?Sized>(ports: &mut P) -> Result<Exit> {
    if ports.stopping()? {
        return Ok(Exit::ExecStop);
    }
    completed(ports)?;
    if inventory(ports)?.iter().flatten().any(|link| link.up) {
        return Err(Error::Links);
    }
    if ports.stopping()? {
        return Ok(Exit::ExecStop);
    }
    ports.park()?;
    Err(Error::Finished)
}

fn supervise<const N: usize, P: Ports<N> + ?Sized>(ports: &mut P, committed: u8) -> Result<Exit> {
    let mut previous = Duration::ZERO;
    let mut pending = true;
    loop {
        let elapsed = match ports.tick(PERIOD) {
            Ok(t) if t.checked_sub(previous).is_some_and(|delta| delta >= PERIOD) => t,
            other => {
                if ports.stopping()? {
                    return Ok(Exit::ExecStop);
                }
                return failed(ports, other.err().unwrap_or(Error::Clock));
            }
        };
        previous = elapsed;
        if ports.finished() != Ok(false) {
            return retire(ports);
        }
        if pending && elapsed > STABLE {
            let fs = ports.fs_ready();
            if fs == Ok(false) {
                continue;
            }
            // Consume permission before any uncertain observation or write.
            // Failure to reset the budget must never restart a running service.
            pending = false;
            if fs == Ok(true) && ports.stopping() == Ok(false) {
                let _ = update_count(ports, committed, 0);
            }
        }
    }
}

/// One invocation, one selected runtime, no fallback. A launch action cannot
/// precede a fresh preflight and the verified, synchronized count increment.
/// After READY this runs until supervision terminates. Only an explicit stop
/// can return ExecStop. Other terminal outcomes remain failures.
///
/// Once stable, a proven absence of the filesystem postpones the reset.
/// An unknown observation, explicit stop or attempted reset consumes the
/// opportunity. Even a failed reset leaves a running service supervised.
pub fn start<const N: usize, P: Ports<N> + ?Sized>(ports: &mut P, reserve: bool) -> Result<Exit> {
    ports.preflight()?;
    if ports.mode()? != Mode::Normal0 {
        return Err(Error::Mode);
    }
    let count = ports.count()?;
    let choice = runtime(count, reserve)?;
    let committed = count + 1;
    update_count(ports, count, committed)?;
    ports.sync()?;
    if let Err(cause) = ports.prepare() {
        if inventory(ports)? == [None; N] && !ports.stop_available()? && !ports.stopping()? {
            ports.park()?;
        }
        return Err(cause);
    }
    if let Err(cause) = ports.activate(choice).and_then(|()| ports.ready()) {
        return failed(ports, cause);
    }
    supervise(ports, committed)
}

#[cfg(test)]
extern crate std;
#[cfg(test)]
mod tests;
