//! Deliberately small, two-line MM authority. This process has no transport.
//! Mutations can only be recorded on a private D-Bus or left unanswered.
use super::*;
use dbus::blocking::stdintf::org_freedesktop_dbus::RequestNameReply;
use std::sync::{mpsc, Arc, Mutex};

const SIM: &str = "org.freedesktop.ModemManager1.Sim";
const BASE: &str = "org.freedesktop.ModemManager1.Modem";
const REG: &str = "org.freedesktop.ModemManager1.Modem.Modem3gpp";
const AUTH: &str = "org.a22x.ModemAuthority1";
const OM: &str = "org.freedesktop.DBus.ObjectManager";

fn value<T: RefArg + 'static>(v: T) -> Variant<Box<dyn RefArg>> {
    Variant(Box::new(v))
}
fn sim(slot: usize) -> Object<'static> {
    Object::from(if slot == 1 {
        "/org/freedesktop/ModemManager1/SIM/7"
    } else {
        "/org/freedesktop/ModemManager1/SIM/9"
    })
}
pub fn modem(slot: usize) -> Object<'static> {
    Object::from(if slot == 1 {
        "/org/freedesktop/ModemManager1/Modem/42"
    } else {
        "/org/freedesktop/ModemManager1/Modem/17"
    })
}
pub fn leg(slot: usize) -> Object<'static> {
    Object::from(format!("/org/freedesktop/ModemManager1/Call/{}", 41 + slot))
}
pub fn waiting(slot: usize) -> Object<'static> {
    Object::from(format!("/org/freedesktop/ModemManager1/Call/{}", 97 + slot))
}

#[derive(Clone, Copy, Default)]
pub enum Card {
    #[default]
    Ready,
    Absent,
    Pin,
    Puk,
}

#[derive(PartialEq, Debug)]
pub enum Argument {
    Tones(String),
    Waiting(Object<'static>),
}
#[derive(Clone, Copy)]
pub struct Voice {
    pub slot: usize,
    pub state: i32,
    pub number: &'static str,
    pub reason: i32,
}
impl Voice {
    pub fn incoming(slot: usize) -> Self {
        Self {
            slot,
            state: 3,
            number: "",
            reason: 2,
        }
    }
    fn fields(self) -> PropMap {
        PropMap::from([
            ("Number".into(), value(self.number.to_owned())),
            ("State".into(), value(self.state)),
            ("StateReason".into(), value(self.reason)),
            ("Multiparty".into(), value(false)),
            (
                "Direction".into(),
                value(if matches!(self.state, 0..=2) {
                    2i32
                } else {
                    1i32
                }),
            ),
        ])
    }
}

#[derive(Default)]
struct Model {
    call: Option<Voice>,
    other: Option<Voice>,
    cards: [Card; 2],
    unknown_registration: [bool; 2],
    profile: Option<(u32, u32)>,
    foreign: bool,
    timeout: bool,
    arguments: Vec<Argument>,
    generation: [u64; 2],
    submitted: Vec<(usize, u64, String)>,
    no_reply: bool,
}

impl Model {
    fn calls(&self) -> impl Iterator<Item = (Object<'static>, Voice)> {
        self.call
            .into_iter()
            .map(|c| (leg(c.slot), c))
            .chain(self.other.into_iter().map(|c| (waiting(c.slot), c)))
    }

    fn respond(&mut self, req: &Message) -> Option<Message> {
        assert!(!req.get_auto_start());
        let reply = req.method_return();
        let path = req.path().unwrap();
        let interface = req.interface().unwrap();
        let member = req.member().unwrap();
        let msg = match (&*interface, &*member) {
            (AUTH, "GetSnapshot") => {
                let lines: HashMap<_, _> = (1..=2)
                    .filter(|s| matches!(self.cards[*s - 1], Card::Ready))
                    .map(|s| (modem(s), (sim(s), s as u32, self.generation[s - 1], 65u32)))
                    .collect();
                let mut children = HashMap::new();
                for (child, c) in self.calls() {
                    let slot = if self.foreign && child == waiting(c.slot) {
                        3 - c.slot
                    } else {
                        c.slot
                    };
                    children.insert(child, (slot as u32, self.generation[slot - 1], false));
                }
                reply.append3(1u32, lines, children)
            }
            (AUTH, "VoiceOperations") => {
                assert_eq!(&*path, ROOT);
                assert_eq!(req.iter_init().arg_type(), dbus::arg::ArgType::Invalid);
                if let Some(profile) = self.profile {
                    reply.append1(profile)
                } else {
                    dbus::MethodErr::no_method("VoiceOperations").to_message(req)
                }
            }
            (OM, "GetManagedObjects") => {
                let mut objects = HashMap::new();
                for s in 1..=2 {
                    let (card, state, lock) = match self.cards[s - 1] {
                        Card::Ready => (sim(s), 8i32, 1u32),
                        Card::Absent => (Object::from("/"), 3, 0),
                        Card::Pin => (sim(s), 2, 2),
                        Card::Puk => (sim(s), 2, 4),
                    };
                    let fields = PropMap::from([
                        (
                            "DeviceIdentifier".into(),
                            value((if s == 1 { "a22x-modem" } else { "a22x-slot2" }).to_owned()),
                        ),
                        (
                            "Plugin".into(),
                            value((if s == 1 { "a22x" } else { "a22x-ipc1" }).to_owned()),
                        ),
                        ("Sim".into(), value(card)),
                        ("PowerState".into(), value(3u32)),
                        ("State".into(), value(state)),
                        ("UnlockRequired".into(), value(lock)),
                        ("CurrentCapabilities".into(), value(8u32)),
                        ("AccessTechnologies".into(), value(1u32 << 14)),
                    ]);
                    let registration = if self.unknown_registration[s - 1] {
                        4u32
                    } else {
                        1u32
                    };
                    let network =
                        PropMap::from([("RegistrationState".into(), value(registration))]);
                    objects.insert(modem(s), HashMap::from([(BASE, fields), (REG, network)]));
                }
                reply.append1(objects)
            }
            (PROPS, "Get") => {
                let (i, k) = req.read2::<String, String>().unwrap();
                match (i.as_str(), k.as_str()) {
                    (SIM, "Active") => reply.append1(Variant(true)),
                    (SIM, "EmergencyNumbers") => reply.append1(Variant(Vec::<String>::new())),
                    (CALL, "State") => reply.append1(Variant(
                        self.calls().find(|(p, _)| p == &path).unwrap().1.state,
                    )),
                    _ => panic!("unexpected property {i}.{k}"),
                }
            }
            (PROPS, "GetAll") => {
                assert_eq!(req.read1::<String>().unwrap(), CALL);
                let (_, call) = self.calls().find(|(p, _)| p == &path).unwrap();
                reply.append1(call.fields())
            }
            (VOICE, "ListCalls") => {
                let paths: Vec<_> = self
                    .calls()
                    .filter(|(_, c)| path == modem(c.slot))
                    .map(|(p, _)| p)
                    .collect();
                reply.append1(paths)
            }
            (AUTH, "Invoke") => {
                let mut input = req.iter_init();
                let line: Object = input.read().unwrap();
                let generation: u64 = input.read().unwrap();
                let target: Object = input.read().unwrap();
                let operation: String = input.read().unwrap();
                let args: Vec<Variant<Box<dyn RefArg>>> = input.read().unwrap();
                assert_eq!(input.arg_type(), dbus::arg::ArgType::Invalid);
                let call = self.call.unwrap();
                assert_eq!(line, modem(call.slot));
                assert_eq!(generation, self.generation[call.slot - 1]);
                assert_eq!(target, leg(call.slot));
                match operation.as_str() {
                    "SendDtmf" => {
                        assert_eq!(call.state, 4);
                        assert_eq!(args.len(), 1);
                        let text = args[0].0.as_any().downcast_ref::<String>().unwrap();
                        self.arguments.push(Argument::Tones(text.clone()));
                    }
                    "HoldAndAccept" | "HangupAndAccept" => {
                        assert_eq!(call.state, 4);
                        let other = self.other.unwrap();
                        assert_eq!((other.slot, other.state), (call.slot, 6));
                        assert_eq!(args.len(), 1);
                        let child = args[0]
                            .0
                            .as_any()
                            .downcast_ref::<Object<'static>>()
                            .unwrap();
                        assert_eq!(*child, waiting(call.slot));
                        self.arguments.push(Argument::Waiting(child.clone()));
                    }
                    "Hangup" => assert!(args.is_empty()),
                    _ => panic!("unexpected operation"),
                }
                self.submitted.push((call.slot, generation, operation));
                if self.no_reply {
                    return None;
                }
                if self.timeout {
                    return Some(
                        dbus::MethodErr::from((
                            "org.freedesktop.ModemManager1.Error.Core.Timeout",
                            "unconfirmed",
                        ))
                        .to_message(req),
                    );
                }
                reply.append1(Vec::<Variant<String>>::new())
            }
            _ => panic!("unexpected MM method {interface}.{member}"),
        };
        Some(msg)
    }
}

enum Event {
    Signal(Message),
    Release,
}
pub struct Source {
    pub name: String,
    state: Arc<Mutex<Model>>,
    events: mpsc::Sender<(Event, mpsc::SyncSender<()>)>,
}
impl Source {
    pub fn new(address: &str) -> Self {
        let bus = Connection::new_address(address).unwrap();
        assert_eq!(
            bus.request_name(MM, false, false, true).unwrap(),
            RequestNameReply::PrimaryOwner
        );
        let name = bus.unique_name().to_string();
        let data = Arc::new(Mutex::new(Model {
            generation: [1; 2],
            ..Default::default()
        }));
        let state = data.clone();
        let (events, rx) = mpsc::channel::<(Event, mpsc::SyncSender<()>)>();
        thread::spawn(move || {
            while let Ok(next) = bus.channel().blocking_pop_message(Duration::from_millis(3)) {
                if let Some(msg) = next.filter(|m| m.msg_type() == MessageType::MethodCall) {
                    assert_eq!(
                        msg.destination().as_deref(),
                        Some(bus.unique_name().as_ref())
                    );
                    let response = data.lock().unwrap().respond(&msg);
                    if let Some(reply) = response {
                        if bus.send(reply).is_err() {
                            break;
                        }
                        bus.channel().flush();
                    }
                }
                while let Ok((event, done)) = rx.try_recv() {
                    match event {
                        Event::Signal(s) => {
                            bus.send(s).unwrap();
                        }
                        Event::Release => {
                            bus.release_name(MM).unwrap();
                        }
                    }
                    // This barrier orders the notification ahead of the
                    // next client request without an arbitrary sleep.
                    let _: (String,) = bus
                        .with_proxy(DBUS, DAEMON, WAIT)
                        .method_call(DBUS, "GetId", ())
                        .unwrap();
                    done.send(()).unwrap();
                }
            }
        });
        Self {
            name,
            state,
            events,
        }
    }
    fn event(&self, event: Event) {
        let (tx, rx) = mpsc::sync_channel(0);
        self.events.send((event, tx)).unwrap();
        rx.recv_timeout(WAIT).unwrap();
    }
    pub fn emit(&self, s: Message) {
        self.event(Event::Signal(s))
    }
    pub fn release(&self) {
        self.event(Event::Release)
    }
    pub fn voice(&self, call: Option<Voice>) {
        self.state.lock().unwrap().call = call
    }
    pub fn secondary_call(&self, call: Voice) {
        self.state.lock().unwrap().other = Some(call);
        self.emit(
            Message::new_signal(modem(call.slot).to_string(), VOICE, "CallAdded")
                .unwrap()
                .append1(waiting(call.slot)),
        );
    }
    pub fn voice_profile(&self, version: u32, mask: u32) {
        self.state.lock().unwrap().profile = Some((version, mask));
    }
    pub fn foreign_waiter(&self, foreign: bool) {
        self.state.lock().unwrap().foreign = foreign;
    }
    pub fn unknown_registration(&self, slot: usize, unknown: bool) {
        self.state.lock().unwrap().unknown_registration[slot - 1] = unknown;
        self.emit(Message::new_signal(ROOT, AUTH, "Changed").unwrap());
    }
    // Independent of the transport receipt. The client must not infer the
    // outcome until it has received both states for the original objects.
    pub fn report_pair(&self, release: bool) {
        let mut state = self.state.lock().unwrap();
        let current = state.call.as_mut().unwrap();
        current.state = if release { 7 } else { 5 };
        current.reason = if release { 4 } else { 10 };
        state.other.as_mut().unwrap().state = 4;
        drop(state);
        self.emit(Message::new_signal(ROOT, AUTH, "Changed").unwrap());
    }
    pub fn timeout(&self) {
        self.state.lock().unwrap().timeout = true;
    }
    pub fn take_arguments(&self) -> Vec<Argument> {
        std::mem::take(&mut self.state.lock().unwrap().arguments)
    }
    pub fn replace(&self, slot: usize) {
        self.card(slot, Card::Ready);
    }
    pub fn card(&self, slot: usize, card: Card) {
        let mut state = self.state.lock().unwrap();
        state.generation[slot - 1] += 1;
        state.cards[slot - 1] = card;
        state.call = state.call.filter(|c| c.slot != slot);
        state.other = state.other.filter(|c| c.slot != slot);
        drop(state);
        self.emit(Message::new_signal(ROOT, AUTH, "Changed").unwrap());
    }
    pub fn pause(&self) {
        self.state.lock().unwrap().no_reply = true;
    }
    pub fn requests(&self) -> Vec<(usize, u64, String)> {
        self.state.lock().unwrap().submitted.clone()
    }
}
