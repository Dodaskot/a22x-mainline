//! The test-only authority is compiled exclusively into a22x-ofono-bridge.
use super::*;
use dbus::arg::{ArgType, Variant};
use provider::Grant;
use std::collections::HashMap;
type OwnerMap = HashMap<ObjectPath, (u32, u64, bool)>;

pub(super) struct Policy;
impl Policy {
    pub const TEST: bool = true;
    pub fn publication_limit(&self) -> Option<Duration> {
        None
    }
    pub fn admit(&self, _: &Connection, _: &Radios) -> Result<()> {
        Ok(())
    }
    pub fn revalidate(&self) -> Result<()> {
        Ok(())
    }
    pub fn prepare(&self, _: &Connection, _: &Peer<'_>) -> Result<()> {
        Ok(())
    }
    pub fn authorize(&self, _: &Connection, _: &Message) -> std::result::Result<(), MethodErr> {
        Ok(())
    }
    pub fn update(&self, _: &Connection, _: &Message) -> Result<()> {
        Ok(())
    }
    pub fn publish(&self, bus: &Connection, message: Message) -> Result<()> {
        bus.send(message).map_err(|_| Fail::Send)?;
        Ok(())
    }
}
fn boolean(fields: &Props, key: &str) -> Result<bool> {
    fields
        .get(key)
        .and_then(|v| v.0.as_any().downcast_ref::<bool>().copied())
        .ok_or(Fail::Shape)
}
fn object<'a>(fields: &'a Props, key: &str) -> Result<&'a str> {
    fields
        .get(key)
        .filter(|v| v.0.arg_type() == ArgType::ObjectPath)
        .and_then(|v| v.0.as_str())
        .ok_or(Fail::Shape)
}

impl Bridge<'_> {
    // The replay protocol does not have Authority1's atomic inventory.
    pub(super) fn idle_pair(&self) -> Result<bool> {
        Ok(false)
    }

    pub(super) fn grants(&self) -> Result<HashMap<ObjectPath, Grant>> {
        self.peer.verify(self.bus).map_err(|_| Fail::Owner)?;
        let proxy = self
            .bus
            .with_proxy(self.peer.owner, ROOT, Duration::from_secs(2));
        let (Variant(version),): (Variant<u32>,) = proxy
            .method_call(PROPS, "Get", (EXT, "Version"))
            .map_err(|_| Fail::Read)?;
        if version != u32::from(a22x_telephony::CONTRACT_VERSION) {
            return Err(Fail::Shape);
        }
        let (Variant(caps),): (Variant<Props>,) = proxy
            .method_call(PROPS, "Get", (EXT, "Capabilities"))
            .map_err(|_| Fail::Read)?;
        for name in [
            "Replay",
            "SharedRadio",
            "ExplicitSmsRouting",
            "DeferredSmsAck",
            "CheckOperation",
        ] {
            if !boolean(&caps, name)? {
                return Err(Fail::Shape);
            }
        }
        let (Variant(lines),): (Variant<HashMap<ObjectPath, Props>>,) = proxy
            .method_call(PROPS, "Get", (EXT, "Lines"))
            .map_err(|_| Fail::Read)?;
        if lines.len() > 2 {
            return Err(Fail::Shape);
        }
        let mut grants = HashMap::new();
        for (path, props) in lines {
            let slot = props
                .get("PhysicalSlot")
                .filter(|p| p.0.arg_type() == ArgType::UInt32)
                .and_then(|v| v.0.as_u64())
                .and_then(|n| u8::try_from(n).ok())
                .and_then(|n| Slot::try_from(n).ok())
                .ok_or(Fail::Shape)?;
            let generation = props
                .get("Generation")
                .filter(|p| p.0.arg_type() == ArgType::UInt64)
                .and_then(|v| v.0.as_u64())
                .filter(|n| *n != 0)
                .ok_or(Fail::Shape)?;
            if object(&props, "OfonoPath")? != "/" {
                return Err(Fail::Conflict);
            }
            grants.insert(
                path,
                Grant {
                    key: Binding { slot, generation },
                    sim: object(&props, "Sim")?.to_owned(),
                    messaging: boolean(&props, "Messaging")?,
                    voice: boolean(&props, "Voice")?,
                    release_after_answer: props.contains_key("ReleaseAfterAnswer")
                        && boolean(&props, "ReleaseAfterAnswer")?,
                    ussd: grant(&props, generation)?,
                    emergency: props
                        .get("EmergencyNumbers")
                        .filter(|p| &*p.0.signature() == "as")
                        .and_then(|v| v.0.as_iter())
                        .ok_or(Fail::Shape)?
                        .map(|v| v.as_str().map(str::to_owned).ok_or(Fail::Shape))
                        .collect::<Result<Vec<_>>>()?,
                    sms_in_flight: boolean(&props, "SubmissionInFlight")?,
                    sms_uncertain: boolean(&props, "SubmissionUncertain")?,
                },
            );
        }
        self.peer.verify(self.bus).map_err(|_| Fail::Owner)?;
        Ok(grants)
    }

    pub(super) fn check_authority(
        &self,
        radio: &Radio,
        operation: &str,
        child: Option<&ObjectPath>,
    ) -> std::result::Result<(), MethodErr> {
        let key = radio.key;
        let verify = || self.peer.verify(self.bus).map_err(|_| unavailable());
        verify()?;
        let proxy = self
            .bus
            .with_proxy(self.peer.owner, ROOT, Duration::from_secs(2));
        let (): () = proxy
            .method_call(
                EXT,
                "CheckOperation",
                (
                    radio.view.modem.clone(),
                    radio.view.sim.clone(),
                    u32::from(key.slot.number()),
                    key.generation,
                    operation,
                    child.cloned().unwrap_or_else(|| ObjectPath::from("/")),
                ),
            )
            .map_err(remote)?;
        verify()?;
        Ok(())
    }

    /// The provider owns this table and advances it independently.
    pub(super) fn call_binding(
        &self,
        source: &ObjectPath,
        expected: Option<&Radio>,
    ) -> Result<Option<(Binding, bool)>> {
        let proxy = self
            .bus
            .with_proxy(self.peer.owner, ROOT, Duration::from_secs(2));
        let (Variant(mut owners),): (Variant<OwnerMap>,) = proxy
            .method_call(PROPS, "Get", (EXT, "OperationOwners"))
            .map_err(|_| Fail::Read)?;
        let Some((number, generation, pending)) = owners.remove(source) else {
            return Ok(None);
        };
        let slot = u8::try_from(number)
            .ok()
            .and_then(|n| Slot::try_from(n).ok())
            .ok_or(Fail::Shape)?;
        if generation == 0 {
            return Err(Fail::Shape);
        }
        let key = Binding { slot, generation };
        if let Some(radio) = expected {
            if radio.key != key {
                return Err(Fail::Stale);
            }
            self.check(key, "voice", Some(source))
                .map_err(|_| Fail::Stale)?;
        }
        Ok(Some((key, pending)))
    }

    pub(super) fn defer_call_creation(
        &self,
        _: Binding,
        modem: &ObjectPath,
        fields: Props,
    ) -> std::result::Result<u32, MethodErr> {
        let mut call = Message::new_method_call(self.peer.owner, &**modem, VOICE, "CreateCall")
            .map_err(|_| unavailable())?;
        call.set_auto_start(false);
        self.bus
            .send(call.append1(fields))
            .map_err(|_| unavailable())
    }
    pub(super) fn defer_create(
        &self,
        _: Binding,
        modem: &ObjectPath,
        fields: Props,
    ) -> std::result::Result<u32, MethodErr> {
        let mut call = Message::new_method_call(self.peer.owner, &**modem, MESSAGING, "Create")
            .map_err(|_| unavailable())?;
        call.set_auto_start(false);
        self.bus
            .send(call.append1(fields))
            .map_err(|_| unavailable())
    }
    pub(super) fn submit_draft(
        &self,
        key: Binding,
        draft: &ObjectPath,
        deadline: Instant,
    ) -> std::result::Result<u32, MethodErr> {
        if Instant::now() >= deadline {
            return Err(of_error(Error::Timeout));
        }
        self.defer_mm(key, draft, "Send", None)
    }
    pub(super) fn dial_client(&self, ticket: &deferred::Ticket) -> bool {
        ticket.caller().is_some()
    }

    pub(super) fn defer_control(
        &self,
        _: Binding,
        target: &ObjectPath,
        member: &str,
        create_deadline: Option<Instant>,
    ) -> std::result::Result<u32, MethodErr> {
        if !matches!(
            (member, create_deadline),
            ("Start", Some(_)) | ("Accept" | "Hangup", None)
        ) {
            return Err(unavailable());
        }
        let mut call = Message::new_method_call(self.peer.owner, &**target, CALL, member)
            .map_err(|_| unavailable())?;
        call.set_auto_start(false);
        if create_deadline.is_some_and(|limit| Instant::now() >= limit) {
            return Err(of_error(Error::Timeout));
        }
        self.bus.send(call).map_err(|_| unavailable())
    }
    pub(super) fn defer_mm(
        &self,
        _: Binding,
        target: &ObjectPath,
        member: &str,
        text: Option<&str>,
    ) -> std::result::Result<u32, MethodErr> {
        let iface = if member == "Send" { SMS } else { USSD };
        let mut call = Message::new_method_call(self.peer.owner, &**target, iface, member)
            .map_err(|_| unavailable())?;
        if let Some(text) = text {
            call = call.append1(text);
        }
        call.set_auto_start(false);
        self.bus.send(call).map_err(|_| unavailable())
    }
}
pub(super) fn empty_reply(message: &Message) -> bool {
    message.iter_init().arg_type() == ArgType::Invalid
}
pub(super) fn draft_reply(message: &Message) -> Option<ObjectPath> {
    let mut args = message.iter_init();
    if message.msg_type() != MessageType::MethodReturn
        || args.arg_type() != ArgType::ObjectPath
        || args.next()
    {
        return None;
    }
    message.read1().ok()
}
pub(super) fn string_reply(message: &Message) -> Option<String> {
    let mut args = message.iter_init();
    if message.msg_type() != MessageType::MethodReturn
        || args.arg_type() != ArgType::String
        || args.next()
    {
        return None;
    }
    message.read1().ok()
}
fn grant(props: &Props, generation: u64) -> Result<Option<&'static str>> {
    let Some(enabled) = props.get("Ussd") else {
        return Ok(None);
    };
    if !enabled
        .0
        .as_any()
        .downcast_ref::<bool>()
        .copied()
        .ok_or(Fail::Shape)?
    {
        return Ok(None);
    }
    let numeric = |name: &str, ty: ArgType| {
        props
            .get(name)
            .filter(|v| v.0.arg_type() == ty)
            .and_then(|v| v.0.as_u64())
            .ok_or(Fail::Shape)
    };
    let current = ussd::state(numeric("UssdState", ArgType::UInt32)?)?;
    let owner = numeric("UssdGeneration", ArgType::UInt64)?;
    match current {
        Some("idle") if owner == 0 => Ok(current),
        Some("active" | "user-response") if owner == generation => Ok(current),
        _ => Ok(None),
    }
}

// The legacy replay contract has no versioned voice profile.
impl Bridge<'_> {
    pub(super) fn voice_support(&self) -> u32 {
        0
    }

    pub(super) fn check_voice_targets(
        &self,
        _: Binding,
        _: &ObjectPath,
        _: Option<&ObjectPath>,
        _: &BTreeMap<ObjectPath, Binding>,
    ) -> std::result::Result<(), MethodErr> {
        Err(of_error(Error::Unsupported))
    }

    pub(super) fn submit_voice(
        &self,
        _: Binding,
        _: &ObjectPath,
        _: &str,
        _: Value,
    ) -> std::result::Result<u32, MethodErr> {
        Err(of_error(Error::Unsupported))
    }
}
