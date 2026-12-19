//! Independent tests of admission and loss with a selected MM, a private
//! dbus-daemon, synthetic n084 nodes and no host bus or device access.
//!
//! Run the ignored integration test in the isolated bwrap test namespace,
//! with an empty capability set, loopback only, a private tmpfs at /tmp,
//! disabled default D-Bus addresses, and these read-only fixtures:
//! /fixture/test, /fixture/a22x-modemd (private), /fixture/owner (ARM64
//! oFono 0.1.7 or a non-launchable standin), the real owner's descriptor
//! /fixture/component.json only for real cases, and /sysroot (QEMU glibc). The normal
//! MM service build is never executed. The test filter "standin" runs only
//! private MM scenarios. In those tests, the oFono ELF is only hashed.
#![cfg(not(feature = "service"))]

#[path = "pair/files.rs"]
mod files;
#[path = "pair/invoke.rs"]
mod invoke;
#[path = "pair/manager.rs"]
mod manager;
#[path = "pair/refusal.rs"]
mod refusal;
#[path = "../src/sha.rs"]
mod sha;

use dbus::{
    arg::Variant,
    blocking::{stdintf::org_freedesktop_dbus::RequestNameReply, Connection},
    channel::Sender,
    Message, Path as Object,
};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{symlink, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const MM: &str = "org.freedesktop.ModemManager1";
const ROOT: &str = "/org/freedesktop/ModemManager1";
const OF: &str = "org.ofono";
const AUTH: &str = "org.a22x.ModemAuthority1";
const DBUS: &str = "org.freedesktop.DBus";
const DAEMON: &str = "/org/freedesktop/DBus";
const LINE: &str = "/org/freedesktop/ModemManager1/Modem/1";
const GUARD: &str = "var/lib/a22x-ofono-native/active.v1";
const SELECTED: &str = "run/a22x-selected";
const OWNER: &str = "/run/a22x-selected/libexec/a22x-ofono/a22x-ofono-owner";
const TIMEOUT: Duration = Duration::from_secs(8);
const READY: &str = "/run/a22x/libexec/a22x-ofono-ready";
const LAUNCH: &str = "/run/a22x/libexec/a22x-mm-launch";
const PINS: &str = "run/a22x/native-r.pins";
const JOURNAL: &str = "var/lib/a22x-mm-native";

fn daemon<'a>(bus: &'a Connection) -> dbus::blocking::Proxy<'a, &'a Connection> {
    bus.with_proxy(DBUS, DAEMON, TIMEOUT)
}

fn limited(command: &mut Command, root: &Path) {
    assert!(
        root.starts_with("/tmp")
            && root
                .file_name()
                .unwrap()
                .as_encoded_bytes()
                .starts_with(b"a22x-v5-bus-")
    );
    let address = format!("unix:path={}/bus", root.display());
    command
        .env_clear()
        .env("PATH", "/usr/bin")
        .env("TMPDIR", "/tmp")
        .env("DBUS_SESSION_BUS_ADDRESS", &address)
        .env("DBUS_SYSTEM_BUS_ADDRESS", &address)
        .stdin(Stdio::null())
        .stdout(Stdio::piped());
}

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
    fn run(cmd: &mut Command, root: &Path, expect: &str) -> Self {
        limited(cmd, root);
        let mut worker = Self(cmd.spawn().unwrap());
        let mut line = String::new();
        BufReader::new(worker.0.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line.trim().split(',').next().unwrap(), expect);
        worker
    }
    fn closed(&mut self) {
        let start = Instant::now();
        while self.0.try_wait().unwrap().is_none() {
            assert!(start.elapsed() < TIMEOUT, "server did not stop");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(self.0.wait().unwrap().code(), Some(73));
    }
}

type Lines = HashMap<Object<'static>, (Object<'static>, u32, u64, u32)>;
type Objects = HashMap<Object<'static>, (u32, u64, bool)>;
fn snapshot(bus: &Connection) -> (Lines, Objects) {
    let (version, lines, objects): (u32, Lines, Objects) = bus
        .with_proxy(MM, ROOT, TIMEOUT)
        .method_call(AUTH, "GetSnapshot", ())
        .unwrap();
    assert_eq!(version, 1);
    assert_eq!(lines.len(), 2);
    (lines, objects)
}

fn create(bus: &Connection, generation: u64) -> Result<Object<'static>, dbus::Error> {
    let properties = HashMap::from([
        ("number", Variant("00000001")),
        ("text", Variant("synthetic")),
    ]);
    let (mut paths,): (Vec<Variant<Object<'static>>>,) =
        bus.with_proxy(MM, ROOT, TIMEOUT).method_call(
            AUTH,
            "Invoke",
            (
                Object::from(LINE),
                generation,
                Object::from(LINE),
                "Create",
                vec![Variant(properties)],
            ),
        )?;
    assert_eq!(paths.len(), 1);
    Ok(paths.pop().unwrap().0)
}

fn unauthorized(bus: &Connection, generation: u64) {
    assert_eq!(
        create(bus, generation).unwrap_err().name(),
        Some("org.freedesktop.ModemManager1.Error.Core.Unauthorized")
    );
}

fn read_one(reader: &mut File, expected: &[u8]) {
    let start = Instant::now();
    let mut buffer = [0; 4096];
    loop {
        match reader.read(&mut buffer) {
            Ok(n) => {
                assert!(buffer[..n].starts_with(expected));
                return;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(start.elapsed() < TIMEOUT);
                thread::sleep(Duration::from_millis(2));
            }
            Err(e) => panic!("{e}"),
        }
    }
}

fn quiet(reader: &mut File) {
    assert_eq!(
        reader.read(&mut [0]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

fn pending(root: &Path) -> Vec<Vec<u8>> {
    fs::read_dir(root.join(JOURNAL))
        .unwrap()
        .map(Result::unwrap)
        .filter(|f| f.file_name().as_encoded_bytes().starts_with(b"pending."))
        .map(|f| fs::read(f.path()).unwrap())
        .collect()
}

#[derive(Clone, Copy, Debug)]
enum Case {
    ReleaseLookup,
    ReleaseSubmit,
    DisconnectLookup,
    DisconnectSubmit,
    Replacement,
    Partial,
    Foreign,
    Standalone,
    RealOwner,
    RealHotplug,
}

struct Fixture {
    root: PathBuf,
    image: PathBuf,
    reader: File,
    bus: Connection,
    broker: Worker,
    manager: manager::Control,
}

fn fixture(serial: usize, paired: bool, activation: Option<&str>) -> Fixture {
    let root = PathBuf::from(format!("/tmp/a22x-v5-bus-rust{serial:04}"));
    fs::create_dir(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let (image, reader) = files::tree(&root, paired);
    let address = format!("unix:path={}/bus", root.display());
    let service = if let Some(name) = activation {
        let dir = root.join("services");
        files::put(
            &dir.join(format!("{name}.service")),
            format!("[D-BUS Service]\nName={name}\nExec=/does-not-exist\n").as_bytes(),
            0o644,
        );
        format!("<servicedir>{}</servicedir>", dir.display())
    } else {
        String::new()
    };
    let config = root.join("bus.conf");
    files::put(
        &config,
        format!(
            r#"<busconfig><type>session</type><listen>{address}</listen>{service}
        <auth>EXTERNAL</auth><policy context="default"><allow send_destination="*"/>
        <allow receive_sender="*"/><allow own="*"/></policy></busconfig>"#
        )
        .as_bytes(),
        0o600,
    );
    let mut launch = Command::new("/usr/bin/dbus-daemon");
    if activation == Some(MM) {
        launch.arg("--systemd-activation");
    }
    let broker = Worker::run(
        launch
            .args(["--nofork", "--print-address=1"])
            .arg(format!("--config-file={}", config.display())),
        &root,
        &address,
    );
    let bus = Connection::new_address(&address).unwrap();
    let manager = manager::run(&address);
    Fixture {
        root,
        image,
        reader,
        bus,
        broker,
        manager,
    }
}

fn selected(image: &Path, root: &Path) -> Command {
    let arch = fs::read(image).unwrap()[18];
    let mut cmd = files::invoke(image, arch);
    cmd.arg("--private-socket")
        .arg(root.join("bus"))
        .args(["--selected-run-ns", "41333789012"]);
    cmd
}

fn exercise(case: Case, serial: usize) {
    let Fixture {
        root,
        image,
        mut reader,
        bus,
        mut broker,
        ..
    } = fixture(serial, !matches!(case, Case::Standalone), None);
    if matches!(case, Case::Standalone) {
        let mut cmd = selected(&image, &root);
        limited(&mut cmd, &root);
        Worker(cmd.spawn().unwrap()).closed();
        quiet(&mut reader);
        return;
    }
    let mut mm = Worker::run(&mut selected(&image, &root), &root, "READY");
    let (identity,): (String,) = daemon(&bus)
        .method_call(DBUS, "GetNameOwner", (MM,))
        .unwrap();
    let (lines, children) = snapshot(&bus);
    assert_eq!(lines[&Object::from(LINE)].2, 1);
    assert!(children.is_empty());
    unauthorized(&bus, 1);
    if matches!(case, Case::RealOwner | Case::RealHotplug) {
        real(&root, &bus, &identity, &mut mm, case);
        quiet(&mut reader);
        return;
    }
    if !matches!(case, Case::Foreign) {
        let (id,): (String,) = daemon(&bus).method_call(DBUS, "GetId", ()).unwrap();
        files::private(&root.join("run/a22x-ofono-native"));
        files::private(&root.join("var/lib/a22x-ofono-native"));
        files::put(
            &root.join(GUARD),
            format!("1 {id} {identity} {} 23456 1 1\n", mm.0.id()).as_bytes(),
            0o600,
        );
        let proc = root.join(format!("proc/{}", std::process::id()));
        fs::create_dir_all(&proc).unwrap();
        symlink(root.join(&OWNER[1..]), proc.join("exe")).unwrap();
    }
    assert_eq!(
        bus.request_name(OF, false, false, true).unwrap(),
        RequestNameReply::PrimaryOwner
    );
    if matches!(case, Case::Foreign) {
        mm.closed();
        quiet(&mut reader);
        return;
    }
    let guard = fs::read(root.join(GUARD)).unwrap();
    let first = create(&bus, 1).unwrap();
    if matches!(case, Case::Partial) {
        // The successful draft above is a barrier: the initial owner
        // admission finished before the card became unavailable.
        files::locked(&root);
        for _ in 0..2 {
            let (_, lines, _): (u32, Lines, Objects) = bus
                .with_proxy(MM, ROOT, TIMEOUT)
                .method_call(AUTH, "GetSnapshot", ())
                .unwrap();
            assert_eq!(lines.len(), 1);
        }
        unauthorized(&bus, 1);
        files::replace(&root);
        let fresh = snapshot(&bus).0[&Object::from(LINE)].2;
        assert!(fresh > 1);
        unauthorized(&bus, fresh);
        snapshot(&bus);
        create(&bus, fresh).unwrap();
        quiet(&mut reader);
        return;
    }
    if matches!(case, Case::Replacement) {
        let other = Connection::new_address(&format!("unix:path={}/bus", root.display())).unwrap();
        files::replace(&root);
        assert_eq!(snapshot(&other).0[&Object::from(LINE)].2, 2);
        unauthorized(&bus, 2);
        snapshot(&bus);
        unauthorized(&bus, 2);
        snapshot(&bus);
        assert_eq!(
            create(&bus, 1).unwrap_err().name(),
            Some("org.freedesktop.ModemManager1.Error.Core.WrongState")
        );
        let current = create(&bus, 2).unwrap();
        assert_ne!(first, current);
        let before = bus.unique_name().to_string();
        bus.release_name(OF).unwrap();
        unauthorized(&bus, 2);
        assert_eq!(&*bus.unique_name(), before);
        assert_eq!(snapshot(&bus).1[&current], (2, 2, false));
        other.request_name(OF, false, false, true).unwrap();
    } else {
        let send = Message::new_method_call(&identity, ROOT, AUTH, "Invoke")
            .unwrap()
            .append3(Object::from(LINE), 1u64, first)
            .append2("Send", Vec::<Variant<String>>::new());
        bus.send(send).unwrap();
        bus.channel().flush();
        read_one(&mut reader, b"raw1 040a02");
        let submit = matches!(case, Case::DisconnectSubmit | Case::ReleaseSubmit);
        if submit {
            files::ack(&root, false);
            read_one(&mut reader, b"raw1 040101");
        }
        let attempts = pending(&root);
        assert_eq!(attempts.len(), 1);
        for _ in 0..24 {
            let ping =
                Message::new_method_call(&identity, ROOT, "org.freedesktop.DBus.Peer", "Ping")
                    .unwrap();
            bus.send(ping).unwrap();
        }
        bus.channel().flush();
        if matches!(case, Case::DisconnectLookup | Case::DisconnectSubmit) {
            broker.0.kill().unwrap();
            broker.0.wait().unwrap();
        } else {
            bus.release_name(OF).unwrap();
        }
        files::ack(&root, submit);
        mm.closed();
        quiet(&mut reader);
        assert_eq!(pending(&root), attempts);
        assert_eq!(fs::read(root.join(GUARD)).unwrap(), guard);
        return;
    }
    mm.closed();
    quiet(&mut reader);
    assert_eq!(fs::read(root.join(GUARD)).unwrap(), guard);
}

fn real(root: &Path, bus: &Connection, identity: &str, mm: &mut Worker, case: Case) {
    let owner = root.join(&OWNER[1..]);
    let command = |mode: &str| {
        let mut cmd = files::invoke(&owner, 183);
        cmd.arg(mode).arg("--bus-socket").arg(root.join("bus"));
        limited(&mut cmd, root);
        cmd
    };
    let ready = command("--prepare")
        .args([
            "--mm-owner",
            identity,
            "--mm-pid",
            &mm.0.id().to_string(),
            "--client-uid",
            "23456",
        ])
        .output()
        .unwrap();
    assert!(ready.status.success());
    assert_eq!(ready.stdout, b"PREPARED\n");
    let mut adapter = Worker(command("--service").spawn().unwrap());
    let proc = root.join(format!("proc/{}", adapter.0.id()));
    fs::create_dir_all(&proc).unwrap();
    symlink(&owner, proc.join("exe")).unwrap();
    let mut line = String::new();
    BufReader::new(adapter.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line.trim(), "READY");
    let (peer,): (String,) = daemon(bus)
        .method_call(DBUS, "GetNameOwner", (OF,))
        .unwrap();
    assert_eq!(snapshot(bus).0[&Object::from(LINE)].2, 1);
    let active = fs::read(root.join(GUARD)).unwrap();
    let hotplug = matches!(case, Case::RealHotplug);
    if hotplug {
        files::replace(root);
        assert_eq!(snapshot(bus).0[&Object::from(LINE)].2, 2);
        // Give the real adapter a full poll period to process the change.
        thread::sleep(Duration::from_millis(650));
        let (current,): (String,) = daemon(bus)
            .method_call(DBUS, "GetNameOwner", (OF,))
            .unwrap();
        assert_eq!(current, peer);
    }
    drop(adapter);
    let start = Instant::now();
    loop {
        let (owned,): (bool,) = daemon(bus)
            .method_call(DBUS, "NameHasOwner", (OF,))
            .unwrap();
        if !owned {
            break;
        }
        assert!(start.elapsed() < TIMEOUT);
        thread::sleep(Duration::from_millis(5));
    }
    unauthorized(bus, 1);
    let retired = command("--retire")
        .arg("--acknowledge-quiescent")
        .output()
        .unwrap();
    if hotplug {
        assert!(!retired.status.success());
        assert_eq!(retired.stderr, b"Error: Reconcile\n");
        assert_eq!(fs::read(root.join(GUARD)).unwrap(), active);
    } else {
        assert!(retired.status.success());
        assert_eq!(retired.stdout, b"RETIRED\n");
        assert!(!root.join(GUARD).exists());
    }
    assert!(mm.0.try_wait().unwrap().is_none());
    assert!(pending(root).is_empty());
}

fn verify_namespace() {
    assert_eq!(std::env::current_dir().unwrap(), Path::new("/fixture"));
    assert_eq!(std::env::current_exe().unwrap(), Path::new("/fixture/test"));
    assert_eq!(
        std::env::var("DBUS_SYSTEM_BUS_ADDRESS").unwrap(),
        "unix:path=/disabled"
    );
    assert_eq!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
        "unix:path=/disabled"
    );
    assert!(!Path::new("/run/dbus/system_bus_socket").exists());
    assert_eq!(Path::new("/proc/self").metadata().unwrap().uid(), 0);
    assert!(fs::read_to_string("/proc/self/status")
        .unwrap()
        .contains("CapEff:\t0000000000000000"));
    let links = fs::read_to_string("/proc/net/dev").unwrap();
    assert_eq!(
        links
            .lines()
            .skip(2)
            .map(|s| s.split_once(':').unwrap().0.trim())
            .collect::<Vec<_>>(),
        ["lo"]
    );
    let image = fs::read("/fixture/a22x-modemd").unwrap();
    assert!(image.windows(16).any(|s| s == b"--private-socket"));
    assert!(matches!(image[18], 62 | 183));
    assert_ne!(
        sha::digest(&image),
        "b63d028136c8baf76c57bcdb70c1f71b4dbc5cd8cbb95265b15a23792218a2a0"
    );
    assert_ne!(
        sha::digest(&image),
        "eacdad075d7a23f0434d99aea5efea8574a9e80d8b4e03aa4f0ad9b187a0043e"
    );
    println!("private MM SHA256 {}", sha::digest(&image));
}

#[test]
#[ignore = "isolated bwrap per module documentation"]
fn selected_pair_standin() {
    verify_namespace();
    for (serial, case) in [
        Case::ReleaseLookup,
        Case::ReleaseSubmit,
        Case::DisconnectLookup,
        Case::DisconnectSubmit,
        Case::Replacement,
        Case::Partial,
        Case::Foreign,
        Case::Standalone,
    ]
    .into_iter()
    .enumerate()
    {
        exercise(case, serial);
        println!("{case:?} OFFLINE_PASS");
    }
}

#[test]
#[ignore = "isolated bwrap per module documentation"]
fn selected_pair_real_owner() {
    verify_namespace();
    for (serial, case) in [(8, Case::RealOwner), (9, Case::RealHotplug)] {
        exercise(case, serial);
        println!("{case:?} OFFLINE_PASS");
    }
}
