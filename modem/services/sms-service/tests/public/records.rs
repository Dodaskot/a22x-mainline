//! Synthetic D18 transcripts, in memory only. Reuse production wire decoding
//! and property encoding. No private adapter or D-Bus connection.
use super::{
    api, child, core, field, props, sms_publication, unhex, Backend, Dict, Error, Message,
    MESSAGING, MM,
};
use a22x_inbox_core::Decoded;
use a22x_sms_service::{
    records::{Batch, Collector, Held, Push, Record, D18},
    Admission, Call, Context, Dispatch, Gate, Marker, Message as Event, Method, Request, Routing,
};
use a22x_telephony::{
    backend::{Direction, Id, SmsState, State},
    subscription::{Service, Slot},
};
use std::io::{self, BufRead};

const NS: u64 = 1_000_000_000;
const NOW: u64 = 2_000_000;
fn number(s: &str) -> u64 {
    s.parse().unwrap()
}
fn slot(s: &str) -> Slot {
    Slot::try_from(s.parse::<u8>().unwrap()).unwrap()
}

struct File {
    name: String,
    slot: Slot,
    when: u64,
    raw: Vec<u8>,
}
impl File {
    fn record(&self) -> Record<'_> {
        Record {
            name: &self.name,
            owner: super::Binding {
                slot: self.slot,
                generation: 1,
            },
            mtime_ns: self.when * NS,
            packet: &self.raw,
        }
    }
}
struct Bridge<'a> {
    mode: &'a str,
    calls: Vec<String>,
}
impl Collector for Bridge<'_> {
    fn check(&mut self) {
        self.calls.push("check".into());
    }
    fn collect(&mut self, r: Record<'_>, m: &Decoded) -> Result<bool, Error> {
        assert_eq!(r.owner.slot, Slot::One);
        self.calls.push(r.name.to_owned());
        if self.mode == "error" {
            return Err(Error::Aborted);
        }
        Ok(matches!(self.mode, "hold" | "push") && m.binary.is_some())
    }
    fn deliver(&mut self, held: &[Held<'_>]) -> Vec<Push> {
        self.calls.push("deliver".into());
        if self.mode != "push" {
            return vec![];
        }
        held.iter()
            .enumerate()
            .map(|(i, h)| Push {
                parts: vec![i],
                data: h.message.binary.as_deref().unwrap().to_vec(),
            })
            .collect()
    }
}
struct Run {
    service: D18,
    published: Option<sms_publication::Published>,
    core: Backend,
    ids: Vec<Id>,
    read: Vec<File>,
    inbox: Vec<File>,
    events: Vec<String>,
    moved: Vec<String>,
    offset: u64,
    serial: u64,
}
impl Run {
    fn new(mode: &str, sms: &str, voice: &str) -> Self {
        let mut b = core();
        for (service, choice) in [(Service::Voice, voice), (Service::Messaging, sms)] {
            if choice != "0" {
                b.prefer(service, a22x_sms_service::sms_setting(choice))
            }
        }
        let routing = match mode {
            "0" => Routing::Explicit,
            "1" => Routing::LegacySend,
            "2" => Routing::LegacyMirror,
            _ => panic!(),
        };
        Self {
            published: (mode == "0").then(sms_publication::Published::default),
            service: D18::new(routing),
            core: b,
            ids: vec![],
            read: vec![],
            inbox: vec![],
            events: vec![],
            moved: vec![],
            offset: 0,
            serial: 0,
        }
    }
    fn add(&mut self, kind: &str, index: &str, lane: &str, age: &str, hex: &str) {
        let suffix = if lane == "0" {
            String::new()
        } else {
            format!(".sim{lane}")
        };
        let file = File {
            name: format!("f{index}{suffix}.hex"),
            slot: if lane == "0" { Slot::One } else { slot(lane) },
            when: NOW + self.offset - number(age),
            raw: unhex(hex),
        };
        if kind == "read" {
            self.read.push(file);
        } else {
            self.inbox.push(file);
        }
    }
    fn ctx(&self, gate: &str) -> Context {
        Context {
            now_ns: (1 + self.offset) * NS,
            gate: Gate {
                owns_bus_name: gate != "unowned",
                present: gate != "absent",
                blocked: gate == "blocked",
            },
        }
    }
    fn index(&self, id: Id) -> usize {
        self.ids.iter().position(|v| *v == id).unwrap() + 1
    }
    fn names(&self, ids: Vec<Id>) -> String {
        ids.into_iter()
            .map(|id| self.index(id).to_string())
            .collect::<Vec<_>>()
            .join(",")
    }
    fn event(&mut self, msg: Event, deleted: bool) {
        if !deleted {
            self.ids.push(msg.id);
        }
        let sign = if let Some(published) = &mut self.published {
            // Explicit D18 has one owning modem. Read the actual signal,
            // including the received flag, before comparing the transcript.
            let added = if deleted {
                None
            } else {
                Some(if msg.received {
                    Direction::Incoming
                } else {
                    Direction::Outgoing
                })
            };
            for slot in Slot::ALL {
                assert_eq!(msg.targets.contains(slot), slot == msg.owner.slot);
            }
            super::signals::membership(published, &self.core, msg.owner, msg.id, added)
        } else if deleted {
            "-"
        } else if msg.received {
            "+"
        } else {
            "d"
        };
        for modem in msg.message_signal(&self.core, true) {
            self.events.push(format!(
                "{sign}{}:{}",
                modem.slot.number(),
                self.index(msg.id)
            ));
        }
    }
    fn archive(&mut self, name: &str) {
        let i = self.inbox.iter().position(|f| f.name == name).unwrap();
        self.read.push(self.inbox.remove(i));
        self.moved.push(name.into());
    }
    fn poll(&mut self, offset: &str, mode: &str, fail: &str) -> String {
        self.offset = number(offset);
        let mut bridge = Bridge {
            mode,
            calls: vec![],
        };
        let rows = self.inbox.iter().map(File::record).collect::<Vec<_>>();
        let read = self.read.iter().map(File::record).collect::<Vec<_>>();
        let scan = Batch {
            realtime_ns: (NOW + self.offset) * NS,
            inbox: &rows,
            read: &read,
        };
        let ctx = self.ctx("open");
        let tick = self
            .service
            .sms_poll(&mut self.core, ctx, scan, &mut bridge)
            .unwrap();
        tick.result.unwrap();
        let duplicates = tick
            .repeated
            .iter()
            .map(|file| file.name.to_owned())
            .collect::<Vec<_>>();
        let expired = tick
            .outgoing
            .replies
            .iter()
            .map(|c| c.result.unwrap_err().mm())
            .collect::<Vec<_>>()
            .join(",");
        let out = format!(
            "P/{}/{}/{}/{}",
            tick.unattributed,
            bridge.calls.join(","),
            duplicates.join(","),
            expired
        );
        for event in tick.added {
            self.event(event, false);
        }
        for name in duplicates {
            if fail == "ok" {
                self.archive(&name)
            }
        }
        out
    }
    fn call(&mut self, modem: &str, verb: &str, args: &[&str]) -> Result<String, Error> {
        self.serial += 1;
        let mut owner = self.core.line(slot(modem)).owner;
        let mut ctx = self.ctx("open");
        let method = match verb {
            "List" => Method::List,
            "Store" => Method::Store,
            "Delete" => {
                let id = self.ids[number(args[0]) as usize - 1];
                if self.published.is_some() {
                    let path = super::modem(owner.slot);
                    let target = api::child(id, State::Sms(SmsState::Draft));
                    let request = Message::new_method_call(MM, &path, MESSAGING, verb)
                        .unwrap()
                        .append1(target);
                    let cmd = super::decode_public(&self.core, &path, MESSAGING, verb, &request)?;
                    assert!(matches!(cmd.action, api::Action::Delete(k) if k == id));
                    assert_eq!(cmd.owner, owner);
                }
                Method::Delete(id)
            }
            "Send" => {
                let id = self.ids[number(args[0]) as usize - 1];
                if self.published.is_some() {
                    let target = api::child(id, State::Sms(SmsState::Draft));
                    let request = Message::new_method_call(MM, &target, super::SMS, verb).unwrap();
                    let cmd =
                        super::decode_public(&self.core, &target, super::SMS, verb, &request)?;
                    assert!(matches!(cmd.action, api::Action::Send(k) if k == id));
                    owner = cmd.owner;
                } else if let Ok(o) = self.core.object(id) {
                    owner = o.owner;
                }
                ctx = self.ctx(args[1]);
                Method::Send(id)
            }
            "Create" => {
                let fields = args.iter().map(|s| field(s)).collect::<Vec<_>>();
                let entries = Dict::new(fields.iter().map(|(name, v)| (name.as_str(), v)));
                let path = super::modem(owner.slot);
                let request = Message::new_method_call(MM, &path, MESSAGING, "Create")
                    .unwrap()
                    .append1(entries);
                let command =
                    super::decode_public(&self.core, &path, MESSAGING, "Create", &request)?;
                let api::Action::Create(number, text, options) = command.action else {
                    panic!()
                };
                Method::Create {
                    number,
                    text,
                    options,
                }
            }
            _ => panic!(),
        };
        let call = Call {
            owner,
            serial: self.serial,
        };
        let result = self
            .service
            .message_call(&mut self.core, call, ctx, method)?;
        match result {
            Admission::Created(msg) => {
                self.event(msg, false);
                Ok(format!("C{}", self.index(msg.id)))
            }
            Admission::Listed(ids) => Ok(format!("L{}", self.names(ids))),
            Admission::Deleted(msg) => {
                self.event(msg, true);
                Ok("D".into())
            }
            Admission::Archive(delete) => {
                let files = self.service.archive_files(&self.core, delete)?.to_vec();
                for name in files {
                    self.archive(&name)
                }
                let ack = self.service.archived(&mut self.core, delete, Ok(()))?;
                ack.result?;
                assert_eq!(
                    self.service.archived(&mut self.core, delete, Ok(())),
                    Err(Error::Stale)
                );
                self.event(ack.delete.message, true);
                Ok("D".into())
            }
            Admission::Sending(job) => {
                let svc = self.service.service();
                let next = svc.send_next(&mut self.core, ctx)?;
                if let Some(request) = next.next {
                    let marker = Marker {
                        owner,
                        tag: job.serial,
                    };
                    assert_eq!(svc.reserve(request, marker)?, None);
                    assert!(matches!(
                        svc.request(&mut self.core, ctx, marker, Some(100))?,
                        Dispatch::Issue(Request::Lookup { .. })
                    ));
                }
                Ok("Sending".into())
            }
        }
    }
    fn emit(&mut self, outcome: String) {
        let lists = Slot::ALL.map(|s| self.names(self.service.list(&self.core, s)));
        let mut properties = Vec::new();
        for o in self.core.objects() {
            let v = self.service.view(&self.core, o.id).unwrap();
            let mut fields = child::mm_child(o).1;
            let stored =
                (v.storage() == sms_publication::STORAGE_ME).then_some(sms_publication::Stored {
                    timestamp: v.timestamp,
                    data: v.data,
                });
            sms_publication::project(&mut fields, o.direction, v.state, stored);
            properties.push(format!("{}:{}", self.index(o.id), props(fields)));
        }
        println!(
            "{}|{}|{}|{}|{}|{}",
            outcome,
            self.events.join(","),
            self.moved.join(","),
            lists[0],
            lists[1],
            properties.join(";")
        );
        self.events.clear();
        self.moved.clear();
        self.core.drain().for_each(drop);
    }
}
pub fn run() {
    let mut trial = None;
    for line in io::stdin().lock().lines() {
        let line = line.unwrap();
        let tokens = line.split_ascii_whitespace().collect::<Vec<_>>();
        if let ["new", mode, sms, voice] = tokens.as_slice() {
            trial = Some(Run::new(mode, sms, voice));
            continue;
        }
        let r = trial.as_mut().unwrap();
        let outcome = match tokens.as_slice() {
            [kind @ ("in" | "read"), index, lane, age, raw] => {
                r.add(kind, index, lane, age, raw);
                continue;
            }
            ["poll", offset, mode, fail] => r.poll(offset, mode, fail),
            ["call", modem, verb, args @ ..] => {
                r.call(modem, verb, args).unwrap_or_else(|e| e.mm().into())
            }
            _ => panic!(),
        };
        r.emit(outcome);
    }
}
