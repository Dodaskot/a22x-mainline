//! Private oFono lifecycle on a synthetic, two-line MM authority.
//! Run the ignored tests in a networkless bwrap namespace with a private /tmp,
//! disabled default buses and a read-only /fixture/owner. The private owner
//! connects only to the per-test socket. No unit, service or hardware mode.
#![cfg(feature = "ofono-owner")]
#[path = "owner_lifecycle/controls.rs"]
mod controls;
#[path = "owner_lifecycle/producer.rs"]
mod producer;
use dbus::{
    arg::{PropMap, RefArg, Variant},
    blocking::Connection,
    channel::Sender,
    Message, MessageType, Path as Object,
};
use producer::{leg, modem, Source, Voice};
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, Read},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::Path,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicU32, Ordering},
    thread,
    time::{Duration, Instant},
};
const MM: &str = "org.freedesktop.ModemManager1";
const ROOT: &str = "/org/freedesktop/ModemManager1";
const CALL: &str = "org.freedesktop.ModemManager1.Call";
const VOICE: &str = "org.freedesktop.ModemManager1.Modem.Voice";
const PROPS: &str = "org.freedesktop.DBus.Properties";
const OF: &str = "org.ofono";
const VC: &str = "org.ofono.VoiceCallManager";
const CHILD: &str = "org.ofono.VoiceCall";
const DBUS: &str = "org.freedesktop.DBus";
const DAEMON: &str = "/org/freedesktop/DBus";
const WAIT: Duration = Duration::from_secs(5);
static INSTANCE: AtomicU32 = AtomicU32::new(0);
type Inventory = Vec<(Object<'static>, PropMap)>;
struct Worker(Child);
impl Drop for Worker {
    fn drop(&mut self) {
        if self.0.try_wait().unwrap().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
impl Worker {
    fn start(cmd: &mut Command, expected: &str) -> Self {
        let mut child = Worker(
            cmd.stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut line = String::new();
        BufReader::new(child.0.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        if line.is_empty() {
            let mut reason = String::new();
            child
                .0
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut reason)
                .unwrap();
            panic!("startup: {reason}");
        }
        assert_eq!(line.trim().split(',').next().unwrap(), expected);
        child
    }
    fn failed(&mut self) -> String {
        let start = Instant::now();
        while self.0.try_wait().unwrap().is_none() {
            assert!(start.elapsed() < WAIT, "owner did not terminate");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(self.0.wait().unwrap().code(), Some(1));
        let mut reason = String::new();
        self.0
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut reason)
            .unwrap();
        reason.trim().to_owned()
    }
}
struct Lab {
    peer: Source,
    client: Connection,
    owner: Worker,
    broker: Worker,
    radios: Vec<Object<'static>>,
}
impl Lab {
    fn new() -> Self {
        assert_eq!(std::env::current_exe().unwrap(), Path::new("/fixture/test"));
        assert!(!Path::new("/run/dbus/system_bus_socket").exists());
        for key in ["DBUS_SYSTEM_BUS_ADDRESS", "DBUS_SESSION_BUS_ADDRESS"] {
            assert_eq!(std::env::var(key).unwrap(), "unix:path=/disabled");
        }
        let links = fs::read_to_string("/proc/net/dev").unwrap();
        assert_eq!(
            links
                .lines()
                .skip(2)
                .map(|s| s.split_once(':').unwrap().0.trim())
                .collect::<Vec<_>>(),
            ["lo"]
        );
        assert!(fs::read_to_string("/proc/self/status")
            .unwrap()
            .contains("CapEff:\t0000000000000000"));
        let serial = INSTANCE.fetch_add(1, Ordering::Relaxed);
        let root = Path::new("/tmp").join(format!("a22x-v5-bus-owner{serial:06}"));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let socket = root.join("bus");
        let address = format!("unix:path={}", socket.display());
        let config = root.join("bus.conf");
        fs::write(&config,format!(r#"<busconfig><type>session</type><listen>{address}</listen><auth>EXTERNAL</auth>
          <policy context="default"><allow send_destination="*" eavesdrop="false"/><allow receive_sender="*"/><allow own="*"/></policy></busconfig>"#)).unwrap();
        let broker = Worker::start(
            Command::new("/usr/bin/dbus-daemon")
                .args(["--nofork", "--print-address=1"])
                .arg(format!("--config-file={}", config.display())),
            &address,
        );
        let client = Connection::new_address(&address).unwrap();
        let peer = Source::new(&address);
        let program = "/fixture/owner";
        let mut cmd = match fs::read(program).unwrap()[18] {
            62 => Command::new(program),
            183 => {
                let mut cmd = Command::new("/usr/bin/qemu-aarch64");
                cmd.args(["-L", "/sysroot", program]);
                cmd
            }
            _ => panic!("unsupported owner architecture"),
        };
        let uid = fs::metadata("/proc/self").unwrap().uid();
        let owner = Worker::start(
            cmd.arg("--bus-socket").arg(socket).args([
                "--mm-owner",
                &peer.name,
                "--mm-pid",
                &std::process::id().to_string(),
                "--client-uid",
                &uid.to_string(),
            ]),
            "READY",
        );
        let mut lab = Lab {
            peer,
            client,
            owner,
            broker,
            radios: Vec::new(),
        };
        lab.radios = lab.modems();
        assert_eq!(lab.radios.len(), 2);
        lab
    }
    fn modems(&self) -> Vec<Object<'static>> {
        let (mut items,): (Inventory,) = self
            .client
            .with_proxy(OF, "/", WAIT)
            .method_call("org.ofono.Manager", "GetModems", ())
            .unwrap();
        items.sort_by_key(|(_, p)| p["Name"].0.as_str().unwrap().to_owned());
        items.into_iter().map(|(p, _)| p).collect()
    }
    fn list(&self, slot: usize) -> Inventory {
        let (items,): (Inventory,) = self
            .client
            .with_proxy(OF, self.radios[slot - 1].clone(), WAIT)
            .method_call(VC, "GetCalls", ())
            .unwrap();
        items
    }
    fn signal(&self, slot: usize, member: &str) {
        self.peer.emit(
            Message::new_signal(modem(slot).to_string(), VOICE, member)
                .unwrap()
                .append1(leg(slot)),
        );
    }
    fn events(&self) -> Vec<String> {
        let mut out = Vec::new();
        let channel = self.client.channel();
        channel.read_write(Some(Duration::ZERO)).unwrap();
        while let Some(signal) = channel.pop_message() {
            if signal.msg_type() != MessageType::Signal {
                continue;
            }
            let member = signal.member().unwrap();
            let key = match (signal.interface().as_deref(), &*member) {
                (Some(VC), "CallAdded") => "added".to_string(),
                (Some(VC), "CallRemoved") => "removed".to_string(),
                (Some(CHILD), "PropertyChanged") => {
                    let (key, value) = signal.read2::<String, Variant<Box<dyn RefArg>>>().unwrap();
                    match key.as_str() {
                        "State" => value.0.as_str().unwrap().to_owned(),
                        "LineIdentification" => "identity".into(),
                        _ => continue,
                    }
                }
                (Some(CHILD), "DisconnectReason") => signal.read1::<String>().unwrap(),
                _ => continue,
            };
            assert_eq!(
                signal.destination().as_deref(),
                Some(self.client.unique_name().as_ref())
            );
            out.push(key);
        }
        out
    }
    fn start(&self, call: Voice) -> Object<'static> {
        self.peer.voice(Some(call));
        self.signal(call.slot, "CallAdded");
        self.signal(call.slot, "CallAdded");
        let calls = self.list(call.slot);
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].1["LineIdentification"].0.as_str(),
            Some(call.number)
        );
        assert!(self.list(3 - call.slot).is_empty());
        assert_eq!(self.events(), ["added"]);
        calls[0].0.clone()
    }
    fn changed(&self, call: Voice) {
        self.peer.voice(Some(call));
        let fields = PropMap::from([(
            "State".into(),
            Variant(Box::new(call.state) as Box<dyn RefArg>),
        )]);
        self.peer.emit(
            Message::new_signal(leg(call.slot).to_string(), PROPS, "PropertiesChanged")
                .unwrap()
                .append3(CALL, fields, Vec::<String>::new()),
        );
    }
}

#[test]
#[ignore = "isolated replay only"]
fn repeated_add_refreshes_identity_once() {
    for slot in 1..=2 {
        let f = Lab::new();
        let mut call = Voice::incoming(slot);
        let path = f.start(call);
        call.number = "+15555550199";
        f.peer.voice(Some(call));
        f.peer.emit(
            Message::new_signal(modem(3 - slot).to_string(), VOICE, "CallAdded")
                .unwrap()
                .append1(leg(slot)),
        );
        assert_eq!(f.list(slot)[0].1["LineIdentification"].0.as_str(), Some(""));
        assert!(f.events().is_empty());
        for _ in 0..3 {
            f.signal(slot, "CallAdded");
        }
        let fresh = f.list(slot);
        assert_eq!(fresh[0].0, path);
        assert_eq!(
            fresh[0].1["LineIdentification"].0.as_str(),
            Some(call.number)
        );
        assert_eq!(f.events(), ["identity"]);
        call.number = "";
        f.peer.voice(Some(call));
        f.signal(slot, "CallAdded");
        let withheld = f.list(slot);
        assert_eq!(withheld[0].0, path);
        assert_eq!(withheld[0].1["LineIdentification"].0.as_str(), Some(""));
        assert_eq!(f.events(), ["identity"]);
        assert!(f.peer.requests().is_empty());
    }
}

#[test]
#[ignore = "isolated replay only"]
fn late_delete_cannot_remove_a_current_call() {
    for slot in 1..=2 {
        let f = Lab::new();
        let call = Voice::incoming(slot);
        let path = f.start(call);
        f.signal(slot, "CallDeleted");
        f.signal(slot, "CallAdded");
        assert_eq!(f.list(slot)[0].0, path);
        assert!(f.events().is_empty());
        f.peer.voice(None);
        for _ in 0..2 {
            f.signal(slot, "CallDeleted");
        }
        assert!(f.list(slot).is_empty());
        assert_eq!(f.events(), ["disconnected", "removed"]);
        assert!(f.peer.requests().is_empty());
    }
}

#[test]
#[ignore = "isolated replay only"]
fn final_state_and_explicit_release() {
    for slot in 1..=2 {
        let f = Lab::new();
        let mut call = Voice::incoming(slot);
        let path = f.start(call);
        let client = f.client.with_proxy(OF, path.clone(), WAIT);
        client
            .method_call::<(), _, _, _>(CHILD, "Hangup", ())
            .unwrap();
        assert!(client
            .method_call::<(), _, _, _>(CHILD, "Hangup", ())
            .is_err());
        assert_eq!(f.list(slot).len(), 1);
        assert!(f.events().is_empty());
        call.state = 7;
        call.reason = 4;
        f.changed(call);
        f.signal(slot, "CallAdded");
        assert!(f.list(slot).is_empty());
        assert_eq!(f.events(), ["local", "disconnected", "removed"]);
        assert_eq!(f.peer.requests(), [(slot, 1, "Hangup".into())]);
    }
}

#[test]
#[ignore = "isolated replay only"]
fn old_object_cannot_reach_a_replacement() {
    for slot in 1..=2 {
        let f = Lab::new();
        let path = f.start(Voice::incoming(slot));
        f.peer.replace(slot);
        let current = f.modems();
        assert_ne!(current[slot - 1], f.radios[slot - 1]);
        assert_eq!(current[2 - slot], f.radios[2 - slot]);
        let err = f
            .client
            .with_proxy(OF, path, WAIT)
            .method_call::<(), _, _, _>(CHILD, "Hangup", ())
            .unwrap_err();
        assert_eq!(err.name(), Some("org.freedesktop.DBus.Error.UnknownObject"));
        assert!(f.peer.requests().is_empty());
    }
}

#[test]
#[ignore = "isolated replay only"]
fn bus_and_owner_loss_during_release() {
    for full in [false, true] {
        for slot in 1..=2 {
            let mut f = Lab::new();
            let path = f.start(Voice::incoming(slot));
            f.peer.pause();
            f.client
                .send(Message::new_method_call(OF, path, CHILD, "Hangup").unwrap())
                .unwrap();
            f.client.channel().flush();
            let start = Instant::now();
            while f.peer.requests().is_empty() {
                assert!(start.elapsed() < WAIT);
                thread::sleep(Duration::from_millis(3));
            }
            for _ in 0..24 {
                f.client
                    .send(
                        Message::new_method_call(OF, "/", "org.freedesktop.DBus.Peer", "Ping")
                            .unwrap(),
                    )
                    .unwrap();
            }
            f.client.channel().flush();
            if full {
                f.broker.0.kill().unwrap();
                f.broker.0.wait().unwrap();
            } else {
                f.peer.release();
            }
            let error = f.owner.failed();
            println!("SIM{slot} full bus loss={full} {error}");
            assert_eq!(error, if full { "Error: Bus" } else { "Error: Owner" });
            assert_eq!(f.peer.requests(), [(slot, 1, "Hangup".into())]);
        }
    }
}
