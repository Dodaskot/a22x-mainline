//! Offline differential driver for the original D18 receiving path. It owns
//! a fresh, empty directory. All receipts are in-process observations.
#![forbid(unsafe_code)]
use a22x_inbox_service::{Backend, Binding, Clock, Inbox, Slot};
use a22x_sms_service::{Admission, Call, Context, Delete, Method, Routing, Service};
use a22x_telephony::{
    backend::{Change, Direction, SmsState, State},
    subscription::{Line, LineState},
};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs::{self, DirBuilder, File};
use std::io::{self, BufRead, Write};
use std::num::NonZeroU32;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

// Use the daemon's actual property dictionary. No D-Bus connection.
#[allow(dead_code)]
#[path = "../../../native/src/bin/shared/contract.rs"]
mod contract;
use contract::{value, Props};
const SMS: &str = "org.freedesktop.ModemManager1.Sms";
const CALL: &str = "org.freedesktop.ModemManager1.Call";
macro_rules! properties {
    ($($key:expr => $data:expr),* $(,)?) => { Props::from([$(($key.to_owned(),value($data))),*]) }
}
pub(crate) use properties;
#[path = "../../../native/src/bin/shared/mm_child.rs"]
mod child;

fn owner(slot: Slot) -> Binding {
    Binding {
        slot,
        generation: 3 + u64::from(slot.number()),
    }
}
fn hex(data: &[u8]) -> String {
    let mut value = String::new();
    for byte in data {
        write!(value, "{byte:02x}").unwrap();
    }
    value
}
fn wait(start: Instant) {
    assert!(start.elapsed() < Duration::from_secs(30));
    std::thread::sleep(Duration::from_micros(250));
}
struct Private(PathBuf);
impl Drop for Private {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
struct Trial {
    inbox: Inbox,
    service: Service,
    archive: Option<Delete>,
    mirror: bool,
    ordered: bool,
    transitions: Vec<String>,
    backend: Backend,
    root: Private,
    serial: u64,
    tick: u64,
    held: bool,
    routed: BTreeSet<String>,
}
impl Trial {
    fn clock(tick: u64) -> Clock {
        Clock {
            boottime_ns: tick,
            realtime_ns: SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos() as u64,
        }
    }
    fn new(mode: &str) -> Self {
        // Independent replays in the same process must never share storage.
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let index = NEXT.fetch_add(1, Ordering::Relaxed);
        let held = mode == "hold";
        #[cfg(not(test))]
        let parent = PathBuf::from(std::env::var_os("TMPDIR").expect("private TMPDIR required"));
        #[cfg(test)]
        let parent = std::env::var_os("TMPDIR")
            .or_else(|| std::env::var_os("EVIDENCE"))
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let path = parent.join(format!("receive-{}-{index}", std::process::id()));
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        let root = Private(path);
        for sub in ["spool", "journal"] {
            DirBuilder::new()
                .mode(0o700)
                .create(root.0.join(sub))
                .unwrap();
        }
        if let Some(history) = mode.strip_prefix("history ") {
            let (lane, body) = history.split_once(' ').unwrap();
            let slot = match lane {
                "1" => Some(Slot::One),
                "2" => Some(Slot::Two),
                "legacy" => None,
                _ => panic!("unexpected historical lane"),
            };
            let name = a22x_telephony::sms_store::file_name(slot, body).unwrap();
            let dir = root.0.join("spool/inbox");
            DirBuilder::new().mode(0o700).create(&dir).unwrap();
            let mut file = File::options()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(dir.join(name))
                .unwrap();
            writeln!(file, "{body}").unwrap();
        }
        let mut backend = Backend::new(NonZeroU32::MIN);
        for slot in Slot::ALL {
            backend
                .update_line(Line {
                    owner: owner(slot),
                    state: LineState::Home,
                })
                .unwrap();
        }
        backend.drain().for_each(drop);
        let tick = 4_000_000_000;
        let inbox = Inbox::attach(
            &mut backend,
            File::open(root.0.join("spool")).unwrap(),
            File::open(root.0.join("journal")).unwrap(),
            Self::clock(tick),
        )
        .unwrap();
        Self {
            inbox,
            service: Service::new(match mode {
                "send" => Routing::LegacySend,
                "mirror" => Routing::LegacyMirror,
                _ => Routing::Explicit,
            }),
            mirror: mode == "mirror",
            ordered: matches!(mode, "mirror" | "send" | "ordered"),
            transitions: Vec::new(),
            archive: None,
            backend,
            root,
            tick,
            serial: 0,
            held,
            routed: BTreeSet::new(),
        }
    }
    fn queue(&mut self, input: &str) {
        self.queue_from(input, owner);
    }
    fn queue_from(&mut self, input: &str, expected_owner: impl Fn(Slot) -> Binding) {
        let rows = input.replace(';', "\n");
        let expected = rows
            .lines()
            .map(|line| {
                let mut fields = line.split(' ');
                let seq: u32 = fields.next().unwrap().parse().unwrap();
                let slot =
                    Slot::try_from(fields.next().unwrap().parse::<u8>().unwrap() + 1).unwrap();
                (expected_owner(slot), seq)
            })
            .collect::<Vec<_>>();
        let mut receipts = Vec::new();
        self.inbox
            .queue(&mut self.backend, Self::clock(self.tick), rows.as_bytes())
            .unwrap();
        let start = Instant::now();
        while !self
            .inbox
            .poll_writer(&mut self.backend, |binding, seq| {
                receipts.push((binding, seq));
                Ok(())
            })
            .unwrap()
        {
            wait(start)
        }
        assert_eq!(receipts, expected);
    }
    fn delete(&mut self, lane: &str, foreign: bool) {
        let slot = Slot::try_from(lane.parse::<u8>().unwrap()).unwrap();
        let view = self.inbox.snapshot(&self.backend, owner(slot)).unwrap();
        assert_eq!(view.len(), 1);
        let id = view[0].object.id;
        self.serial += 1;
        let caller = if foreign {
            if slot == Slot::One {
                Slot::Two
            } else {
                Slot::One
            }
        } else {
            slot
        };
        let call = Call {
            owner: owner(caller),
            serial: self.serial,
        };
        let request = self.service.prepare(
            &mut self.backend,
            Some(&self.inbox),
            call,
            Context::default(),
            Method::Delete(id),
        );
        if foreign && !(self.mirror && slot == Slot::Two) {
            assert_eq!(request, Err(a22x_telephony::Error::InvalidArgs));
            self.transitions.push("InvalidArgs".to_owned());
            return;
        }
        let Admission::Archive(delete) = request.unwrap() else {
            panic!("missing archive")
        };
        assert_eq!(delete.message.owner, owner(slot));
        self.archive = Some(delete);
        self.inbox
            .delete(&mut self.backend, id, self.serial)
            .unwrap();
        assert!(self.inbox.snapshot(&self.backend, owner(slot)).unwrap()[0].pending);
    }
    fn targets(&mut self, message: a22x_sms_service::Message, sign: char) {
        for slot in Slot::ALL {
            if message.targets.contains(slot) {
                self.transitions.push(format!("{sign}{}", slot.number()));
            }
        }
    }
    fn settle(&mut self, deleting: bool) {
        let mut completed = false;
        let start = Instant::now();
        loop {
            let update = self
                .inbox
                .poll_with(
                    &mut self.backend,
                    Self::clock(self.tick),
                    &mut || {
                        self.serial += 1;
                        self.serial
                    },
                    &mut |binding, record| {
                        assert_eq!(binding, owner(Slot::One));
                        assert_eq!(record.slot(), Some(Slot::One));
                        assert!(self.routed.insert(record.name.clone()));
                        Ok(self.held)
                    },
                )
                .unwrap();
            for id in update.added {
                let message = self
                    .service
                    .received(&self.backend, &self.inbox, id)
                    .unwrap();
                assert!(message.received && message.targets.contains(message.owner.slot));
                self.targets(message, '+');
            }
            if let Some(done) = update.completion {
                assert!(!completed && deleting);
                assert_eq!(done.result, Ok(()));
                assert_eq!(done.serial, self.serial);
                assert_eq!(update.removed, [done.id]);
                let archived = self
                    .service
                    .archived(
                        &self.backend,
                        self.archive.take().unwrap(),
                        self.serial,
                        &done,
                    )
                    .unwrap();
                assert_eq!(archived.result, Ok(()));
                self.targets(archived.delete.message, '-');
                completed = true;
            }
            if !self.inbox.busy() {
                break;
            }
            wait(start)
        }
        assert_eq!(deleting, completed);
    }
    fn names(&self, sub: &str) -> String {
        let path = self.root.0.join("spool").join(sub);
        if !path.exists() {
            return String::new();
        }
        let mut names = fs::read_dir(path)
            .unwrap()
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        names.sort();
        names.join(",")
    }
    // A client may have local drafts on the same modem. The standard list
    // can include aliases, but the committed incoming view must never do so.
    fn catalogue(&mut self, out: &mut impl Write) {
        use a22x_telephony::subscription::Service as Preference;
        self.backend.prefer(Preference::Messaging, Slot::Two);
        let mut drafts = Vec::new();
        for slot in Slot::ALL {
            self.serial += 1;
            let make = Method::Create {
                number: "00".to_owned(),
                text: format!("D{}", slot.number()),
                options: Default::default(),
            };
            let Admission::Created(message) = self
                .service
                .prepare(
                    &mut self.backend,
                    Some(&self.inbox),
                    Call {
                        owner: owner(slot),
                        serial: self.serial,
                    },
                    Context::default(),
                    make,
                )
                .unwrap()
            else {
                panic!("expected local draft")
            };
            assert!(!message.received && !self.inbox.owns(message.id));
            self.targets(message, 'd');
            drafts.push((slot, message.id));
        }
        let mut lists = Vec::new();
        for slot in Slot::ALL {
            let committed = self.inbox.snapshot(&self.backend, owner(slot)).unwrap();
            assert_eq!(committed.len(), 1);
            let visible = self.service.list(&self.backend, slot);
            let entries = visible
                .into_iter()
                .map(|id| {
                    let o = self.backend.object(id).unwrap();
                    assert!(o.state == State::Sms(SmsState::Draft) || self.inbox.owns(id));
                    format!("{}:{}", o.owner.slot.number(), o.text.as_deref().unwrap())
                })
                .collect::<Vec<_>>();
            lists.push(entries.join(","));
        }
        for (slot, id) in drafts {
            self.serial += 1;
            let call = Call {
                owner: owner(slot),
                serial: self.serial,
            };
            let Admission::Deleted(removed) = self
                .service
                .prepare(
                    &mut self.backend,
                    Some(&self.inbox),
                    call,
                    Context::default(),
                    Method::Delete(id),
                )
                .unwrap()
            else {
                panic!("local draft required no archive")
            };
            self.targets(removed, '-');
            self.serial += 1;
            assert_eq!(
                self.service.prepare(
                    &mut self.backend,
                    Some(&self.inbox),
                    Call {
                        serial: self.serial,
                        ..call
                    },
                    Context::default(),
                    Method::Delete(id)
                ),
                Err(a22x_telephony::Error::NotFound)
            );
        }
        assert_eq!(self.backend.drain().count(), 4);
        self.transitions.sort();
        writeln!(
            out,
            "{};{};NotFound|",
            lists.join(";"),
            self.transitions.join(",")
        )
        .unwrap();
        self.transitions.clear();
    }
    fn report(&mut self, out: &mut impl Write) {
        let mut messages = Vec::new();
        let mut events = Vec::new();
        let mut storage = Vec::new();
        for slot in Slot::ALL {
            let view = self.inbox.snapshot(&self.backend, owner(slot)).unwrap();
            let ids = self.service.list(&self.backend, slot);
            let mut view = view;
            if self.mirror && slot == Slot::One {
                view.extend(
                    self.inbox
                        .snapshot(&self.backend, owner(Slot::Two))
                        .unwrap(),
                );
                view.sort_by_key(|item| item.object.id);
            }
            assert_eq!(
                ids,
                view.iter().map(|item| item.object.id).collect::<Vec<_>>()
            );
            for item in view {
                let object = item.object;
                assert!(
                    object.owner == owner(slot)
                        || (self.mirror && slot == Slot::One && object.owner == owner(Slot::Two))
                );
                assert_eq!(object.direction, Direction::Incoming);
                assert_eq!(object.state, State::Sms(SmsState::Received));
                assert!(!item.pending && item.data.is_none());
                let visible = self
                    .service
                    .view(&self.backend, Some(&self.inbox), object.id)
                    .unwrap();
                assert_eq!(visible.timestamp, Some(item.timestamp));
                assert_eq!(visible.data, item.data);
                assert!(!visible.pending_delete && visible.message.received);
                assert_eq!(visible.message.owner, object.owner);
                assert!(visible.message.targets.contains(slot));
                let (iface, fields) = child::mm_child(object);
                assert_eq!(iface, SMS);
                assert_eq!(fields["Number"].0.as_str(), Some(object.number.as_str()));
                assert_eq!(fields["Text"].0.as_str(), object.text.as_deref());
                let state = fields["State"].0.as_u64().unwrap();
                assert_eq!(state, u64::from(visible.state.mm()));
                let kind = fields["PduType"].0.as_u64().unwrap();
                storage.push(format!(
                    "{}/{}",
                    slot.number(),
                    fields["Storage"].0.as_u64().unwrap()
                ));
                messages.push(format!(
                    "{}/{state}/{kind}/{}/{}/{}/{}",
                    slot.number(),
                    hex(object.number.as_bytes()),
                    hex(object.text.as_ref().unwrap().as_bytes()),
                    item.timestamp,
                    item.files.len()
                ));
            }
        }
        for change in self.backend.drain() {
            match change {
                Change::Added {
                    direction: Direction::Incoming,
                    state: State::Sms(SmsState::Received),
                    owner,
                    ..
                } => events.push(format!("+{}", owner.slot.number())),
                Change::Removed {
                    state: State::Sms(SmsState::Received),
                    owner,
                    ..
                } => events.push(format!("-{}", owner.slot.number())),
                _ => panic!("unexpected backend transition"),
            }
        }
        if !self.ordered {
            messages.sort()
        }
        events.sort();
        self.transitions.sort();
        if !self.mirror {
            assert_eq!(
                self.transitions
                    .iter()
                    .filter(|v| *v != "InvalidArgs")
                    .collect::<Vec<_>>(),
                events.iter().collect::<Vec<_>>()
            );
        }
        let events = std::mem::take(&mut self.transitions);
        let routed = self.routed.iter().cloned().collect::<Vec<_>>().join(",");
        writeln!(
            out,
            "{}|{}|{}|{}|{}|{}",
            messages.join(","),
            events.join(","),
            routed,
            self.names("inbox"),
            self.names("read"),
            storage.join(",")
        )
        .unwrap();
    }
}
fn replay(input: impl BufRead, mut out: impl Write) {
    let mut current = None;
    for line in input.lines() {
        let command = line.unwrap();
        let (op, args) = command.split_once(' ').unwrap_or((&command, ""));
        if op == "new" {
            current = Some(Trial::new(args));
        }
        let t = current.as_mut().unwrap();
        match op {
            "new" | "poll" => (),
            "catalogue" => {
                t.catalogue(&mut out);
                continue;
            }
            "batch" => t.queue(args),
            "delete" | "foreign" => t.delete(args, op == "foreign"),
            "before" => t.tick = t.inbox.deadline_ns().unwrap() - 1,
            "expired" => t.tick = t.inbox.deadline_ns().unwrap(),
            _ => panic!("unexpected synthetic test"),
        }
        t.settle(t.archive.is_some());
        t.report(&mut out);
    }
}

fn main() {
    replay(io::stdin().lock(), io::stdout().lock());
}

#[cfg(test)]
mod d18;
#[cfg(test)]
mod tests;
