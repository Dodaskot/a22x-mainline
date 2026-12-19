// SPDX-License-Identifier: GPL-2.0-or-later
//! Native-only, single-attempt MM launch. No command, argument, path or bus
//! address is accepted from a client. The caller collects verified evidence.
//! The sole OS transfer is an explicit consuming execveat on a checked File.
#![deny(unsafe_op_in_unsafe_fn)]
mod exec;
mod generation;
mod image;
mod journal;
pub mod layout;

pub use a22x_admission_native::{Digest, FileId, R1Host, Result, Seal, LAUNCHER, R1_MM_UNIT};
pub use generation::{
    GenerationReader, Read, ReadPair, Source, OPEN_FLAGS, ORIGIN, READER_SOURCE_SHA256,
};
pub use image::{Authority, Body, Entry, Image, ENTRY, REQUIRES, ROOT};
pub use journal::{Directory, Journal, Stamp, DIR_FLAGS, INBOX_DIR, STATE_DIR};

fn require(ok: bool, reason: &'static str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(reason)
    }
}

pub struct Context<'a> {
    pub pid: u32,
    pub uid: u32,
    pub euid: u32,
    pub root: &'a str,
    pub run_is_mount: bool,
    pub runtime: &'a str,
    pub argv: &'a [&'a str],
}

/// Supplied twice. No changes to the selector's sealed image, policy, PID,
/// bus, journal or owners may be hidden between preflight and final check.
pub struct Boundary<'a> {
    pub ordinal: u64,
    pub context: Context<'a>,
    pub host: R1Host<'a>,
    pub journal: Journal<'a>,
    pub image: Image<'a>,
}

#[derive(Eq, PartialEq)]
struct Checked {
    authority: Digest,
    tree: image::Identity,
    journal: [Option<Stamp>; 2],
}

impl Boundary<'_> {
    fn verify(&self, pins: &Authority) -> Result<Checked> {
        let c = &self.context;
        require(
            c.uid == 0
                && c.euid == 0
                && c.root == "/"
                && c.run_is_mount
                && c.runtime == ROOT
                && c.argv == [LAUNCHER]
                && self.ordinal != 0,
            "wrong-launch-context",
        )?;
        let (tree, row) = self.image.verify(pins)?;
        let authority = self.host.native_start(c.pid, row.mm_launch, row.ready)?;
        let journal = self.journal.verify()?;
        Ok(Checked {
            authority,
            tree,
            journal,
        })
    }
}

/// No Clone or Copy. The descriptor must be retained by the collector for
/// this entire sequence. Acquiring generation evidence is the second step.
pub struct Preflight {
    pins: Authority,
    ordinal: u64,
    checked: Checked,
}
pub struct Plan {
    before: Preflight,
    run_ns: u64,
}

/// Exact, inert argv for contract verification. Only Plan::exec can issue
/// the syscall, after independently binding the open descriptor.
pub struct Invocation {
    run: String,
}
impl Invocation {
    pub fn argv(&self) -> [&str; 4] {
        [ENTRY, "--service", "--run-ns", self.run.as_str()]
    }
}

pub fn prepare(pins: Authority, before: &Boundary<'_>) -> Result<Preflight> {
    let checked = before.verify(&pins)?;
    Ok(Preflight {
        pins,
        ordinal: before.ordinal,
        checked,
    })
}

/// A recorded observation yields only an inert replay. The real transfer
/// requires a fresh acquisition through GenerationReader.
///
/// ```compile_fail
/// use a22x_mm_launch_native::Replay;
/// fn forbidden(plan: Replay, file: std::fs::File) {
///     let _ = plan.exec(file, || Err("old-record"));
/// }
/// ```
pub struct Replay(Plan);
impl Replay {
    pub fn check(self, after: &Boundary<'_>) -> Result<Invocation> {
        self.0.check(after)
    }
}

impl Preflight {
    /// Replay two independently recorded reads in a synthetic owner.
    pub fn measure(self, observations: ReadPair<'_>) -> Result<Replay> {
        let pair = observations.verify(self.ordinal)?;
        Ok(Replay(self.bind(pair)))
    }

    /// Enforce fresh acquisition and fail before the second open if the
    /// first sample or any of its path/descriptor facts is already invalid.
    pub fn read(self, reader: &impl GenerationReader) -> Result<Plan> {
        let pair = generation::acquire(reader, self.ordinal)?;
        Ok(self.bind(pair))
    }

    fn bind(mut self, (run_ns, ordinal): (u64, u64)) -> Plan {
        self.ordinal = ordinal;
        Plan {
            before: self,
            run_ns,
        }
    }
}

impl Plan {
    /// Offline contract inspection consumes the plan just like a launch.
    pub fn check(self, after: &Boundary<'_>) -> Result<Invocation> {
        require(
            after.ordinal > self.before.ordinal,
            "stale-final-observation",
        )?;
        require(
            self.before.checked == after.verify(&self.before.pins)?,
            "launch-evidence-changed",
        )?;
        Ok(Invocation {
            run: self.run_ns.to_string(),
        })
    }
}

/// A dedicated BOOT launcher provides fresh observations. Generation
/// capture is never requested before the first full image/host check.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Preflight,
    BeforeExec,
}

pub trait Collector: GenerationReader {
    /// Only the fixed MM executable, securely opened under the selected
    /// directory with O_NOFOLLOW | O_RDONLY | O_CLOEXEC. Take the owned
    /// descriptor retained from preflight, measured by both captures.
    fn executable(&self) -> Result<std::fs::File>;
    fn capture(&self, phase: Phase) -> Result<Boundary<'_>>;
}

pub const REFUSAL: u8 = 73;

fn sequence<C: Collector>(
    pins: Authority,
    collector: &C,
    transfer: impl FnOnce(Plan) -> Result<std::convert::Infallible>,
) -> std::process::ExitCode {
    let attempt = collector
        .capture(Phase::Preflight)
        .and_then(|b| prepare(pins, &b))
        .and_then(|first| first.read(collector))
        .and_then(transfer);
    match attempt {
        Ok(never) => match never {},
        Err(reason) => {
            // Fixed names of checks only.
            eprintln!("a22x-mm-launch: refused ({reason})");
            std::process::ExitCode::from(REFUSAL)
        }
    }
}

/// Call once from the native BOOT entry point and return its exit code.
/// The caller has pinned the catalog independently and owns the private
/// media evidence. No stdout, command fallback or automatic retry.
pub fn launch<C: Collector>(pins: Authority, collector: &C) -> std::process::ExitCode {
    sequence(pins, collector, |plan| {
        plan.exec(collector.executable()?, || {
            collector.capture(Phase::BeforeExec)
        })
    })
}

#[cfg(test)]
#[allow(dead_code)]
#[path = "../../admission-native/tests/support/mod.rs"]
mod support;
#[cfg(test)]
mod tests;
