//! Exercise the built worker only inside an operator-provided private /run.
//! No socket path override exists in the deployed program.
#![cfg(target_os = "linux")]
use std::env;
use std::fs::{self, File, TryLockError};
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const WORKER: &str = env!("CARGO_BIN_EXE_a22x-ims");
const LIMIT: Duration = Duration::from_secs(12);
const PEER: &str = "2001:db8::2";
const SESSION: &str = "2001:db8::1 2001:db8::2 -";
const SOCKET: &str = "t2-powerd.sock";

fn identity(path: &Path) -> (u64, u64) {
    let info = fs::symlink_metadata(path).unwrap();
    assert!(!info.is_symlink());
    (info.dev(), info.ino())
}

struct PrivateRun {
    root: PathBuf,
    claims: PathBuf,
    listener: UnixListener,
    bound: (u64, u64),
}

impl PrivateRun {
    fn new() -> Self {
        let root =
            PathBuf::from(env::var_os("A22X_WAKE_TEST_ROOT").expect("private /run alias required"));
        assert!(root.is_absolute() && root != Path::new("/run"));
        assert_eq!(root.canonicalize().unwrap(), root);
        assert!(fs::symlink_metadata(&root).unwrap().is_dir());
        assert_eq!(
            identity(&root),
            identity(Path::new("/run")),
            "missing private /run bind"
        );
        assert!(
            fs::read_dir(&root).unwrap().next().is_none(),
            "private root must be fresh"
        );
        let socket = root.join(SOCKET);
        // Bind only inside the caller's fresh test directory. Never unlink
        // or replace a socket, and never connect to the broker in the test.
        let listener = UnixListener::bind(&socket).unwrap();
        let bound = identity(&socket);
        let claims = root.join("claims");
        fs::create_dir(&claims).unwrap();
        Self {
            root,
            claims,
            listener,
            bound,
        }
    }

    fn verify(&self) {
        let mounted = Path::new("/run").join(SOCKET);
        assert_eq!(identity(&self.root), identity(Path::new("/run")));
        assert_eq!(identity(&self.root.join(SOCKET)), self.bound);
        assert_eq!(identity(&mounted), self.bound);
        assert!(fs::symlink_metadata(mounted)
            .unwrap()
            .file_type()
            .is_socket());
    }

    fn claim(&self, slot: u8) -> File {
        File::options()
            .read(true)
            .write(true)
            .open(self.claims.join(format!(".a22x-ims-{slot}.lock")))
            .unwrap()
    }

    fn marker(&self, slot: u8) -> PathBuf {
        self.claims.join(if slot == 1 {
            "volte-registered"
        } else {
            "volte-registered2"
        })
    }

    fn accept(&self) -> UnixStream {
        assert!(readable(&self.listener, LIMIT), "missing lease request");
        let (stream, _) = self.listener.accept().unwrap();
        stream.set_read_timeout(Some(LIMIT)).unwrap();
        stream.set_write_timeout(Some(LIMIT)).unwrap();
        stream
    }
}

fn readable(file: &impl AsRawFd, timeout: Duration) -> bool {
    let mut fd = libc::pollfd {
        fd: file.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let ms = timeout.as_millis().try_into().unwrap();
    // SAFETY: exactly one live pollfd for the duration of this call.
    let count = unsafe { libc::poll(&mut fd, 1, ms) };
    assert!(
        count >= 0 && fd.revents & libc::POLLNVAL == 0,
        "poll failed"
    );
    count == 1
}

struct Lines<R> {
    source: R,
    pending: Vec<u8>,
}
impl<R: AsRawFd + Read> Lines<R> {
    fn new(source: R) -> Self {
        Self {
            source,
            pending: Vec::new(),
        }
    }
    fn next(&mut self) -> String {
        let deadline = Instant::now() + LIMIT;
        loop {
            if let Some(n) = self.pending.iter().position(|&b| b == b'\n') {
                let mut line = self.pending.drain(..=n).collect::<Vec<_>>();
                line.pop();
                return String::from_utf8(line).unwrap();
            }
            assert!(self.pending.len() < 4096);
            assert!(
                readable(
                    &self.source,
                    deadline.saturating_duration_since(Instant::now())
                ),
                "worker line timed out"
            );
            let mut buf = [0; 512];
            let n = self.source.read(&mut buf).unwrap();
            assert!(n > 0, "early worker EOF");
            self.pending.extend_from_slice(&buf[..n]);
        }
    }
    fn end(&mut self) {
        assert!(self.pending.is_empty());
        assert!(readable(&self.source, LIMIT));
        assert_eq!(
            self.source.read(&mut [0]).unwrap(),
            0,
            "unexpected extra data"
        );
    }
}

struct Worker {
    child: Child,
    control: Lines<ChildStdout>,
    actions: Option<Lines<PipeReader>>,
    events: Option<PipeWriter>,
    slot: u8,
    generation: u64,
    unavailable: bool,
}

impl Worker {
    fn spawn(run: &PrivateRun, slot: u8, generation: u64) -> Self {
        run.verify();
        let (rx, events) = io::pipe().unwrap();
        let (actions, tx) = io::pipe().unwrap();
        let (input, output) = (rx.as_raw_fd(), tx.as_raw_fd());
        assert!(input > 2 && output > 2);
        let mut cmd = match (
            env::var_os("A22X_WAKE_TEST_QEMU"),
            env::var_os("A22X_WAKE_TEST_SYSROOT"),
        ) {
            (None, None) => Command::new(WORKER),
            (Some(qemu), Some(prefix)) => {
                assert!(Path::new(&qemu).is_absolute() && Path::new(&prefix).is_absolute());
                let mut cmd = Command::new(qemu);
                cmd.arg("-L").arg(prefix).arg(WORKER);
                cmd
            }
            _ => panic!("both QEMU executable and sysroot are required"),
        };
        cmd.env_clear()
            .arg("--slot")
            .arg(slot.to_string())
            .arg("--generation")
            .arg(generation.to_string())
            .arg("--events-fd")
            .arg(input.to_string())
            .arg("--actions-fd")
            .arg(output.to_string())
            .arg("--marker-dir")
            .arg(&run.claims)
            .arg("--wake")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // SAFETY: in the child, only the two pipe ends above need to
        // survive exec. fcntl is async-signal-safe and takes scalar values.
        unsafe {
            cmd.pre_exec(move || {
                for fd in [input, output] {
                    if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let mut child = cmd.spawn().unwrap();
        let control = Lines::new(child.stdout.take().unwrap());
        Self {
            child,
            control,
            actions: Some(Lines::new(actions)),
            events: Some(events),
            slot,
            generation,
            unavailable: false,
        }
    }

    fn send(&mut self, body: &str) {
        let packet = format!("{} {} {body}\n", self.slot, self.generation);
        self.events
            .as_mut()
            .unwrap()
            .write_all(packet.as_bytes())
            .unwrap();
    }
    fn action(&mut self, expected: &str) {
        let actions = self.actions.as_mut().unwrap();
        let head = format!("{} {} ", self.slot, self.generation);
        let mut line = actions.next();
        if line == format!("{head}alarm-unavailable") {
            assert!(!self.unavailable, "alarm failure repeated");
            self.unavailable = true;
            line = actions.next();
        }
        let body = line.strip_prefix(&head).expect("cross-generation output");
        if expected.starts_with("exchange ") {
            let tail = body.strip_prefix(expected).unwrap();
            let (deadline, session) = tail.split_once(' ').unwrap();
            assert!(deadline.parse::<u64>().unwrap() > 0);
            assert_eq!(session, SESSION);
        } else if expected == "confirm 2 " {
            assert!(body.strip_prefix(expected).unwrap().parse::<u64>().unwrap() > 0);
        } else {
            assert_eq!(body, expected);
        }
    }
    fn register(&mut self) {
        self.send(&format!("network 1 {SESSION}"));
        self.action("start");
        self.action("clear");
        self.action("exchange 1 initial 7200 ");
        if self.generation > 7 {
            // A stale receipt has an otherwise identical ticket number.
            let stale = format!("{} {} complete 1 refused\n", self.slot, self.generation - 1);
            self.events
                .as_mut()
                .unwrap()
                .write_all(stale.as_bytes())
                .unwrap();
        }
        // Keep enough of the grant for a second process to try replacing
        // generation seven while its renewal is active.
        let life = if self.generation == 7 { 8 } else { 4 };
        self.send(&format!("complete 1 grant {life} {PEER} 1 1"));
        self.action("subscribe 1");
        self.action("confirm 2 ");
        self.send("complete 2 confirmed");
        assert_eq!(self.control.next(), "registered");
        self.action("registered 1");
    }
    fn finish(mut self, code: i32) {
        let until = Instant::now() + LIMIT;
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < until, "worker did not exit");
            thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(status.code(), Some(code));
        self.control.end();
        if let Some(actions) = &mut self.actions {
            actions.end();
        }
        let mut stderr = self.child.stderr.take().unwrap();
        assert_eq!(stderr.read(&mut [0]).unwrap(), 0);
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        // A failed assertion must not strand this test's own child.
        if self.child.try_wait().is_ok_and(|status| status.is_none()) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Reply {
    Accepted,
    Truncated,
    Lost,
    Refused,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Exit {
    Events,
    Actions,
    Quit,
    Eof,
    Signal,
}

fn respond(mut stream: Lines<UnixStream>, reply: Reply) {
    assert!(stream.pending.is_empty());
    match reply {
        Reply::Accepted => {
            stream.source.write_all(b"o").unwrap();
            stream.source.write_all(b"k\n").unwrap();
        }
        Reply::Truncated => stream.source.write_all(b"ok").unwrap(),
        Reply::Lost => {
            // Deliberately send nothing. The worker must close this stream
            // on its own bounded receipt timeout and retain the release.
            stream.end();
        }
        Reply::Refused => stream.source.write_all(b"err").unwrap(),
    }
}

fn broker(run: &PrivateRun, slot: u8, reply: Reply, held: mpsc::SyncSender<()>) -> String {
    let claim = run.claim(slot);
    let mut stream = Lines::new(run.accept());
    let command = stream.next();
    let name = command
        .strip_prefix("block a22x-ims-")
        .and_then(|v| v.strip_suffix(" 45 IMS"))
        .expect("invalid lease request");
    assert!(name.len() == 16 && name.bytes().all(|c| c.is_ascii_hexdigit()));
    assert!(matches!(claim.try_lock(), Err(TryLockError::WouldBlock)));
    respond(stream, reply);
    held.send(()).unwrap();
    if reply != Reply::Refused {
        let mut release = Lines::new(run.accept());
        let request = release.next();
        assert!(
            request == format!("unblock a22x-ims-{name}"),
            "wrong generation released"
        );
        // Even a broken supervisory channel must leave the slot locked
        // until the worker has finished its bounded release exchange.
        assert!(
            matches!(claim.try_lock(), Err(TryLockError::WouldBlock)),
            "slot released ahead of broker"
        );
        respond(release, reply);
    }
    name.into()
}

fn stop(mut worker: Worker, how: Exit) {
    match how {
        Exit::Events => {
            drop(worker.events.take());
        }
        Exit::Actions => {
            drop(worker.actions.take());
            worker
                .child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(b"quit\n")
                .unwrap();
        }
        Exit::Quit => {
            let stdin = worker.child.stdin.as_mut().unwrap();
            stdin.write_all(b"qui").unwrap();
            stdin.write_all(b"t\ncall @3 123\n").unwrap();
        }
        Exit::Eof => {
            drop(worker.child.stdin.take());
        }
        Exit::Signal => {
            assert!(worker.child.try_wait().unwrap().is_none());
            let pid = libc::pid_t::try_from(worker.child.id()).unwrap();
            assert!(pid > 0);
            // SAFETY: this test still owns the live unreaped child.
            assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
        }
    }
    if how != Exit::Actions {
        worker.action("release");
    }
    if matches!(how, Exit::Events | Exit::Actions) {
        assert_eq!(worker.control.next(), "unregistered crashed");
        worker.finish(1);
    } else {
        worker.action("ussi 1 reset 1");
        assert_eq!(worker.control.next(), "unregistered stopped");
        worker.action("unregistered 1 stopped");
        worker.action("cancel 3");
        worker.action("exchange 4 withdraw 0 ");
        worker.send("complete 4 withdrawn");
        worker.action("close 1 1");
        worker.finish(0);
    }
}

#[test]
#[ignore = "requires a fresh private /run alias and the built --wake worker"]
fn wake_process() {
    let run = PrivateRun::new();
    let mut names = std::collections::BTreeSet::new();
    for (slot, generation, reply, how) in [
        (1, 7, Reply::Truncated, Exit::Events),
        (1, 8, Reply::Accepted, Exit::Signal),
        (2, 7, Reply::Accepted, Exit::Actions),
        (2, 8, Reply::Lost, Exit::Quit),
        (1, 9, Reply::Refused, Exit::Eof),
        (2, 9, Reply::Accepted, Exit::Eof),
    ] {
        let mut worker = Worker::spawn(&run, slot, generation);
        worker.action("ready 1");
        worker.register();
        let name = thread::scope(|scope| {
            let (held, receipt) = mpsc::sync_channel(1);
            let isolated = &run;
            let pending = scope.spawn(move || broker(isolated, slot, reply, held));
            worker.action("exchange 3 refresh 7200 ");
            worker.action("hold exchange 45");
            receipt.recv_timeout(LIMIT).unwrap();
            if generation == 7 {
                let mut conflict = Worker::spawn(&run, slot, generation + 1);
                assert_eq!(conflict.control.next(), "unregistered crashed");
                conflict.finish(1);
            }
            println!("slot={slot} generation={generation} reply={reply:?} shutdown={how:?} alarm_unavailable={}",worker.unavailable);
            stop(worker, how);
            pending.join().unwrap()
        });
        assert!(names.insert(name), "lease identifier reused across workers");
        assert!(
            !readable(&run.listener, Duration::ZERO),
            "duplicate broker command"
        );
        run.claim(slot).try_lock().unwrap();
        assert_eq!(fs::read(run.marker(slot)).unwrap(), b"unknown\n");
    }
}
