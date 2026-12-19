//! Same Rust client and typed assertions for each pinned D18 implementation
//! and the native service. Each runs on a separate, disposable private bus.
//! The existing reference provider substitutes a command sink and card witnesses.
use super::*;
#[path = "dialogs.rs"]
mod dialogs;
#[path = "generation.rs"]
mod generation;
#[path = "lifecycle.rs"]
mod lifecycle;
#[path = "publication.rs"]
mod publication;
use dbus::arg::{AppendAll, RefArg};
use dbus::blocking::stdintf::org_freedesktop_dbus::ReleaseNameReply;
use std::collections::{BTreeMap, HashMap};

type Obj = ObjectPath<'static>;
type Input = Vec<Variant<Box<dyn RefArg>>>;
type Lines = HashMap<Obj, (Obj, u32, u64, u32)>;
type Children = HashMap<Obj, (u32, u64, bool)>;
type Snapshot = (u32, Lines, Children);
type Trace = BTreeMap<String, String>;

const OWNER: &str = "org.ofono";
const ACTIONS: &str = "org.a22x.ProviderFixture.Actions";
const ORIGINAL: &str = "040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9";
const FIRST: &str = "9e1b2d009283456bd50120ca92bb722af12aef0479e0a1335ecf2d52ee29a1a9";
const SECOND: &str = "ca73792460b2c53162e54f474e03b60cf665c613c69a3c54f783ed99c6b84e20";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Provider {
    Native,
    Baseline,
    Roll29,
    D18,
}
impl Provider {
    fn launch(self, lab: &Lab, address: &str) -> Process {
        if self == Provider::Native {
            return lab.manager();
        }
        let here = env::current_dir().unwrap();
        let native = if here.ends_with("mm-daemon") {
            here.parent().unwrap()
        } else {
            &here
        };
        let (commit, digest) = match self {
            Provider::Native => unreachable!(),
            Provider::Baseline => ("17a5639100a1e45840d5b123717a8368f648749d", ORIGINAL),
            Provider::Roll29 => ("f4756e5a9f1e492a5a9d9dd25ead07b2722262f4", FIRST),
            Provider::D18 => ("56f2d2420153df16995ed6b85cad65617f8b5cf5", SECOND),
        };
        // This is the unchanged bundled reference program, not a system
        // daemon. Verify its tree using the provider's pinned Source checks.
        let mut reference = Command::new("/usr/bin/python3");
        reference
            .env_clear()
            .env("PATH", "/usr/bin")
            .env("HOME", "/tmp")
            .env("LC_ALL", "C.UTF-8")
            .env("DBUS_SYSTEM_BUS_ADDRESS", address)
            .env("DBUS_SESSION_BUS_ADDRESS", address)
            .arg("-B")
            .arg(native.join("tests/authority_provider.py"));
        // A sandbox can mount just the five pinned files for each version
        // without granting the reference process access to a Git repository.
        if let Some(trees) = env::var_os("A22X_MM_REFERENCE_TREES") {
            reference
                .arg("--tree")
                .arg(PathBuf::from(trees).join(commit));
        } else {
            reference.arg("--commit").arg(commit);
        }
        let mut process = Process::launch(
            reference
                .arg("--daemon-sha256")
                .arg(digest)
                .arg("--private-socket")
                .arg(lab.0.join("bus")),
        );
        assert_eq!(process.line(), "READY");
        process
    }
}

struct Endpoint {
    kind: Provider,
    bus: Connection,
    observer: Connection,
    peer: UnixDatagram,
    _owner: Process,
    _daemon: Process,
    lab: Lab,
    unique: String,
    trace: Trace,
}

fn modem(slot: u8) -> Obj {
    ObjectPath::from(format!("{ROOT}/Modem/{}", slot - 1))
}

fn snapshot(bus: &Connection) -> Snapshot {
    bus.with_proxy(MM, ROOT, TIMEOUT)
        .method_call(EXT, "GetSnapshot", ())
        .unwrap()
}

fn claim(bus: &Connection) {
    assert_eq!(
        bus.request_name(OWNER, false, false, true).unwrap(),
        RequestNameReply::PrimaryOwner
    );
}

fn release(bus: &Connection) {
    assert_eq!(bus.release_name(OWNER).unwrap(), ReleaseNameReply::Released);
}

fn text_input(text: &str) -> Input {
    vec![Variant(Box::new(text.to_owned()))]
}

fn draft(method: &str) -> Input {
    let mut fields = PropMap::new();
    fields.insert(
        "number".to_string(),
        Variant(Box::new("00000001".to_string())),
    );
    if method == "Create" {
        fields.insert(
            "text".to_string(),
            Variant(Box::new("synthetic".to_string())),
        );
    }
    vec![Variant(Box::new(fields))]
}

fn error(e: dbus::Error) -> String {
    e.name()
        .unwrap()
        .strip_prefix("org.freedesktop.ModemManager1.Error.Core.")
        .unwrap_or_else(|| panic!("unexpected D-Bus error {:?}", e.name()))
        .to_string()
}

fn invoke(
    bus: &Connection,
    slot: u8,
    generation: u64,
    target: &Obj,
    method: &str,
    args: Input,
) -> Result<Vec<Variant<Obj>>, String> {
    let out: Result<(Vec<Variant<Obj>>,), _> = bus.with_proxy(MM, ROOT, TIMEOUT).method_call(
        EXT,
        "Invoke",
        (modem(slot), generation, target, method, args),
    );
    out.map(|r| r.0).map_err(error)
}

impl Endpoint {
    fn new(kind: Provider) -> Self {
        let lab = Lab::new();
        let (daemon, bus) = lab.bus();
        let address = format!("unix:path={}/bus", lab.0.display());
        let observer = Connection::new_address(&address).unwrap();
        assert_ne!(observer.unique_name(), bus.unique_name());
        let channel = lab.0.join("peer.sock");
        let peer = UnixDatagram::bind(&channel).unwrap();
        fs::set_permissions(&channel, fs::Permissions::from_mode(0o600)).unwrap();
        peer.set_read_timeout(Some(TIMEOUT)).unwrap();
        let owner = kind.launch(&lab, &address);
        let (unique,): (String,) = observer
            .with_proxy("org.freedesktop.DBus", "/org/freedesktop/DBus", TIMEOUT)
            .method_call("org.freedesktop.DBus", "GetNameOwner", (MM,))
            .unwrap();
        assert!(unique.starts_with(':'));
        let mut endpoint = Self {
            kind,
            bus,
            observer,
            peer,
            _owner: owner,
            _daemon: daemon,
            lab,
            unique,
            trace: Trace::new(),
        };
        let snap = snapshot(&endpoint.observer);
        assert_eq!(snap, snapshot(&endpoint.bus));
        assert_eq!((snap.0, snap.1.len(), snap.2.len()), (1, 2, 0));
        for slot in [1, 2] {
            let (sim, physical, generation, flags) = &snap.1[&modem(slot)];
            assert_eq!(sim.to_string(), format!("{ROOT}/SIM/{}", slot - 1));
            endpoint.record(
                &format!("initial-{slot}"),
                (*physical, *generation, *flags),
                (u32::from(slot), 1, 71),
            );
        }
        claim(&endpoint.bus);
        endpoint
    }
    fn record<T: std::fmt::Debug + Eq>(&mut self, key: &str, actual: T, expected: T) {
        assert_eq!(actual, expected, "{:?}/{key}", self.kind);
        assert!(self
            .trace
            .insert(key.to_owned(), format!("{actual:?}"))
            .is_none());
    }
    fn control(&self, method: &str, args: impl AppendAll) {
        assert_ne!(self.kind, Provider::Native);
        self.observer
            .with_proxy(MM, ROOT, TIMEOUT)
            .method_call::<(), _, _, _>(ACTIONS, method, args)
            .unwrap();
    }
    fn create(&mut self, slot: u8, generation: u64, method: &str) -> Obj {
        let mut paths = invoke(
            &self.bus,
            slot,
            generation,
            &modem(slot),
            method,
            draft(method),
        )
        .unwrap();
        assert_eq!(paths.len(), 1);
        let path = paths.pop().unwrap().0;
        let family = if method == "Create" { "SMS" } else { "Call" };
        assert!(path.starts_with(&format!("{ROOT}/{family}/")));
        let snap = snapshot(&self.observer);
        self.record(
            &format!("created-{slot}-{method}-{generation}"),
            snap.2[&path],
            (u32::from(slot), generation, false),
        );
        path
    }
    fn send(&self, slot: u8, target: &Obj, method: &str, args: Input) -> u32 {
        let mut request = Message::new_method_call(MM, ROOT, EXT, "Invoke").unwrap();
        request.append_all((modem(slot), 1u64, target, method, args));
        let serial = self.bus.send(request).unwrap();
        self.bus.channel().flush();
        serial
    }
    fn awaiting(&self, serial: u32) {
        self.bus.channel().read_write(Some(Duration::ZERO)).unwrap();
        while let Some(m) = self.bus.channel().pop_message() {
            assert_ne!(m.get_reply_serial(), Some(serial), "premature completion");
        }
    }
    fn response(&self, serial: u32) -> Result<Vec<Variant<String>>, String> {
        let end = Instant::now() + TIMEOUT;
        loop {
            let time = end.checked_duration_since(Instant::now()).expect("timeout");
            let mut answer = self
                .bus
                .channel()
                .blocking_pop_message(time)
                .unwrap()
                .expect("no reply");
            if answer.get_reply_serial() != Some(serial) {
                continue;
            }
            assert_eq!(answer.sender().unwrap().to_string(), self.unique);
            assert_eq!(
                answer.destination().unwrap().to_string(),
                self.bus.unique_name().to_string()
            );
            answer.as_result().map_err(error)?;
            return Ok(answer.read1().unwrap());
        }
    }
    fn terminate(self) -> Trace {
        let _ = snapshot(&self.observer);
        self.peer.set_nonblocking(true).unwrap();
        assert_eq!(
            self.peer.recv(&mut [0u8; 1025]).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert!(self.lab.markers().is_empty(), "unsettled lab operation");
        self.trace
    }
}

fn admission(kind: Provider, slot: u8) -> Trace {
    let mut e = Endpoint::new(kind);
    let sibling = 3 - slot;
    let parent = modem(slot);
    e.record(
        "reader-refused",
        invoke(&e.observer, slot, 1, &parent, "Create", draft("Create")).unwrap_err(),
        "Unauthorized".to_string(),
    );
    for (name, generation, target, method, args, wanted) in [
        ("unknown", 1, &parent, "Delete", vec![], "Unsupported"),
        ("stale", 0, &parent, "Cancel", vec![], "WrongState"),
        (
            "future",
            2,
            &parent,
            "CreateCall",
            draft("CreateCall"),
            "WrongState",
        ),
        ("extra", 1, &parent, "Cancel", text_input(""), "InvalidArgs"),
        (
            "wrong-type",
            1,
            &parent,
            "Create",
            text_input(""),
            "InvalidArgs",
        ),
        ("no-ussd", 1, &parent, "Cancel", vec![], "WrongState"),
        (
            "other-line",
            1,
            &modem(sibling),
            "Cancel",
            vec![],
            "InvalidArgs",
        ),
        (
            "missing",
            1,
            &ObjectPath::from(format!("{ROOT}/Call/999")),
            "Start",
            vec![],
            "NotFound",
        ),
    ] {
        let result = invoke(&e.bus, slot, generation, target, method, args);
        e.record(name, result.unwrap_err(), wanted.to_string());
    }
    let sms = e.create(slot, 1, "Create");
    let call = e.create(slot, 1, "CreateCall");
    let neighbor = e.create(sibling, 1, "Create");
    for (name, owner, path, method, wanted) in [
        ("wrong-voice", slot, &sms, "Start", "InvalidArgs"),
        ("wrong-sms", slot, &call, "Send", "InvalidArgs"),
        ("foreign-sms", sibling, &sms, "Send", "WrongState"),
        ("foreign-call", sibling, &call, "Start", "WrongState"),
    ] {
        e.record(
            name,
            invoke(&e.bus, owner, 1, path, method, vec![]).unwrap_err(),
            wanted.to_string(),
        );
    }
    release(&e.bus);
    claim(&e.observer);
    e.record(
        "retired-adapter",
        invoke(&e.bus, slot, 1, &sms, "Send", vec![]).unwrap_err(),
        "Unauthorized".to_string(),
    );
    e.record(
        "new-adapter",
        invoke(&e.observer, slot, 1, &parent, "Cancel", vec![]).unwrap_err(),
        "WrongState".to_string(),
    );
    release(&e.observer);
    claim(&e.bus);
    if kind == Provider::Native {
        let (node, value) = if slot == 1 {
            ("sim-card-status","SIM1 READY events=3 latest=INIT_COMPLETE query=READY\nSIM2 NO_REPORT events=0 latest=NO_REPORT query=NOT_SENT\n")
        } else {
            ("sim2_v2","version=2 run_ns=41333789012 channel=195 boundary=17 card_event=17 cs_event=18 ps_event=19 epoch=6 events=19 status=READY cs=6 ps=6 cs_act=33 ps_act=33\n")
        };
        fs::write(e.lab.0.join("n084").join(node), value).unwrap();
    } else {
        e.control("Plan", ("before-invoke",));
    }
    e.record(
        "old-child-on-old-owner",
        invoke(&e.bus, slot, 1, &sms, "Send", vec![]).unwrap_err(),
        "WrongState".to_string(),
    );
    let snap = snapshot(&e.bus);
    e.record("direct-generation", snap.1[&parent].2, 2);
    e.record(
        "neighbor-preserved",
        snap.2[&neighbor],
        (u32::from(sibling), 1, false),
    );
    e.record(
        "old-children-withdrawn",
        snap.2.contains_key(&sms) || snap.2.contains_key(&call),
        false,
    );
    let new = e.create(slot, 2, "Create");
    e.record("protected-path", sms != new, true);
    e.terminate()
}

fn sms(kind: Provider, slot: u8, accept: bool) -> Trace {
    let mut e = Endpoint::new(kind);
    let path = e.create(slot, 1, "Create");
    let serial = e.send(slot, &path, "Send", vec![]);
    let receipt = if kind == Provider::Native {
        let (path, body, _) = receive(&e.peer, &e.lab.0, slot, 4);
        e.peer.send_to(&body, path).unwrap();
        Some(receive(&e.peer, &e.lab.0, slot, 5))
    } else {
        None
    };
    let snap = snapshot(&e.bus);
    e.record("busy-child", snap.2[&path], (u32::from(slot), 1, true));
    e.record("busy-line", snap.1[&modem(slot)].3, 87);
    e.record("other-line", snap.1[&modem(3 - slot)].3, 71);
    e.awaiting(serial);
    // The original Send still owns its one pending serial. A second call
    // on the same connection must get its own refusal, without finishing it.
    let duplicate = e.send(slot, &path, "Send", vec![]);
    assert!(duplicate > serial);
    e.record(
        "same-send-pending",
        e.response(duplicate).unwrap_err(),
        "InProgress".to_string(),
    );
    assert_eq!(snapshot(&e.bus), snap);
    e.awaiting(serial);
    // The outstanding reply still belongs to the original connection.
    // New invocations by that connection must fail once its name is gone.
    release(&e.bus);
    claim(&e.observer);
    e.record(
        "pending-old-owner",
        invoke(&e.bus, slot, 1, &path, "Send", vec![]).unwrap_err(),
        "Unauthorized".to_string(),
    );
    if let Some((path, mut body, _)) = receipt {
        let result = body.len() - 3;
        body[result] = u8::from(!accept);
        e.peer.send_to(&body, path).unwrap();
    } else {
        e.control("Resolve", (if accept { "ok" } else { "negative" },));
    }
    let answer = e.response(serial).map(|a| a.len());
    e.record(
        "single-result",
        answer,
        if accept {
            Ok(0)
        } else {
            Err("Failed".to_string())
        },
    );
    let snap = snapshot(&e.observer);
    e.record("settled-child", snap.2[&path], (u32::from(slot), 1, false));
    e.record("settled-line", snap.1[&modem(slot)].3, 71);
    e.record(
        "same-send-completed",
        invoke(&e.observer, slot, 1, &path, "Send", vec![]).unwrap_err(),
        "WrongState".to_string(),
    );
    e.awaiting(serial);
    e.terminate()
}

#[test]
#[ignore = "run only with the bundled isolated reference owners and private MM"]
fn typed_authority_and_reply() {
    for slot in [1, 2] {
        for action in [
            "admission",
            "positive",
            "negative",
            "outgoing",
            "incoming",
            "respond",
            "cancel",
        ] {
            eprintln!("checking slot={slot} action={action}");
            let run = |kind| match action {
                "admission" => admission(kind, slot),
                "incoming" | "outgoing" => dialogs::call(kind, slot, action == "incoming"),
                "respond" | "cancel" => dialogs::ussd(kind, slot, action == "cancel"),
                _ => sms(kind, slot, action == "positive"),
            };
            let baseline = run(Provider::Baseline);
            let first = run(Provider::Roll29);
            let second = run(Provider::D18);
            let actual = run(Provider::Native);
            assert_eq!(baseline, first);
            assert_eq!(first, second);
            assert_eq!(first, actual);
            for (method, value) in &actual {
                println!("equal\t{slot}\t{action}\t{method}\t{value}");
            }
        }
    }
}
