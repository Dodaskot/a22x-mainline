//! Observe the ordinary MM publication, independently of Authority1.
//! A successful method return alone is not evidence that the peer SIM
//! got the right object list or that the signal named the right modem.
use super::*;
use dbus::MessageType;

const VOICE: &str = "org.freedesktop.ModemManager1.Modem.Voice";
const SMS: &str = "org.freedesktop.ModemManager1.Modem.Messaging";
const PROPS: &str = "org.freedesktop.DBus.Properties";

type Publication = (String, Obj, Obj);

fn listen(e: &Endpoint) -> Connection {
    let bus = Connection::new_address(&format!("unix:path={}/bus", e.lab.0.display())).unwrap();
    for interface in [VOICE, SMS, PROPS] {
        bus.add_match_no_cb(&format!(
            "type='signal',sender='{}',interface='{interface}'",
            e.unique
        ))
        .unwrap();
    }
    bus
}

fn collect(bus: &Connection, e: &Endpoint) -> Vec<Publication> {
    assert_eq!(snapshot(bus), snapshot(&e.bus));
    bus.channel().read_write(Some(Duration::ZERO)).unwrap();
    let mut signals = vec![];
    let mut previous = 0;
    while let Some(m) = bus.channel().pop_message() {
        if m.sender().as_deref() != Some(e.unique.as_str()) {
            continue;
        }
        assert_eq!(m.msg_type(), MessageType::Signal);
        assert!(m.get_serial().unwrap() > previous);
        previous = m.get_serial().unwrap();
        let parent = m.path().unwrap().into_static();
        let (key, path) = match (m.interface().as_deref(), m.member().as_deref()) {
            (Some(VOICE), Some("CallAdded")) => ("CallAdded", m.read1::<Obj>().unwrap()),
            (Some(SMS), Some("Added")) => {
                let (child, incoming): (Obj, bool) = m.read2().unwrap();
                assert!(!incoming);
                ("Added", child)
            }
            (Some(PROPS), Some("PropertiesChanged")) => {
                let (iface, fields, invalid): (String, PropMap, Vec<String>) = m.read3().unwrap();
                let key = match iface.as_str() {
                    VOICE => "Calls",
                    SMS => "Messages",
                    _ => continue,
                };
                assert!(invalid.is_empty());
                assert_eq!(fields.len(), 1);
                let paths = fields[key]
                    .0
                    .as_iter()
                    .unwrap()
                    .map(|p| ObjectPath::from(p.as_str().unwrap().to_string()))
                    .collect::<Vec<Obj>>();
                assert_eq!(paths.len(), 1);
                (key, paths[0].clone())
            }
            _ => panic!("unexpected child signal"),
        };
        signals.push((key.to_owned(), parent, path));
    }
    signals
}

fn exact(e: &Endpoint, slot: u8, path: &Obj, call: bool) {
    let (interface, property, method) = if call {
        (VOICE, "Calls", "ListCalls")
    } else {
        (SMS, "Messages", "List")
    };
    for line in [slot, 3 - slot] {
        let proxy = e.observer.with_proxy(MM, modem(line), TIMEOUT);
        let (listed,): (Vec<Obj>,) = proxy.method_call(interface, method, ()).unwrap();
        let (Variant(paths),): (Variant<Vec<Obj>>,) = proxy
            .method_call(PROPS, "Get", (interface, property))
            .unwrap();
        assert_eq!(listed, paths);
        assert_eq!(paths.len(), usize::from(slot == line));
        if slot == line {
            assert_eq!(paths[0], *path);
        }
    }
}

#[test]
#[ignore = "isolated, synthetic private bus and pinned source tree only"]
fn child_publication_is_exclusive_ordered_and_once() {
    for kind in [Provider::Baseline, Provider::Native] {
        for slot in [1, 2] {
            let mut e = Endpoint::new(kind);
            let watcher = listen(&e);
            let call = e.create(slot, 1, "CreateCall");
            let sms = e.create(3 - slot, 1, "Create");
            let events = collect(&watcher, &e);
            assert_eq!(
                events,
                vec![
                    ("Calls".into(), modem(slot), call.clone()),
                    ("CallAdded".into(), modem(slot), call.clone()),
                    ("Messages".into(), modem(3 - slot), sms.clone()),
                    ("Added".into(), modem(3 - slot), sms.clone()),
                ]
            );
            exact(&e, slot, &call, true);
            exact(&e, 3 - slot, &sms, false);
            assert_eq!(snapshot(&e.observer).2.len(), 2);
            assert!(collect(&watcher, &e).is_empty());
            println!("CHILD|{kind:?}|SIM{slot}=Calls,CallAdded|SIM{}=Messages,Added(false)|lists=properties|extra=0",3-slot);
            e.terminate();
        }
    }
}
