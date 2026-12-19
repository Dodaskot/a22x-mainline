//! Optional DSDS discovery. Standard clients use MM/oFono without this
//! interface. Paths are references only and never interpreted as slot IDs.
use super::{bus::*, view::Node, Adapter};
use a22x_telephony::{subscription::Service, Error, CONTRACT_VERSION};
use dbus::Message;
use std::collections::HashMap;

const SERVICES: [(Service, &str); 3] = [
    (Service::Voice, "voice"),
    (Service::Messaging, "sms"),
    (Service::Data, "data"),
];

impl Adapter {
    pub fn telephony(&self) -> Props {
        let lines: HashMap<ObjectPath, Props> = self
            .lines()
            .map(|line| {
                let slot = line.owner.slot;
                (
                    modem(slot),
                    properties! {
                        "PhysicalSlot"=>u32::from(slot.number()),
                        "Generation"=>line.owner.generation,
                        "Label"=>format!("SIM {}",slot.number()),
                        "Sim"=>sim(slot),
                        "OfonoPath"=>if self.internal_ofono {of_modem(slot)} else {ObjectPath::from("/")},
                        "Registered"=>line.state.registered(),
                        "Voice"=>line.state.unlocked(),
                        "Messaging"=>line.state.unlocked(),
                        "Data"=>false, "Ussd"=>false
                    },
                )
            })
            .collect();
        let preferences = self.engine.preferences();
        let defaults: HashMap<String, ObjectPath> = SERVICES
            .into_iter()
            .map(|(service, name)| {
                let path = preferences[service as usize]
                    .filter(|slot| self.engine.line(*slot).state.visible())
                    .map_or_else(|| ObjectPath::from("/"), modem);
                (name.to_owned(), path)
            })
            .collect();
        let capabilities = properties! {
            "SharedRadio"=>true,
            "MaxConcurrentCalls"=>1u32,
            "MaxActiveDataBearers"=>0u32,
            "DualIms"=>false,
            "AutomaticDataFallback"=>false,
            "Replay"=>true,
        };
        properties! {
            "Version"=>u32::from(CONTRACT_VERSION),
            "Lines"=>lines,
            "Defaults"=>defaults,
            "Capabilities"=>capabilities
        }
    }

    pub fn set_default(&mut self, req: &Message) -> Reply {
        let (name, path, generation) = req
            .read3::<String, ObjectPath, u64>()
            .map_err(|_| invalid())?;
        let err = |e| failure(TELEPHONY, e);
        let service = SERVICES
            .into_iter()
            .find(|(_, key)| name == *key)
            .map(|p| p.0)
            .ok_or_else(|| err(Error::InvalidArgs))?;
        let Some(Node::Modem(slot)) = self.node(&path) else {
            return Err(err(Error::NotFound));
        };
        let line = self.engine.line(slot);
        if line.owner.generation != generation || !line.state.unlocked() {
            return Err(err(Error::WrongState));
        }
        // The data bearer adapter is not yet exposed by this profile.
        if service == Service::Data {
            return Err(err(Error::Unsupported));
        }
        self.engine.prefer(service, slot);
        Ok(req.method_return())
    }
}
