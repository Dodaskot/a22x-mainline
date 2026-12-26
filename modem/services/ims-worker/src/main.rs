//! Linux single-reader owner. The supervisor passes two private pipes.
//! Only explicit --wake enables the fixed local power broker.
#![deny(unsafe_op_in_unsafe_fn)]
mod broker;
#[path = "power_socket.rs"]
mod power_socket;
pub(crate) mod reader;
use a22x_ims_worker::{
    lifecycle::{self, Notice, Output},
    link,
    marker::Directory,
    registration::{Action, Lease},
    service::Intent,
    wake::{Alarm, AlarmTimer, OneShot, Outcome, TIMER_FLAGS},
    wire::send,
    Binding, Clock, Error, Slot, SECOND,
};
use broker::{Broker, Linux, Port};
use reader::{Reader, Ready};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::FileTypeExt;
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str =
    "a22x-ims --generation N --events-fd N --actions-fd N --marker-dir DIR [--slot 1|2] [--after-ticket N] [--wake]";
struct Config {
    owner: Binding,
    ticket_floor: u64,
    events: RawFd,
    actions: RawFd,
    marker: PathBuf,
    wake: bool,
}
fn config() -> Option<Config> {
    let (mut slot, mut generation, mut events, mut actions, mut marker, mut wake) =
        (None, None, None, None, None, false);
    let mut args = std::env::args_os().skip(1);
    let mut floor = None;
    while let Some(flag) = args.next() {
        match flag.to_str()? {
            "--slot" if slot.is_none() => {
                slot = Some(Slot::try_from(args.next()?.to_str()?.parse::<u8>().ok()?).ok()?)
            }
            "--generation" if generation.is_none() => {
                generation = Some(args.next()?.to_str()?.parse::<u64>().ok()?)
            }
            "--events-fd" if events.is_none() => {
                events = Some(args.next()?.to_str()?.parse::<i32>().ok()?)
            }
            "--actions-fd" if actions.is_none() => {
                actions = Some(args.next()?.to_str()?.parse::<i32>().ok()?)
            }
            "--marker-dir" if marker.is_none() => marker = Some(PathBuf::from(args.next()?)),
            "--after-ticket" if floor.is_none() => {
                let raw = args.next()?;
                let raw = raw.to_str()?;
                let n = raw.parse::<u64>().ok()?;
                if n == 0
                    || n > a22x_ims_worker::registration::MAX_TICKET_FLOOR
                    || raw != n.to_string()
                {
                    return None;
                }
                floor = Some(n);
            }
            "--wake" if !wake => wake = true,
            _ => return None,
        }
    }
    let lane = match std::env::var_os("A22X_IMS_LANE")
        .as_deref()
        .map(|s| s.to_str())
    {
        None => None,
        Some(Some("0")) => Some(Slot::One),
        Some(Some("1")) => Some(Slot::Two),
        _ => return None,
    };
    if lane.is_some() && slot.is_some() && lane != slot {
        return None;
    }
    let slot = slot.or(lane).unwrap_or(Slot::One);
    let (generation, events, actions, marker) = (generation?, events?, actions?, marker?);
    if generation == 0 || events < 3 || actions < 3 || events == actions || !marker.is_absolute() {
        return None;
    }
    Some(Config {
        owner: Binding { slot, generation },
        ticket_floor: floor.unwrap_or(0),
        events,
        actions,
        marker,
        wake,
    })
}

fn os(value: libc::c_int) -> io::Result<libc::c_int> {
    if value < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(value)
    }
}
fn err(_: Error) -> io::Error {
    io::ErrorKind::InvalidData.into()
}
fn clock_ns(id: libc::clockid_t) -> io::Result<u64> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: ts is initialized, writable, and not aliased.
    os(unsafe { libc::clock_gettime(id, &mut ts) })?;
    Ok((ts.tv_sec as u64)
        .saturating_mul(SECOND)
        .saturating_add(ts.tv_nsec as u64))
}
fn clock() -> io::Result<Clock> {
    sample_clock(clock_ns)
}
fn sample_clock(mut read: impl FnMut(libc::clockid_t) -> io::Result<u64>) -> io::Result<Clock> {
    // Sampling can straddle suspend. Take the protocol time last so a
    // receipt cannot inherit a pre-suspend lifetime from the pacing clock.
    let mono_ns = read(libc::CLOCK_MONOTONIC)?;
    let boot_ns = read(libc::CLOCK_BOOTTIME)?;
    Ok(Clock { boot_ns, mono_ns })
}
fn inherited(raw: RawFd, mode: i32) -> io::Result<File> {
    // SAFETY: fcntl checks the inherited descriptor before taking ownership.
    let flags = os(unsafe { libc::fcntl(raw, libc::F_GETFL) })?;
    if flags & libc::O_ACCMODE != mode {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // SAFETY: the two validated, distinct descriptor numbers >=3 are owned by
    // this dedicated child. No intervening close or concurrent fd users.
    let file = unsafe { File::from_raw_fd(raw) };
    if !file.metadata()?.file_type().is_fifo() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // SAFETY: fd is live. Neither fcntl command takes a pointer.
    os(unsafe { libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK) })?;
    os(unsafe { libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC) })?;
    Ok(file)
}

fn output_pipe(cfg: &Config) -> io::Result<File> {
    // SAFETY: F_DUPFD_CLOEXEC returns a fresh descriptor or -1.
    let fd = os(unsafe { libc::fcntl(1, libc::F_DUPFD_CLOEXEC, 3) })?;
    let pipe = inherited(fd, libc::O_WRONLY)?;
    // A missing inherited descriptor must never alias this fresh pipe.
    if fd == cfg.actions || fd == cfg.events {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(pipe)
}

fn termination() -> io::Result<File> {
    // SAFETY: Linux sigset_t is an integer bitset. Initialize the entire
    // object, including words beyond the kernel mask that some libc
    // implementations leave untouched when clearing the signal set.
    let mut set = unsafe { std::mem::zeroed::<libc::sigset_t>() };
    // SAFETY: writable, initialized signal set.
    os(unsafe { libc::sigemptyset(&mut set) })?;
    for signal in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: valid set and signal.
        os(unsafe { libc::sigaddset(&mut set, signal) })?;
    }
    // SAFETY: set is initialized and the optional previous mask is unused.
    os(unsafe { libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) })?;
    // SAFETY: mask stays valid throughout descriptor creation.
    let fd = os(unsafe { libc::signalfd(-1, &set, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK) })?;
    // SAFETY: signalfd returned a newly owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

struct Timer {
    file: File,
    armed: OneShot,
}
impl Timer {
    fn new(id: libc::clockid_t, flags: libc::c_int) -> io::Result<Self> {
        // SAFETY: scalar arguments only, checked before taking ownership.
        let fd = os(unsafe { libc::timerfd_create(id, flags) })?;
        // SAFETY: timerfd_create returned a newly owned descriptor.
        Ok(Self {
            file: unsafe { File::from_raw_fd(fd) },
            armed: OneShot::default(),
        })
    }
}
impl AsRawFd for Timer {
    fn as_raw_fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }
}
impl AlarmTimer for Timer {
    fn due(&self) -> Option<u64> {
        self.armed.due()
    }
    fn set(&mut self, when: Option<u64>) -> io::Result<()> {
        self.armed.plan(when, |time| {
            let spec = time.timer_spec()?;
            // SAFETY: initialized spec and an owned live timer descriptor.
            os(unsafe {
                libc::timerfd_settime(
                    self.file.as_raw_fd(),
                    libc::TFD_TIMER_ABSTIME,
                    &spec,
                    std::ptr::null_mut(),
                )
            })?;
            Ok(())
        })
    }
    fn consume(&mut self) -> io::Result<()> {
        self.armed.consume(|bytes| self.file.read(bytes))
    }
}

fn fd(raw: RawFd) -> libc::pollfd {
    libc::pollfd {
        fd: raw,
        events: libc::POLLIN,
        revents: 0,
    }
}
fn interests(
    stopping: bool,
    events: RawFd,
    signals: RawFd,
    clock: RawFd,
    alarm: Option<RawFd>,
) -> [libc::pollfd; 5] {
    [
        fd(if stopping { -1 } else { 0 }),
        fd(events),
        fd(if stopping { -1 } else { signals }),
        fd(clock),
        fd(alarm.unwrap_or(-1)),
    ]
}
fn wait(fds: &mut [libc::pollfd], timeout_ms: i32) -> io::Result<()> {
    // SAFETY: slice points to fds.len() writable entries, held for this call.
    os(unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) })?;
    Ok(())
}

/// Own the single private output channel and the lease issued through it.
/// An indeterminate write closes this path for good, even during teardown.
struct Actions<W: Write, P: Port = Linux> {
    file: W,
    owner: Binding,
    held: bool,
    broker: Option<Broker<P>>,
}
impl<W: Write, P: Port> Actions<W, P> {
    fn new(file: W, owner: Binding, port: Option<P>) -> io::Result<Self> {
        Ok(Self {
            file,
            owner,
            held: false,
            broker: port.map(|p| Broker::new(owner, p)).transpose()?,
        })
    }

    fn write(&mut self, text: &str) -> io::Result<()> {
        send(&mut self.file, text).inspect_err(|_| self.held = false)
    }
    fn status(&mut self, body: &str) -> io::Result<()> {
        self.write(&format!(
            "{} {} {body}",
            self.owner.slot.number(),
            self.owner.generation
        ))
    }
    fn start(&mut self, [commands, signals]: &[libc::pollfd; 2]) -> io::Result<bool> {
        if (commands.revents | signals.revents) & (libc::POLLNVAL | libc::POLLERR) != 0
            || signals.revents & libc::POLLHUP != 0
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // The supervisor can close stdin before the child first runs.
        // Preserve any buffered commands for the single regular reader.
        if signals.revents & libc::POLLIN != 0
            || commands.revents & (libc::POLLIN | libc::POLLHUP) == libc::POLLHUP
        {
            return Ok(false);
        }
        self.status("ready 1")?;
        Ok(true)
    }
    fn alarm_failed(&mut self, output: &mut Output<'_, impl Write>) -> io::Result<()> {
        self.status("alarm-unavailable")?;
        idle(output, Notice::WakeUnavailable)
    }
    fn plan_alarm(
        &mut self,
        alarm: &mut Alarm<impl AlarmTimer>,
        when: Option<u64>,
        output: &mut Output<'_, impl Write>,
    ) -> io::Result<()> {
        let prior = alarm.due();
        if alarm.plan(when, || self.release_observed(output))? {
            return self.alarm_failed(output);
        }
        if when.is_some() && when != prior && alarm.due() == when {
            idle(output, Notice::WakeArmed)?;
        }
        Ok(())
    }
    fn consume_alarm(
        &mut self,
        alarm: &mut Alarm<impl AlarmTimer>,
        output: &mut Output<'_, impl Write>,
    ) -> io::Result<()> {
        let armed = alarm.due().is_some();
        if alarm.consume(|| self.release_observed(output))? {
            return self.alarm_failed(output);
        }
        // A WouldBlock race leaves the same absolute deadline armed.
        if armed && alarm.due().is_none() {
            idle(output, Notice::WakeElapsed)?;
        }
        Ok(())
    }
    fn ready(
        &mut self,
        fds: &[libc::pollfd; 5],
        timer: &mut impl AlarmTimer,
        alarm: &mut Alarm<impl AlarmTimer>,
        output: &mut Output<'_, impl Write>,
    ) -> io::Result<Ready> {
        let [commands, events, signals, clock, wake] = fds;
        const BROKEN: libc::c_short = libc::POLLHUP | libc::POLLERR | libc::POLLNVAL;
        // As at startup, a broken signal descriptor is not a request to
        // stop. In particular it cannot turn owner EOF into a clean exit.
        if (commands.revents | events.revents) & libc::POLLNVAL != 0
            || (signals.revents | clock.revents) & BROKEN != 0
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if clock.revents != 0 {
            // A stale timer edge is not a failed service. Do not retry
            // the read or lose a simultaneous stop or withdrawal receipt.
            if let Err(e) = timer.consume() {
                if e.kind() != io::ErrorKind::WouldBlock || clock.revents != libc::POLLIN {
                    return Err(e);
                }
            }
        }
        if wake.revents & BROKEN != 0 {
            // Even a concurrent counter cannot revive a failed optional
            // alarm. Retire its lease once and keep the mandatory clock.
            if alarm.timer().is_some() {
                alarm.close(|| self.release_observed(output))?;
                self.alarm_failed(output)?;
            }
        } else if wake.revents != 0 {
            self.consume_alarm(alarm, output)?;
        }
        Ok(Ready {
            stop: signals.revents & libc::POLLIN != 0,
            commands: commands.revents != 0,
            events: events.revents != 0,
        })
    }
    fn hold(&mut self, lease: Lease) -> io::Result<Option<Outcome>> {
        let intent = Intent::Registration(Action::Lease(lease));
        link::dispatch(self.owner, intent, |_, text| self.write(text))?;
        self.held = true;
        if let Some(broker) = &mut self.broker {
            // The action line is an observation when this process owns
            // power. A successful pipe write is never a broker receipt.
            return broker.apply(lease);
        }
        Ok(None)
    }
    fn release_receipt(&mut self) -> io::Result<Option<Outcome>> {
        let mut outcome = None;
        if std::mem::take(&mut self.held) {
            if let Some(broker) = &mut self.broker {
                outcome = broker.apply(Lease::Release)?;
            }
            let release = Intent::Registration(Action::Lease(Lease::Release));
            link::dispatch(self.owner, release, |_, text| self.write(text))?;
        }
        Ok(outcome)
    }
    fn release(&mut self) -> io::Result<()> {
        self.release_receipt().map(drop)
    }
    fn release_observed(&mut self, output: &mut Output<'_, impl Write>) -> io::Result<()> {
        if matches!(
            self.release_receipt()?,
            Some(Outcome::Refused | Outcome::Unknown)
        ) {
            idle(output, Notice::WakeExpiryPending)?;
        }
        Ok(())
    }
}

// The poll loop uses io::Result, but an unsuppressed observer fault is
// already classified. Never turn it back into an ordinary sink error.
#[derive(Debug)]
struct ObservationFault(lifecycle::Fault);

impl std::fmt::Display for ObservationFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0.code())
    }
}
impl std::error::Error for ObservationFault {}

fn idle(output: &mut Output<'_, impl Write>, notice: Notice) -> io::Result<()> {
    output
        .idle(notice)
        .map_err(|fault| io::Error::other(ObservationFault(fault)))
}

fn run_fault(error: io::Error) -> lifecycle::Fault {
    error
        .downcast::<ObservationFault>()
        .map_or_else(lifecycle::fault, |fault| fault.0)
}
impl<W: Write, P: Port> Drop for Actions<W, P> {
    fn drop(&mut self) {
        // A failed reader cannot complete a withdrawal. The independent
        // lease can still be returned once over an intact action pipe.
        let _ = self.release();
    }
}

fn run(cfg: &Config, output: &mut Output<'_, File>) -> io::Result<()> {
    let owner = cfg.owner;
    let mut events = inherited(cfg.events, libc::O_RDONLY)?;
    let file = inherited(cfg.actions, libc::O_WRONLY)?;
    let signals = termination()?;
    // Rust drops locals in reverse declaration order. A replacement must
    // not claim this slot during the previous broker's last bounded receipt,
    // including errors on either owner pipe.
    let directory = Directory::new(&cfg.marker);
    let _claim = directory.claim(owner.slot)?;
    let mut timer = Timer::new(libc::CLOCK_BOOTTIME, TIMER_FLAGS)?;
    let mut alarm = Alarm::open_linux(cfg.wake, Timer::new);
    // Declare after the optional alarm so an error releases the lease first.
    let mut actions = Actions::new(file, owner, cfg.wake.then(Linux::default))?;
    let mut reader = Reader::new(owner, clock()?, directory, cfg.ticket_floor)?;
    let mut startup = [fd(0), fd(signals.as_raw_fd())];
    wait(&mut startup, 0)?;
    if !actions.start(&startup)? {
        return Ok(());
    }
    if cfg.wake && alarm.timer().is_none() {
        actions.alarm_failed(output)?;
    }
    loop {
        let (stopping, deadline) =
            match reader.advance(clock()?, &mut actions, &mut alarm, output)? {
                reader::Next::Done => return Ok(()),
                reader::Next::Again => continue,
                reader::Next::Wait { stopping, deadline } => (stopping, deadline),
            };
        timer.set(deadline)?;
        let mut fds = interests(
            stopping,
            events.as_raw_fd(),
            signals.as_raw_fd(),
            timer.as_raw_fd(),
            alarm
                .timer()
                .filter(|t| t.due().is_some())
                .map(AsRawFd::as_raw_fd),
        );
        match wait(&mut fds, -1) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        }
        let ready = actions.ready(&fds, &mut timer, &mut alarm, output)?;
        // Retiring a failed alarm above can wait for a lease receipt.
        // Re-evaluate the lifetime after that bounded delay.
        let now = clock()?;
        reader.receive(
            now,
            ready,
            |bytes| {
                // SAFETY: fd 0 remains owned by this process and bytes is
                // writable for the supplied length.
                let n = unsafe { libc::read(0, bytes.as_mut_ptr().cast(), bytes.len()) };
                usize::try_from(n).map_err(|_| io::Error::last_os_error())
            },
            &mut events,
            &mut actions,
        )?;
    }
}

fn main() -> ExitCode {
    let Some(cfg) = config() else {
        eprintln!("{USAGE}");
        return ExitCode::from(64);
    };
    match lifecycle::supervise(
        cfg.owner,
        || output_pipe(&cfg),
        None,
        |out| run(&cfg, out).map_err(run_fault),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn release_is_once_on_orderly_close_and_drop() {
        for slot in Slot::ALL {
            for explicit in [false, true] {
                let mut sink = Vec::new();
                {
                    let mut actions = Actions::<_, Linux> {
                        file: &mut sink,
                        broker: None,
                        owner: Binding {
                            slot,
                            generation: 7,
                        },
                        held: true,
                    };
                    if explicit {
                        actions.release().unwrap();
                        actions.release().unwrap();
                    }
                }
                assert_eq!(sink, format!("{} 7 release\n", slot.number()).as_bytes());
            }
        }
    }

    struct Short(usize);
    impl Write for Short {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.0 += 1;
            Ok(data.len() - 1)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn ambiguous_write_never_gets_a_second_attempt_on_drop() {
        for release in [true, false] {
            let mut short = Short(0);
            {
                let mut actions = Actions::<_, Linux> {
                    file: &mut short,
                    broker: None,
                    owner: Binding {
                        slot: Slot::Two,
                        generation: 7,
                    },
                    held: true,
                };
                let result = if release {
                    actions.release()
                } else {
                    actions.status("alarm-unavailable")
                };
                assert_eq!(result.unwrap_err().kind(), io::ErrorKind::WriteZero);
            }
            assert_eq!(short.0, 1);
        }
    }
}
