// SPDX-License-Identifier: GPL-2.0-or-later
//! R1 boot service for the existing C kernel transport. There is no
//! interpreter, network input, development root or runtime fallback.
#![deny(unsafe_op_in_unsafe_fn)]
mod files;
mod links;
mod modules;
mod pair;
mod power;
mod reader;
mod steps;

use a22x_attempts_native::Attempts;
use a22x_boot_state_native::{
    self as state, Error, Links, Mode, Ports, Result, Runtime, observation,
};
use a22x_kernel_set_native::Verified;
use a22x_platform_native::{Identity, Platform, Root};
use modules::Parameters;
use power::Rails;
use reader::Reader;
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};
use steps::Step;

const ENTRY: &str = "/run/a22x/lib/a22x-modem/a22x-modem";
const STOPPING: &str = "/run/a22x-modem-stopping";
const STOP: &str = "/sys/kernel/debug/a22x_sms/stop";
const STATE: &str = "/sys/kernel/debug/a22x_sms/state";
const CONTINUITY: &str = "/sys/kernel/debug/a22x_ccci_runtime_probe/service-continuity";

/// The place of the last refused check, for the one line in the journal.
static REFUSED: std::sync::Mutex<Option<&'static std::panic::Location<'static>>> =
    std::sync::Mutex::new(None);

#[track_caller]
fn refused() -> Error {
    if let Ok(mut place) = REFUSED.lock() {
        *place = Some(std::panic::Location::caller());
    }
    Error::Unknown
}

#[track_caller]
fn ensure(valid: bool) -> Result<()> {
    if valid { Ok(()) } else { Err(refused()) }
}
#[track_caller]
fn checked<T>(v: std::result::Result<T, impl Sized>) -> Result<T> {
    match v {
        Ok(value) => Ok(value),
        Err(_) => Err(refused()),
    }
}

mod nv;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    Start,
    Stop,
    /// After the unit has ended. systemd tells how in SERVICE_RESULT.
    Settle,
    /// Read the modem's files from this phone's own partitions. Runs as a
    /// process of its own: it works in a private mount namespace.
    Files,
    /// Keep what the modem has changed since, in the layer of this phone.
    Keep,
}

fn operation(args: &[&OsStr], source: Option<&OsStr>) -> Result<Operation> {
    ensure(source == Some(OsStr::new("/run/a22x")))?;
    match args {
        [entry] if *entry == OsStr::new(ENTRY) => Ok(Operation::Start),
        [entry, sub] if *entry == OsStr::new(ENTRY) && *sub == OsStr::new("stop") => {
            Ok(Operation::Stop)
        }
        [entry, sub] if *entry == OsStr::new(ENTRY) && *sub == OsStr::new("settle") => {
            Ok(Operation::Settle)
        }
        [entry, sub] if *entry == OsStr::new(ENTRY) && *sub == OsStr::new("files") => {
            Ok(Operation::Files)
        }
        [entry, sub] if *entry == OsStr::new(ENTRY) && *sub == OsStr::new("keep") => {
            Ok(Operation::Keep)
        }
        _ => Err(Error::Unknown),
    }
}

fn deliberate(result: Option<&OsStr>) -> bool {
    result == Some(OsStr::new("success"))
}

fn kernel_clean(input: &[u8]) -> Result<()> {
    // Early in the start no module at all is loaded yet.
    if input.is_empty() {
        return Ok(());
    }
    ensure(input.ends_with(b"\n"))?;
    let mut seen = false;
    for row in input[..input.len() - 1].split(|&v| v == b'\n') {
        let name = row
            .split(|b| b.is_ascii_whitespace())
            .next()
            .ok_or(Error::Unknown)?;
        ensure(
            !name.is_empty()
                && ![
                    b"a22x_ccci".as_slice(),
                    b"a22x_mt6315",
                    b"a22x_ccb",
                    // n106 on: the one module, the platform driver
                    b"a22x_modem",
                ]
                .iter()
                .any(|n| name.starts_with(n)),
        )?;
        seen = true;
    }
    ensure(seen)
}

fn boot_mode(input: &[u8]) -> Result<Mode> {
    let bytes = input.get(8..12).ok_or(Error::Unknown)?;
    Ok(if bytes == [0; 4] {
        Mode::Normal0
    } else {
        Mode::Other
    })
}

fn notify_address(value: &OsStr) -> Result<SocketAddr> {
    let bytes = value.as_bytes();
    if let Some(name) = bytes.strip_prefix(b"@") {
        ensure(!name.is_empty() && !name.contains(&0))?;
        checked(SocketAddr::from_abstract_name(name))
    } else {
        let path = Path::new(value);
        ensure(
            path.starts_with("/run")
                && !path
                    .components()
                    .any(|p| p == std::path::Component::ParentDir),
        )?;
        checked(SocketAddr::from_pathname(path))
    }
}

fn state_read() -> Result<observation::State> {
    observation::state(&files::read(STATE, 65536)?)
}

fn continuity() -> Result<bool> {
    observation::continuity(&files::prefix(CONTINUITY, 513)?)
}

struct Boot {
    root: Root,
    platform: Platform,
    group: Option<Verified>,
    attempts: Option<Attempts>,
    notification: Option<UnixDatagram>,
    began: Option<Instant>,
    preferred: bool,
    reader: Option<Reader>,
    sample: Option<observation::State>,
    rails: Rails,
    stopping: Option<File>,
    checking_stop: bool,
    requested: bool,
}

impl Boot {
    fn open() -> Result<Self> {
        // SAFETY: Linux getuid and geteuid are read-only and take no inputs.
        ensure(
            cfg!(all(target_os = "linux", target_arch = "aarch64"))
                && unsafe { libc::geteuid() == 0 && libc::getuid() == 0 },
        )?;
        let root = checked(Root::system())?;
        let run = checked(fs::symlink_metadata("/run"))?;
        ensure(
            run.is_dir()
                && run.mode() & 0o7022 == 0
                && run.uid() == 0
                && run.dev() != checked(fs::metadata("/"))?.dev(),
        )?;
        checked(a22x_platform_native::system_kernel())?;
        let platform = checked(Platform::inspect(&root))?;
        let current = checked(fs::metadata("/proc/self/exe"))?;
        let named = checked(checked(root.open(&ENTRY[1..]))?.metadata())?;
        ensure(current.mode() == 0o100755 && Identity::from(&current) == Identity::from(&named))?;
        checked(platform.recheck(&root))?;
        Ok(Self {
            root,
            platform,
            group: None,
            attempts: None,
            notification: None,
            began: None,
            preferred: false,
            reader: None,
            sample: None,
            rails: Rails::Initial,
            stopping: None,
            checking_stop: false,
            requested: false,
        })
    }

    fn verify_group(&self) -> Result<&Verified> {
        let group = self.group.as_ref().ok_or(Error::Unknown)?;
        checked(group.recheck(&self.root))?;
        checked(self.platform.recheck(&self.root))?;
        Ok(group)
    }

    fn unopened(&self) -> Result<()> {
        ensure(!files::available(STOPPING)? && !files::available(STOP)?)?;
        kernel_clean(&files::prefix("/proc/modules", 1 << 20)?)?;
        ensure(links::links()? == [None; 3])
    }

    fn counter(&mut self) -> Result<&mut Attempts> {
        self.attempts.as_mut().ok_or(Error::Count)
    }

    /// One step of steps.rs. Module options pass through Parameters, which
    /// gives the kernel exactly the bytes of the step and erases its copy.
    fn run(&mut self, step: Step) -> Result<()> {
        match step {
            Step::Insert(name, options) => {
                let group = self.group.as_ref().ok_or(Error::Unknown)?;
                let options = Parameters::read(options)?;
                modules::insert(group, name, options.as_cstr()?)
            }
            Step::Stage(command) => files::send_once(files::open(steps::STAGE, true)?, command),
            Step::Phase(path, expected) => files::phase(&files::read(path, 65536)?, expected),
            Step::FinishCold => modules::finish_cold_init(),
            Step::Restore => self.rails.restore(),
            Step::Reader => {
                self.reader = Some(Reader::begin()?);
                Ok(())
            }
        }
    }
}

impl Ports<3> for Boot {
    fn preflight(&mut self) -> Result<()> {
        ensure(self.group.is_none() && self.attempts.is_none())?;
        self.unopened()?;
        let notify = std::env::var_os("NOTIFY_SOCKET").ok_or(Error::Unknown)?;
        let socket = checked(UnixDatagram::unbound())?;
        checked(socket.set_write_timeout(Some(Duration::from_secs(2))))?;
        checked(socket.connect_addr(&notify_address(&notify)?))?;
        self.notification = Some(socket);
        // A root installed beside another one has no counter yet.
        if a22x_attempts_native::prepare(&self.root)? {
            eprintln!("a22x-modem: first start on this system, attempts counter made");
        }
        self.attempts = Some(Attempts::open(&self.root)?);
        self.group = Some(checked(a22x_kernel_set_native::verify(&self.root))?);
        self.verify_group()?;
        // The module's defaults are its configuration (steps.rs). The old
        // parameter file (one name per recorded start step) is no longer read.
        self.unopened()
    }

    fn mode(&mut self) -> Result<Mode> {
        boot_mode(&files::prefix("/proc/device-tree/chosen/atag,boot", 12)?)
    }
    fn count(&mut self) -> Result<u8> {
        self.counter()?.read()
    }
    fn write_count(&mut self, n: u8) -> Result<()> {
        self.counter()?.write(n)
    }
    fn sync(&mut self) -> Result<()> {
        self.counter()?.sync()
    }

    fn prepare(&mut self) -> Result<()> {
        let set = self.verify_group()?.set();
        self.unopened()?;
        nv::begin();
        self.rails.park()?;
        // Five modules or three (the owner inside runtime.ko): steps.rs.
        for step in steps::prepare(set) {
            self.run(step)?;
        }
        Ok(())
    }

    fn activate(&mut self, choice: Runtime) -> Result<()> {
        // This service owns the primary declared in its BOOT image. Another
        // image or a reserve needs its own explicit, verified activation.
        ensure(choice == Runtime::Primary && !files::available(STOPPING)?)?;
        // The module answers the modem from this image. Without one it
        // still has its recorded answers, so a failure here is no stop.
        nv::finish();
        let set = self.verify_group()?.set();
        self.run(steps::activate(set))?;
        self.group = None;
        let reader = self.reader.as_ref().ok_or(Error::Unknown)?;
        files::wait(Duration::from_secs(20), Duration::from_millis(200), || {
            if !reader.online()? || !files::available(STATE)? {
                return Ok(false);
            }
            let s = state_read()?;
            ensure(s.finished != Some(true))?;
            Ok(s.fs && s.finished == Some(false))
        })
    }

    fn ready(&mut self) -> Result<()> {
        self.reader.as_ref().ok_or(Error::Unknown)?.healthy()?;
        let socket = self.notification.take().ok_or(Error::Unknown)?;
        ensure(!files::available(STOPPING)? && checked(socket.send(b"READY=1"))? == 7)?;
        self.began = Some(Instant::now());
        Ok(())
    }

    fn tick(&mut self, period: Duration) -> Result<Duration> {
        let began = self.began.ok_or(Error::Clock)?;
        self.sample = None;
        std::thread::sleep(period);
        // The order of the first file requests depends on the original timing
        // of the kernel writer. Leave that stage alone.
        if !self.preferred && began.elapsed() >= Duration::from_secs(2) {
            self.preferred = true;
            power::prefer_writer();
        }
        if !files::available(STOPPING)? {
            self.reader.as_ref().ok_or(Error::Unknown)?.healthy()?;
        }
        Ok(began.elapsed())
    }

    fn finished(&mut self) -> Result<bool> {
        if self.checking_stop {
            return continuity();
        }
        let s = state_read()?;
        let finished = s.finished.ok_or(Error::Unknown)?;
        self.sample = Some(s);
        Ok(finished)
    }

    fn fs_ready(&mut self) -> Result<bool> {
        self.sample.take().map(|s| s.fs).ok_or(Error::Unknown)
    }
    fn stopping(&mut self) -> Result<bool> {
        files::available(STOPPING)
    }
    fn mark_stopping(&mut self) -> Result<()> {
        self.checking_stop = true;
        ensure(self.stopping.is_none())?;
        self.stopping = Some(checked(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(STOPPING),
        )?);
        Ok(())
    }
    fn links(&mut self) -> Result<Links<3>> {
        links::links()
    }
    fn down(&mut self, slot: usize, ifindex: u32) -> Result<()> {
        ensure(self.stopping.is_some())?;
        links::down(slot, ifindex)
    }
    fn stop_available(&mut self) -> Result<bool> {
        files::available(STOP)
    }
    fn request_stop(&mut self) -> Result<()> {
        ensure(self.stopping.is_some() && !self.requested)?;
        self.requested = true;
        files::send_once(files::open(STOP, true)?, b"Y")
    }
    fn wait_finished(&mut self, limit: Duration) -> Result<()> {
        self.checking_stop = true;
        files::wait(limit, Duration::from_millis(100), continuity)
    }
    fn parked(&mut self) -> Result<bool> {
        power::parked()
    }
    fn power_off(&mut self) -> Result<bool> {
        power::off()
    }
    fn park(&mut self) -> Result<()> {
        self.rails.park()
    }
}

fn run() -> Result<()> {
    let args: Vec<_> = std::env::args_os().collect();
    let source = std::env::var_os("A22X_RUNTIME");
    let op = operation(
        &args.iter().map(|v| v.as_os_str()).collect::<Vec<_>>(),
        source.as_deref(),
    )?;
    if op == Operation::Settle {
        // A shutdown soon after the start is not a failed start. Only a
        // confirmed stop counts; everything else keeps the count.
        return if deliberate(std::env::var_os("SERVICE_RESULT").as_deref())
            && files::available(STOPPING)?
            && power::parked()?
        {
            Attempts::open(&checked(Root::system())?)?.forgive()
        } else {
            Ok(())
        };
    }
    if op == Operation::Files {
        return nv::build();
    }
    if op == Operation::Keep {
        return nv::keep();
    }
    let mut controller = Boot::open()?;
    match op {
        Operation::Settle | Operation::Files | Operation::Keep => Ok(()),
        Operation::Start => state::start(&mut controller, false).map(|_| ()),
        Operation::Stop => {
            // First of all: what the modem has learnt in this run.
            nv::keep_before_stop();
            state::stop(&mut controller)
        }
    }
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            let place = REFUSED.lock().ok().and_then(|place| *place);
            match place.filter(|_| reason == Error::Unknown) {
                Some(at) => eprintln!(
                    "a22x boot service stopped (check {}:{})",
                    at.file(),
                    at.line()
                ),
                None => eprintln!("a22x boot service stopped ({reason:?})"),
            }
            ExitCode::FAILURE
        }
    }
}
#[cfg(test)]
mod tests;
