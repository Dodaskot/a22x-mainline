//! Decode a normal MM operation or an Authority1 envelope exactly once.
//! Arguments keep the same wire types and duplicate-key validation.
use super::bus::*;
use a22x_telephony::{
    backend::{Backend, Direction, Id, SmsOptions, SmsState, State},
    subscription::{Binding, Slot},
    Error,
};
use dbus::{
    arg::{ArgType, Iter},
    Message, MethodErr,
};

#[path = "../../src/bin/shared/mm_options.rs"]
mod options;
#[path = "per_sim.rs"]
pub(crate) mod per_sim;
#[path = "sms_reply.rs"]
pub(crate) mod sms_reply;

pub fn child(id: Id, state: State) -> ObjectPath {
    let kind = if matches!(state, State::Call(..)) {
        "Call"
    } else {
        "SMS"
    };
    format!("{ROOT}/{kind}/{}", id.raw()).into()
}

pub enum Action {
    CreateCall(String),
    Create(String, String, SmsOptions),
    Start(Id),
    Answer(Id),
    Hangup(Id),
    HangupAll,
    SetHeld(Id, bool),
    /// Make this held call and the conversation one.
    Join(Id),
    Manage {
        release: bool,
    },
    SendDtmf(Id, String),
    #[cfg(not(feature = "service"))]
    Switch {
        active: Id,
        waiting: Id,
        release: bool,
    },
    DeleteCall(Id),
    Send(Id),
    Delete(Id),
    Initiate(String),
    Respond(String),
    Cancel,
}

pub struct Command {
    pub owner: Binding,
    pub action: Action,
}

type Result<T> = std::result::Result<T, Error>;
fn bad() -> Error {
    Error::InvalidArgs
}

// Enforce exact input signatures even for direct callers of decode. A
// successful recurse(Array) alone cannot distinguish empty av from empty as.
fn arguments(mut args: Iter<'_>, signature: &str) -> Result<()> {
    if signature.is_empty() {
        if args.arg_type() != ArgType::Invalid {
            return Err(bad());
        }
    } else if args.arg_type() == ArgType::Invalid || &*args.signature() != signature || args.next()
    {
        return Err(bad());
    }
    Ok(())
}

struct Fields {
    props: Props,
    unsupported: bool,
}

// A HashMap alone would silently choose one destination if an input
// dictionary contained duplicate entries. Check the original order first.
fn typed_fields(it: &mut Iter<'_>, voice: bool) -> Result<Fields> {
    let mut items = it.recurse(ArgType::Array).ok_or_else(bad)?;
    let mut props = Props::new();
    let mut names = std::collections::BTreeSet::new();
    let mut unsupported = false;
    while items.arg_type() != ArgType::Invalid {
        let mut item = items.recurse(ArgType::DictEntry).ok_or_else(bad)?;
        let key = item.read::<&str>().map_err(|_| bad())?;
        if !names.insert(key) {
            return Err(bad());
        }
        let mut inner = item.recurse(ArgType::Variant).ok_or_else(bad)?;
        let expected = match key {
            "number" => "s",
            "text" if !voice => "s",
            "data" if !voice => "ay",
            "validity" if !voice => "(uv)",
            "delivery-report-request" if !voice => "b",
            // The type and duplicate checks cover the full dictionary,
            // including fields we cannot honour. Never unpack their values.
            _ => {
                unsupported = true;
                items.next();
                continue;
            }
        };
        if &*inner.signature() != expected {
            return Err(bad());
        }
        // No recursively nested user variants may escape the validator.
        if expected == "(uv)" {
            let mut tuple = inner.recurse(ArgType::Struct).ok_or_else(bad)?;
            tuple.next();
            if tuple.recurse(ArgType::Variant).ok_or_else(bad)?.arg_type() != ArgType::UInt32 {
                return Err(bad());
            }
        }
        let value = item.read::<Value>().map_err(|_| bad())?;
        props.insert(key.to_owned(), value);
        items.next();
    }
    Ok(Fields { props, unsupported })
}
fn line(path: &str) -> Result<Slot> {
    Slot::ALL
        .into_iter()
        .find(|&slot| *modem(slot) == *path)
        .ok_or(Error::NotFound)
}
// A caller-supplied generation and a retained object must both designate
// the same live line. No preferred line is consulted on failure.
fn require(
    backend: &Backend,
    slot: Slot,
    object: Option<Binding>,
    guard: Option<Binding>,
) -> Result<Binding> {
    let current = backend.line(slot);
    if current.owner.generation == 0
        || !backend.speaks(current.owner)
        || guard.is_some_and(|g| g != current.owner)
        || object.is_some_and(|o| o != current.owner)
    {
        return Err(Error::WrongState);
    }
    Ok(current.owner)
}

// PerSim.check_send validates an unsent draft. The public Send method handles
// a queued attempt first (InProgress), even when its native object still
// looks like a draft. Neither check consumes a serial or reserves a write.
pub(crate) fn require_unsent(
    backend: &Backend,
    owner: Binding,
    id: Id,
    state: SmsState,
) -> Result<()> {
    let object = backend.object(id)?;
    if object.direction != Direction::Outgoing
        || object.state != State::Sms(SmsState::Draft)
        || state != SmsState::Draft
    {
        return Err(Error::WrongState);
    }
    require(backend, owner.slot, Some(object.owner), Some(owner))?;
    Ok(())
}

fn object(b: &Backend, path: &str) -> Result<(Binding, Id, bool)> {
    b.objects()
        .find(|o| *child(o.id, o.state) == *path)
        .map(|o| (o.owner, o.id, matches!(o.state, State::Call(..))))
        .ok_or(Error::NotFound)
}

fn route(member: &str, wrapped: bool) -> Result<(&'static str, &'static str)> {
    Ok(match member {
        "CreateCall" => (VOICE, "a{sv}"),
        "Create" => (MESSAGING, "a{sv}"),
        "Start" | "Accept" | "Hangup" => (CALL, ""),
        "Send" => (SMS, ""),
        "SendDtmf" if !wrapped => (CALL, "s"),
        "Initiate" | "Respond" => (USSD, "s"),
        "Cancel" => (USSD, ""),
        "Delete" if !wrapped => (MESSAGING, "o"),
        "DeleteCall" if !wrapped => (VOICE, "o"),
        "HangupAll" | "HoldAndAccept" | "HangupAndAccept" if !wrapped => (VOICE, ""),
        "A22xSetHeld" if !wrapped => (CALL, "b"),
        "JoinMultiparty" if !wrapped => (CALL, ""),
        _ => return Err(Error::Unsupported),
    })
}

#[cfg(test)]
pub fn decode(
    b: &Backend,
    path: &str,
    iface: &str,
    member: &str,
    message: &Message,
    #[cfg(not(feature = "service"))] voice_fixture: bool,
) -> Result<Command> {
    decode_with_generation(
        b,
        path,
        iface,
        member,
        message,
        #[cfg(not(feature = "service"))]
        voice_fixture,
        |owner, epoch| owner.generation == epoch,
    )
}

pub(crate) fn decode_with_generation(
    b: &Backend,
    path: &str,
    iface: &str,
    member: &str,
    message: &Message,
    #[cfg(not(feature = "service"))] voice_fixture: bool,
    current_epoch: impl FnOnce(Binding, u64) -> bool,
) -> Result<Command> {
    let mut args = message.iter_init();
    if iface == EXT {
        if path != ROOT || member != "Invoke" {
            return Err(Error::Unsupported);
        }
        let modem = args.read::<ObjectPath>().map_err(|_| bad())?;
        let generation = args.read::<u64>().map_err(|_| bad())?;
        let target = args.read::<ObjectPath>().map_err(|_| bad())?;
        let member = args.read::<String>().map_err(|_| bad())?;
        let (inner, signature) = match member.as_str() {
            #[cfg(not(feature = "service"))]
            "SendDtmf" if voice_fixture => (CALL, "s"),
            #[cfg(not(feature = "service"))]
            "HoldAndAccept" | "HangupAndAccept" if voice_fixture => (CALL, "o"),
            _ => route(&member, true)?,
        };
        arguments(args, "av")?;
        let mut values = args.recurse(ArgType::Array).ok_or_else(bad)?;
        let mut value = if signature.is_empty() {
            if values.arg_type() != ArgType::Invalid {
                return Err(bad());
            }
            None
        } else {
            let mut value = values.recurse(ArgType::Variant).ok_or_else(bad)?;
            if &*value.signature() != signature || values.next() {
                return Err(bad());
            }
            Some(value)
        };
        let slot = line(&modem)?;
        let current = require(b, slot, None, None)?;
        if generation == 0 || !current_epoch(current, generation) {
            return Err(Error::WrongState);
        }
        if !matches!(inner, CALL | SMS) && target != modem {
            return Err(bad());
        }
        ordinary(b, &target, inner, &member, value.as_mut(), Some(current))
    } else {
        let (expected, signature) = route(member, false)?;
        if iface != expected {
            return Err(Error::Unsupported);
        }
        arguments(args, signature)?;
        ordinary(
            b,
            path,
            iface,
            member,
            (!signature.is_empty()).then_some(&mut args),
            None,
        )
    }
}

fn ordinary(
    b: &Backend,
    target: &str,
    iface: &str,
    member: &str,
    arg: Option<&mut Iter<'_>>,
    guard: Option<Binding>,
) -> Result<Command> {
    let (owner, id) = if matches!(iface, CALL | SMS) {
        let (owner, id, voice) = object(b, target)?;
        let owner = require(b, owner.slot, Some(owner), guard)?;
        if voice != (iface == CALL) {
            return Err(bad());
        }
        (owner, Some(id))
    } else {
        (require(b, line(target)?, None, guard)?, None)
    };
    let action = match member {
        "CreateCall" | "Create" => {
            let Fields { props, unsupported } = typed_fields(arg.ok_or_else(bad)?, iface == VOICE)?;
            if unsupported {
                return Err(Error::Unsupported);
            }
            let n = options::field(&props, "number")?;
            if iface == VOICE {
                Action::CreateCall(n)
            } else {
                // D18 validates a destination before binary and validity
                // options. The backend still validates every direct draft.
                let number = a22x_telephony::sms_submit::normalize(&n)?;
                Action::Create(
                    number,
                    options::sms_text(&props)?,
                    options::sms_options(&props)?,
                )
            }
        }
        "DeleteCall" | "Delete" => {
            let path = arg
                .ok_or_else(bad)?
                .read::<ObjectPath>()
                .map_err(|_| bad())?;
            let (bound, id, voice) = object(b, &path)?;
            if bound != owner || voice != (iface == VOICE) {
                return Err(bad());
            }
            if voice {
                Action::DeleteCall(id)
            } else {
                Action::Delete(id)
            }
        }
        #[cfg(not(feature = "service"))]
        "HoldAndAccept" | "HangupAndAccept" if guard.is_some() => {
            let path = arg
                .ok_or_else(bad)?
                .read::<ObjectPath>()
                .map_err(|_| bad())?;
            let (bound, waiting, call) = object(b, &path)?;
            if bound != owner || !call {
                return Err(bad());
            }
            Action::Switch {
                active: id.ok_or_else(bad)?,
                waiting,
                release: member == "HangupAndAccept",
            }
        }
        "Start" => Action::Start(id.ok_or_else(bad)?),
        "Accept" => Action::Answer(id.ok_or_else(bad)?),
        "Hangup" => Action::Hangup(id.ok_or_else(bad)?),
        "Send" => Action::Send(id.ok_or_else(bad)?),
        "HoldAndAccept" | "HangupAndAccept" => Action::Manage {
            release: member == "HangupAndAccept",
        },
        "A22xSetHeld" => Action::SetHeld(
            id.ok_or_else(bad)?,
            arg.ok_or_else(bad)?.read::<bool>().map_err(|_| bad())?,
        ),
        "JoinMultiparty" => Action::Join(id.ok_or_else(bad)?),
        "HangupAll" => Action::HangupAll,
        "SendDtmf" => Action::SendDtmf(
            id.ok_or_else(bad)?,
            arg.ok_or_else(bad)?.read::<String>().map_err(|_| bad())?,
        ),
        "Initiate" | "Respond" => {
            let text = arg.ok_or_else(bad)?.read::<String>().map_err(|_| bad())?;
            if member == "Initiate" {
                Action::Initiate(text)
            } else {
                Action::Respond(text)
            }
        }
        "Cancel" => Action::Cancel,
        _ => return Err(Error::Unsupported),
    };
    Ok(Command { owner, action })
}

/// A deferred response stays bound to its original card and request.
pub struct Completion {
    pub owner: Binding,
    pub serial: u64,
    pub result: Result<Response>,
}

pub enum Response {
    Empty,
    /// The final Submit was accepted. Publish that state before a later
    /// send on the same line can change the uncertainty flag.
    SmsSent {
        id: Id,
        reference: u8,
    },
    Path(ObjectPath),
    Text(String),
    /// Fixed local diagnostic for an asynchronous CS USSD failure.
    UssdFailure(String),
}
pub fn reply(
    request: &Message,
    result: Result<Response>,
) -> std::result::Result<Message, MethodErr> {
    let ret = request.method_return();
    let output = result.map_err(|e| failure(e.mm()))?;
    let wrapped = request.interface().as_deref() == Some(EXT);
    Ok(match output {
        Response::UssdFailure(reason) => {
            return Err((format!("{MM}.Error.Core.Failed"), reason).into())
        }
        Response::Empty | Response::SmsSent { .. } if wrapped => ret.append1(Vec::<Value>::new()),
        Response::Path(p) if wrapped => ret.append1(vec![value(p)]),
        Response::Text(t) if wrapped => ret.append1(vec![value(t)]),
        Response::Empty | Response::SmsSent { .. } => ret,
        Response::Path(p) => ret.append1(p),
        Response::Text(t) => ret.append1(t),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use a22x_telephony::subscription::{Line, LineState, Selection};
    use std::{io::Read, num::NonZeroU32};

    fn model(slot: Slot, change: u8) -> Backend {
        let mut b = Backend::new(NonZeroU32::new(1).unwrap());
        for (s, generation) in [(Slot::One, 7), (Slot::Two, 11)] {
            b.update_line(Line {
                owner: Binding {
                    slot: s,
                    generation,
                },
                state: LineState::Home,
            })
            .unwrap();
        }
        let owner = b.line(slot).owner;
        let selection = Selection::Explicit(slot);
        let call = b.create_call(selection, "001".into()).unwrap();
        let sms = b
            .create_sms(selection, "002".into(), "fixture".into())
            .unwrap();
        match change {
            0 => (),
            1 => {
                b.delete(owner, call).unwrap();
                b.delete(owner, sms).unwrap();
            }
            2 | 3 => b
                .update_line(Line {
                    owner: Binding {
                        generation: owner.generation + 1,
                        ..owner
                    },
                    state: if change == 2 {
                        LineState::Home
                    } else {
                        LineState::Pin
                    },
                })
                .unwrap(),
            _ => panic!("unknown fixture"),
        }
        b.drain().for_each(drop);
        b
    }

    fn execute(b: &Backend, request: &Message, _fixture: bool) -> Result<Command> {
        decode(
            b,
            &request.path().unwrap(),
            &request.interface().unwrap(),
            &request.member().unwrap(),
            request,
            #[cfg(not(feature = "service"))]
            _fixture,
        )
    }

    #[test]
    fn exact_argument_count_and_array_type() {
        let b = model(Slot::One, 0);
        let m = modem(Slot::One);
        let call = |method| {
            Message::new_method_call(MM, ROOT, EXT, method)
                .unwrap()
                .append3(m.clone(), 7u64, m.clone())
                .append1("Cancel")
        };
        let empty = Vec::<Value>::new;
        assert!(execute(&b, &call("Invoke").append1(empty()), false).is_ok());
        for request in [
            call("Invoke").append1(Vec::<String>::new()),
            call("Invoke").append2(empty(), false),
            call("Invoke"),
            Message::new_method_call(MM, m.clone(), USSD, "Cancel")
                .unwrap()
                .append1(0u32),
            Message::new_method_call(MM, m.clone(), USSD, "Respond")
                .unwrap()
                .append2("x", 1u32),
        ] {
            assert!(matches!(
                execute(&b, &request, false),
                Err(Error::InvalidArgs)
            ));
        }
        assert!(matches!(
            execute(&b, &call("Other").append1(empty()), false),
            Err(Error::Unsupported)
        ));
        let wrong_path = Message::new_method_call(MM, m.clone(), EXT, "Invoke")
            .unwrap()
            .append3(m.clone(), 7u64, m)
            .append2("Cancel", empty());
        assert!(matches!(
            execute(&b, &wrong_path, false),
            Err(Error::Unsupported)
        ));
    }

    #[test]
    fn stage_voice_extensions_stay_separate() {
        use a22x_telephony::backend::Reason;
        let mut b = model(Slot::Two, 1);
        let owner = b.line(Slot::Two).owner;
        let active = b.incoming(owner, 1, "001".into(), None).unwrap();
        b.observe_call(owner, active, 4, Reason::Accepted, None)
            .unwrap();
        let waiting = b.incoming_waiting(owner, 2, "002".into()).unwrap();
        let target = child(active, b.object(active).unwrap().state);
        let other = child(waiting, b.object(waiting).unwrap().state);
        for (name, arg) in [
            ("SendDtmf", value("1".to_string())),
            ("HoldAndAccept", value(other.clone())),
            ("HangupAndAccept", value(other.clone())),
        ] {
            let msg = Message::new_method_call(MM, ROOT, EXT, "Invoke")
                .unwrap()
                .append3(modem(Slot::Two), 11u64, target.clone())
                .append2(name, vec![arg]);
            assert!(matches!(execute(&b, &msg, false), Err(Error::Unsupported)));
            #[cfg(feature = "service")]
            assert!(matches!(execute(&b, &msg, true), Err(Error::Unsupported)));
            #[cfg(not(feature = "service"))]
            match execute(&b, &msg, true).unwrap().action {
                Action::SendDtmf(id, digit) => {
                    assert_eq!((name, id, digit.as_str()), ("SendDtmf", active, "1"));
                }
                Action::Switch {
                    active: a,
                    waiting: w,
                    release,
                } => {
                    assert_eq!(
                        (a, w, release),
                        (active, waiting, name == "HangupAndAccept")
                    );
                }
                _ => panic!("unexpected fixture operation"),
            }
        }
    }

    // Hash the sorted (key, variant) pairs exactly as they are serialized.
    // This covers all public defaults, variant signatures and nested values.
    fn draft(owner: Binding, number: String, text: String, options: SmsOptions) -> Result<String> {
        let mut b = Backend::new(NonZeroU32::new(1).unwrap());
        b.update_line(Line {
            owner,
            state: LineState::Home,
        })?;
        let id = b.create_sms_with(Selection::Explicit(owner.slot), number, text, options)?;
        let object = b.object(id)?;
        assert_eq!(object.owner, owner);
        let (interface, fields) = mm_child(object);
        assert_eq!(interface, SMS);
        let mut rows: Vec<_> = fields.into_iter().collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        let mut message = Message::new_method_call(MM, ROOT, SMS, "Draft")
            .unwrap()
            .append1(rows);
        message.set_serial(1);
        let mut output = None;
        message
            .marshal(|bytes| {
                assert_eq!(bytes[0], b'l');
                let body = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
                output = Some(crate::sha::digest(&bytes[bytes.len() - body..]));
                Ok::<(), ()>(())
            })
            .unwrap();
        Ok(output.unwrap())
    }

    // Only the test binary consumes locally generated GVariant frames.
    // The full synthetic input is never logged. No bus or transport exists.
    fn result(b: &Backend, msg: &Message, probe: u8) -> Result<String> {
        use crate::sha::digest;
        if probe == 1 || probe == 2 {
            let fields = typed_fields(&mut msg.iter_init(), probe == 1)?;
            drop(fields);
            return Ok("typed".into());
        }
        let command = execute(b, msg, false)?;
        let action = match command.action {
            Action::CreateCall(n) => {
                let normalized = a22x_voice_service::cs::wire::normalize(&n)?;
                format!("CreateCall/{}", digest(normalized.as_bytes()))
            }
            Action::Create(n, text, o) => format!("Create/{}", draft(command.owner, n, text, o)?),
            Action::Start(id) => format!("Start/{}", id.raw()),
            Action::Answer(id) => format!("Accept/{}", id.raw()),
            Action::Hangup(id) => format!("Hangup/{}", id.raw()),
            Action::Send(id) => format!("Send/{}", id.raw()),
            Action::Initiate(s) => format!("Initiate/{}", digest(s.as_bytes())),
            Action::Respond(s) => format!("Respond/{}", digest(s.as_bytes())),
            Action::Cancel => "Cancel".to_string(),
            _ => panic!("unexpected operation"),
        };
        Ok(format!(
            "{}/{}/{}",
            command.owner.slot.number(),
            command.owner.generation,
            action
        ))
    }

    // Independent of the transport. A voice check stops at a fresh draft.
    fn admission(slot: Slot, flags: u8, msg: &Message) -> Result<String> {
        use a22x_voice_service::cs::{Gate, Intent, Request, State as Voice};
        let mut b = Backend::new(NonZeroU32::new(1).unwrap());
        let current = Binding {
            slot,
            generation: if slot == Slot::One { 7 } else { 11 },
        };
        let stale = Binding {
            generation: current.generation - 1,
            ..current
        };
        let other = Binding {
            slot: Slot::ALL[1 - slot as usize],
            ..current
        };
        b.update_line(Line {
            owner: current,
            state: if flags & 1 != 0 {
                LineState::Pin
            } else {
                LineState::Home
            },
        })?;
        let object = match flags & 6 {
            0 => None,
            4 => Some(current),
            _ => Some(stale),
        };
        let guard = match flags & 12 {
            0 => None,
            4 => Some(current),
            8 => Some(stale),
            _ => Some(other),
        };
        let binding = require(&b, slot, object, guard)?;
        if flags & 16 != 0 {
            let Action::CreateCall(number) = execute(&b, msg, false)?.action else {
                panic!("voice fixture")
            };
            let mut voice = Voice::new(false);
            voice.set_gate(Gate {
                owns_bus_name: true,
                present: true,
                ..Gate::default()
            });
            voice.registration(binding, flags & 32 != 0, flags & 64 != 0)?;
            assert!(matches!(
                voice.prepare(&mut b, binding, 1, 1, Request::Create(&number))?,
                Intent::Created(_)
            ));
            assert!(b.unresolved().is_none());
        }
        Ok(format!("{}/{}", binding.slot.number(), binding.generation))
    }

    fn check_send(slot: Slot, condition: u8, msg: &Message) -> Result<String> {
        let mut b = Backend::new(NonZeroU32::new(1).unwrap());
        let owner = Binding {
            slot,
            generation: if slot == Slot::One { 7 } else { 11 },
        };
        b.update_line(Line {
            owner,
            state: LineState::Home,
        })?;
        let id = if condition == 1 {
            b.incoming(owner, 1, "002".into(), Some("fixture".into()))?
        } else {
            b.create_sms(Selection::Explicit(slot), "002".into(), "fixture".into())?
        };
        let command = execute(&b, msg, false)?;
        assert!(matches!(command.action,Action::Send(target) if target==id));
        let mut pending = a22x_sms_core::State::default();
        if condition == 3 {
            pending.prepare(&mut b, owner, 1, 1, id)?;
        }
        let expected = if condition == 2 {
            Binding {
                generation: owner.generation - 1,
                ..owner
            }
        } else {
            command.owner
        };
        let prior = pending.head();
        let draft = require_unsent(&b, expected, id, pending.state(&b, id)?);
        if condition == 3 {
            assert_eq!(draft, Err(Error::WrongState));
            assert_eq!(
                pending.prepare(&mut b, expected, 2, 2, id).err(),
                Some(Error::InProgress)
            );
            assert!(pending.head() == prior);
        }
        draft?;
        let admitted = pending.prepare(&mut b, expected, 2, 2, id)?;
        assert!(admitted.owner == owner && admitted.id == id);
        Ok("accepted".into())
    }

    #[test]
    fn persim_frames() {
        if std::env::var_os("A22X_PERSIM_FRAMES").is_none() {
            let b = model(Slot::Two, 0);
            let request = Message::new_method_call(MM, ROOT, EXT, "Invoke")
                .unwrap()
                .append3(modem(Slot::Two), 10u64, modem(Slot::Two))
                .append2("Cancel", Vec::<Value>::new());
            assert!(matches!(
                execute(&b, &request, false),
                Err(Error::WrongState)
            ));
            return;
        }
        let mut input = std::io::stdin().lock();
        let mut header = [0; 7];
        let mut total = 0;
        while input.read(&mut header[..1]).unwrap() != 0 {
            input.read_exact(&mut header[1..]).unwrap();
            let size = u32::from_le_bytes(header[3..].try_into().unwrap()) as usize;
            assert!(size <= 256 * 1024);
            let mut raw = vec![0; size];
            input.read_exact(&mut raw).unwrap();
            let msg = Message::demarshal(&raw).unwrap();
            let slot = Slot::try_from(header[0]).unwrap();
            let outcome = match header[2] {
                3 => admission(slot, header[1], &msg),
                4 => check_send(slot, header[1], &msg),
                _ => {
                    let mut b = model(slot, header[1]);
                    let value = result(&b, &msg, header[2]);
                    assert!(b.drain().next().is_none() && b.unresolved().is_none());
                    value
                }
            }
            .unwrap_or_else(|e| e.mm().into());
            println!("PERSIM {total} {outcome}");
            total += 1;
        }
        assert!(total > 0);
    }
}
