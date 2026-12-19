// SPDX-License-Identifier: GPL-2.0-or-later
//! Two independent BOOT observations sandwich the generation reads. The
//! original checked executable stays open through the final transfer.
#![forbid(unsafe_code)]
use a22x_bus_snapshot_native::OwnershipWatch;
use a22x_launch_snapshot_native::Snapshot as Files;
use a22x_mm_launch_native::{
    self as mm, Authority, Boundary, Collector, Context, FileId, GenerationReader, Phase, Source,
};
use a22x_runtime_native::{MANAGER, Result, SELECTOR, Snapshot, System, credentials, need};
use std::cell::{Cell, OnceCell};
use std::fs::{File, Metadata, OpenOptions};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

struct Sample {
    host: Snapshot,
    files: Files,
    ordinal: u64,
}

struct Launch {
    system: System,
    receipt: Vec<u8>,
    count: Cell<u64>,
    owners: Cell<Option<(Phase, OwnershipWatch)>>,
    first: OnceCell<Sample>,
    last: OnceCell<Sample>,
}

fn identity(info: Metadata) -> Source {
    Source {
        id: FileId {
            dev: info.dev(),
            ino: info.ino(),
        },
        uid: info.uid(),
        gid: info.gid(),
        mode: info.mode(),
        links: info.nlink(),
    }
}

impl Launch {
    fn new(system: System, receipt: Vec<u8>, watch: OwnershipWatch) -> Self {
        Self {
            system,
            receipt,
            count: Cell::new(0),
            owners: Cell::new(Some((Phase::Preflight, watch))),
            first: OnceCell::new(),
            last: OnceCell::new(),
        }
    }
    fn next(&self) -> Result<u64> {
        let id = self
            .count
            .get()
            .checked_add(1)
            .ok_or("observation-overflow")?;
        self.count.set(id);
        Ok(id)
    }
    fn generation_phase(&self, path: &str) -> Result<()> {
        need(
            path == mm::ORIGIN && self.first.get().is_some() && self.last.get().is_none(),
            "generation-phase",
        )
    }
}

impl GenerationReader for Launch {
    type Handle = File;
    fn credentials(&self) -> Result<(u32, u32)> {
        Ok(credentials())
    }
    fn resolve(&self, path: &str) -> Result<String> {
        self.generation_phase(path)?;
        std::fs::canonicalize(path)
            .ok()
            .and_then(|p| p.into_os_string().into_string().ok())
            .ok_or("generation-origin")
    }
    fn named(&self, path: &str) -> Result<Source> {
        self.generation_phase(path)?;
        std::fs::symlink_metadata(path)
            .map(identity)
            .map_err(|_| "generation-location")
    }
    fn open(&self, path: &str, flags: i32) -> Result<(u64, Self::Handle)> {
        self.generation_phase(path)?;
        need(flags == mm::OPEN_FLAGS, "generation-flags")?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(flags)
            .open(path)
            .map_err(|_| "generation-open")?;
        Ok((self.next()?, file))
    }
    fn opened(&self, handle: &Self::Handle) -> Result<Source> {
        handle
            .metadata()
            .map(identity)
            .map_err(|_| "generation-metadata")
    }
    fn read_once(&self, handle: &mut Self::Handle, buf: &mut [u8]) -> Result<usize> {
        handle.read(buf).map_err(|_| "generation-read")
    }
}

fn context(args: &[std::ffi::OsString], runtime: Option<&std::ffi::OsStr>) -> Result<()> {
    need(
        args.len() == 1
            && args[0] == mm::LAUNCHER
            && runtime == Some(std::ffi::OsStr::new(mm::ROOT)),
        "launcher-context",
    )
}

// A transient owner can leave both samples reporting Free. Consume the same
// subscription even if sampling fails. No phase may reconnect or retry.
fn watched<W, T>(
    slot: &Cell<Option<(Phase, W)>>,
    phase: Phase,
    sample: impl FnOnce() -> Result<T>,
    confirm: impl FnOnce(W, &T) -> Result<W>,
) -> Result<T> {
    let (expected, held) = slot.take().ok_or("launcher-watch-consumed")?;
    need(expected == phase, "launcher-watch-order")?;
    let snapshot = sample()?;
    let held = confirm(held, &snapshot)?;
    if phase == Phase::Preflight {
        slot.set(Some((Phase::BeforeExec, held)));
    }
    Ok(snapshot)
}

impl Collector for Launch {
    fn executable(&self) -> Result<File> {
        self.first
            .get()
            .ok_or("missing-preflight")?
            .files
            .executable()
    }

    fn capture(&self, phase: Phase) -> Result<Boundary<'_>> {
        // The last barrier ends at BeforeExec. Plan::exec still verifies the
        // boundary and ELF descriptor; the daemon must recheck before claim.
        watched(
            &self.owners,
            phase,
            || self.sample(phase),
            |watch, boundary| watch.confirm(boundary.host.bus),
        )
    }
}

impl Launch {
    fn sample(&self, phase: Phase) -> Result<Boundary<'_>> {
        let (cell, retained) = match phase {
            Phase::Preflight => (&self.first, None),
            Phase::BeforeExec => (&self.last, Some(self.executable()?)),
        };
        need(cell.get().is_none(), "repeated-launch-phase")?;
        let env = std::env::var_os("A22X_RUNTIME");
        context(&std::env::args_os().collect::<Vec<_>>(), env.as_deref())?;
        self.system.module()?;
        let files = Files::capture(retained.as_ref(), &authority(&self.system), &self.receipt)?;
        let host = Snapshot::capture(&self.system)?;
        let ordinal = self.next()?;
        cell.set(Sample {
            host,
            files,
            ordinal,
        })
        .map_err(|_| "repeated-launch-phase")?;
        let stored = cell.get().ok_or("missing-sample")?;
        let (uid, euid) = credentials();
        Ok(Boundary {
            ordinal: stored.ordinal,
            context: Context {
                pid: std::process::id(),
                uid,
                euid,
                root: "/",
                run_is_mount: true,
                runtime: mm::ROOT,
                argv: &[mm::LAUNCHER],
            },
            host: stored.host.view(),
            journal: stored.files.journal(),
            image: stored.files.image(),
        })
    }
}

fn authority(system: &System) -> Authority {
    Authority {
        pins: system.platform.pins,
        media: system.platform.media,
    }
}

fn receipt_bytes(data: Vec<u8>) -> Result<Vec<u8>> {
    need(
        (2..=2048).contains(&data.len())
            && data.ends_with(b"}\n")
            && data.starts_with(b"{")
            && !data[..data.len() - 1].contains(&b'\n')
            && data.is_ascii()
            && !data.contains(&0),
        "invalid-selector-reply",
    )?;
    Ok(data)
}

/// Keep full static dependency analysis inside the already approved BOOT
/// verifier. Both MM snapshots must match the exact bytes that it checked.
/// A failed process or a lost response never causes a second invocation.
fn verify(system: &System) -> Result<Vec<u8>> {
    context(
        &std::env::args_os().collect::<Vec<_>>(),
        std::env::var_os("A22X_RUNTIME").as_deref(),
    )?;
    let checker = system.platform.held(&system.root, SELECTOR)?;
    let fd = checker.as_raw_fd();
    need(fd > 2, "bad-verifier-fd")?;
    system.platform.recheck(&system.root)?;
    let limit = Instant::now() + Duration::from_secs(12);
    let mut child = Command::new(format!("/proc/self/fd/{fd}"))
        .arg0("/run/a22x/libexec/a22x-runtime")
        .arg("verify")
        .env_clear()
        .env("LANG", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|_| "verifier-launch")?;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < limit => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("verifier-interrupted");
            }
        }
    };
    need(status.success(), "verifier-refused")?;
    let mut bytes = Vec::new();
    child
        .stdout
        .take()
        .ok_or("missing-verifier-output")?
        .take(2049)
        .read_to_end(&mut bytes)
        .map_err(|_| "verifier-output")?;
    system.platform.recheck(&system.root)?;
    receipt_bytes(bytes)
}

fn main() -> ExitCode {
    // Success replaces this process. A D-Bus activation request skips the
    // unit's restart delay, so wait here before the next automatic attempt.
    // While the phone starts the cause passes quickly, and every second counts
    // for the first connection.
    let code = start();
    std::thread::sleep(if uptime() < Duration::from_secs(120) {
        Duration::from_millis(300)
    } else {
        Duration::from_secs(4)
    });
    code
}

fn uptime() -> Duration {
    std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split('.').next()?.parse().ok())
        .map_or(Duration::MAX, Duration::from_secs)
}

fn refuse(reason: &str) -> ExitCode {
    eprintln!("a22x-mm-launch: refused ({reason})");
    ExitCode::from(mm::REFUSAL)
}

fn start() -> ExitCode {
    let system = match System::open(MANAGER) {
        Ok(system) => system,
        Err(reason) => return refuse(reason),
    };
    // After a crash in this boot. At boot the selection has already done it.
    if a22x_runtime_native::leftovers::retire(std::path::Path::new("/"), 0).is_err() {
        return refuse("leftovers");
    }
    let receipt = match verify(&system) {
        Ok(receipt) => receipt,
        Err(reason) => return refuse(reason),
    };
    let watch = match OwnershipWatch::begin() {
        Ok(watch) => watch,
        Err(reason) => return refuse(reason),
    };
    mm::launch(authority(&system), &Launch::new(system, receipt, watch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_owner_queue_survives_two_free_samples() {
        for event in [
            None,
            Some("org.ofono"),
            Some("org.freedesktop.ModemManager1"),
            Some("systemd-replaced"),
            Some("disconnected"),
        ] {
            let queue = Cell::new(None);
            let slot = Cell::new(Some((Phase::Preflight, &queue)));
            let sample = || Ok("free");
            let confirm = |held: &Cell<Option<&'static str>>, observed: &&str| {
                assert!(std::ptr::eq(held, &queue));
                assert_eq!(*observed, "free");
                held.take().map_or(Ok(&queue), Err)
            };
            assert_eq!(
                watched(&slot, Phase::Preflight, sample, confirm),
                Ok("free")
            );
            queue.set(event);
            assert_eq!(
                watched(&slot, Phase::BeforeExec, sample, confirm),
                event.map_or(Ok("free"), Err)
            );
            assert_eq!(
                watched(&slot, Phase::BeforeExec, || panic!(), confirm),
                Err("launcher-watch-consumed")
            );
        }
    }

    #[test]
    fn a_bad_phase_or_missing_snapshot_consumes_the_launch_watch() {
        for bad in [Phase::BeforeExec, Phase::Preflight] {
            let slot = Cell::new(Some((Phase::Preflight, ())));
            let result = watched(
                &slot,
                bad,
                || {
                    assert_eq!(bad, Phase::Preflight);
                    Err::<(), _>("capture-failed")
                },
                |_, _| panic!(),
            );
            assert_eq!(
                result,
                Err(if bad == Phase::BeforeExec {
                    "launcher-watch-order"
                } else {
                    "capture-failed"
                })
            );
            assert!(slot.take().is_none());
        }
    }

    #[test]
    fn require_one_bounded_complete_response_before_validation() {
        assert!(receipt_bytes(b"{}\n".to_vec()).is_ok());
        for bytes in [
            b"".as_slice(),
            b"{}",
            "error\n".as_bytes(),
            b"{}\n{}\n",
            b"{\n}\n",
            b"{\0}\n",
            b"{\xff}\n",
        ] {
            assert!(receipt_bytes(bytes.to_vec()).is_err());
        }
        assert!(receipt_bytes(format!("{{{}}}\n", "x".repeat(2046)).into_bytes()).is_err());
    }
    #[test]
    fn only_a_single_fixed_argv_and_selected_origin() {
        let runtime = Some(std::ffi::OsStr::new(mm::ROOT));
        let arg = std::ffi::OsString::from(mm::LAUNCHER);
        assert!(context(std::slice::from_ref(&arg), runtime).is_ok());
        assert!(context(&[], runtime).is_err());
        assert!(context(&["a22x-mm-launch".into()], runtime).is_err());
        assert!(context(&[arg.clone(), "--service".into()], runtime).is_err());
        assert!(context(std::slice::from_ref(&arg), None).is_err());
        assert!(context(&[arg], Some(std::ffi::OsStr::new("/usr/lib/a22x/native-r"))).is_err());
    }
}
