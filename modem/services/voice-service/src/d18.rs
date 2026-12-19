//! D18 method routing after bus signature and sender checks. The bus owner
//! resolves paths in its own object table and retains the original arguments
//! for delegated services. No argument is logged or sent by this module.
use super::*;
use a22x_telephony::backend::Direction;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Path {
    Root,
    Modem(Slot),
    /// A single, shared Voice interface without PerSim. The owner resolves
    /// its selected line before dispatch and must keep that exact generation.
    SharedVoice(Binding),
    Sim(Slot),
    /// A well-formed path outside the visible call table has no Id.
    Call(Option<Id>),
    SecondaryBearer,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Interface {
    Authority,
    Audio,
    Sim,
    Voice,
    Call,
    Messaging,
    Sms,
    Ussd,
    Bearer,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Bearer {
    Default,
    Mms,
    All,
    Foreign,
}

/// D-Bus types have already been checked. Keep property order until duplicate
/// keys and variant types have been validated by the owning service.
#[derive(Clone, Copy)]
pub enum Args<'a> {
    Empty,
    Fields(&'a [(&'a str, Option<&'a str>)]),
    Target(Option<Id>),
    Flag(bool),
    Text(&'a str),
    Bearer(Bearer),
    Modes(u32, u32),
    Delegated,
}

#[derive(Default, Clone, Copy)]
pub struct Context {
    pub claiming: bool,
    pub data2: bool,
    pub authority: bool,
    pub per_sim: bool,
    pub mms_active: bool,
    /// The MMS owner evaluated the exact path, interface, method and input.
    pub mms_reserved: bool,
    pub connected: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mixer {
    Speaker(bool),
    Mute(bool),
    Bluetooth(bool),
}

impl Mixer {
    pub fn request(self, monotonic_ns: u64) -> audio::Request<'static> {
        match self {
            Self::Speaker(on) => audio::Request::SetSpeaker(on),
            Self::Mute(on) => audio::Request::SetMute(on),
            Self::Bluetooth(on) => audio::Request::SetBluetooth { on, monotonic_ns },
        }
    }
}

/// Each variant denotes one handoff of the original invocation. The receiving
/// owner validates its payload and alone decides whether to perform any I/O.
#[derive(Debug, PartialEq, Eq)]
pub enum Port {
    Data2,
    Authority,
    Audio(Mixer),
    Sim,
    Ussd,
    /// Preserve the original wire dictionary for sms_create_types.
    CreateMessage,
    /// Only the SMS owner may complete Send after the final part.
    PendingSend,
    Message,
    ManagedObjects,
    Enable(bool),
    ListBearers,
    Status,
    /// The connection owner runs connection_options on the original variants.
    SimpleConnect,
    BearerConnect,
    /// Record the close before disconnecting. A manual close of the active
    /// context cancels automatic data reconnection.
    Disconnect {
        clear_reconnect: bool,
    },
    Modes(u32),
}

impl Port {
    /// Hand off the original invocation once, without retry or redirection.
    pub fn dispatch<T>(self, forward: impl FnOnce(Self) -> Result<T, Fault>) -> Result<T, Error> {
        forward(self).map_err(Fault::error)
    }
}

pub enum Fault {
    DataPolicy,
    Core(Error),
    Failed,
}
impl Fault {
    /// Deliberately omit payloads and private exception text.
    pub fn error(self) -> Error {
        match self {
            Self::DataPolicy => Error::WrongState,
            Self::Core(value) => value,
            Self::Failed => Error::Rejected,
        }
    }
}

/// A resolved, unissued Voice method. Only call() can build this value.
pub struct Voice<'a> {
    path: Path,
    method: &'a str,
    args: Args<'a>,
}

#[must_use]
pub enum Route<'a> {
    Voice(Voice<'a>),
    Delegate(Port),
}

/// Modemd.call dispatch order matters. Claiming wins over every service and
/// a secondary bearer belongs to its own data plane. Neither a generic member
/// nor a supplied object path can bypass the secondary modem restriction.
pub fn call<'a>(
    context: Context,
    path: Path,
    iface: Interface,
    method: &'a str,
    args: Args<'a>,
) -> Result<Route<'a>, Error> {
    use Interface::*;
    use Route::Delegate;
    if context.claiming {
        return Err(Error::WrongState);
    }
    if context.data2 && path == Path::SecondaryBearer {
        return Ok(Delegate(Port::Data2));
    }
    if context.authority && path == Path::Root && iface == Authority {
        return Ok(Delegate(Port::Authority));
    }
    if matches!(path, Path::SharedVoice(_)) && (context.per_sim || iface != Voice) {
        return Err(Error::InvalidArgs);
    }
    if matches!(path, Path::Modem(Slot::Two) | Path::Sim(Slot::Two))
        && !(context.per_sim
            && path == Path::Modem(Slot::Two)
            && matches!(iface, Voice | Messaging | Ussd))
    {
        return Err(Error::Unsupported);
    }
    if path == Path::Modem(Slot::One) && matches!(method, "Disconnect" | "DeleteBearer") {
        let valid = match args {
            Args::Bearer(self::Bearer::Default) => true,
            Args::Bearer(self::Bearer::All) => method == "Disconnect",
            Args::Bearer(self::Bearer::Mms) => context.mms_active,
            _ => false,
        };
        if !valid {
            return Err(Error::InvalidArgs);
        }
    }
    let flag = || {
        if let Args::Flag(v) = args {
            Ok(v)
        } else {
            Err(Error::InvalidArgs)
        }
    };
    let port = match iface {
        Audio => Port::Audio(match method {
            "SetSpeaker" => Mixer::Speaker(flag()?),
            "SetMute" => Mixer::Mute(flag()?),
            "SetBluetooth" => Mixer::Bluetooth(flag()?),
            _ => return Err(Error::Rejected),
        }),
        Sim => Port::Sim,
        Voice | Call => {
            let endpoint = match (iface, path) {
                (Voice, Path::Modem(_) | Path::SharedVoice(_)) | (Call, Path::Call(_)) => path,
                (Call, _) => return Err(Error::NotFound),
                _ => return Err(Error::InvalidArgs),
            };
            return Ok(Route::Voice(self::Voice {
                path: endpoint,
                method,
                args,
            }));
        }
        Ussd => Port::Ussd,
        Messaging | Sms => match method {
            "Create" => Port::CreateMessage,
            "Send" => Port::PendingSend,
            _ => Port::Message,
        },
        _ => match method {
            "GetManagedObjects" => Port::ManagedObjects,
            "Enable" => Port::Enable(flag()?),
            _ if context.mms_reserved => return Err(Error::Unsupported),
            "ListBearers" => Port::ListBearers,
            "GetStatus" => Port::Status,
            "CreateBearer" | "DeleteBearer" => return Err(Error::Unsupported),
            "Connect" if iface == Bearer => Port::BearerConnect,
            "Connect" => Port::SimpleConnect,
            "Disconnect" => Port::Disconnect {
                clear_reconnect: context.data2 && context.connected,
            },
            "SetCurrentModes" => match args {
                Args::Modes(mask @ (2 | 6 | 14 | 30), 0) => Port::Modes(mask),
                Args::Modes(..) => return Err(Error::Unsupported),
                _ => return Err(Error::InvalidArgs),
            },
            _ => return Err(Error::Unsupported),
        },
    };
    Ok(Delegate(port))
}

impl Service {
    /// D18 voice_sim2 for a legacy shared Voice interface. The caller
    /// supplies the observed preference and the attached SIM2 generation.
    /// A failed read or an unconfirmed CS domain yields no SIM2 route.
    /// This does not choose an alternate line, or change any existing call.
    pub fn voice_sim2(
        &self,
        b: &Backend,
        preference: Result<&str, Error>,
        attached: Option<Binding>,
    ) -> Option<Path> {
        let owner = attached?;
        let line = b.line(Slot::Two);
        (preference.ok()?.trim() == "2"
            && owner == line.owner
            && line.state.registered()
            && self.lane(owner).is_ok_and(|lane| lane.cs))
        .then_some(Path::SharedVoice(owner))
    }

    /// Use the same one-shot admission and effects as prepare(). The D18
    /// boundary preserves its public reply codes for unsupported call
    /// operations and its idempotent deletion of an already absent object.
    pub fn voice_call<'a>(
        &mut self,
        b: &mut Backend,
        owner: Binding,
        serial: u64,
        now_ns: u64,
        call: Voice<'a>,
    ) -> Result<Update<'a>, Error> {
        let lane = self.begin_request(b, owner, serial, now_ns)?;
        let Voice { path, method, args } = call;
        let req = match path {
            Path::Modem(_) | Path::SharedVoice(_) => {
                if matches!(path, Path::Modem(slot) if slot != owner.slot)
                    || matches!(path, Path::SharedVoice(line) if line != owner)
                {
                    return Err(Error::Stale);
                }
                if matches!(
                    (path, method, args),
                    (Path::SharedVoice(_), "ListCalls", Args::Empty)
                ) {
                    return Ok(Update {
                        calls: Some(self.shared_calls(b)),
                        ..Update::done(owner, serial)
                    });
                }
                if matches!((method, args), ("DeleteCall", Args::Target(None))) {
                    return Ok(Update::done(owner, serial));
                }
                if let ("DeleteCall", Args::Target(Some(id))) = (method, args) {
                    if !b.object(id).is_ok_and(|o| {
                        matches!(o.state, Object::Call(..)) && self.visible(b, o.owner, id)
                    }) {
                        return Ok(Update::done(owner, serial));
                    }
                }
                self.modem_request(b, owner, method, args)?
            }
            Path::Call(Some(id)) => self.object_request(b, owner, id, method, args)?,
            Path::Call(None) => return Err(Error::NotFound),
            _ => return Err(Error::InvalidArgs),
        };
        // D18's manage(), multi_control() and send_dtmf() expose refusals as
        // Failed after the SIM and object guards. Keep stale, timeout and
        // one-shot attempt errors intact. Never reissue a refused action.
        let grouped_accept =
            method == "Accept" && self.dialog.as_ref().is_some_and(|d| d.grouped());
        match self.prepare_admitted(b, owner, lane, req) {
            Err(Error::WrongState | Error::InProgress)
                if grouped_accept || matches!(method, "HoldAndAccept" | "HangupAndAccept") =>
            {
                Err(Error::Rejected)
            }
            Err(Error::InProgress)
                if method == "SendDtmf" && (self.switching() || self.closing()) =>
            {
                Err(Error::Rejected)
            }
            outcome => outcome,
        }
    }

    /// Visible objects on a single shared modem interface, in creation order.
    /// This does not grant permission to act on a different line.
    pub fn shared_calls(&self, b: &Backend) -> Vec<Id> {
        b.objects()
            .filter_map(|o| self.visible(b, o.owner, o.id).then_some(o.id))
            .collect()
    }

    fn modem_request<'a>(
        &self,
        b: &Backend,
        owner: Binding,
        method: &str,
        args: Args<'a>,
    ) -> Result<Request<'a>, Error> {
        use cs::Request as R;
        let request = match (method, args) {
            ("ListCalls", Args::Empty) => return Ok(Request::ListCalls),
            ("CreateCall", Args::Fields(fields)) => {
                cs::wire::destination(fields)?;
                if current(b).is_some() || self.owns_ims() {
                    return Err(Error::Rejected);
                }
                // The normalizer must see the exact validated original value.
                let [("number", Some(number))] = fields else {
                    return Err(Error::InvalidArgs);
                };
                R::Create(number)
            }
            ("DeleteCall", Args::Target(Some(id))) => R::Delete(id),
            ("HangupAll", Args::Empty) => R::HangupAll,
            ("HoldAndAccept" | "HangupAndAccept", Args::Empty) => {
                if current(b).is_some_and(|(line, _)| line != owner) {
                    return Err(Error::WrongState);
                }
                if current(b).is_none()
                    || self
                        .dialog
                        .as_ref()
                        .is_some_and(|d| d.target(b, &[Phase::Waiting, Phase::Held]).is_none())
                {
                    return Err(Error::Rejected);
                }
                if method == "HoldAndAccept" {
                    R::HoldAndAccept
                } else {
                    R::HangupAndAccept
                }
            }
            (
                "ListCalls" | "CreateCall" | "DeleteCall" | "HangupAll" | "HoldAndAccept"
                | "HangupAndAccept",
                _,
            ) => return Err(Error::InvalidArgs),
            _ => return Err(Error::Rejected),
        };
        Ok(Request::Voice(request))
    }

    fn object_request<'a>(
        &self,
        b: &Backend,
        owner: Binding,
        id: Id,
        method: &str,
        args: Args<'a>,
    ) -> Result<Request<'a>, Error> {
        use cs::Request as R;
        let o = b.object(id)?;
        if o.owner != owner {
            return Err(Error::Stale);
        }
        self.voice_lane(b, id)?;
        let state = phase(b, id)?;
        let request = match (method, args) {
            ("Start", Args::Empty) => {
                if o.direction != Direction::Outgoing
                    || !matches!(state, Phase::Draft | Phase::Dialing | Phase::Alerting)
                    || self.current_call(b, owner)? != Some(id)
                {
                    return Err(Error::WrongState);
                }
                R::Start(id)
            }
            ("Accept", Args::Empty) => {
                if o.direction != Direction::Incoming
                    || !matches!(state, Phase::Incoming | Phase::Waiting)
                {
                    return Err(Error::WrongState);
                }
                R::Answer(id)
            }
            ("Hangup", Args::Empty) => R::Hangup(id),
            ("A22xSetHeld", Args::Flag(value)) => {
                if !self.can_hold(b, id) {
                    return Err(Error::Rejected);
                }
                R::SetHeld(id, value)
            }
            ("SendDtmf", Args::Text(tones)) => {
                if state != Phase::Active
                    || tones.is_empty()
                    || !tones
                        .bytes()
                        .all(|c| b"0123456789*#ABCD".contains(&c.to_ascii_uppercase()))
                {
                    return Err(Error::Rejected);
                }
                if tones.len() > audio::MAX_TONES {
                    return Err(Error::TooMany);
                }
                return Ok(Request::SendDtmf { call: id, tones });
            }
            ("Start" | "Accept" | "Hangup" | "A22xSetHeld" | "SendDtmf", _) => {
                return Err(Error::InvalidArgs)
            }
            _ => return Err(Error::Rejected),
        };
        Ok(Request::Voice(request))
    }
}
