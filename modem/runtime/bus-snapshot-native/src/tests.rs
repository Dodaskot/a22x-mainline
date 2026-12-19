// SPDX-License-Identifier: GPL-2.0-or-later
//! All inputs are in memory. No real channel, path, process or service.
use super::files::Node;
use super::wire::Wire;
use super::*;
use a22x_admission_native::FileId;
use dbus::arg::Variant;
use dbus::{Message, MessageType, Path};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

#[allow(dead_code)]
#[path = "../../admission-native/tests/support/mod.rs"]
mod reference;

const DRIVER: &str = "org.freedesktop.DBus";
const PATH: &str = "/org/freedesktop/DBus";
const MM: &str = "org.freedesktop.ModemManager1";
const OFONO: &str = "org.ofono";
const SYSTEMD: &str = "org.freedesktop.systemd1";
const MANAGER: &str = ":1.0";
const ME: &str = ":1.42";
const UNIT: &str = "/org/freedesktop/systemd1/unit/dbus_2eservice";
const ARGV: &[u8] =
    b"/usr/bin/dbus-daemon\0--system\0--address=systemd:\0--systemd-activation\0--nofork\0";
fn binary() -> Node {
    Node {
        id: FileId { dev: 3, ino: 4 },
        uid: 0,
        mode: libc::S_IFREG | 0o755,
        links: 1,
        size: 12345,
        stamp: 456,
    }
}

#[derive(Default)]
struct Fixture {
    serial: Cell<u32>,
    connected: Cell<bool>,
    second: Cell<bool>,
    queue: RefCell<VecDeque<Message>>,
    methods: RefCell<Vec<String>>,
    rules: RefCell<Vec<String>>,
    fault: &'static str,
    after: bool,
    listed: u8,
    identities: Cell<u8>,
}
struct Model(Rc<Fixture>);
impl Model {
    fn new(fault: &'static str, after: bool, listed: u8) -> Self {
        Self(Rc::new(Fixture {
            fault,
            after,
            listed,
            ..Fixture::default()
        }))
    }
    fn capture(&self) -> Result<Snapshot> {
        let (snapshot, proof) = capture(self, |c| {
            assert!(Rc::ptr_eq(&self.0, c));
            assert!(!c.second.replace(true));
            assert_eq!(c.identities.get(), 1);
            assert!(c.queue.borrow().is_empty());
            if c.fails("probe") {
                return Err("probe-rejected");
            }
            if c.fails("loss") {
                c.signal("NameOwnerChanged", MM)
            }
            if c.fails("restart") {
                c.signal("NameOwnerChanged", SYSTEMD)
            }
            if c.fails("change") {
                c.signal("ActivatableServicesChanged", "")
            }
            if c.fails("duplicate-acquired") {
                c.signal("NameAcquired", ME)
            }
            Ok(99u32)
        })?;
        assert_eq!(proof, 99);
        assert!(self.0.queue.borrow().is_empty());
        Ok(snapshot)
    }
}
impl Host for Model {
    type Link = Rc<Fixture>;
    fn socket(&self) -> Result<Node> {
        let mut s = Node {
            mode: libc::S_IFSOCK | 0o666,
            ..binary()
        };
        match self.0.fault() {
            "socket-owner" => s.uid = 10,
            "socket-type" => s.mode = libc::S_IFLNK | 0o777,
            "socket-link" => s.links = 2,
            "socket-replaced" => s.id.ino += 1,
            "missing" => return Err(BAD),
            _ => (),
        }
        Ok(s)
    }
    fn connect(&self) -> Result<Self::Link> {
        assert!(!self.0.connected.replace(true));
        need(!self.0.fails("connect"), BAD)?;
        Ok(self.0.clone())
    }
    fn process(&self, pid: u32) -> Result<Process> {
        assert_eq!(pid, 20);
        let mut p = Process {
            pid_dir: FileId { dev: 1, ino: 2 },
            exe: binary().id,
            binary: binary(),
            argv: ARGV.to_vec(),
            parent: 1,
            broker: false,
        };
        match self.0.fault() {
            "process-replaced" => p.pid_dir.ino += 1,
            "process-missing" => p.pid_dir.ino = 0,
            "exe" => p.exe.ino += 1,
            "exe-dev" => p.exe.dev += 1,
            "owner" => p.binary.uid = 11,
            "writable" => p.binary.mode |= 0o020,
            "suid" => p.binary.mode |= 0o4000,
            "symlink" => p.binary.mode = libc::S_IFLNK | 0o777,
            "mode" => p.binary.mode &= !0o111,
            "links" => p.binary.links = 2,
            "empty" => p.binary.size = 0,
            "stamp" => p.binary.stamp = 0,
            "binary-replaced" => {
                p.binary.id.ino += 1;
                p.exe = p.binary.id
            }
            "binary-size" => p.binary.size += 1,
            "binary-time" => p.binary.stamp += 1,
            "args-changed" => p.argv.extend_from_slice(b"--nopidfile\0"),
            "too-long" => p.argv.resize(1025, 0),
            "eof" => {
                p.argv.pop();
            }
            "duplicate" => p.argv.extend_from_slice(b"--system\0"),
            "session" => p.argv.extend_from_slice(b"--session\0"),
            "program" => p.argv[0] = b'!',
            "arg-missing" => p.argv.truncate(30),
            "denied" => return Err(BAD),
            _ => (),
        }
        Ok(p)
    }
}
impl Fixture {
    fn fault(&self) -> &'static str {
        if self.after == self.second.get() {
            self.fault
        } else {
            ""
        }
    }
    fn fails(&self, f: &str) -> bool {
        self.fault() == f
    }
    fn signal(&self, member: &str, arg: &str) {
        let mut m = Message::new_signal(PATH, DRIVER, member).unwrap();
        m.set_sender(Some(DRIVER.into()));
        if member == "NameAcquired" {
            m.set_destination(Some(ME.into()))
        }
        self.queue
            .borrow_mut()
            .push_back(if member == "NameOwnerChanged" {
                m.append3(arg, ":1.6", ":1.7")
            } else {
                m.append1(arg)
            })
    }
    fn driver(&self, m: &Message, member: &str, r: Message) -> Message {
        assert_eq!(m.interface().as_deref(), Some(DRIVER));
        assert_eq!(m.path().as_deref(), Some(PATH));
        let arg = m.read1::<&str>().ok();
        match member {
            "Hello" => {
                assert_eq!(self.serial.get(), 1);
                assert!(arg.is_none());
                if !self.fails("no-acquired") && !self.fails("deferred-acquired") {
                    self.signal(
                        "NameAcquired",
                        if self.fails("wrong-acquired") {
                            ":1.222"
                        } else {
                            ME
                        },
                    );
                }
                r.append1(ME)
            }
            "AddMatch" => {
                if self.fails("deferred-acquired") && self.rules.borrow().is_empty() {
                    self.signal("NameAcquired", ME)
                }
                self.rules.borrow_mut().push(arg.unwrap().into());
                if self.fails("bad-match") {
                    r.append1(false)
                } else {
                    r
                }
            }
            "GetId" => {
                if self.fails("early-loss") {
                    self.signal("NameOwnerChanged", OFONO)
                }
                r.append1(match self.fault() {
                    "short-id" => "f",
                    "zero-id" => "00000000000000000000000000000000",
                    "new-id" => "cccccccccccccccccccccccccccccccc",
                    _ => "0123456789abcdef0123456789abcdef",
                })
            }
            "GetConnectionUnixProcessID" => match arg.unwrap() {
                DRIVER => r.append1(if self.fails("bad-daemon") {
                    1u32
                } else {
                    20u32
                }),
                MANAGER | ":1.7" => r.append1(if self.fails("wrong-pid") { 9u32 } else { 1u32 }),
                _ => panic!(),
            },
            "GetNameOwner" => {
                assert_eq!(arg, Some(SYSTEMD));
                self.identities.set(self.identities.get() + 1);
                r.append1(match self.fault() {
                    "bad-name" => ":1.00",
                    "self" => ME,
                    "not-unique" => SYSTEMD,
                    "changed-name" => ":1.7",
                    _ => MANAGER,
                })
            }
            "GetConnectionUnixUser" => {
                assert!(matches!(arg, Some(MANAGER | ":1.7")));
                r.append1(if self.fails("wrong-uid") {
                    1000u32
                } else {
                    0u32
                })
            }
            "NameHasOwner" => r.append1(match arg.unwrap() {
                MM => self.fails("busy-mm"),
                OFONO => self.fails("busy-ofono"),
                SYSTEMD => {
                    // Absent on the first question in the late-join case.
                    let asked = self
                        .methods
                        .borrow()
                        .iter()
                        .filter(|m| *m == "NameHasOwner")
                        .count();
                    !(self.fails("late-systemd") && asked == 1)
                }
                _ => panic!(),
            }),
            "ListActivatableNames" => {
                let mut names = vec!["org.unrelated"];
                if self.listed & 1 != 0 || self.fails("mm-list-change") {
                    names.push(MM)
                }
                if self.listed & 2 != 0 || self.fails("ofono-list-change") {
                    names.push(OFONO)
                }
                if self.fails("duplicate-list") {
                    names.extend([MM, MM])
                }
                r.append1(names)
            }
            _ => panic!("unexpected driver call"),
        }
    }
    fn manager(&self, m: &Message, member: &str, r: Message) -> Message {
        assert_eq!(self.identities.get(), if self.second.get() { 2 } else { 1 });
        if member == "GetUnit" {
            assert_eq!(m.path().as_deref(), Some("/org/freedesktop/systemd1"));
            assert_eq!(
                m.interface().as_deref(),
                Some("org.freedesktop.systemd1.Manager")
            );
            assert_eq!(m.read1::<&str>().unwrap(), "dbus.service");
            return r.append1(
                Path::new(if self.fails("unit-path") {
                    "/other"
                } else {
                    UNIT
                })
                .unwrap(),
            );
        }
        assert_eq!(member, "Get");
        assert_eq!(m.path().as_deref(), Some(UNIT));
        assert_eq!(
            m.interface().as_deref(),
            Some("org.freedesktop.DBus.Properties")
        );
        let (iface, key) = m.read2::<&str, &str>().unwrap();
        assert_eq!(
            iface,
            if matches!(key, "MainPID" | "Type") {
                "org.freedesktop.systemd1.Service"
            } else {
                "org.freedesktop.systemd1.Unit"
            }
        );
        let invalid = self.fails(key);
        match key {
            "Id" => r.append1(Variant(if invalid {
                "other.service"
            } else {
                "dbus.service"
            })),
            "LoadState" => r.append1(Variant(if invalid { "masked" } else { "loaded" })),
            "ActiveState" => r.append1(Variant(if invalid { "activating" } else { "active" })),
            "MainPID" => r.append1(Variant(if invalid { 21u32 } else { 20u32 })),
            "Type" => r.append1(Variant(if invalid { "simple" } else { "notify" })),
            "FragmentPath" => r.append1(Variant(if invalid {
                "/elsewhere"
            } else {
                "/usr/lib/systemd/system/dbus.service"
            })),
            "DropInPaths" if self.fails("bad-array") => r.append1(Variant(Vec::<u32>::new())),
            "DropInPaths" if self.fails("bare-array") => r.append1(Vec::<String>::new()),
            "DropInPaths" => r.append1(Variant(if invalid { vec!["/other"] } else { vec![] })),
            _ => panic!(),
        }
    }
}
impl Wire for Rc<Fixture> {
    fn send(&self, mut m: Message) -> Result<u32> {
        assert!(!m.get_auto_start());
        assert!(!m.get_no_reply());
        assert_eq!(m.msg_type(), MessageType::MethodCall);
        assert!(self.queue.borrow().is_empty());
        let serial = self.serial.get() + 1;
        self.serial.set(serial);
        m.set_serial(if self.fails("serial") {
            serial + 1
        } else {
            serial
        });
        let dest = m.destination().unwrap().to_string();
        let method = m.member().unwrap().to_string();
        self.methods.borrow_mut().push(method.clone());
        let mut r = m.method_return();
        r.set_sender(Some(
            if self.fails("sender") {
                ":1.999"
            } else {
                &dest
            }
            .into(),
        ));
        r.set_destination(Some(
            if self.fails("destination") {
                ":1.888"
            } else {
                ME
            }
            .into(),
        ));
        let mut r = match dest.as_str() {
            DRIVER => self.driver(&m, &method, r),
            MANAGER => self.manager(&m, &method, r),
            _ => panic!("unverified destination"),
        };
        if self.fails("trailing") {
            r = r.append1(true)
        }
        self.queue.borrow_mut().push_back(r);
        Ok(serial)
    }
    fn receive(&self, timeout: Duration) -> Result<Option<Message>> {
        assert!(timeout <= Duration::from_millis(1500));
        if self.fails("disconnect") {
            return Err(BAD);
        }
        Ok(self.queue.borrow_mut().pop_front())
    }
}
#[test]
fn same_r1_digests_before_selection_and_launch() {
    let m = Model::new("", false, 0);
    let s = m.capture().unwrap();
    assert_eq!(s.bus(), reference::host().bus);
    assert_eq!(s.mm_owner(), Name::Free);
    assert_eq!(s.ofono_owner(), Name::Free);
    for launching in [false, true] {
        let mut h = reference::r1(launching);
        if !launching {
            h.store.condition_result = None;
            h.store.conditions = &[];
        }
        let decide = |h: a22x_admission_native::R1Host<'_>| {
            if launching {
                h.native_start(40, reference::PIN, reference::OTHER)
            } else {
                h.before_selection(reference::PIN, reference::OTHER)
            }
        };
        let expected = decide(h).unwrap();
        h.bus = s.bus();
        h.mm_owner = s.mm_owner();
        h.ofono_owner = s.ofono_owner();
        h.stock.manager_activatable = Some(s.manager_activatable());
        h.stock.adapter_activatable = Some(s.adapter_activatable());
        assert_eq!(decide(h), Ok(expected));
        println!("R1\tlaunch={launching}\t{expected:02x?}");
    }
    assert_eq!(m.0.identities.get(), 2);
    let methods = m.0.methods.borrow();
    for (key, n) in [
        ("Hello", 1),
        ("GetId", 4),
        ("AddMatch", 4),
        ("NameHasOwner", 5),
        ("GetNameOwner", 2),
        ("GetUnit", 2),
        ("Get", 14),
        ("GetConnectionUnixProcessID", 4),
        ("GetConnectionUnixUser", 2),
        ("ListActivatableNames", 2),
    ] {
        assert_eq!(methods.iter().filter(|s| s.as_str() == key).count(), n);
    }
    let rules = m.0.rules.borrow();
    for (i, key) in [SYSTEMD, MM, OFONO].iter().enumerate() {
        assert_eq!(rules[i],format!("type='signal',sender='{DRIVER}',interface='{DRIVER}',path='{PATH}',member='NameOwnerChanged',arg0='{key}'"));
    }
    assert!(rules[3].ends_with("member='ActivatableServicesChanged'"));
}

#[test]
fn activatable_names_independent_of_ownership() {
    for bits in 0..4 {
        let s = Model::new("", false, bits).capture().unwrap();
        assert_eq!(s.manager_activatable(), bits & 1 != 0);
        assert_eq!(s.adapter_activatable(), bits & 2 != 0);
        assert_eq!(s.mm_owner(), Name::Free);
        assert_eq!(s.ofono_owner(), Name::Free);
    }
}

#[test]
fn owner_can_appear_and_disappear_between_two_valid_free_snapshots() {
    let first = Model::new("", false, 1).capture().unwrap();
    let second = Model::new("", false, 1).capture().unwrap();
    assert_eq!(first.bus(), second.bus());
    for name in [MM, OFONO] {
        let host = Model::new("", false, 1);
        let watch = Watch::begin(&host)
            .unwrap()
            .confirm(&host, Some(first.bus()))
            .unwrap();
        // The channel is not read during staging or a suspend. Both
        // independent endpoint checks would still return Free after wake.
        for (old, new) in [("", ":1.31"), (":1.31", "")] {
            let mut event = Message::new_signal(PATH, DRIVER, "NameOwnerChanged").unwrap();
            event.set_sender(Some(DRIVER.into()));
            host.0
                .queue
                .borrow_mut()
                .push_back(event.append3(name, old, new));
        }
        let serial = host.0.serial.get();
        assert_eq!(
            watch.confirm(&host, Some(second.bus())).err(),
            Some(CHANGED)
        );
        assert_eq!(host.0.serial.get(), serial);
        assert_eq!(host.0.queue.borrow().len(), 1);
    }
}

#[test]
fn selection_watch_rejects_late_loss_different_bus_or_stale_captures() {
    let reference = Model::new("", false, 1).capture().unwrap();
    for problem in [
        "",
        "busy-mm",
        "busy-ofono",
        "socket-replaced",
        "new-id",
        "changed-name",
        "disconnect",
        "early-loss",
        "ofono-list-change",
    ] {
        let host = Model::new(problem, true, 1);
        let watch = Watch::begin(&host)
            .unwrap()
            .confirm(&host, Some(reference.bus()))
            .unwrap()
            .confirm(&host, Some(reference.bus()))
            .unwrap();
        host.0.second.set(true);
        assert_eq!(
            watch.confirm(&host, None).is_ok(),
            problem.is_empty(),
            "{problem}"
        );
        assert_eq!(
            host.0
                .methods
                .borrow()
                .iter()
                .filter(|s| *s == "Hello")
                .count(),
            1
        );
        assert_eq!(host.0.rules.borrow().len(), 4);
    }
    for mut_bus in 0..4 {
        let host = Model::new("", false, 1);
        let watch = Watch::begin(&host).unwrap();
        let mut bus = reference.bus();
        match mut_bus {
            0 => bus.id = "cccccccccccccccccccccccccccccccc",
            1 => bus.daemon_pid += 1,
            2 => bus.systemd[0].name = ":1.9",
            _ => bus.systemd[1].pid += 1,
        }
        assert_eq!(watch.confirm(&host, Some(bus)).err(), Some(CHANGED));
    }
}

fn rejected(f: &'static str, after: bool) -> &'static str {
    let m = Model::new(f, after, 0);
    let err = m
        .capture()
        .err()
        .unwrap_or_else(|| panic!("accepted {f} at after={after}"));
    assert_eq!(m.0.second.get(), after, "{f}");
    println!("DENIED\t{after}\t{f}\t{err}");
    err
}

#[test]
fn no_contact_with_occupied_providers() {
    for after in [false, true] {
        for fault in ["busy-mm", "busy-ofono"] {
            let m = Model::new(fault, after, 3);
            assert_eq!(m.capture().err(), Some(BUSY));
            assert_eq!(m.0.second.get(), after);
            if !after {
                assert!(!m.0.methods.borrow().iter().any(|k| k == "GetUnit"))
            }
        }
    }
}

#[test]
fn systemd_may_take_its_name_a_moment_after_the_bus_starts() {
    let m = Model::new("late-systemd", false, 0);
    assert!(m.capture().is_ok());
    let asked = m.0.methods.borrow();
    assert_eq!(asked.iter().filter(|k| *k == "NameHasOwner").count(), 6);
}

#[test]
fn reject_transport_and_identity_failures() {
    for fault in ["socket-owner", "socket-type", "socket-link", "missing"] {
        let m = Model::new(fault, false, 0);
        assert_eq!(m.capture().err(), Some(BAD));
        assert!(!m.0.connected.get());
    }
    for fault in ["connect", "no-acquired", "wrong-acquired", "bad-match"] {
        rejected(fault, false);
    }
    for after in [false, true] {
        for fault in [
            "zero-id",
            "short-id",
            "bad-daemon",
            "duplicate-list",
            "bad-name",
            "not-unique",
            "self",
            "wrong-pid",
            "wrong-uid",
            "sender",
            "trailing",
            "destination",
            "serial",
            "disconnect",
            "unit-path",
            "Id",
            "LoadState",
            "ActiveState",
            "Type",
            "MainPID",
            "FragmentPath",
            "DropInPaths",
            "bare-array",
            "bad-array",
            "early-loss",
        ] {
            rejected(fault, after);
        }
    }
}

#[test]
fn no_publication_after_probe_failure_or_owner_loss() {
    assert_eq!(rejected("probe", true), "probe-rejected");
    for change in [
        "loss",
        "restart",
        "change",
        "duplicate-acquired",
        "socket-replaced",
        "changed-name",
        "new-id",
        "mm-list-change",
        "ofono-list-change",
        "binary-replaced",
        "process-replaced",
        "binary-time",
        "binary-size",
        "args-changed",
    ] {
        assert_eq!(
            rejected(change, true),
            if change == "changed-name" {
                MANAGER_CHANGE
            } else {
                CHANGED
            }
        );
    }
}
#[test]
fn require_trusted_executable_and_exact_arguments_both_times() {
    for after in [false, true] {
        for fault in [
            "process-missing",
            "exe",
            "exe-dev",
            "owner",
            "writable",
            "suid",
            "symlink",
            "mode",
            "links",
            "empty",
            "stamp",
            "too-long",
            "eof",
            "duplicate",
            "session",
            "program",
            "arg-missing",
            "denied",
        ] {
            assert_eq!(rejected(fault, after), BAD);
        }
    }
}

#[test]
fn verify_identity_before_both_manager_transactions() {
    for second in [false, true] {
        for fault in [
            "busy-mm",
            "busy-ofono",
            "wrong-uid",
            "wrong-pid",
            "not-unique",
            "bad-daemon",
            "short-id",
        ] {
            let model = Model::new(fault, second, 0);
            assert!(model.capture().is_err());
            assert_eq!(
                model
                    .0
                    .methods
                    .borrow()
                    .iter()
                    .filter(|s| s.as_str() == "GetUnit")
                    .count(),
                usize::from(second)
            );
        }
    }
    for fault in ["changed-name", "new-id", "socket-replaced"] {
        let model = Model::new(fault, true, 0);
        assert!(model.capture().is_err());
        assert_eq!(
            model
                .0
                .methods
                .borrow()
                .iter()
                .filter(|s| s.as_str() == "GetUnit")
                .count(),
            1
        );
    }
    let s = Model::new("deferred-acquired", false, 0).capture().unwrap();
    assert_eq!(s.bus(), reference::host().bus);
}

#[test]
fn a_listed_name_alone_does_not_authorize_activation() {
    use a22x_admission_native::{Activation, FileState, DEBIAN_FILE, DEBIAN_MM};
    for bits in 0..4 {
        let s = Model::new("", false, bits).capture().unwrap();
        let mut h = reference::r1(false);
        h.bus = s.bus();
        h.mm_owner = s.mm_owner();
        h.ofono_owner = s.ofono_owner();
        h.store.condition_result = None;
        h.store.conditions = &[];
        h.stock.manager_activatable = Some(s.manager_activatable());
        h.stock.adapter_activatable = Some(s.adapter_activatable());
        let absent = h.before_selection(reference::PIN, reference::OTHER);
        assert_eq!(absent.is_ok(), bits == 0);
        h.stock.manager_descriptor = Activation::Single {
            path: DEBIAN_FILE,
            sha256: DEBIAN_MM,
        };
        assert!(h
            .before_selection(reference::PIN, reference::OTHER)
            .is_err());
        let mask = "/etc/systemd/system/ModemManager.service";
        h.stock.manager.file = FileState::Masked(mask);
        h.stock.manager.fragment = mask;
        h.stock.manager.load = "masked";
        let vetted = h.before_selection(reference::PIN, reference::OTHER);
        assert_eq!(vetted.is_ok(), bits == 1);
        println!("ACTIVATION\t{bits}\t{:?}\t{:?}", absent.err(), vetted.err());
    }
}

#[test]
fn launcher_arguments_allow_order_and_optional_flags_only() {
    for tail in [
        "--address=systemd:\0--systemd-activation\0--system\0",
        "--system\0--nofork\0--syslog-only\0--nopidfile\0--address=systemd:\0--systemd-activation\0"
    ]{
        let mut p=Model::new("",false,0).process(20).unwrap();
        p.argv=format!("/usr/bin/dbus-daemon\0{tail}").into_bytes();
        p.verify().unwrap();
        p.argv.push(0);
        assert_eq!(p.verify(),Err(BAD));
    }
}
