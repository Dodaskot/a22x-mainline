//! Property-only systemd service. Does not provide a start/stop method.
use super::*;
use std::sync::{Arc, Mutex};

const NAME: &str = "org.freedesktop.systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
const PROPS: &str = "org.freedesktop.DBus.Properties";
const NATIVE: &str = "a22x-ofono.service";
const WRITER: &str = "a22x-sms-store.service";
const MODEM: &str = "a22x-modemd.service";
const STOCK_MM: &str = "ModemManager.service";
const BUS_UNIT: &str = "dbus.service";
const UNIT: &str = "/org/freedesktop/systemd1/unit/";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fault {
    #[default]
    None,
    Enabled(&'static str),
    Active(&'static str),
    Native(&'static str),
    Masked,
    Lost,
}

#[derive(Clone, Default)]
pub struct Control(Arc<Mutex<Fault>>);
impl Control {
    pub fn set(&self, fault: Fault) {
        *self.0.lock().unwrap() = fault;
    }
    pub fn assert_alive(&self, bus: &Connection) {
        assert_eq!(owned(bus, NAME), *self.0.lock().unwrap() != Fault::Lost);
    }
}

fn unit(name: &str) -> String {
    format!("{UNIT}{}", name.replace('-', "_2d").replace('.', "_2e"))
}
fn missing(request: &Message, error: &'static str) -> Message {
    dbus::MethodErr::from((error, "unavailable")).to_message(request)
}
fn owned(bus: &Connection, name: &str) -> bool {
    let (present,): (bool,) = daemon(bus)
        .method_call(DBUS, "NameHasOwner", (name,))
        .unwrap();
    present
}
fn process(bus: &Connection, name: &str) -> u32 {
    let (pid,): (u32,) = daemon(bus)
        .method_call(DBUS, "GetConnectionUnixProcessID", (name,))
        .unwrap();
    pid
}
type ExecStart = (
    &'static str,
    Vec<&'static str>,
    bool,
    u64,
    u64,
    u64,
    u64,
    u32,
    i32,
    i32,
);
fn cmd(args: &[&'static str]) -> Vec<ExecStart> {
    vec![(args[0], args.to_vec(), false, 0, 0, 0, 0, 0, 0, 0)]
}
fn serve(bus: &Connection, request: &Message, fault: Fault) -> Message {
    assert!(
        !request.get_auto_start(),
        "manager probes must not request activation"
    );
    assert_eq!(
        request.destination().as_deref(),
        Some(bus.unique_name().as_ref())
    );
    let interface = request.interface().unwrap();
    let method = request.member().unwrap();
    let reply = request.method_return();
    match (&*interface, &*method) {
        (MANAGER, "GetUnitFileState") => {
            let name = request.read1::<String>().unwrap();
            if name == STOCK_MM && fault == Fault::Masked {
                return reply.append1("masked");
            }
            if matches!(fault, Fault::Enabled(n) if n == name) {
                return reply.append1("enabled");
            }
            missing(request, "org.freedesktop.DBus.Error.FileNotFound")
        }
        (MANAGER, "GetUnit") => {
            let name = request.read1::<String>().unwrap();
            if name == NATIVE && fault == Fault::Native("missing") {
                return missing(request, "org.freedesktop.systemd1.NoSuchUnit");
            }
            if matches!(name.as_str(), NATIVE | WRITER | MODEM)
                || (fault == Fault::Masked && matches!(name.as_str(), BUS_UNIT | STOCK_MM))
                || matches!(fault, Fault::Active(n) if n == name)
            {
                reply.append1(Object::from(unit(&name)))
            } else {
                missing(request, "org.freedesktop.systemd1.NoSuchUnit")
            }
        }
        (PROPS, "Get") => {
            let (iface, key) = request.read2::<String, String>().unwrap();
            assert!(matches!(
                iface.as_str(),
                "org.freedesktop.systemd1.Unit" | "org.freedesktop.systemd1.Service"
            ));
            let path = request.path().unwrap();
            let name = [
                MODEM,
                WRITER,
                NATIVE,
                "a22x-ofono-native.service",
                "ofono.service",
                STOCK_MM,
                BUS_UNIT,
                "dbus-org.freedesktop.ModemManager1.service",
            ]
            .into_iter()
            .find(|n| unit(n) == *path)
            .unwrap();
            let fragment = match name {
                STOCK_MM => format!("/etc/systemd/system/{name}"),
                BUS_UNIT => format!("/usr/lib/systemd/system/{name}"),
                _ => format!("/run/systemd/system/{name}"),
            };
            let active = matches!(name, MODEM | BUS_UNIT)
                || (name == NATIVE && owned(bus, OF))
                || fault == Fault::Active(name);
            if name == NATIVE && matches!(fault, Fault::Native(k) if k == key) {
                return match key.as_str() {
                    "MainPID" => reply.append1(Variant(1u32)),
                    "DropInPaths" => reply.append1(Variant(vec!["/other.conf"])),
                    "User" | "Group" => reply.append1(Variant("unknown")),
                    "Type" => reply.append1(Variant("dbus")),
                    "ExecStart" | "ExecStartPost" => reply.append1(Variant(cmd(&["/other"]))),
                    "Restart" => reply.append1(Variant("on-failure")),
                    "FragmentPath" => reply.append1(Variant("/other.service")),
                    "BusName" => reply.append1(Variant(OF)),
                    "ActiveState" => reply.append1(Variant("failed")),
                    _ => panic!("missing negative case for {key}"),
                };
            }
            match key.as_str() {
                "Type" if name == BUS_UNIT => reply.append1(Variant("notify")),
                "Type" => reply.append1(Variant(if name == MODEM { "dbus" } else { "exec" })),
                "Restart" if name == MODEM => reply.append1(Variant("on-failure")),
                "Restart" => reply.append1(Variant("no")),
                "BusName" => reply.append1(Variant(if name == MODEM { MM } else { "" })),
                "User" | "Group" => reply.append1(Variant("root")),
                "MainPID" => {
                    let pid = if !active {
                        0u32
                    } else if name == BUS_UNIT {
                        process(bus, DBUS)
                    } else if name == NATIVE {
                        process(bus, OF)
                    } else if owned(bus, MM) {
                        process(bus, MM)
                    } else {
                        process(bus, &request.sender().unwrap())
                    };
                    reply.append1(Variant(pid))
                }
                "ControlPID" => reply.append1(Variant(0u32)),
                "ActiveState" => reply.append1(Variant(if active { "active" } else { "inactive" })),
                "SubState" => reply.append1(Variant("dead")),
                "Job" => reply.append1(Variant((0u32, Object::from("/")))),
                "LoadState" if name == STOCK_MM && fault == Fault::Masked => {
                    reply.append1(Variant("masked"))
                }
                "LoadState" => reply.append1(Variant("loaded")),
                "ConditionResult" => reply.append1(Variant(false)),
                "Conditions" => reply.append1(Variant(vec![(
                    "ConditionPathExists",
                    false,
                    true,
                    "/run/a22x-selected/mm.inbox.native",
                    -1i32,
                )])),
                "FragmentPath" => reply.append1(Variant(fragment)),
                "DropInPaths" => reply.append1(Variant(if name == MODEM {
                    vec![format!("{fragment}.d/00-a22x-boot-layout.conf")]
                } else {
                    vec![]
                })),
                "ExecStart" if name == MODEM => reply.append1(Variant(cmd(&[LAUNCH]))),
                "ExecStart" => reply.append1(Variant(cmd(&[
                    OWNER,
                    "--service",
                    "--bus-socket",
                    "/run/dbus/system_bus_socket",
                ]))),
                "ExecStartPost" => reply.append1(Variant(cmd(&[READY, "${MAINPID}"]))),
                _ => panic!("invalid service property"),
            }
        }
        _ => panic!("unexpected manager method"),
    }
}

pub fn run(address: &str) -> Control {
    let bus = Connection::new_address(address).unwrap();
    assert_eq!(
        bus.request_name(NAME, false, false, true).unwrap(),
        RequestNameReply::PrimaryOwner
    );
    let control = Control::default();
    let state = control.clone();
    thread::spawn(move || {
        while let Ok(message) = bus
            .channel()
            .blocking_pop_message(Duration::from_millis(50))
        {
            let fault = *state.0.lock().unwrap();
            if fault == Fault::Lost {
                break;
            }
            if let Some(request) = message.filter(|m| m.msg_type() == dbus::MessageType::MethodCall)
            {
                let result = serve(&bus, &request, fault);
                if bus.send(result).is_err() {
                    break;
                }
                bus.channel().flush();
            }
        }
    });
    control
}
