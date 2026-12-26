//! Linux-only process resources. All configuration is explicitly supplied.
//! Child ownership is retained until try_wait confirms termination.
use super::*;
use a22x_ims_worker::wire::{Lines, MAX_LINE};
use state::Finals;
use std::fs::File;
use std::io::{self, PipeReader, PipeWriter, Read};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command as Spawn, ExitStatus, Stdio};

#[cfg(test)]
#[path = "process_tests.rs"]
mod process_tests;

/// The owner authenticates the executable, checks its per-service authority,
/// and supplies open files. The child receives no ambient environment or FDs.
pub struct Config {
    pub worker: File,
    pub marker_dir: File,
    pub wake: bool,
}
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum Phase {
    Starting,
    Running,
    Stopping,
    Terminating,
    Killing,
    Exited,
}

const START: u64 = 5 * SECOND;
const STOP: u64 = 65 * SECOND;
const TERM: u64 = 12 * SECOND;
const REAP: u64 = SECOND / 100;

// Consume the deadline before handing a signal to the owned child. Even
// an uncertain delivery must not cause another attempt at the same stage.
fn expire(phase: &mut Phase, next: &mut Option<u64>, now: u64) -> Option<Phase> {
    if next.is_none_or(|due| now < due) {
        return None;
    }
    let previous = *phase;
    match previous {
        Phase::Starting => *next = None,
        Phase::Stopping => {
            *phase = Phase::Terminating;
            *next = Some(now.saturating_add(TERM));
        }
        Phase::Terminating => {
            *phase = Phase::Killing;
            *next = None;
        }
        _ => return None,
    }
    Some(previous)
}

fn io_error(_: io::Error) -> Error {
    Error::Aborted
}
fn checked(result: i32) -> io::Result<i32> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}
fn nonblocking(file: &impl AsRawFd) -> Result<(), Error> {
    // SAFETY: this live pipe is exclusively owned by the caller. Both fcntl
    // arguments are scalars and no pointer or ownership is transferred.
    unsafe {
        let flags = checked(libc::fcntl(file.as_raw_fd(), libc::F_GETFL)).map_err(io_error)?;
        checked(libc::fcntl(
            file.as_raw_fd(),
            libc::F_SETFL,
            flags | libc::O_NONBLOCK,
        ))
        .map_err(io_error)?;
    }
    Ok(())
}
fn write_once(file: &PipeWriter, buf: &[u8]) -> io::Result<usize> {
    // SAFETY: buf remains live for the full single nonblocking write. The
    // owner must use the standard Rust process SIGPIPE disposition (ignored).
    let n = unsafe { libc::write(file.as_raw_fd(), buf.as_ptr().cast(), buf.len()) };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

fn validate(cfg: &Config) -> Result<(), Error> {
    // SAFETY: no parameters or side effects.
    let uid = unsafe { libc::geteuid() };
    let exe = cfg.worker.metadata().map_err(io_error)?;
    let dir = cfg.marker_dir.metadata().map_err(io_error)?;
    if cfg.worker.as_raw_fd() < 3
        || cfg.marker_dir.as_raw_fd() < 3
        || !exe.is_file()
        || exe.mode() & 0o6022 != 0
        || exe.mode() & 0o111 == 0
        || (exe.uid() != 0 && exe.uid() != uid)
        || !dir.is_dir()
        || dir.uid() != uid
        || dir.mode() & 0o777 != 0o700
    {
        return Err(Error::Rejected);
    }
    let mut magic = [0; 4];
    cfg.worker
        .read_exact_at(&mut magic, 0)
        .map_err(|_| Error::Rejected)?;
    if &magic != b"\x7fELF" {
        return Err(Error::Rejected);
    }
    Ok(())
}

#[derive(Default)]
struct Channel<R = PipeReader> {
    fd: Option<R>,
    lines: Lines,
    at_limit: bool,
    reaped: bool,
}
impl<R: Read> Channel<R> {
    fn new(fd: R) -> Self {
        Self {
            fd: Some(fd),
            lines: Lines::default(),
            at_limit: false,
            reaped: false,
        }
    }
    fn raw(&self) -> RawFd
    where
        R: AsRawFd,
    {
        self.fd.as_ref().map_or(-1, AsRawFd::as_raw_fd)
    }
    /// Up to four pipe buffers per service per poll. A line crossing a read
    /// boundary is never exposed until the newline arrives.
    fn drain(
        &mut self,
        state: &mut State,
        now: u64,
        private: bool,
        out: &mut Vec<Event>,
    ) -> Result<bool, Fault> {
        self.at_limit = false;
        let result = self.read_batch(state, now, private, out);
        if !matches!(result, Ok(false)) {
            // EOF, overflow and read failures retire this exact stream.
            // A partial frame must never survive a new worker generation.
            self.fd = None;
            self.lines = Lines::default();
        }
        result
    }

    fn read_batch(
        &mut self,
        state: &mut State,
        now: u64,
        private: bool,
        out: &mut Vec<Event>,
    ) -> Result<bool, Fault> {
        let Some(fd) = &mut self.fd else {
            return Ok(false);
        };
        let mut buf = [0; MAX_LINE];
        for _ in 0..4 {
            let read = match fd.read(&mut buf) {
                // After a confirmed wait no new bytes can belong to this
                // worker. A surviving duplicate writer cannot prolong its
                // ownership. Interrupted reads still need a later turn.
                Err(e) if self.reaped && e.kind() == io::ErrorKind::WouldBlock => Ok(0),
                result => result,
            };
            match read {
                Ok(0) => {
                    if self.lines.is_partial() || (private && state.partial_batch()) {
                        return Err(Fault::Truncated);
                    }
                    return Ok(true);
                }
                Ok(n) => {
                    if !private {
                        // D18 decodes stdout with ASCII replacement. One
                        // non-digit per byte preserves the byte limit and
                        // ensures a damaged number cannot become a valid one.
                        // Keys, verbs and private control frames stay strict.
                        for byte in &mut buf[..n] {
                            if !byte.is_ascii() {
                                *byte = b'?';
                            }
                        }
                    }
                    self.lines
                        .feed(&buf[..n], |line| {
                            let event = if private {
                                state.action(state.owner(), now, line)?
                            } else {
                                let line = line.trim_ascii();
                                if line.is_empty() {
                                    return Ok(());
                                }
                                state.legacy(state.owner(), now, line)?
                            };
                            if let Some(event) = event {
                                out.push(event)
                            }
                            Ok(())
                        })
                        .map_err(|_| Fault::InvalidMessage)?;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                    // This turn ended without proving the FIFO empty. Retain
                    // any terminal identities until a fresh bounded read.
                    self.at_limit = true;
                    return Ok(false);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(_) => return Err(Fault::ReadFailure),
            }
        }
        self.at_limit = true;
        Ok(false)
    }
}

/// One bounded turn of both queues. A private read error must not erase the
/// identities needed to attribute complete public lines from the same turn.
struct Batch {
    events: Vec<Event>,
    finals: Finals,
    closed: bool,
    fault: Option<Fault>,
    more: bool,
}

impl Batch {
    fn poll(
        state: &mut State,
        now: u64,
        private: &mut Channel<impl Read>,
        public: &mut Channel<impl Read>,
        exit: &mut Option<ExitStatus>,
        wait: impl FnOnce() -> io::Result<Option<ExitStatus>>,
    ) -> Result<Self, Error> {
        // Check the child *before* reading. Otherwise stdout can become
        // readable between EAGAIN and a successful wait, and the fault
        // would discard the identity needed to deliver its last line.
        if exit.is_none() {
            *exit = wait().map_err(io_error)?;
        }
        private.reaped = exit.is_some();
        public.reaped = exit.is_some();
        Ok(Self::read(state, now, private, public))
    }

    fn read(
        state: &mut State,
        now: u64,
        private: &mut Channel<impl Read>,
        public: &mut Channel<impl Read>,
    ) -> Self {
        let finals = state.finals();
        let mut events = Vec::new();
        let actions = private.drain(state, now, true, &mut events);
        let status = public.drain(state, now, false, &mut events);
        Self {
            events,
            finals,
            closed: actions == Ok(true) || status == Ok(true),
            fault: actions.err().or(status.err()),
            more: public.at_limit || public.lines.is_partial(),
        }
    }

    fn finish(&mut self, live: bool, exited: bool, pending: Option<Fault>) {
        let reported = self.events.iter().find_map(|e| match e.kind {
            EventKind::Fault(f) => Some(f),
            _ => None,
        });
        self.fault = reported
            .or(self.fault)
            .or(pending)
            .or((live && (self.closed || exited)).then_some(Fault::ChannelClosed));
        if live && self.fault.is_none() {
            return;
        }
        // Never promote a new dialog or a permit on the strength of a final
        // batch. Repeated lines cannot consume the same snapshot twice.
        self.events.retain(|e| match &e.kind {
            EventKind::Fault(_) => false,
            EventKind::Unregistered(_) => {
                self.finals.unregister();
                true
            }
            k => k.cleanup() || self.finals.take(k).is_some(),
        });
        self.more &= reported.is_none() && self.finals.pending();
    }
}

/// One owned process for exactly one binding. No method spawns a replacement
/// implicitly and step never sleeps, waits on a helper, or calls a backend.
pub struct Client {
    state: State,
    child: Child,
    exit: Option<ExitStatus>,
    commands: Option<PipeWriter>,
    observations: Option<PipeWriter>,
    actions: Channel,
    stdout: Channel,
    phase: Phase,
    planned: bool,
    next: Option<u64>,
    reap: Option<u64>,
    pending_fault: Option<Fault>,
}
impl Client {
    pub fn spawn(owner: Binding, now_ns: u64, cfg: Config) -> Result<Self, Error> {
        Self::spawn_after(owner, now_ns, cfg, 0)
    }

    /// Keep the pipe reader's lower bound even if the new worker exits
    /// without issuing a ticket. Never carry a registration or a socket.
    pub fn spawn_after(
        owner: Binding,
        now_ns: u64,
        cfg: Config,
        floor: u64,
    ) -> Result<Self, Error> {
        let state = State::after_ticket(owner, now_ns, floor)?;
        validate(&cfg)?;
        let (stdin, commands) = io::pipe().map_err(io_error)?;
        let (stdout, worker_stdout) = io::pipe().map_err(io_error)?;
        let (events, observations) = io::pipe().map_err(io_error)?;
        let (actions, worker_actions) = io::pipe().map_err(io_error)?;
        nonblocking(&commands)?;
        nonblocking(&stdout)?;
        nonblocking(&observations)?;
        nonblocking(&actions)?;
        let event_fd = events.as_raw_fd();
        let action_fd = worker_actions.as_raw_fd();
        let marker_fd = cfg.marker_dir.as_raw_fd();
        if event_fd < 3 || action_fd < 3 {
            return Err(Error::Rejected);
        }
        let mut cmd = Spawn::new(format!("/proc/self/fd/{}", cfg.worker.as_raw_fd()));
        cmd.env_clear()
            .current_dir("/")
            .stdin(Stdio::from(OwnedFd::from(stdin)))
            .stdout(Stdio::from(OwnedFd::from(worker_stdout)))
            .stderr(Stdio::null())
            .arg("--slot")
            .arg(owner.slot.number().to_string())
            .arg("--generation")
            .arg(owner.generation.to_string())
            .arg("--events-fd")
            .arg(event_fd.to_string())
            .arg("--actions-fd")
            .arg(action_fd.to_string())
            .arg("--marker-dir")
            .arg(format!("/proc/self/fd/{marker_fd}"));
        if cfg.wake {
            cmd.arg("--wake");
        }
        if floor != 0 {
            cmd.arg("--after-ticket").arg(floor.to_string());
        }
        // SAFETY: after fork, only scalar raw syscalls, fcntl and errno are
        // used. All three live FDs are held by this scope until exec completes.
        // CLOEXEC preserves Rust's exec-error pipe up to a successful exec.
        // A kernel without close_range(CLOEXEC) fails before starting a worker.
        unsafe {
            cmd.pre_exec(move || {
                if libc::syscall(
                    libc::SYS_close_range,
                    3u32,
                    u32::MAX,
                    libc::CLOSE_RANGE_CLOEXEC,
                ) < 0
                {
                    return Err(io::Error::last_os_error());
                }
                for fd in [event_fd, action_fd, marker_fd] {
                    checked(libc::fcntl(fd, libc::F_SETFD, 0))?;
                }
                Ok(())
            });
        }
        let child = cmd.spawn().map_err(io_error)?;
        Ok(Self {
            state,
            child,
            exit: None,
            commands: Some(commands),
            observations: Some(observations),
            actions: Channel::new(actions),
            stdout: Channel::new(stdout),
            phase: Phase::Starting,
            planned: false,
            next: Some(now_ns.saturating_add(START)),
            reap: None,
            pending_fault: None,
        })
    }

    /// Explicit new authorization is needed for every replacement. The old
    /// generation must be reaped and independently reconciled.
    pub fn rebind(&mut self, owner: Binding, now_ns: u64, cfg: Config) -> Result<(), Error> {
        if owner.slot != self.owner().slot
            || owner.generation <= self.owner().generation
            || now_ns < self.state.now_ns()
        {
            return Err(Error::Stale);
        }
        if !self.stopped() || self.uncertain().is_some() {
            return Err(Error::InProgress);
        }
        *self = Self::spawn(owner, now_ns, cfg)?;
        Ok(())
    }

    pub fn owner(&self) -> Binding {
        self.state.owner()
    }
    /// Highest registration ticket seen for this exact binding.
    pub fn last_ticket(&self) -> u64 {
        self.state.last_ticket()
    }
    pub fn phase(&self) -> Phase {
        self.phase
    }
    pub fn ready(&self) -> bool {
        self.state.ready()
    }
    pub fn registered(&self) -> bool {
        self.state.registered()
    }
    pub fn epoch(&self) -> Option<u64> {
        self.state.epoch()
    }
    pub fn owns_voice(&self) -> bool {
        self.state.owns_voice()
    }
    pub fn multi_ready(&self) -> bool {
        self.state.multi_ready()
    }
    pub fn stopped(&self) -> bool {
        self.phase == Phase::Exited
    }
    pub fn uncertain(&self) -> Option<(Binding, u64)> {
        self.state.uncertain()
    }
    pub fn uncertain_all(&self) -> impl Iterator<Item = (Binding, u64)> + '_ {
        self.state.uncertain_all()
    }
    pub fn reconcile(
        &mut self,
        owner: Binding,
        serial: u64,
        outcome: Outcome,
    ) -> Result<(), Error> {
        self.state.reconcile(owner, serial, outcome)
    }
    /// Borrowed POLLIN targets [private actions, status]. -1 marks EOF.
    /// Fetch again after step, stop or rebind. The caller must not read them.
    pub fn poll_fds(&self) -> [RawFd; 2] {
        [self.actions.raw(), self.stdout.raw()]
    }
    pub fn deadline_ns(&self) -> Option<u64> {
        // A partial frame followed by WouldBlock requires fresh POLLIN or
        // the original stop deadline. A full or interrupted read budget needs
        // another turn, since unread complete records may still be buffered.
        if self.pending_fault.is_some() && self.stdout.at_limit {
            return Some(self.state.now_ns());
        }
        self.next.into_iter().chain(self.reap).min()
    }

    /// Authority is already gone while the remaining buffered stdout is
    /// drained. The service must freeze its dispatcher before the next tick.
    pub fn pending_fault(&self) -> bool {
        self.pending_fault.is_some()
    }

    pub fn send(
        &mut self,
        owner: Binding,
        serial: u64,
        now_ns: u64,
        cmd: Command<'_>,
    ) -> Result<Delivery, Error> {
        self.state.check(owner, now_ns)?;
        let pipe = self.commands.as_ref().ok_or(Error::WrongState)?;
        let r = self
            .state
            .send(owner, serial, now_ns, cmd, |buf| write_once(pipe, buf))?;
        if r == Delivery::Unknown {
            self.begin_stop(false)?;
        }
        Ok(r)
    }
    pub fn observe(
        &mut self,
        owner: Binding,
        serial: u64,
        now_ns: u64,
        event: Observation<'_>,
    ) -> Result<Delivery, Error> {
        self.state.check(owner, now_ns)?;
        let pipe = self.observations.as_ref().ok_or(Error::WrongState)?;
        let r = self
            .state
            .observe(owner, serial, now_ns, event, |buf| write_once(pipe, buf))?;
        if r == Delivery::Unknown {
            self.begin_stop(false)?;
        }
        Ok(r)
    }
    fn begin_stop(&mut self, planned: bool) -> Result<(), Error> {
        self.state.retiring = Finals::default();
        self.state.interrupt(self.owner())?;
        if matches!(self.phase, Phase::Starting | Phase::Running) {
            // EOF is the existing worker's orderly quit. The second pipe
            // remains open specifically for a withdrawal receipt.
            self.commands = None;
            self.planned = planned;
            self.phase = Phase::Stopping;
            self.next = Some(self.state.now_ns().saturating_add(STOP));
        } else if !planned {
            self.planned = false;
        }
        Ok(())
    }
    pub fn interrupt(&mut self, owner: Binding) -> Result<(), Error> {
        if owner != self.owner() {
            return Err(Error::Stale);
        }
        self.begin_stop(true)
    }
    pub fn stop(&mut self, owner: Binding, now_ns: u64) -> Result<(), Error> {
        self.state.check(owner, now_ns)?;
        if matches!(self.phase, Phase::Starting | Phase::Running) {
            let finals = self.state.finals();
            self.begin_stop(true)?;
            self.state.retiring = finals;
        }
        Ok(())
    }
    fn fault(&mut self, kind: Fault, out: &mut Vec<Event>) -> Result<(), Error> {
        self.begin_stop(false)?;
        out.push(Event {
            binding: self.owner(),
            serial: None,
            kind: EventKind::Fault(kind),
        });
        Ok(())
    }
    /// Hand off each returned intent at most once. The caller must recheck
    /// ownership, deadline and current phase before authorizing a side effect.
    pub fn step(&mut self, owner: Binding, now_ns: u64) -> Result<Vec<Event>, Error> {
        self.state.check(owner, now_ns)?;
        if self.stopped() {
            return Ok(Vec::new());
        }
        let mut batch = Batch::poll(
            &mut self.state,
            now_ns,
            &mut self.actions,
            &mut self.stdout,
            &mut self.exit,
            || self.child.try_wait(),
        )?;
        batch.finish(
            matches!(self.phase, Phase::Starting | Phase::Running),
            self.exit.is_some(),
            self.pending_fault.take(),
        );
        let mut out = batch.events;
        if let Some(fault) = batch.fault {
            if batch.more && self.next.is_none_or(|t| now_ns < t) {
                // Preserve the per-turn read limit and the existing stop
                // deadline. No pending result permits a write or a restart.
                self.begin_stop(false)?;
                self.state.retiring = batch.finals;
                self.pending_fault = Some(fault);
            } else {
                self.fault(fault, &mut out)?;
            }
        }
        if let Some(status) = self.exit {
            if self.poll_fds() == [-1, -1] {
                self.commands = None;
                self.observations = None;
                self.phase = Phase::Exited;
                self.next = None;
                self.reap = None;
                out.push(Event {
                    binding: owner,
                    serial: None,
                    kind: EventKind::Exited {
                        code: status.code(),
                        signal: status.signal(),
                        planned: self.planned,
                    },
                });
                return Ok(out);
            }
            // A reaped process can still have buffered pipe data. Never
            // signal it again, even if a new process now has the same PID.
            self.next = None;
            self.reap = Some(now_ns.saturating_add(REAP));
            return Ok(out);
        }
        if self.phase == Phase::Starting && self.ready() {
            self.phase = Phase::Running;
            self.next = None;
        }
        if let Some(expired) = expire(&mut self.phase, &mut self.next, now_ns) {
            match expired {
                Phase::Starting => self.fault(Fault::StartupTimeout, &mut out)?,
                Phase::Stopping => {
                    self.fault(Fault::TerminationTimeout, &mut out)?;
                    // SAFETY: this is our unreaped child. A stale PID cannot
                    // be reused until its sole owner, this Client, reaps it.
                    unsafe { libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM) };
                }
                Phase::Terminating => {
                    let _ = self.child.kill();
                }
                _ => {}
            }
        }
        // EOF may precede actual exit by a scheduler tick. Reap promptly
        // without converting a normal idle client into a periodic poll.
        if self.poll_fds() == [-1, -1] || self.phase == Phase::Killing {
            self.reap = Some(now_ns.saturating_add(REAP));
        }
        Ok(out)
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        // The normal nonblocking path is stop/step through Exited. This
        // emergency guard prevents leaking a child on owner destruction.
        if self.exit.is_none() {
            if self.phase != Phase::Killing {
                let _ = self.child.kill();
            }
            let _ = self.child.wait();
        }
    }
}
