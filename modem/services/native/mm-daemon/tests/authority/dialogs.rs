//! Reference commands are sink counters. The native endpoint uses its private
//! datagram protocol. Neither path passes a command to a device or host bus.
use super::*;

#[path = "redial.rs"]
mod redial;
#[path = "w23.rs"]
mod w23;

struct Transit {
    address: PathBuf,
    id: u64,
    tick: u32,
    data: Vec<u8>,
}
struct Peer<'a> {
    endpoint: &'a Endpoint,
    slot: u8,
}

impl Peer<'_> {
    fn receive(&self, opcode: u8) -> Transit {
        assert_eq!(self.endpoint.kind, Provider::Native);
        let mut bytes = [0u8; 1025];
        let (size, from) = self.endpoint.peer.recv_from(&mut bytes).unwrap();
        assert!((32..=1024).contains(&size));
        let address = from.as_pathname().unwrap().to_path_buf();
        assert_eq!(address.parent(), Some(self.endpoint.lab.0.as_path()));
        assert!(address
            .file_name()
            .unwrap()
            .as_encoded_bytes()
            .starts_with(b"mm-"));
        assert_eq!(&bytes[..8], b"A22TX001");
        assert_eq!(&bytes[8..12], &[opcode, self.slot, 0, 0]);
        assert_eq!(&bytes[12..20], &1u64.to_le_bytes());
        let id = u64::from_le_bytes(bytes[20..28].try_into().unwrap());
        assert_ne!(id, 0);
        if opcode != 7 {
            let marker = self.endpoint.lab.0.join(format!("pending.{id:016x}"));
            let body = fs::read(marker).unwrap();
            assert_eq!(body.len(), 40);
            assert_eq!(&body[..6], b"MMIO02");
            assert_eq!(body[6], self.slot);
        }
        Transit {
            address,
            id,
            tick: u32::from_le_bytes(bytes[28..32].try_into().unwrap()),
            data: bytes[32..size].to_vec(),
        }
    }

    fn emit(&self, tx: &Transit, event: (u8, u16, u32), body: &[u8]) {
        let (kind, method, seq) = event;
        let mut bytes = b"A22RX001".to_vec();
        bytes.extend([kind, self.slot]);
        bytes.extend(method.to_le_bytes());
        bytes.extend(1u64.to_le_bytes());
        bytes.extend(if method == 0 { tx.id } else { 0 }.to_le_bytes());
        bytes.extend(seq.to_le_bytes());
        bytes.extend(tx.tick.to_le_bytes());
        bytes.extend(body);
        assert_eq!(
            self.endpoint.peer.send_to(&bytes, &tx.address).unwrap(),
            bytes.len()
        );
    }

    fn incoming(&self) -> Obj {
        if self.endpoint.kind != Provider::Native {
            let (path,): (Obj,) = self
                .endpoint
                .observer
                .with_proxy(MM, ROOT, TIMEOUT)
                .method_call(ACTIONS, "Incoming", (self.slot, "call"))
                .unwrap();
            return path;
        }
        let targets = fs::read_dir(&self.endpoint.lab.0)
            .unwrap()
            .filter_map(|row| {
                let path = row.unwrap().path();
                path.file_name()
                    .unwrap()
                    .as_encoded_bytes()
                    .starts_with(b"mm-")
                    .then_some(path)
            })
            .collect::<Vec<_>>();
        let [address]: [PathBuf; 1] = targets.try_into().unwrap();
        let initial = Transit {
            address,
            id: 0,
            tick: 0,
            data: Vec::new(),
        };
        self.emit(&initial, (3, 0x0202, 1), &[]);
        let response = self.receive(7);
        assert!(response.data.is_empty());
        let mut sample = vec![1, 0, 0, 1, 0, 5, 0, 8, 0];
        sample.extend(b"00000001");
        self.emit(&response, (2, 0x0206, 2), &sample);
        let end = Instant::now() + TIMEOUT;
        loop {
            let children = snapshot(&self.endpoint.observer).2;
            if !children.is_empty() {
                assert_eq!(children.len(), 1);
                return children.into_keys().next().unwrap();
            }
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(4));
        }
    }

    fn command(&self, op: u8, function: u8) -> Option<Transit> {
        if self.endpoint.kind != Provider::Native {
            return None;
        }
        let tx = self.receive(op);
        if op == 6 {
            assert_eq!(tx.data[0], function);
        }
        self.emit(&tx, (1, 0, 0), &[]);
        Some(tx)
    }

    fn ussd_reply(&self, tx: Option<Transit>, menu: bool) {
        if let Some(tx) = tx {
            let text: &[u8] = if menu {
                b"synthetic-prompt"
            } else {
                b"synthetic-end"
            };
            let mut bytes = vec![
                if menu { 2 } else { 1 },
                0x44,
                u8::try_from(text.len()).unwrap(),
            ];
            bytes.extend(text);
            self.emit(&tx, (3, 0x0c08, if menu { 1 } else { 2 }), &bytes);
        } else {
            self.endpoint
                .control("Ussd", (self.slot, if menu { "request" } else { "end" }));
        }
    }

    fn verify(&self, names: &[&str]) {
        if self.endpoint.kind == Provider::Native {
            return;
        }
        let (stats,): (HashMap<String, u32>,) = self
            .endpoint
            .observer
            .with_proxy(MM, ROOT, TIMEOUT)
            .method_call(ACTIONS, "Stats", ())
            .unwrap();
        for name in names {
            assert_eq!(stats.get(&format!("{name}{}", self.slot)), Some(&1));
            assert!(!stats.contains_key(&format!("{name}{}", 3 - self.slot)));
        }
    }
}

pub(super) fn call(kind: Provider, slot: u8, inbound: bool) -> Trace {
    let mut e = Endpoint::new(kind);
    let path = if inbound {
        Peer { endpoint: &e, slot }.incoming()
    } else {
        e.create(slot, 1, "CreateCall")
    };
    let visible = snapshot(&e.bus).2;
    e.record("call-owner", visible[&path], (u32::from(slot), 1, false));
    let (method, opcode) = if inbound { ("Accept", 2) } else { ("Start", 1) };
    for (name, op) in [(method, opcode), ("Hangup", 3)] {
        let serial = e.send(slot, &path, name, vec![]);
        Peer { endpoint: &e, slot }.command(op, 0);
        let result = e.response(serial).map(|items| items.len());
        e.record(name, result, Ok(0));
        e.record(
            &format!("pending-{name}"),
            snapshot(&e.bus).2[&path],
            (u32::from(slot), 1, op != 3),
        );
        e.awaiting(serial);
    }
    Peer { endpoint: &e, slot }.verify(&[if inbound { "answer" } else { "dial" }, "hangup"]);
    e.terminate()
}

pub(super) fn ussd(kind: Provider, slot: u8, cancel: bool) -> Trace {
    let mut e = Endpoint::new(kind);
    let parent = modem(slot);
    let serial = e.send(slot, &parent, "Initiate", text_input("*123#"));
    let tx = Peer { endpoint: &e, slot }.command(6, 1);
    let flags = snapshot(&e.bus).1;
    e.record("active", flags[&parent].3, 79);
    e.record("other-inactive", flags[&modem(3 - slot)].3, 71);
    e.awaiting(serial);
    Peer { endpoint: &e, slot }.ussd_reply(tx, true);
    let response = e.response(serial).unwrap();
    assert_eq!(response.len(), 1);
    e.record("Initiate", response[0].0.as_str(), "synthetic-prompt");
    e.record(
        "wrong-dialog",
        invoke(&e.bus, 3 - slot, 1, &modem(3 - slot), "Cancel", vec![]).unwrap_err(),
        "WrongState".to_string(),
    );
    let (name, input, op) = if cancel {
        ("Cancel", vec![], 3)
    } else {
        ("Respond", text_input("1"), 2)
    };
    let serial = e.send(slot, &parent, name, input);
    let tx = Peer { endpoint: &e, slot }.command(6, op);
    if !cancel {
        e.awaiting(serial);
        Peer { endpoint: &e, slot }.ussd_reply(tx, false);
    }
    let reply = e.response(serial).unwrap();
    e.record(
        name,
        reply.into_iter().map(|r| r.0).collect::<Vec<_>>(),
        if cancel {
            vec![]
        } else {
            vec!["synthetic-end".to_string()]
        },
    );
    e.record("closed", snapshot(&e.bus).1[&parent].3, 71);
    e.awaiting(serial);
    Peer { endpoint: &e, slot }.verify(&["initiate", if cancel { "cancel" } else { "respond" }]);
    e.terminate()
}
