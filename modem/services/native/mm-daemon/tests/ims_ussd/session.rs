use super::*;
use transport::SecFrame;
use ussd::{Consumers, Floors, LegacyRows, Ownership, Sec, Snapshot};

#[derive(Default)]
struct Observers {
    floors: Floors,
    finish: bool,
}
impl Consumers for Observers {
    fn legacy_cb(&mut self, data: LegacyRows<'_>) -> Result<()> {
        mark(format!("legacy:{}", hex(data.selected.as_bytes())));
        Ok(())
    }
    fn cs_verdict(&mut self, seq: u32, code: u16) -> bool {
        note(format!("managed:{seq}"));
        mark(format!("verdict:{code}"));
        !self.finish
    }
}
pub struct Session {
    work: Work,
    backend: Backend,
    pending: BTreeMap<u64, (Binding, Message)>,
    serial: u64,
    observers: Observers,
    defer: bool,
    public: BTreeMap<u64, u64>,
}

fn visible_result(request: &Message, owner: Binding, serial: u64, result: Result<Response>) {
    let slot = owner.slot as usize;
    let empty = matches!(result, Ok(Response::Empty));
    match api::reply(request, result) {
        Ok(_) if empty => mark(format!("empty:{serial}:{slot}")),
        Ok(m) => {
            let text = m.read1::<String>().unwrap();
            mark(format!("ok:{serial}:{slot}:{}", hex(text.as_bytes())));
        }
        Err(e) => mark(format!(
            "err:{serial}:{slot}:{}:{}",
            e.errorname().rsplit('.').next().unwrap(),
            hex(e.description().as_bytes())
        )),
    }
}
impl Session {
    pub fn new() -> Self {
        let mut backend = Backend::new(NonZeroU32::new(1).unwrap());
        let mut ussd = ussd::State::new();
        for slot in Slot::ALL {
            let owner = Binding {
                slot,
                generation: 7 + slot as u64,
            };
            backend
                .update_line(Line {
                    owner,
                    state: LineState::Home,
                })
                .unwrap();
            ussd.bind_at(owner, 0, clocks().unwrap()).unwrap();
        }
        let mut work = Work::new(Some(Transport {
            raw: Some(Vec::new()),
            tag: 100,
            ..Transport::default()
        }));
        work.ussd = ussd;
        Self {
            work,
            backend,
            pending: BTreeMap::new(),
            serial: 0,
            observers: Observers::default(),
            defer: false,
            public: BTreeMap::new(),
        }
    }
    fn current(&mut self) -> bool {
        let result = self
            .work
            .ussd
            .current_at(clocks().unwrap(), |slot| {
                let line = self.backend.line(slot);
                note(format!("check:{}:{}", slot as usize, line.owner.generation));
                line.state.unlocked().then_some(line.owner)
            })
            .unwrap();
        match result {
            Ownership::Idle => {
                note("idle".into());
                true
            }
            Ownership::Current(_) => true,
            Ownership::Withdrawn { owner, update } => {
                assert!(update.cleanup.is_none());
                self.work.ussd_update(owner, update);
                self.work.dialogue = None;
                note("withdrawn".into());
                false
            }
        }
    }
    fn publish(&mut self) {
        for slot in Slot::ALL {
            let changes = std::mem::take(&mut self.work.ussd_changed[slot as usize]);
            if changes != ussd::Changed::default() {
                mark(format!(
                    "props:{}:{}",
                    slot as usize,
                    prop(&self.work.ussd, slot)
                ));
            }
        }
        for item in std::mem::take(&mut self.work.completed) {
            let serial = *self.public.get(&item.serial).unwrap_or(&item.serial);
            let Some((owner, msg)) = self.pending.remove(&serial) else {
                note(format!("not-admitted:{}", item.serial));
                continue;
            };
            assert_eq!(owner, item.owner);
            note(format!("completed:{}:{}", item.serial, owner.slot as usize));
            let result = if self.backend.line(owner.slot).owner == owner {
                item.result
            } else {
                Err(Error::WrongState)
            };
            visible_result(&msg, owner, serial, result);
        }
        if let Some(marker) = self
            .work
            .session
            .filter(|m| !self.work.ussd.bound(m.owner) && self.work.ussd.uncertain().is_none())
        {
            self.work.io().unwrap().settle(marker).unwrap();
            self.work.session = None;
        }
    }
    fn receipt(&mut self) {
        if let Some(a) = self.work.io().unwrap().receipt.pop_front() {
            let (marker, ticket) = self.work.dialogue.expect("receipt for unissued request");
            assert!(a == marker);
            note(format!("receipt:{}", a.tag));
            self.work
                .dispatch_ussd(marker, ticket, Outcome::Confirmed)
                .unwrap()
        }
    }
    fn request(&mut self, slot: Slot, op: &str, text: &str) {
        self.serial += 1;
        let serial = self.serial;
        let path = bus::modem(slot);
        let mut msg = Message::new_method_call(bus::MM, path.clone(), bus::USSD, op).unwrap();
        if op != "Cancel" {
            msg = msg.append1(text);
        }
        msg.set_serial(u32::try_from(serial).unwrap());
        let cmd = match api::decode(&self.backend, &path, bus::USSD, op, &msg) {
            Ok(command) => command,
            Err(e) => {
                let owner = self.backend.line(slot).owner;
                note(format!("decode:{e:?}"));
                visible_result(&msg, owner, serial, Err(e));
                return;
            }
        };
        let owner = cmd.owner;
        assert_eq!(owner.slot, slot);
        let mm = self.work.next_serial().unwrap();
        assert!(self.public.insert(mm, serial).is_none());
        if self.work.ussd.ussi_selected() && slot == Slot::One && op == "Initiate" {
            self.work.ims_ussd.test_token = Some(support::TOKEN);
        }
        note(format!("daemon:{serial}:{mm}"));
        let outcome = self
            .work
            .request_ussd(&self.backend, owner, mm, false, &cmd.action);
        match outcome {
            Ok(Admission::Done(reply)) => visible_result(&msg, owner, serial, Ok(reply)),
            Err(e) => {
                note(format!("denied:{e:?}"));
                visible_result(&msg, owner, serial, Err(e))
            }
            Ok(Admission::Await(n)) => {
                assert_eq!(n, mm);
                assert!(self.pending.insert(serial, (owner, msg)).is_none());
                if !self.defer {
                    self.receipt();
                }
            }
        }
    }
    fn poll(&mut self, raw: Option<Vec<u8>>) {
        self.work.io().unwrap().raw = raw.clone();
        self.work.ussd_timer(true).unwrap();
        mark(format!(
            "cb:{}",
            u8::from(self.observers.floors.legacy_cb.is_none())
        ));
        mark("read".into());
        let result = (|| -> Result<()> {
            let snap = Snapshot::parse(raw.as_deref().ok_or(Error::Aborted)?)?;
            let mut floors = self.observers.floors;
            let shared = snap.share(Some(self.work.sec_floor), &mut floors, &mut self.observers);
            self.observers.floors = floors;
            shared?;
            let mut events = VecDeque::new();
            snap.visit_since(self.work.sec_floor, |row| {
                if let Some((slot, kind)) = row.event {
                    let owner = self.backend.line(slot).owner;
                    let (frame, data) = match kind {
                        Sec::Verdict([12, 7, 3, lo, hi, ..]) => (
                            SecFrame::Management(u16::from_le_bytes([*lo, *hi])),
                            Vec::new(),
                        ),
                        Sec::Verdict(v) => (SecFrame::Verdict, v.to_vec()),
                        Sec::Indication(v) => (SecFrame::Indication, v.to_vec()),
                        Sec::Other => (SecFrame::Other, Vec::new()),
                    };
                    events.push_back((
                        Event {
                            owner,
                            sequence: row.sequence,
                            stamp_ms: row.stamp_ms,
                            data,
                        },
                        frame,
                    ));
                }
                Ok(())
            })?;
            while let Some((event, frame)) = events.pop_front() {
                if let SecFrame::Management(code) = frame {
                    note(format!("management:{code}"));
                }
                let lane = event.owner.slot as usize;
                note(format!("row:{}:{lane}", event.sequence));
                self.work.ussd_event(&event, frame)?;
                note(format!(
                    "observed:{lane}:{}",
                    prop(&self.work.ussd, event.owner.slot)
                ));
            }
            Ok(())
        })();
        if let Err(e) = result {
            note(format!("scan:{e:?}"));
            mark(format!("fault:{e:?}"));
        }
        self.work.ussd_timer(false).unwrap();
        if self.work.ims.binding(Slot::One) == Some(support::A)
            && self.work.ims.readiness(support::A).worker
            && self.backend.line(Slot::One).owner == support::A
        {
            self.work
                .ims_ussd_refresh(&self.backend, support::A)
                .unwrap();
        }
    }
    pub fn step(&mut self, op: &str, slot: Slot, arg: &str) -> String {
        let mut ret = "ok";
        match op {
            "init" => (),
            "Initiate" | "Respond" | "Cancel" => self.request(slot, op, arg),
            "poll" => self.poll(Some(arg.as_bytes().to_vec())),
            "fail" => self.poll(None),
            "load" => self.work.io().unwrap().raw = Some(arg.as_bytes().to_vec()),
            "no-read" => self.work.io().unwrap().raw = None,
            "refuse" => self.work.io().unwrap().refuse = arg == "1",
            "legacy" => self.observers.floors.legacy_cb = arg.parse().ok(),
            "management" => {
                self.observers.finish = arg.ends_with('!');
                self.observers.floors.cs = arg.trim_end_matches('!').parse().ok()
            }
            "prepared" => {
                let mut line = self.backend.line(slot);
                let owner = line.owner;
                let now = clocks().unwrap();
                self.work
                    .ussd
                    .boundary(owner, 0, (now.monotonic_ns / 1_000_000) as u32)
                    .unwrap();
                let _unpublished = self
                    .work
                    .ussd
                    .prepare_mm(owner, 1, now, ussd::Request::Initiate("*00#"), false, true)
                    .unwrap();
                line.owner.generation += 1;
                self.backend.update_line(line).unwrap();
                assert!(!self.current());
                ret = "false";
                assert!(self.work.ussd.pending().is_none() && self.work.ussd.uncertain().is_none());
                assert!(self.work.io().unwrap().open.is_empty());
            }
            "blocked" => {
                let mut line = self.backend.line(slot);
                line.owner.generation += 1;
                line.state = LineState::Pin;
                self.backend.update_line(line).unwrap();
            }
            "replace" => {
                let mut line = self.backend.line(slot);
                line.owner.generation += 1;
                self.backend.update_line(line).unwrap();
            }
            "rebind" => self
                .work
                .ussd
                .bind_at(
                    self.backend.line(slot).owner,
                    self.work.sec_floor,
                    clocks().unwrap(),
                )
                .unwrap(),
            "ready" => worker::setup(&mut self.work, &mut self.backend).unwrap(),
            "event" => match worker::event(&mut self.work, &mut self.backend, arg) {
                Ok(()) => (),
                Err(Error::Stale)
                    if self.work.ussd.active().is_none()
                        && self.work.ussd.pending().is_none()
                        && self.pending.is_empty() =>
                {
                    note("stale-event".into())
                }
                Err(e) => panic!("unexpected event rejection {e:?}"),
            },
            "deny" => worker::WRITE.set(worker::Write::Deny),
            "short" => worker::WRITE.set(worker::Write::Short),
            "prewrite" | "current" => ret = if self.current() { "true" } else { "false" },
            "defer" => self.defer = arg == "1",
            "receipt" => self.receipt(),
            _ => panic!("unknown operation"),
        }
        self.publish();
        if self.work.ussd.uncertain().is_some() {
            let a = self.work.ussd.fence().unwrap();
            let io = self.work.io.as_ref().unwrap();
            assert!(io.unknown && self.work.ims_journal.holds(a.owner));
            assert_eq!(io.open.get(&a.io_serial.unwrap()), Some(&a.owner));
            note(format!("held:{}:{}", a.serial, a.io_serial.unwrap()));
        }
        ret.to_string()
    }
    pub fn snapshot(&self) -> String {
        let s = &self.work.ussd;
        let pending = self
            .pending
            .keys()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join("+");
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            prop(s, Slot::One),
            prop(s, Slot::Two),
            num(s.owner().map(|b| b.slot as u64)),
            if pending.is_empty() { "-" } else { &pending },
            num(s.deadline_ns().map(|x| x / 1_000_000)),
            self.work.sec_floor,
            num(self.observers.floors.legacy_cb.map(u64::from)),
            num(self.observers.floors.cs.map(u64::from)),
            u8::from(s.ussi_selected())
        )
    }
}
