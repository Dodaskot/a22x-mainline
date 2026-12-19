//! Synthetic request/receipt tests on one disposable D-Bus. This test
//! never selects a system or session bus and only stops its own children.
#![cfg(all(target_os = "linux", not(feature = "service")))]

use dbus::{
    arg::{PropMap, Variant},
    blocking::{stdintf::org_freedesktop_dbus::RequestNameReply, Connection},
    channel::Sender,
    Message, Path as ObjectPath,
};
use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    os::unix::{
        fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
        net::UnixDatagram,
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::atomic::{AtomicU32, Ordering},
    thread,
    time::{Duration, Instant},
};

const MM: &str = "org.freedesktop.ModemManager1";
const ROOT: &str = "/org/freedesktop/ModemManager1";
const EXT: &str = "org.a22x.ModemAuthority1";
const TIMEOUT: Duration = Duration::from_secs(8);
static SERIAL: AtomicU32 = AtomicU32::new(1);

struct Lab(PathBuf);
impl Lab {
    fn new() -> Self {
        let path = PathBuf::from(format!(
            "/tmp/a22x-v5-bus-{}_{:06}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let lab = Lab(path);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(lab.0.join("n084"))
            .unwrap();
        lab.file(
            "n084/state",
            "stop=0 finished=0 error=0 blocked=0 t_first=41333\n\
            d17q_v=1 d17d_v=1 d17e_run=41333789012 d17d_run=41333789012\n\
            registered=12 domain=3 state=2 act=33 scg=0 rsrp=-92 nr_rsrp=0\n",
        );
        lab.file(
            "n084/sim-card-status",
            "SIM1 READY events=2 latest=INIT_COMPLETE query=READY\n\
            SIM2 NO_REPORT events=0 latest=NO_REPORT query=NOT_SENT\n",
        );
        lab.file(
            "n084/sim2_v2",
            "version=2 run_ns=41333789012 channel=195 boundary=9 \
            card_event=9 cs_event=10 ps_event=11 epoch=5 events=11 status=READY \
            cs=6 ps=6 cs_act=33 ps_act=33\n",
        );
        lab
    }
    fn file(&self, name: &str, text: &str) {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(self.0.join(name))
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }
    fn bus(&self) -> (Process, Connection) {
        let address = format!("unix:path={}/bus", self.0.display());
        self.file(
            "bus.conf",
            &format!(
                r#"<busconfig>
          <type>session</type><listen>{address}</listen><auth>EXTERNAL</auth>
          <policy context="default"><allow send_destination="*"/><allow receive_sender="*"/>
          <allow own="*"/></policy></busconfig>"#
            ),
        );
        let mut command = Command::new("dbus-daemon");
        command
            .args(["--nofork", "--print-address=1"])
            .arg(format!("--config-file={}/bus.conf", self.0.display()));
        let mut bus = Process::launch(&mut command);
        assert_eq!(bus.line().split(',').next(), Some(address.as_str()));
        (bus, Connection::new_address(&address).unwrap())
    }
    fn start(&self) -> Process {
        let binary = env::var_os("A22X_MM_REPLAY_PROGRAM")
            .or_else(|| option_env!("CARGO_BIN_EXE_a22x-modemd").map(Into::into))
            .map(PathBuf::from)
            .unwrap()
            .canonicalize()
            .unwrap();
        assert_eq!(binary.file_name().unwrap(), "a22x-modemd");
        let mut command = if let Some(sysroot) = env::var_os("A22X_REPLAY_QEMU_SYSROOT") {
            let mut qemu = Command::new("qemu-aarch64");
            qemu.arg("-L").arg(sysroot).arg(&binary);
            qemu
        } else {
            Command::new(&binary)
        };
        Process::launch(
            command
                .arg("--private-socket")
                .arg(self.0.join("bus"))
                .args(["--t-first", "41333", "--stage-io"]),
        )
    }
    fn manager(&self) -> Process {
        let mut child = self.start();
        assert_eq!(child.line(), "READY");
        child
    }
    fn markers(&self) -> Vec<PathBuf> {
        fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .as_encoded_bytes()
                    .starts_with(b"pending.")
            })
            .collect()
    }
}
impl Drop for Lab {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Process(Child);
impl Process {
    fn launch(command: &mut Command) -> Self {
        Self(
            command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        )
    }
    fn line(&mut self) -> String {
        let mut text = String::new();
        BufReader::new(self.0.stdout.as_mut().unwrap())
            .read_line(&mut text)
            .unwrap();
        text.trim().to_owned()
    }
    fn wait(&mut self) -> ExitStatus {
        let until = Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < until, "private child did not exit");
            thread::sleep(Duration::from_millis(5));
        }
    }
    fn stop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
    fn pause(&mut self) {
        assert!(self.0.try_wait().unwrap().is_none());
        let pid = i32::try_from(self.0.id()).unwrap();
        let mut status = 0;
        // SAFETY: this live, unreaped child belongs to this test. Only its
        // PID can be passed; waitpid receives a writable status integer.
        unsafe {
            assert_eq!(libc::kill(pid, libc::SIGSTOP), 0);
            assert_eq!(libc::waitpid(pid, &mut status, libc::WUNTRACED), pid);
        }
        assert!(libc::WIFSTOPPED(status));
    }
    fn resume(&mut self) {
        let pid = i32::try_from(self.0.id()).unwrap();
        // SAFETY: same child, stopped and not reaped by pause().
        assert_eq!(unsafe { libc::kill(pid, libc::SIGCONT) }, 0);
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        self.stop()
    }
}

fn queue(bus: &Connection, slot: u8) {
    assert_eq!(
        bus.request_name("org.ofono", false, false, true).unwrap(),
        RequestNameReply::PrimaryOwner
    );
    let modem = ObjectPath::from(format!("{ROOT}/Modem/{}", slot - 1));
    let mut fields = PropMap::new();
    for (name, value) in [("number", "00000001"), ("text", "synthetic")] {
        fields.insert(name.to_owned(), Variant(Box::new(value.to_owned())));
    }
    let proxy = bus.with_proxy(MM, ROOT, TIMEOUT);
    let (paths,): (Vec<Variant<ObjectPath<'static>>>,) = proxy
        .method_call(
            EXT,
            "Invoke",
            (&modem, 1u64, &modem, "Create", vec![Variant(fields)]),
        )
        .unwrap();
    assert_eq!(paths.len(), 1);
    let child = &paths[0].0;
    assert!(child.starts_with(&format!("{ROOT}/SMS/")));
    let mut send = Message::new_method_call(MM, ROOT, EXT, "Invoke").unwrap();
    send.append_all((&modem, 1u64, child, "Send", Vec::<Variant<String>>::new()));
    bus.send(send).unwrap();
    bus.channel().flush();
}

fn receive(peer: &UnixDatagram, root: &Path, slot: u8, op: u8) -> (PathBuf, Vec<u8>, PathBuf) {
    let mut data = [0u8; 1025];
    let (len, source) = peer.recv_from(&mut data).unwrap();
    let path = source.as_pathname().unwrap();
    assert_eq!(path.parent(), Some(root));
    assert!(path
        .file_name()
        .unwrap()
        .as_encoded_bytes()
        .starts_with(b"mm-"));
    assert!((32..=1024).contains(&len));
    assert_eq!(&data[..8], b"A22TX001");
    assert_eq!(&data[8..10], &[op, slot]);
    assert_eq!(&data[12..20], &1u64.to_le_bytes());
    let tag = u64::from_le_bytes(data[20..28].try_into().unwrap());
    let marker = root.join(format!("pending.{tag:016x}"));
    let mut reply = b"A22RX001".to_vec();
    let (kind, method, seq, body): (u8, u16, u32, &[u8]) = match op {
        4 => (2, 0x040a, 1, &[3, 0x91, 0x21, 0xf3, 0, 0, 0, 0, 0, 0, 0, 0]),
        5 => (3, 0x0401, 2, &[0, 0, 0, 45]),
        _ => unreachable!(),
    };
    reply.extend([kind, slot]);
    reply.extend(method.to_le_bytes());
    reply.extend(&data[12..28]);
    reply.extend(seq.to_le_bytes());
    reply.extend(&data[28..32]);
    reply.extend(body);
    (path.to_owned(), reply, marker)
}

fn interrupted(slot: u8, stage: u8, backlog: bool) -> bool {
    let lab = Lab::new();
    let (mut daemon, bus) = lab.bus();
    let socket = lab.0.join("peer.sock");
    let peer = UnixDatagram::bind(&socket).unwrap();
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
    peer.set_read_timeout(Some(TIMEOUT)).unwrap();
    let mut mm = lab.manager();
    queue(&bus, slot);
    let mut current = receive(&peer, &lab.0, slot, 4);
    if stage == 5 {
        peer.send_to(&current.1, &current.0).unwrap();
        current = receive(&peer, &lab.0, slot, 5);
    }
    let (path, reply, marker) = current;
    let before = fs::read(&marker).unwrap();
    assert_eq!(before.len(), 32);
    assert_eq!(lab.markers().as_slice(), std::slice::from_ref(&marker));
    mm.pause();
    if backlog {
        for _ in 0..24 {
            let ping =
                Message::new_method_call(MM, ROOT, "org.freedesktop.DBus.Peer", "Ping").unwrap();
            bus.send(ping).unwrap();
        }
        let name = "org.freedesktop.DBus";
        let (owner,): (String,) = bus
            .with_proxy(name, "/org/freedesktop/DBus", TIMEOUT)
            .method_call(name, "GetNameOwner", (MM,))
            .unwrap();
        assert!(owner.starts_with(':'));
    }
    daemon.stop();
    peer.send_to(&reply, &path).unwrap();
    mm.resume();
    let status = mm.wait().code();
    peer.set_nonblocking(true).unwrap();
    let extra = match peer.recv(&mut [0u8; 1025]) {
        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => false,
        Ok(_) => true,
        Err(err) => panic!("{err}"),
    };
    let kept = lab.markers().as_slice() == std::slice::from_ref(&marker)
        && fs::read(marker).unwrap() == before;
    println!(
        "slot={slot} stage={stage} backlog={backlog} exit={status:?} extra={extra} retained={kept}"
    );
    status == Some(73) && !extra && kept
}

#[test]
#[ignore = "run in a private bwrap fixture with no host bus"]
fn lost_bus_with_queued_receipt() {
    let mut failures = 0;
    for slot in [1, 2] {
        for stage in [4, 5] {
            for backlog in [false, true] {
                failures += usize::from(!interrupted(slot, stage, backlog));
            }
        }
    }
    assert_eq!(failures, 0);
}

#[path = "authority/comparison.rs"]
mod comparison;
