//! Session API for libcallaudio. The existing MM owner retains all control.
//! On disappearance or indeterminate delivery, leave the bus without retry.
mod buses;
#[path = "../shared/ownership.rs"]
mod ownership;
#[path = "../shared/pinned.rs"]
mod pinned;

use a22x_telephony::unheard::{Known, Unheard};
use buses::Pair;
use dbus::{
    arg::{prop_cast, ArgType, PropMap, Variant},
    blocking::{BlockingSender, Connection},
    channel::Sender,
    Message, MessageType, MethodErr,
};
use ownership::Peer;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MM: &str = "org.freedesktop.ModemManager1";
const ROOT: &str = "/org/freedesktop/ModemManager1";
const CONTROL: &str = "org.a22x.CallAudio";
const AUDIO: &str = "org.mobian_project.CallAudio";
const PATH: &str = "/org/mobian_project/CallAudio";
const PROPS: &str = "org.freedesktop.DBus.Properties";
const INTROSPECT: &str = "org.freedesktop.DBus.Introspectable";
const PEER: &str = "org.freedesktop.DBus.Peer";
const UNKNOWN: u32 = 255;
const KEYS: [&str; 3] = ["AudioMode", "SpeakerState", "MicState"];
type Properties = BTreeMap<&'static str, Variant<u32>>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct State([u32; 3]);

impl State {
    fn properties(self, previous: Option<Self>) -> Properties {
        KEYS.iter()
            .enumerate()
            .filter(|(index, _)| previous.map(|s| s.0[*index]) != Some(self.0[*index]))
            .map(|(index, key)| (*key, Variant(self.0[index])))
            .collect()
    }
    fn refresh(&mut self, values: &PropMap) -> Result<()> {
        let read = |name: &str, invert: bool| -> Result<u32> {
            if !values.contains_key(name) {
                return Ok(UNKNOWN);
            }
            let value = *prop_cast::<bool>(values, name).ok_or("invalid control property")?;
            Ok(u32::from(value ^ invert))
        };
        let speaker = read("Speaker", false)?;
        let mic = read("Mute", true)?;
        self.0[1] = speaker;
        self.0[2] = mic;
        Ok(())
    }
}

/// An error that MM itself answered, unlike a lost owner or a timeout.
fn refused(name: Option<&str>) -> bool {
    name.is_some_and(|name| name.starts_with("org.freedesktop.ModemManager1.Error."))
}

fn signature(m: &Message, types: &[ArgType]) -> bool {
    let mut args = m.iter_init();
    for t in types {
        if args.arg_type() != *t {
            return false;
        }
        args.next();
    }
    args.arg_type() == ArgType::Invalid
}

/// Interface and method in the words of this program, None for any other.
fn known(m: &Message) -> Option<Known> {
    let (interface, member) = (m.interface()?, m.member()?);
    [
        (AUDIO, "SelectMode"),
        (AUDIO, "EnableSpeaker"),
        (AUDIO, "MuteMic"),
        (PROPS, "Get"),
        (PROPS, "GetAll"),
        (PROPS, "Set"),
    ]
    .into_iter()
    .find(|known| *known == (&*interface, &*member))
}

struct Bridge<'a> {
    pair: &'a Pair,
    peer: Peer<'a>,
    state: State,
}

impl Bridge<'_> {
    fn emit(&self, previous: State) -> Result<()> {
        let changes = self.state.properties(Some(previous));
        if changes.is_empty() {
            return Ok(());
        }
        let msg = Message::new_signal(PATH, PROPS, "PropertiesChanged")?.append3(
            AUDIO,
            changes,
            Vec::<String>::new(),
        );
        self.pair.session.send(msg).map_err(|_| "signal delivery")?;
        Ok(())
    }

    fn refresh(&mut self) -> Result<()> {
        let bus = &self.pair.system;
        let (values,): (PropMap,) =
            pinned::proxy(bus, self.peer.owner, ROOT).method_call(PROPS, "GetAll", (CONTROL,))?;
        self.peer.verify(bus)?;
        self.state.refresh(&values)
    }

    /// Signals are hints. MM may publish a provisional value and immediately
    /// restore its previous state if the audio process declines a request.
    fn events(&mut self) -> Result<bool> {
        let channel = self.pair.system.channel();
        channel
            .read_write(Some(Duration::ZERO))
            .map_err(|_| "system disconnected")?;
        let mut dirty = false;
        while let Some(m) = channel.pop_message() {
            if self.peer.lost(&m) {
                return Err("MM owner changed".into());
            }
            if m.msg_type() == MessageType::Signal
                && m.sender().as_deref() == Some(self.peer.owner)
                && m.path().as_deref() == Some(ROOT)
                && m.interface().as_deref() == Some(PROPS)
                && m.member().as_deref() == Some("PropertiesChanged")
                && m.read1::<&str>().ok() == Some(CONTROL)
            {
                dirty = true;
            }
        }
        Ok(dirty)
    }

    fn set(&mut self, member: &str, value: bool) -> Result<bool> {
        let bus = &self.pair.system;
        self.peer.verify(bus)?;
        self.events()?;
        let mut call =
            Message::new_method_call(self.peer.owner, ROOT, CONTROL, member)?.append1(value);
        call.set_auto_start(false);
        let reply = match bus.send_with_reply_and_block(call, Duration::from_secs(3)) {
            Ok(reply) => reply,
            // Without a call there is nothing to switch and MM refuses. That
            // is an answer: compare what MM shows, and keep this service.
            Err(error) if refused(error.name()) => {
                self.events()?;
                self.refresh()?;
                return Ok(self.shows(member, value));
            }
            Err(error) => return Err(error.into()),
        };
        if reply.sender().as_deref() != Some(self.peer.owner)
            || !signature(&reply, &[ArgType::Boolean])
        {
            return Err("unconfirmed control result".into());
        }
        let ok = reply.read1::<bool>()?;
        self.events()?;
        self.refresh()?;
        Ok(ok && self.shows(member, value))
    }

    fn shows(&self, member: &str, value: bool) -> bool {
        let observed = if member == "SetSpeaker" {
            self.state.0[1]
        } else {
            self.state.0[2]
        };
        observed == u32::from(value ^ (member == "SetMute"))
    }

    fn handle(&mut self, m: &Message) -> Result<Message> {
        use ArgType::{Boolean, String as Str, UInt32};
        let reply = || m.method_return();
        let err = |name: &'static str| MethodErr::from((name, "request refused")).to_message(m);
        let invalid = || err("org.freedesktop.DBus.Error.InvalidArgs");
        let sender = m.sender().ok_or("missing sender")?;
        if !sender.starts_with(':')
            || buses::uid(&self.pair.session, &sender).ok() != Some(self.pair.local)
        {
            return Ok(err("org.freedesktop.DBus.Error.AccessDenied"));
        }
        if m.path().as_deref() != Some(PATH) {
            return Ok(err("org.freedesktop.DBus.Error.UnknownObject"));
        }
        let iface = m.interface();
        let member = m.member();
        let action = (iface.as_deref(), member.as_deref());
        let mut old = self.state;
        let result = match action {
            (Some(INTROSPECT), Some("Introspect")) if signature(m, &[]) => {
                reply().append1(include_str!("contract.xml"))
            }
            (Some(PEER), Some("Ping")) if signature(m, &[]) => reply(),
            (Some(PROPS), Some("GetAll"))
                if signature(m, &[Str]) && m.read1::<&str>()? == AUDIO =>
            {
                reply().append1(self.state.properties(None))
            }
            (Some(PROPS), Some("Get")) if signature(m, &[Str, Str]) => {
                let (interface, key) = m.read2::<&str, &str>()?;
                if interface != AUDIO {
                    invalid()
                } else if let Some(value) = self.state.properties(None).get(key) {
                    reply().append1(*value)
                } else {
                    err("org.freedesktop.DBus.Error.UnknownProperty")
                }
            }
            (Some(PROPS), Some("Set")) if signature(m, &[Str, Str, ArgType::Variant]) => {
                err("org.freedesktop.DBus.Error.PropertyReadOnly")
            }
            (Some(AUDIO), Some("SelectMode")) if signature(m, &[UInt32]) => {
                let mode = m.read1::<u32>()?;
                if mode > 1 {
                    return Ok(reply().append1(false));
                }
                let accepted = if mode == 0 {
                    let speaker = self.set("SetSpeaker", false)?;
                    let mic = self.set("SetMute", false)?;
                    self.emit(old)?;
                    old = self.state;
                    speaker && mic && self.state.0[1..] == [0, 1]
                } else {
                    true
                };
                self.state.0[0] = mode;
                reply().append1(accepted)
            }
            (Some(AUDIO), Some("EnableSpeaker" | "MuteMic")) if signature(m, &[Boolean]) => {
                let target = if action.1 == Some("EnableSpeaker") {
                    "SetSpeaker"
                } else {
                    "SetMute"
                };
                reply().append1(self.set(target, m.read1::<bool>()?)?)
            }
            (Some(AUDIO), Some("SelectMode" | "EnableSpeaker" | "MuteMic"))
            | (Some(PROPS), Some("Get" | "GetAll" | "Set"))
            | (Some(PEER), Some("Ping"))
            | (Some(INTROSPECT), Some("Introspect")) => invalid(),
            _ => err("org.freedesktop.DBus.Error.UnknownMethod"),
        };
        self.emit(old)?;
        Ok(result)
    }

    fn serve(mut self) -> Result<()> {
        let session = &self.pair.session;
        let system = &self.pair.system;
        self.peer.watch(system)?;
        system.add_match_no_cb(&format!("type='signal',sender='{}',interface='{PROPS}',path='{ROOT}',member='PropertiesChanged',arg0='{CONTROL}'",self.peer.owner))?;
        self.refresh()?;
        if self.state.0[1..] == [UNKNOWN, UNKNOWN] {
            return Err("absent audio interface".into());
        }
        self.pair.claim(AUDIO)?;
        self.peer.verify(system)?;
        if self.events()? {
            self.refresh()?;
        }
        READY.store(true, Ordering::Relaxed);
        println!("READY");
        let mut unheard = Unheard::default();
        loop {
            let old = self.state;
            let dirty = self.events()?;
            if dirty {
                self.refresh()?;
                self.emit(old)?;
            }
            let channel = session.channel();
            channel
                .read_write(Some(Duration::ZERO))
                .map_err(|_| "session disconnected")?;
            if let Some(request) = channel.pop_message() {
                if request.msg_type() == MessageType::MethodCall && request.get_no_reply() {
                    if let Some(line) = unheard.line(known(&request)) {
                        eprintln!("a22x-callaudio: {line}");
                    }
                } else if request.msg_type() == MessageType::MethodCall {
                    let result = self.handle(&request);
                    let response = match result {
                        Ok(response) => response,
                        Err(error) => {
                            let refused = MethodErr::failed(&"unconfirmed audio request")
                                .to_message(&request);
                            let _ = session.send(refused);
                            channel.flush();
                            return Err(error);
                        }
                    };
                    session.send(response).map_err(|_| "session reply")?;
                }
                continue;
            }
            if !dirty {
                self.pair.wait()?
            }
        }
    }
}

fn run(args: &[String]) -> Result<()> {
    if args == ["--version"] {
        println!("a22x-callaudio 0.1.0");
        return Ok(());
    }
    if args == ["--help"] {
        println!("a22x-callaudio --session");
        return Ok(());
    }
    let pair = Pair::select(args)?;
    let peer = Peer::new(MM, &pair.owner, &pair.pid)?;
    Bridge {
        pair: &pair,
        peer,
        state: State([0, UNKNOWN, UNKNOWN]),
    }
    .serve()
}

/// The name is owned and requests are answered.
static READY: AtomicBool = AtomicBool::new(false);

/// The session asks for this service while the modem service is still
/// starting. A dialer that is refused then has no call audio until the next
/// login, so look again for a moment. Nothing is repeated once it was ready.
fn patient(args: &[String], limit: Duration) -> Result<()> {
    let start = Instant::now();
    loop {
        match run(args) {
            Err(_) if !READY.load(Ordering::Relaxed) && start.elapsed() < limit => {
                std::thread::sleep(Duration::from_millis(200));
            }
            other => return other,
        }
    }
}

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).take(9).collect();
    let args: Option<Vec<_>> = args.into_iter().map(|arg| arg.into_string().ok()).collect();
    let result = match args.as_deref() {
        // Only the real session waits, a wrong argument fails at once.
        Some([mode]) if mode == "--session" => {
            patient(&[mode.clone()], Duration::from_secs(10)).map_err(|e| e.to_string())
        }
        Some(args) => run(args).map_err(|e| e.to_string()),
        None => Err("invalid arguments".into()),
    };
    if let Err(reason) = result {
        eprintln!("a22x-callaudio: session unavailable ({reason})");
        std::process::exit(73)
    }
}
