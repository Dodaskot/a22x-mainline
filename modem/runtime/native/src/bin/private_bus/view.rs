//! Both frontends project the same immutable identities and state.
use super::{bus::*, Adapter};
use a22x_telephony::{
    backend::{CallState, Direction, Id, Object, SmsState, State},
    subscription::{Line, LineState, Service, Slot},
};
use dbus::arg::Variant;
use std::collections::{BTreeSet, HashMap};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Node {
    Root,
    Manager,
    Control,
    Modem(Slot),
    Sim(Slot),
    Radio(Slot),
    Mm(Id),
    Of(Id),
    Folder,
}

pub fn mm_state(state: LineState) -> i32 {
    match state {
        LineState::Pin | LineState::Puk => 2,
        LineState::Home | LineState::Roaming => 8,
        LineState::Searching => 7,
        _ => 3,
    }
}

fn registration(state: LineState) -> (u32, &'static str) {
    match state {
        LineState::Home => (1, "registered"),
        LineState::Roaming => (5, "roaming"),
        LineState::Searching => (2, "searching"),
        _ => (4, "unknown"),
    }
}

fn lock(state: LineState) -> (u32, &'static str) {
    match state {
        LineState::Pin => (2, "pin"),
        LineState::Puk => (4, "puk"),
        _ => (1, "none"),
    }
}

fn mm_modem(line: Line) -> Props {
    let slot = line.owner.slot;
    let technology = if line.state.registered() {
        1u32 << 14
    } else {
        0
    };
    properties! {
        "Sim"=>sim(slot), "SimSlots"=>vec![sim(slot)], "PrimarySimSlot"=>1u32,
        "Bearers"=>Vec::<ObjectPath>::new(), "SupportedCapabilities"=>vec![8u32],
        "CurrentCapabilities"=>8u32, "MaxBearers"=>0u32, "MaxActiveBearers"=>0u32,
        "MaxActiveMultiplexedBearers"=>0u32, "Manufacturer"=>"Replay".to_owned(),
        "Model"=>format!("Line {}",slot.number()), "Revision"=>env!("CARGO_PKG_VERSION").to_owned(),
        "CarrierConfiguration"=>"".to_owned(), "CarrierConfigurationRevision"=>"".to_owned(), "HardwareRevision"=>"".to_owned(),
        "DeviceIdentifier"=>format!("fixture-line-{}",slot.number()), "Device"=>"".to_owned(), "Physdev"=>"".to_owned(),
        "Drivers"=>Vec::<String>::new(), "Plugin"=>"offline-replay".to_owned(), "PrimaryPort"=>"".to_owned(),
        "Ports"=>Vec::<(String,u32)>::new(), "EquipmentIdentifier"=>"".to_owned(),
        "UnlockRequired"=>lock(line.state).0, "UnlockRetries"=>HashMap::<u32,u32>::new(),
        "State"=>mm_state(line.state), "StateFailedReason"=>0u32, "AccessTechnologies"=>technology,
        "SignalQuality"=>(0u32,false), "OwnNumbers"=>Vec::<String>::new(), "PowerState"=>3u32,
        "SupportedModes"=>vec![(8u32,0u32)], "CurrentModes"=>(8u32,0u32),
        "SupportedBands"=>Vec::<u32>::new(), "CurrentBands"=>Vec::<u32>::new(),
        "SupportedIpFamilies"=>0u32
    }
}

fn mm_registration(line: Line) -> Props {
    properties! {
        "Imei"=>"".to_owned(), "RegistrationState"=>registration(line.state).0, "OperatorName"=>"".to_owned(),
        "OperatorCode"=>"".to_owned(), "NetworkRejection"=>Props::new(), "EnabledFacilityLocks"=>0u32,
        "SubscriptionState"=>0u32, "EpsUeModeOperation"=>0u32, "Pco"=>Vec::<(u32,bool,Vec<u8>)>::new(),
        "InitialEpsBearer"=>ObjectPath::from("/"), "InitialEpsBearerSettings"=>Props::new(),
        "PacketServiceState"=>0u32, "Nr5gRegistrationSettings"=>Props::new()
    }
}

fn mm_sim(slot: Slot, synthetic: bool) -> Props {
    // A fixed pair of synthetic cards for preference persistence tests.
    // These values cannot be overridden by a client or the host.
    let identifier = match (synthetic, slot) {
        (false, _) => "",
        (true, Slot::One) => "fixture-subscription-A",
        (true, Slot::Two) => "fixture-subscription-B",
    };
    properties! {
        "Active"=>true, "SimIdentifier"=>identifier.to_owned(), "Imsi"=>"".to_owned(), "Eid"=>"".to_owned(), "OperatorIdentifier"=>"".to_owned(),
        "OperatorName"=>"".to_owned(), "EmergencyNumbers"=>Vec::<String>::new(),
        "PreferredNetworks"=>Vec::<(String,u32)>::new(), "Gid1"=>Vec::<u8>::new(),
        "Gid2"=>Vec::<u8>::new(), "SimType"=>1u32, "EsimStatus"=>0u32, "Removability"=>1u32
    }
}

fn mm_child(object: &Object) -> (&'static str, Props) {
    let outgoing = object.direction == Direction::Outgoing;
    let direction = if outgoing { 2 } else { 1 };
    let number = object.number.clone();
    match object.state {
        State::Call(state, reason) => (
            CALL,
            properties! {
                "State"=>state.mm(), "StateReason"=>reason as i32, "Direction"=>direction,
                "Number"=>number,"Multiparty"=>false,"AudioPort"=>"".to_owned(),"AudioFormat"=>Props::new()
            },
        ),
        State::Sms(state) => (
            SMS,
            properties! {
                "State"=>state.mm(), "PduType"=>direction as u32, "Number"=>number,
                "Text"=>object.text.clone().unwrap_or_default(), "Data"=>Vec::<u8>::new(),
                "SMSC"=>"".to_owned(), "Validity"=>object.sms_options.validity().map_or((0u32,Variant(0u32)),|v|(1u32,Variant(v))), "Class"=>-1i32, "TeleserviceId"=>0u32,
                "ServiceCategory"=>0u32, "DeliveryReportRequest"=>object.sms_options.delivery_report_request, "MessageReference"=>u32::from(object.sms_reference.unwrap_or(0)),
                "Timestamp"=>"".to_owned(), "DischargeTimestamp"=>"".to_owned(), "DeliveryState"=>0x100u32, "Storage"=>0u32
            },
        ),
    }
}

pub fn of_modem_props(line: Line) -> Props {
    let mut interfaces = vec![OF_SIM];
    let mut features = vec!["sim"];
    if line.state.unlocked() {
        interfaces.extend([OF_NETWORK, OF_VOICE, OF_MSG]);
        features.extend(["net", "sms"]);
    }
    properties! {
        "Powered"=>true, "Online"=>line.state.unlocked(), "Lockdown"=>false,
        "Name"=>format!("Replay line {}",line.owner.slot.number()),
        "Interfaces"=>interfaces.into_iter().map(str::to_owned).collect::<Vec<_>>(),"Features"=>features.into_iter().map(str::to_owned).collect::<Vec<_>>(),"Type"=>"test".to_owned(),
        "Manufacturer"=>"Replay".to_owned(),"Model"=>format!("Line {}",line.owner.slot.number()),
        "Revision"=>env!("CARGO_PKG_VERSION").to_owned(),"Capabilities"=>vec!["lte".to_owned()]
    }
}

fn of_interfaces(line: Line) -> Interfaces {
    let mut interfaces = Interfaces::from([
        (OF_MODEM.into(), of_modem_props(line)),
        (
            OF_SIM.into(),
            properties! {"Present"=>true,"PinRequired"=>lock(line.state).1.to_owned(),
            "SubscriberNumbers"=>Vec::<String>::new(),"LockedPins"=>Vec::<String>::new()},
        ),
    ]);
    if line.state.unlocked() {
        let mut network =
            properties! {"Status"=>registration(line.state).1.to_owned(),"Name"=>"".to_owned()};
        if line.state.registered() {
            network.insert("Technology".into(), value("lte".to_owned()));
        }
        interfaces.insert(OF_NETWORK.into(), network);
        interfaces.insert(
            OF_VOICE.into(),
            properties! {"EmergencyNumbers"=>Vec::<String>::new()},
        );
        interfaces.insert(OF_MSG.into(), properties! {"UseDeliveryReports"=>false});
    }
    interfaces
}

pub fn of_child(object: &Object) -> Option<(&'static str, Props)> {
    match object.state {
        State::Call(CallState::Ended, _) => None,
        State::Call(state, _) => Some((
            OF_CALL,
            properties! {
                "State"=>state.ofono()?.to_owned(), "LineIdentification"=>object.number.clone(),
                "Name"=>"".to_owned(),"Multiparty"=>false, "Emergency"=>false
            },
        )),
        State::Sms(SmsState::Sending | SmsState::Uncertain) => {
            Some((OF_SMS, properties! {"State"=>"pending".to_owned()}))
        }
        _ => None,
    }
}

impl Adapter {
    pub fn lines(&self) -> impl Iterator<Item = Line> + '_ {
        Slot::ALL
            .into_iter()
            .map(|slot| self.engine.line(slot))
            .filter(|line| line.state.visible())
    }

    pub fn paths(&self, slot: Slot, service: Service) -> Vec<ObjectPath> {
        self.engine
            .objects()
            .filter(|o| o.owner.slot == slot && o.state.service() == service)
            .map(|o| mm_object(o.id, o.state))
            .collect()
    }

    pub fn of_list(&self, slot: Slot, service: Service) -> Vec<(ObjectPath, Props)> {
        self.engine
            .objects()
            .filter(|o| o.owner.slot == slot && o.state.service() == service)
            .filter_map(|o| Some((of_object(slot, o.id, o.state), of_child(o)?.1)))
            .collect()
    }

    pub fn modem_interfaces(&self, line: Line) -> Interfaces {
        let slot = line.owner.slot;
        let mut ifaces = Interfaces::from([
            (MODEM.into(), mm_modem(line)),
            (REG.into(), mm_registration(line)),
        ]);
        if line.state.unlocked() {
            ifaces.insert(SIMPLE.into(), Props::new());
            ifaces.insert(
                VOICE.into(),
                properties! {"Calls"=>self.paths(slot,Service::Voice),"EmergencyOnly"=>false},
            );
            ifaces.insert(
                MESSAGING.into(),
                properties! {"Messages"=>self.paths(slot,Service::Messaging),
                "SupportedStorages"=>Vec::<u32>::new(),"DefaultStorage"=>0u32},
            );
        }
        ifaces
    }

    pub fn interfaces(&self, node: Node) -> Interfaces {
        let mut fields = match node {
            Node::Root => Interfaces::from([
                (
                    MM.into(),
                    properties! {"Version"=>env!("CARGO_PKG_VERSION").to_owned()},
                ),
                (OM.into(), Props::new()),
                (TELEPHONY.into(), self.telephony()),
            ]),
            Node::Manager => Interfaces::from([(MANAGER.into(), Props::new())]),
            Node::Control => Interfaces::from([(REPLAY.into(), Props::new())]),
            Node::Modem(slot) => self.modem_interfaces(self.engine.line(slot)),
            Node::Sim(slot) => {
                Interfaces::from([(SIM.into(), mm_sim(slot, self.synthetic_subscriptions))])
            }
            Node::Radio(slot) => of_interfaces(self.engine.line(slot)),
            Node::Mm(id) | Node::Of(id) => {
                let Ok(object) = self.engine.object(id) else {
                    return Interfaces::new();
                };
                let pair = if matches!(node, Node::Mm(_)) {
                    Some(mm_child(object))
                } else {
                    of_child(object)
                };
                let Some((name, properties)) = pair else {
                    return Interfaces::new();
                };
                Interfaces::from([(name.into(), properties)])
            }
            Node::Folder => Interfaces::new(),
        };
        if matches!(
            node,
            Node::Root | Node::Modem(_) | Node::Sim(_) | Node::Mm(_)
        ) {
            fields.insert(PROPS.into(), Props::new());
        }
        fields.insert(PEER.into(), Props::new());
        fields.insert(INTROSPECT.into(), Props::new());
        fields
    }

    pub fn nodes(&self) -> Vec<(ObjectPath, Node)> {
        let mut nodes = vec![
            (ROOT.into(), Node::Root),
            ("/".into(), Node::Manager),
            (CONTROL.into(), Node::Control),
        ];
        for line in self.lines() {
            let slot = line.owner.slot;
            nodes.extend([
                (modem(slot), Node::Modem(slot)),
                (sim(slot), Node::Sim(slot)),
                (of_modem(slot), Node::Radio(slot)),
            ]);
        }
        for object in self.engine.objects() {
            let id = object.id;
            nodes.push((mm_object(id, object.state), Node::Mm(id)));
            if matches!(
                object.state,
                State::Call(
                    CallState::Dialing
                        | CallState::Alerting
                        | CallState::Incoming
                        | CallState::Active,
                    _
                ) | State::Sms(SmsState::Sending | SmsState::Uncertain)
            ) {
                nodes.push((of_object(object.owner.slot, id, object.state), Node::Of(id)));
            }
        }
        if !self.internal_ofono {
            nodes.retain(|(_, n)| !matches!(n, Node::Manager | Node::Of(_) | Node::Radio(_)));
        }
        nodes
    }

    pub fn node(&self, path: &str) -> Option<Node> {
        let mut prefix = path.to_string();
        if path != "/" {
            prefix.push('/');
        }
        let mut folder = false;
        for (candidate, node) in self.nodes() {
            if &*candidate == path {
                return Some(node);
            }
            folder |= candidate.starts_with(&prefix);
        }
        folder.then_some(Node::Folder)
    }

    pub fn children(&self, path: &str) -> Vec<String> {
        let prefix = format!("{}/", path.trim_end_matches('/'));
        let mut children = BTreeSet::new();
        for (candidate, _) in self.nodes() {
            if let Some(first) = candidate
                .strip_prefix(&prefix)
                .and_then(|s| s.split('/').next())
            {
                if !first.is_empty() {
                    children.insert(first.to_owned());
                }
            }
        }
        children.into_iter().collect()
    }
}
