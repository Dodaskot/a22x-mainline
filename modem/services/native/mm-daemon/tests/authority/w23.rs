//! W23. The radio profile and an existing incoming CS call are independent.
//! Private synthetic D-Bus plus datagrams only. No external reference or worker.
use super::*;
const VOICE: &str = "org.freedesktop.ModemManager1.Modem.Voice";
const CALL: &str = "org.freedesktop.ModemManager1.Call";
const PROPS: &str = "org.freedesktop.DBus.Properties";

fn until<T>(mut test: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + TIMEOUT;
    loop {
        if let Some(value) = test() {
            return value;
        }
        assert!(Instant::now() < end, "state did not arrive");
        thread::sleep(Duration::from_millis(5));
    }
}

fn sample(e: &Endpoint, event: u32, act: u32) {
    let state = if act == 0 { 6 } else { 8 };
    let access = match act {
        0 => 0,
        1 => 2,
        33 => 1 << 14,
        _ => unreachable!(),
    };
    let cs = if act == 0 { 0 } else { 6 };
    let ps = if act == 33 { 6 } else { 0 };
    replace_radio(e, &format!(
        "boundary=9 card_event=9 cs_event={} ps_event={event} epoch=5 events={event} status=READY cs={cs} ps={ps} cs_act={act} ps_act={act}",event-1));
    until(|| {
        let (fields,): (PropMap,) = e
            .observer
            .with_proxy(MM, modem(2), TIMEOUT)
            .method_call(PROPS, "GetAll", ("org.freedesktop.ModemManager1.Modem",))
            .unwrap();
        (fields["AccessTechnologies"].0.as_u64() == Some(access)
            && fields["State"].0.as_i64() == Some(state))
        .then_some(())
    });
    let (_, lines, _) = snapshot(&e.bus);
    for line in [1, 2] {
        assert_eq!(
            (lines[&modem(line)].1, lines[&modem(line)].2),
            (u32::from(line), 1)
        );
    }
    println!("RADIO|slot=2|generation=1|access={access}|mm={state}");
}

fn replace_radio(e: &Endpoint, fields: &str) {
    let file = e.lab.0.join("n084/sim2_v2");
    let staged = file.with_extension("staged");
    let mut pending = fs::OpenOptions::new()
        .create_new(true)
        .mode(0o600)
        .write(true)
        .open(&staged)
        .unwrap();
    writeln!(pending, "version=2 run_ns=41333789012 channel=195 {fields}").unwrap();
    fs::rename(staged, file).unwrap();
}

fn signal_bus(e: &Endpoint) -> Connection {
    let watcher = Connection::new_address(&format!("unix:path={}/bus", e.lab.0.display())).unwrap();
    watcher
        .add_match_no_cb(&format!(
            "type='signal',sender='{}',interface='{VOICE}',member='CallAdded'",
            e.unique
        ))
        .unwrap();
    watcher
}

// Keep an independent trace until deletion. A property change alone does
// not prove that the correct public call received the matching signal.
fn monitor(e: &Endpoint) -> Connection {
    let bus = Connection::new_address(&format!("unix:path={}/bus", e.lab.0.display())).unwrap();
    for interface in [CALL, VOICE, PROPS] {
        bus.add_match_no_cb(&format!(
            "type='signal',sender='{}',interface='{interface}'",
            e.unique
        ))
        .unwrap();
    }
    bus
}

fn finish(e: &Endpoint, report: &Connection, path: &Obj, answered: bool, late: bool) {
    let call = |slot| {
        e.observer
            .with_proxy(MM, modem(slot), TIMEOUT)
            .method_call::<(), _, _, _>(VOICE, "DeleteCall", (path,))
    };
    assert!(call(1).is_err());
    assert_eq!(snapshot(&e.bus).2.len(), 1);
    call(2).unwrap();
    assert!(snapshot(report).2.is_empty());
    report.channel().read_write(Some(Duration::ZERO)).unwrap();
    let mut trace = Vec::new();
    while let Some(m) = report.channel().pop_message() {
        if m.sender().as_deref() != Some(e.unique.as_str()) {
            continue;
        }
        let target = m.path().unwrap();
        match (m.interface().as_deref(), m.member().as_deref()) {
            (Some(VOICE), Some(name)) => {
                assert_eq!(target, modem(2));
                assert_eq!(m.read1::<Obj>().unwrap(), *path);
                trace.push(name.to_owned());
            }
            (Some(CALL), Some("StateChanged")) => {
                assert_eq!(target, *path);
                let (old, new, why): (i32, i32, u32) = m.read3().unwrap();
                trace.push(format!("{old}>{new}/{why}"));
            }
            (Some(PROPS), Some("PropertiesChanged")) => {
                let (iface, fields, invalid): (String, PropMap, Vec<String>) = m.read3().unwrap();
                if iface == VOICE && fields.contains_key("Calls") {
                    assert_eq!(target, modem(2));
                    assert!(invalid.is_empty());
                    let paths = fields["Calls"]
                        .0
                        .as_iter()
                        .unwrap()
                        .map(|p| p.as_str().unwrap())
                        .collect::<Vec<_>>();
                    assert!(paths.is_empty() || paths == [path.to_string()]);
                    trace.push(format!("Calls({})", paths.len()));
                } else if iface == CALL {
                    assert_eq!(target, *path);
                    assert!(invalid.is_empty());
                    if let Some(value) = fields.get("Number") {
                        assert_eq!(value.0.as_str(), Some("00008"));
                        trace.push("Number".into());
                    }
                    if let Some(value) = fields.get("State") {
                        trace.push(format!(
                            "props{}/{}",
                            value.0.as_i64().unwrap(),
                            fields["StateReason"].0.as_i64().unwrap()
                        ));
                    }
                }
            }
            _ => panic!("unexpected signal"),
        }
    }
    let mut expected = vec!["Calls(1)", "CallAdded"];
    if late {
        expected.push("Number");
    }
    if answered {
        expected.extend(["props4/3", "3>4/3"]);
    }
    expected.extend([
        "props7/4",
        if answered { "4>7/4" } else { "3>7/4" },
        "Calls(0)",
        "CallDeleted",
    ]);
    assert_eq!(trace, expected);
    println!("SIGNALS|slot=2|peer=0|{}", trace.join(","));
    silent(e);
}

fn added(e: &Endpoint, bus: &Connection, child: &Obj) -> usize {
    let _ = snapshot(bus);
    bus.channel().read_write(Some(Duration::ZERO)).unwrap();
    let mut total = 0;
    while let Some(m) = bus.channel().pop_message() {
        if m.interface().as_deref() != Some(VOICE) {
            continue;
        }
        assert_eq!(m.sender().as_deref(), Some(e.unique.as_str()));
        assert_eq!(m.path().unwrap(), modem(2));
        assert_eq!(m.member().as_deref(), Some("CallAdded"));
        assert_eq!(m.read1::<Obj>().unwrap(), *child);
        total += 1;
    }
    total
}

fn address(e: &Endpoint) -> Transit {
    let sockets: Vec<_> = fs::read_dir(&e.lab.0)
        .unwrap()
        .filter_map(|row| {
            let path = row.unwrap().path();
            path.file_name()
                .unwrap()
                .as_encoded_bytes()
                .starts_with(b"mm-")
                .then_some(path)
        })
        .collect();
    assert_eq!(sockets.len(), 1);
    Transit {
        address: sockets[0].clone(),
        id: 0,
        tick: 0,
        data: vec![],
    }
}

fn silent(e: &Endpoint) {
    let _ = snapshot(&e.bus);
    e.peer.set_nonblocking(true).unwrap();
    assert_eq!(
        e.peer.recv(&mut [0; 64]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    e.peer.set_nonblocking(false).unwrap();
}

fn view(e: &Endpoint, path: &Obj, state: i64, reason: i64, pending: bool, number: &str) {
    until(|| {
        let (_, _, children) = snapshot(&e.observer);
        assert_eq!(children.len(), 1);
        let (line, epoch, busy) = children[path];
        assert_eq!((line, epoch), (2, 1));
        let (fields,): (PropMap,) = e
            .observer
            .with_proxy(MM, path, TIMEOUT)
            .method_call(PROPS, "GetAll", (CALL,))
            .unwrap();
        assert_eq!(fields["Direction"].0.as_i64(), Some(1));
        (busy == pending
            && fields["State"].0.as_i64() == Some(state)
            && fields["StateReason"].0.as_i64() == Some(reason)
            && fields["Number"].0.as_str() == Some(number))
        .then_some(())
    });
    for line in [1, 2] {
        let (paths,): (Vec<Obj>,) = e
            .observer
            .with_proxy(MM, modem(line), TIMEOUT)
            .method_call(VOICE, "ListCalls", ())
            .unwrap();
        if line == 2 {
            assert_eq!(paths.as_slice(), std::slice::from_ref(path))
        } else {
            assert!(paths.is_empty())
        }
    }
    println!(
        "VIEW|slot=2|generation=1|state={state}|reason={reason}|pending={pending}|anonymous={}",
        number.is_empty()
    );
}

fn ring(e: &Endpoint, watcher: &Connection) -> (Obj, Transit) {
    let peer = Peer {
        endpoint: e,
        slot: 2,
    };
    let initial = address(e);
    peer.emit(&initial, (3, 0x0202, 1), &[]);
    let path = until(|| snapshot(&e.bus).2.into_keys().next());
    let query = peer.receive(7);
    assert!(query.data.is_empty());
    view(e, &path, 3, 2, false, "");
    until(|| (added(e, watcher, &path) == 1).then_some(()));
    silent(e);
    (path, query)
}

fn refuse(e: &Endpoint, slot: u8, epoch: u64, path: &Obj, method: &str, why: &str) {
    assert_eq!(
        invoke(&e.bus, slot, epoch, path, method, vec![]).unwrap_err(),
        why
    );
    silent(e);
}

fn run(start_searching: bool, answer: bool) {
    let e = Endpoint::new(Provider::Native);
    let watcher = signal_bus(&e);
    let report = monitor(&e);
    let peer = Peer {
        endpoint: &e,
        slot: 2,
    };
    if start_searching {
        sample(&e, 13, 0)
    }
    let (path, query) = ring(&e, &watcher);
    if !start_searching {
        sample(&e, 13, 0)
    }
    view(&e, &path, 3, 2, false, "");
    refuse(&e, 1, 1, &path, "Accept", "WrongState");
    refuse(&e, 2, 2, &path, "Accept", "WrongState");
    refuse(&e, 2, 1, &path, "Start", "WrongState");
    refuse(&e, 2, 1, &path, "Accept", "WrongState");
    let other = Peer {
        endpoint: &e,
        slot: 1,
    };
    // Neither another radio's list nor its disconnect is a match.
    other.emit(&query, (2, 0x0206, 1), &[1, 0, 0, 7, 0, 5, 0, 1, 0, b'9']);
    other.emit(&query, (3, 0x0205, 2), &[0, 0, 7, 4]);
    refuse(&e, 2, 1, &path, "Accept", "WrongState");
    view(&e, &path, 3, 2, false, "");
    peer.emit(&query, (2, 0x0206, 2), &[1, 0, 0, 7, 0, 5, 0, 0, 0]);
    // The full roster names the call without identifying the subscriber.
    // A synchronous Authority1 snapshot drives a poll before the reply.
    view(&e, &path, 3, 2, false, "");
    silent(&e);
    if answer {
        let serial = e.send(2, &path, "Accept", vec![]);
        peer.command(2, 0);
        assert!(e.response(serial).unwrap().is_empty());
        e.awaiting(serial);
        view(&e, &path, 3, 2, true, "");
        refuse(&e, 2, 1, &path, "Accept", "InProgress");
        refuse(&e, 1, 1, &path, "Hangup", "WrongState");
    }
    sample(&e, 15, 1);
    if answer {
        peer.emit(&query, (3, 0x0205, 3), &[0, 0, 7, 3]);
        view(&e, &path, 4, 3, false, "");
        refuse(&e, 2, 1, &path, "Accept", "WrongState");
    } else {
        view(&e, &path, 3, 2, false, "");
    }
    sample(&e, 17, 0);
    peer.emit(&query, (3, 0x0205, 4), &[0, 0, 7, 4]);
    view(&e, &path, 7, 4, false, "");
    sample(&e, 19, 33);
    view(&e, &path, 7, 4, false, "");
    refuse(&e, 2, 1, &path, "Accept", "WrongState");
    assert_eq!(added(&e, &watcher, &path), 0);
    silent(&e);
    finish(&e, &report, &path, answer, false);
    e.terminate();
    println!("W23|initial_search={start_searching}|Answer={}|CallAdded=1|duplicates=0|peer=0|anonymous=true",u8::from(answer));
}

#[test]
#[ignore = "private synthetic W23 lab only"]
fn w23_existing_answer() {
    run(false, true)
}
#[test]
#[ignore = "private synthetic W23 lab only"]
fn w23_searching_answer() {
    run(true, true)
}
#[test]
#[ignore = "private synthetic W23 lab only"]
fn w23_searching_missed() {
    run(true, false)
}
#[test]
#[ignore = "private synthetic W23 lab only"]
fn w23_existing_missed() {
    run(false, false)
}

#[test]
#[ignore = "private synthetic W23 lab only"]
fn w23_late_number_and_wrong_id() {
    let e = Endpoint::new(Provider::Native);
    let watcher = signal_bus(&e);
    let report = monitor(&e);
    let peer = Peer {
        endpoint: &e,
        slot: 2,
    };
    sample(&e, 13, 0);
    let (path, query) = ring(&e, &watcher);
    peer.emit(
        &query,
        (2, 0x0206, 2),
        &[1, 0, 0, 7, 0, 5, 0, 5, 0, b'0', b'0', b'0', b'0', b'8'],
    );
    view(&e, &path, 3, 2, false, "00008");
    peer.emit(&query, (2, 0x0206, 3), &[1, 0, 0, 8, 0, 5, 0, 1, 0, b'9']);
    refuse(&e, 2, 1, &path, "Accept", "WrongState");
    view(&e, &path, 3, 2, false, "00008");
    peer.emit(&query, (3, 0x0205, 4), &[0, 0, 8, 4]);
    let inventory = peer.receive(7);
    assert!(inventory.data.is_empty());
    view(&e, &path, 3, 2, false, "00008");
    peer.emit(&inventory, (3, 0x0205, 5), &[0, 0, 7, 4]);
    view(&e, &path, 7, 4, false, "00008");
    assert_eq!(added(&e, &watcher, &path), 0);
    finish(&e, &report, &path, false, true);
    e.terminate();
    println!("W23|late_number=1|other_id=ignored|Answer=0|CallAdded=1|duplicates=0|peer=0");
}

#[test]
#[ignore = "private synthetic W23 lab only"]
fn w23_replacement_retires_the_confirmed_call() {
    let e = Endpoint::new(Provider::Native);
    let watcher = signal_bus(&e);
    let peer = Peer {
        endpoint: &e,
        slot: 2,
    };
    sample(&e, 13, 0);
    let (path, query) = ring(&e, &watcher);
    peer.emit(&query, (2, 0x0206, 2), &[1, 0, 0, 7, 0, 5, 0, 0, 0]);
    view(&e, &path, 3, 2, false, "");
    replace_radio(&e,"boundary=17 card_event=17 cs_event=18 ps_event=19 epoch=6 events=19 status=READY cs=6 ps=6 cs_act=33 ps_act=33");
    until(|| (snapshot(&e.bus).1[&modem(2)].2 == 2).then_some(()));
    assert!(snapshot(&e.bus).2.is_empty());
    peer.emit(&query, (2, 0x0206, 3), &[1, 0, 0, 7, 0, 5, 0, 1, 0, b'9']);
    peer.emit(&query, (3, 0x0205, 4), &[0, 0, 7, 3]);
    for action in ["Start", "Accept", "Hangup"] {
        refuse(&e, 2, 1, &path, action, "WrongState");
        refuse(&e, 2, 2, &path, action, "NotFound");
        refuse(&e, 1, 1, &path, action, "NotFound");
    }
    assert!(snapshot(&e.bus).2.is_empty());
    assert_eq!(added(&e, &watcher, &path), 0);
    e.terminate();
    println!("W23|retired=1|late_rows=ignored|Answer=0|CallAdded=1|duplicates=0|peer=0");
}
