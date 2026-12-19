//! Synthetic Authority1 v1 over a private Unix bus. The same missing
//! binding could mean an absent card, a locked SIM or interrupted evidence.
use super::super::super::quiet;
use super::*;
use dbus::arg::Variant;
use dbus::channel::Sender;
use dbus::{Message, MessageType, Path as BusPath};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MM_NAME: &str = "org.freedesktop.ModemManager1";

struct Model {
    lines: authority::Lines,
    snapshots: u32,
    torn: bool,
    pending: bool,
    end: bool,
}

impl Model {
    fn answer(&mut self, req: Message) -> Message {
        assert!(!req.get_auto_start());
        let reply = req.method_return();
        match req.member().as_deref().unwrap() {
            "GetUnit" => reply.append1(BusPath::from("/fixture/manager")),
            "GetSnapshot" => {
                self.snapshots += 1;
                let mut lines = self.lines.clone();
                if self.torn && self.snapshots % 2 == 0 {
                    lines.retain(|_, (_, slot, _, _)| *slot != 2);
                }
                let mut children = authority::Children::default();
                if self.pending {
                    children.insert("/org/freedesktop/ModemManager1/SMS/7".into(), (1, 1, true));
                }
                reply.append3(1u32, lines, children)
            }
            "Get" => {
                let (_, field) = req.read2::<String, String>().unwrap();
                match field.as_str() {
                    "MainPID" => reply.append1(Variant(std::process::id())),
                    "ActiveState" => reply.append1(Variant("active")),
                    "State" => reply.append1(Variant(1u32)),
                    "Active" => reply.append1(Variant(true)),
                    "EmergencyNumbers" => reply.append1(Variant(Vec::<String>::new())),
                    _ => panic!("unexpected property"),
                }
            }
            "ListCalls" => reply.append1(Vec::<BusPath<'static>>::new()),
            _ => panic!("no activation or Invoke during admission"),
        }
    }
}

#[test]
#[ignore = "isolated tmpfs and private bus"]
fn real_quiet_and_native_pair_gate() {
    let (_broker, client, server) = test_manager::bus();
    server.request_name(MM_NAME, false, false, true).unwrap();
    let peer = server.unique_name().to_string();
    let model = Arc::new(Mutex::new(Model {
        lines: lines([1, 1]),
        snapshots: 0,
        torn: false,
        pending: false,
        end: false,
    }));
    let worker_model = model.clone();
    let worker = std::thread::spawn(move || {
        while !worker_model.lock().unwrap().end {
            if let Some(req) = server
                .channel()
                .blocking_pop_message(Duration::from_millis(50))
                .unwrap()
            {
                if req.msg_type() == MessageType::MethodCall {
                    let reply = worker_model.lock().unwrap().answer(req);
                    server.send(reply).unwrap();
                    server.channel().flush();
                }
            }
        }
    });
    let inspect = || quiet(&client, 0, &peer, std::process::id(), 23456);
    let set = |generation: [u64; 2], flags: u32| {
        let mut locked = model.lock().unwrap();
        locked.lines = lines(generation);
        for (_, _, _, f) in locked.lines.values_mut() {
            *f = flags;
        }
        locked.snapshots = 0;
        locked.torn = false;
        locked.pending = false;
    };
    for flags in [0, 6, 7, 65, 69] {
        set([1, 1], flags);
        assert!(matches!(inspect(), Err(Fail::Policy)), "flags={flags}");
        assert_eq!(model.lock().unwrap().snapshots, 1);
    }
    // RELEASE_AFTER_ANSWER without VOICE is an invalid protocol shape.
    set([1, 1], 70);
    assert!(matches!(inspect(), Err(Fail::Shape)));
    println!("Actual quiet() flags 0/6/7/65/69 rejected by policy, 70 invalid shape");
    set([0, 0], 71);
    assert!(matches!(inspect(), Err(Fail::Policy)));
    for generations in [[1, 0], [0, 2]] {
        set(generations, 71);
        let record = inspect().unwrap();
        assert_eq!(record.generation, generations);
        // The direct private API can still see the line. The selected R1
        // service must refuse it before writing any preparation.
        assert!(matches!(record.admission_pair(&client), Err(Fail::Policy)));
    }
    set([1, 1], 71);
    let record = inspect().unwrap();
    let pair = record.admission_pair(&client).unwrap();
    let binding = pair_scope("fixture", &record, &pair).unwrap();
    assert_eq!(model.lock().unwrap().snapshots, 4);
    for generations in [[1, 0], [0, 1], [0, 0]] {
        set(generations, 71);
        assert!(record.admission_pair(&client).is_err());
    }
    for generations in [[1, 2], [2, 1]] {
        set(generations, 71);
        let fresh = record.admission_pair(&client).unwrap();
        assert!(pair_scope("fixture", &record, &fresh).is_err());
    }
    set([1, 1], 71);
    model.lock().unwrap().torn = true;
    assert!(matches!(record.admission_pair(&client), Err(Fail::Stale)));
    set([1, 1], 71);
    model.lock().unwrap().pending = true;
    assert!(matches!(
        record.admission_pair(&client),
        Err(Fail::Reconcile)
    ));
    set([1, 1], 71);
    for (_, slot, _, _) in model.lock().unwrap().lines.values_mut() {
        *slot = 3 - *slot;
    }
    let moved = record.admission_pair(&client).unwrap();
    assert_ne!(pair_scope("fixture", &record, &moved).unwrap(), binding);
    println!("Actual quiet() flags=71 accepted two slots, incomplete/replaced/torn/pending observations refused");
    model.lock().unwrap().end = true;
    worker.join().unwrap();
}

#[test]
#[ignore = "isolated tmpfs"]
fn exact_mapping_survives_iteration_order_but_never_a_replacement() {
    let lab = Lab::new(Source::Boot);
    let direct = lab.open().unwrap();
    let initial = Selection {
        bus: "a".repeat(32),
        owner: ":1.8".to_string(),
        pid: PID,
        client: 23456,
        generation: [1, 1],
        daemon: None,
    };
    let original = lines(initial.generation);
    let data = direct.prepare(&initial, &original).unwrap();
    let (active, hash, seal) = Selection::prepared(&data).unwrap();
    let bound = lab
        .admit_with(Some((&active, hash, seal, &original)))
        .unwrap();
    let unordered = lines(initial.generation);
    bound.confirm_pair(&unordered).unwrap();
    let mut switched = unordered.clone();
    for (_, slot, _, _) in switched.values_mut() {
        *slot = 3 - *slot;
    }
    let mut sim = unordered.clone();
    sim.values_mut().next().unwrap().0 = "/org/freedesktop/ModemManager1/SIM/9000".into();
    let mut modem = unordered.clone();
    let path = modem.keys().next().unwrap().clone();
    let row = modem.remove(&path).unwrap();
    modem.insert("/org/freedesktop/ModemManager1/Modem/8000".into(), row);
    for changed in [
        switched,
        sim,
        modem,
        lines([0, 0]),
        lines([1, 0]),
        lines([0, 1]),
        lines([2, 1]),
        lines([1, 2]),
    ] {
        assert!(bound.confirm_pair(&changed).is_err());
        assert!(lab
            .admit_with(Some((&active, hash, seal, &changed)))
            .is_err());
    }
    // The marker format is unchanged but the old identity-only seal no
    // longer authorizes publication.
    let previous = direct.mm.seal(hash, &active);
    assert!(lab
        .admit_with(Some((&active, hash, &previous, &original)))
        .is_err());
}
