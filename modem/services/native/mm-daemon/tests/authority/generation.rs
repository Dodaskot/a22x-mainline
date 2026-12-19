//! All calls below go through the public envelope on one disposable bus.
//! Neither the results nor the evidence include a destination or payload.
use super::*;
use dbus::MessageType;

struct Watch {
    events: Connection,
    last: u32,
}

impl Watch {
    fn new(e: &Endpoint) -> Self {
        let address = format!("unix:path={}/bus", e.lab.0.display());
        let events = Connection::new_address(&address).unwrap();
        events
            .add_match_no_cb(&format!(
                "type='signal',sender='{}',interface='{EXT}',path='{ROOT}',member='Changed'",
                e.unique
            ))
            .unwrap();
        Self { events, last: 0 }
    }

    fn changes(&mut self, e: &Endpoint) -> usize {
        // A synchronous call on this exact connection is a FIFO barrier.
        // All earlier owner broadcasts must be visible before counting.
        assert_eq!(snapshot(&self.events), snapshot(&e.observer));
        self.events
            .channel()
            .read_write(Some(Duration::ZERO))
            .unwrap();
        let mut count = 0;
        while let Some(m) = self.events.channel().pop_message() {
            if m.interface().as_deref() != Some(EXT) {
                continue;
            }
            assert_eq!(m.msg_type(), MessageType::Signal);
            assert_eq!(m.sender().as_deref(), Some(e.unique.as_str()));
            assert_eq!(m.path().as_deref(), Some(ROOT));
            assert_eq!(m.member().as_deref(), Some("Changed"));
            assert_eq!(m.iter_init().arg_type(), dbus::arg::ArgType::Invalid);
            let serial = m.get_serial().unwrap();
            assert!(serial > self.last);
            self.last = serial;
            count += 1;
        }
        count
    }
}

fn rotate(e: &Endpoint, slot: u8) {
    if e.kind == Provider::Native {
        let (node, value) = if slot == 1 {
            ("sim-card-status","SIM1 READY events=3 latest=INIT_COMPLETE query=READY\nSIM2 NO_REPORT events=0 latest=NO_REPORT query=NOT_SENT\n")
        } else {
            ("sim2_v2","version=2 run_ns=41333789012 channel=195 boundary=17 card_event=17 cs_event=18 ps_event=19 epoch=6 events=19 status=READY cs=6 ps=6 cs_act=33 ps_act=33\n")
        };
        replace(e, node, value);
    } else {
        e.control("Plan", (if slot == 1 { "replace1" } else { "replace2" },));
    }
    let end = Instant::now() + TIMEOUT;
    while snapshot(&e.bus).1[&modem(slot)].2 != 2 {
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(4));
    }
}

fn replace(e: &Endpoint, node: &str, data: &str) {
    let path = e.lab.0.join("n084").join(node);
    let tmp = path.with_extension("staged");
    fs::OpenOptions::new()
        .create_new(true)
        .mode(0o600)
        .write(true)
        .open(&tmp)
        .unwrap()
        .write_all(data.as_bytes())
        .unwrap();
    fs::rename(tmp, path).unwrap();
}

fn lock_state(e: &Endpoint, lock: u32) {
    let (plan, row) = match lock {
        2 => ("primary-pin","boundary=12 card_event=12 cs_event=0 ps_event=0 epoch=6 events=12 status=PIN_REQUIRED cs=-1 ps=-1 cs_act=-1 ps_act=-1"),
        4 => ("primary-puk","boundary=14 card_event=14 cs_event=0 ps_event=0 epoch=7 events=14 status=PUK_REQUIRED cs=-1 ps=-1 cs_act=-1 ps_act=-1"),
        1 => ("unlocked","boundary=17 card_event=17 cs_event=18 ps_event=19 epoch=8 events=19 status=READY cs=6 ps=6 cs_act=33 ps_act=33"),
        _ => unreachable!(),
    };
    if e.kind == Provider::Native {
        replace(
            e,
            "sim2_v2",
            &format!("version=2 run_ns=41333789012 channel=195 {row}\n"),
        );
    } else {
        e.control("Plan", (plan,));
    }
    let end = Instant::now() + TIMEOUT;
    loop {
        let (rows,): (HashMap<Obj, HashMap<String, PropMap>>,) = e
            .observer
            .with_proxy(MM, ROOT, TIMEOUT)
            .method_call(
                "org.freedesktop.DBus.ObjectManager",
                "GetManagedObjects",
                (),
            )
            .unwrap();
        let observed = rows
            .get(&modem(2))
            .and_then(|interfaces| interfaces.get("org.freedesktop.ModemManager1.Modem"))
            .and_then(|fields| fields.get("UnlockRequired"))
            .and_then(|v| v.0.as_u64());
        if observed == Some(u64::from(lock)) {
            return;
        }
        assert!(
            Instant::now() < end,
            "{:?} wanted {lock}, saw {observed:?}, modems={}",
            e.kind,
            rows.len()
        );
        thread::sleep(Duration::from_millis(4));
    }
}

fn refusal(
    e: &Endpoint,
    bus: &Connection,
    slot: u8,
    generation: u64,
    child: &Obj,
    method: &str,
    expected: &str,
) -> u32 {
    let mut request = Message::new_method_call(MM, ROOT, EXT, "Invoke").unwrap();
    request.append_all((modem(slot), generation, child, method, Input::new()));
    let serial = bus.send(request).unwrap();
    bus.channel().flush();
    let until = Instant::now() + TIMEOUT;
    loop {
        let time = until
            .checked_duration_since(Instant::now())
            .expect("timeout");
        let mut reply = bus
            .channel()
            .blocking_pop_message(time)
            .unwrap()
            .expect("reply");
        if reply.get_reply_serial() != Some(serial) {
            continue;
        }
        assert_eq!(reply.sender().as_deref(), Some(e.unique.as_str()));
        assert_eq!(
            reply.destination().as_deref(),
            Some(bus.unique_name().as_ref())
        );
        assert_eq!(reply.msg_type(), MessageType::Error);
        assert_eq!(
            error(reply.as_result().unwrap_err()),
            expected,
            "{:?} {slot} {generation} {method}",
            e.kind
        );
        break;
    }
    serial
}

fn silent(e: &Endpoint) {
    let _ = snapshot(&e.bus);
    if e.kind == Provider::Native {
        assert!(e.lab.markers().is_empty());
        e.peer.set_nonblocking(true).unwrap();
        assert_eq!(
            e.peer.recv(&mut [0; 1]).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        e.peer.set_nonblocking(false).unwrap();
    } else {
        let (commands,): (HashMap<String, u32>,) = e
            .observer
            .with_proxy(MM, ROOT, TIMEOUT)
            .method_call(ACTIONS, "Stats", ())
            .unwrap();
        for operation in [
            "dial1", "dial2", "answer1", "answer2", "hangup1", "hangup2", "submit1", "submit2",
        ] {
            assert!(!commands.contains_key(operation));
        }
    }
}

fn stale(kind: Provider, slot: u8) {
    let mut e = Endpoint::new(kind);
    let mut watch = Watch::new(&e);
    let sibling = 3 - slot;
    let native = kind == Provider::Native;
    let call = e.create(slot, 1, "CreateCall");
    let sms = e.create(slot, 1, "Create");
    let peer = e.create(sibling, 1, "Create");
    let before = snapshot(&e.bus);
    let added = watch.changes(&e);
    assert_eq!(added, if native { 3 } else { 0 });
    silent(&e);
    let mut last = 0;
    for (child, op) in [
        (&call, "Start"),
        (&call, "Accept"),
        (&call, "Hangup"),
        (&sms, "Send"),
    ] {
        let serial = refusal(&e, &e.bus, sibling, 1, child, op, "WrongState");
        assert!(serial > last);
        last = serial;
        let _ = refusal(&e, &e.observer, slot, 1, child, op, "Unauthorized");
        assert_eq!(snapshot(&e.bus), before);
        assert_eq!(watch.changes(&e), 0);
        silent(&e);
        println!("BIND|{kind:?}|{slot}|foreign|{op}|WrongState|Unauthorized|serial={serial}|changes=0|writes=0");
    }
    // Let the name disappear, then move it to the other connection.
    // Both connections stay alive. A previously authorized caller must
    // never start a retained object once its well-known name is gone.
    release(&e.bus);
    for (stage, successor) in [("unowned", false), ("reclaimed", true)] {
        if successor {
            claim(&e.observer);
        }
        let serial = refusal(&e, &e.bus, slot, 1, &call, "Start", "Unauthorized");
        assert!(serial > last);
        last = serial;
        assert_eq!(snapshot(&e.bus), before);
        assert_eq!(watch.changes(&e), 0);
        silent(&e);
        println!("ADAPTER|{kind:?}|{slot}|{stage}|Start=Unauthorized|changes=0|writes=0");
    }
    release(&e.observer);
    claim(&e.bus);
    assert_eq!(snapshot(&e.bus), before);
    silent(&e);
    rotate(&e, slot);
    let after = snapshot(&e.bus);
    let changed = watch.changes(&e);
    println!("BIND|{kind:?}|{slot}|replace|generation=2|added={added}|changes={changed}");
    assert_eq!(changed, 1);
    assert_eq!(after.2.len(), 1);
    assert_eq!(after.2[&peer], (u32::from(sibling), 1, false));
    assert_eq!(after.1[&modem(sibling)], before.1[&modem(sibling)]);
    for (line, generation, label) in [
        (slot, 1, "retired"),
        (slot, 2, "replacement"),
        (sibling, 1, "sibling"),
    ] {
        for (child, op) in [
            (&call, "Start"),
            (&call, "Accept"),
            (&call, "Hangup"),
            (&sms, "Send"),
        ] {
            // The native registry deletes a retired object immediately. A
            // wrong modem generation is still rejected before child lookup.
            let expected = if native && label != "retired" {
                "NotFound"
            } else {
                "WrongState"
            };
            let serial = refusal(&e, &e.bus, line, generation, child, op, expected);
            assert!(serial > last);
            last = serial;
            assert_eq!(snapshot(&e.bus), after);
            assert_eq!(watch.changes(&e), 0);
            silent(&e);
            println!(
                "BIND|{kind:?}|{slot}|{label}|{op}|{expected}|serial={serial}|changes=0|writes=0"
            );
        }
    }
    let _ = e.terminate();
}

#[test]
#[ignore = "isolated, synthetic private bus and pinned source tree only"]
fn replaced_child_is_never_an_authorization() {
    for kind in [Provider::Baseline, Provider::Native] {
        for slot in [1, 2] {
            stale(kind, slot);
        }
    }
}

#[test]
#[ignore = "isolated, synthetic private bus and pinned source tree only"]
fn invisible_line_never_rebinds_a_draft() {
    for kind in [Provider::Baseline, Provider::Native] {
        let mut e = Endpoint::new(kind);
        let path = e.create(2, 1, "CreateCall");
        let sms = e.create(1, 1, "Create");
        let before = snapshot(&e.bus);
        let mut watch = Watch::new(&e);
        for (lock, changes) in [(2, 1), (4, 0), (1, 1)] {
            lock_state(&e, lock);
            let (_, lines, children) = snapshot(&e.observer);
            let epoch = lines.get(&modem(2)).map_or(0, |row| row.2);
            if lock == 1 {
                // MM's update() also retires a locked-to-locked internal
                // generation. The original increments on re-exposure only.
                // Clients compare generation for equality, never succession.
                assert_eq!(epoch, if kind == Provider::Native { 4 } else { 2 });
                assert_eq!(lines[&modem(2)].3, 71);
            } else {
                assert_eq!(epoch, 0);
            }
            assert_eq!(lines[&modem(1)], before.1[&modem(1)]);
            assert_eq!(children.len(), 1);
            assert_eq!(children[&sms], before.2[&sms]);
            assert_eq!(watch.changes(&e), changes);
            let _ = refusal(&e, &e.bus, 2, 1, &path, "Start", "WrongState");
            assert_eq!(watch.changes(&e), 0);
            silent(&e);
            println!("LOCK|{kind:?}|SIM2|unlock={lock}|epoch={epoch}|changes={changes}|old=WrongState|writes=0|SIM1=stable");
        }
        let epoch = snapshot(&e.bus).1[&modem(2)].2;
        // A hidden child cannot reappear on a later visible generation,
        // even when the SIM's public fields look identical.
        assert!(!snapshot(&e.bus).2.contains_key(&path));
        if kind == Provider::Native {
            let current = e.create(2, epoch, "CreateCall");
            assert_ne!(current, path);
            silent(&e);
        }
        e.terminate();
    }
}
