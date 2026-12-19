//! One versioned, explicitly selected MM authority. A line is usable only
//! while both its physical slot and card generation match that authority.
use super::*;
use model::{Field, Fields, Line};

pub struct Radio {
    epoch: u32,
    pub key: Binding,
    pub view: Line,
    pub release_after_answer: bool,
}
pub type Radios = BTreeMap<Slot, Radio>;
impl Radio {
    pub fn path(&self) -> ObjectPath {
        // A newly connected MM can start its generation counter at one
        // again. A client retaining an old path must rediscover the line.
        format!(
            "{}_m{}_g{}",
            model::path(self.key.slot),
            self.epoch,
            self.key.generation
        )
        .into()
    }
    pub fn props(&self) -> Props {
        self.view
            .map(OF_MODEM)
            .expect("model includes modem properties")
    }
    fn add(
        &mut self,
        name: &'static str,
        features: Option<&str>,
        properties: Fields,
    ) -> Result<()> {
        let fields = self.view.properties.get_mut(OF_MODEM).ok_or(Fail::Shape)?;
        for (key, value) in [("Interfaces", Some(name)), ("Features", features)] {
            if let Some(item) = value {
                let Some(Field::List(list)) = fields.get_mut(key) else {
                    return Err(Fail::Shape);
                };
                list.push(item.to_owned());
            }
        }
        self.view.properties.insert(name, properties);
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct Grant {
    pub(super) key: Binding,
    pub(super) sim: String,
    pub(super) messaging: bool,
    pub(super) voice: bool,
    pub(super) release_after_answer: bool,
    pub(super) ussd: Option<&'static str>,
    pub(super) emergency: Vec<String>,
    pub(super) sms_in_flight: bool,
    pub(super) sms_uncertain: bool,
}
impl Bridge<'_> {
    pub fn snapshot(&self) -> Result<Radios> {
        let epoch = self
            .peer
            .owner
            .strip_prefix(":1.")
            .and_then(|n| n.parse().ok())
            .ok_or(Fail::Owner)?;
        let mut grants = self.grants()?;
        let lines = model::read(self.bus, &self.peer, gate::Policy::TEST)?;
        if grants != self.grants()? || grants.len() > lines.len() {
            return Err(Fail::Stale);
        }
        let mut result = Radios::new();
        for (slot, view) in lines {
            let Some(grant) = grants.remove(&view.modem) else {
                if gate::Policy::TEST {
                    return Err(Fail::Shape);
                }
                // A present, PIN-locked or unconfirmed card may have
                // standard MM state but no capability to dispatch.
                result.insert(
                    slot,
                    Radio {
                        epoch,
                        key: Binding {
                            slot,
                            generation: 0,
                        },
                        release_after_answer: false,
                        view,
                    },
                );
                continue;
            };
            if grant.key.slot != slot || grant.sim != *view.sim {
                return Err(Fail::Shape);
            }
            let mut radio = Radio {
                epoch,
                key: grant.key,
                release_after_answer: grant.release_after_answer,
                view,
            };
            if grant.voice && radio.view.registered {
                radio.add(
                    OF_VOICE,
                    None,
                    Fields::from([("EmergencyNumbers", Field::List(grant.emergency))]),
                )?;
            }
            if let Some(state) = grant.ussd.filter(|_| radio.view.registered) {
                radio.add(
                    OF_USSD,
                    Some("ussd"),
                    Fields::from([("State", Field::Text(state.to_owned()))]),
                )?;
            }
            if grant.messaging && radio.view.registered {
                let reports = self.messages.reports(grant.key);
                radio.add(
                    OF_MSG,
                    Some("sms"),
                    Fields::from([("UseDeliveryReports", Field::Flag(reports))]),
                )?;
            }
            result.insert(slot, radio);
        }
        if !grants.is_empty() {
            return Err(Fail::Shape);
        }
        Ok(result)
    }

    /// Validate the observed binding. The owner separately enforces a fresh
    /// generation check at the time of each mutating operation.
    pub fn check(
        &self,
        key: Binding,
        operation: &str,
        child: Option<&ObjectPath>,
    ) -> std::result::Result<ObjectPath, MethodErr> {
        let radio = self.radios.get(&key.slot).ok_or_else(unavailable)?;
        let iface = match operation {
            "voice" | "control" | "release" => OF_VOICE,
            "sms" | "submit" => OF_MSG,
            "ussd" | "ussd-start" | "ussd-respond" | "ussd-cancel" => OF_USSD,
            _ => return Err(unavailable()),
        };
        if key.generation == 0 || radio.key != key || !radio.view.properties.contains_key(iface) {
            return Err(unavailable());
        }
        self.check_authority(radio, operation, child)?;
        Ok(radio.view.modem.clone())
    }
    pub fn refresh(&mut self) -> Result<()> {
        // A SIM can disappear after GetManagedObjects and before Get(Active),
        // or between the two read-only authority snapshots. Discard that
        // entire view. This is limited to notification-driven discovery on
        // an already admitted connection, never startup, Invoke, a client
        // operation, the generation high-water check or a policy failure.
        let fresh = match self.snapshot() {
            Err(Fail::Read | Fail::Stale) if !gate::Policy::TEST => {
                self.bus.policy.revalidate()?;
                self.peer.verify(self.bus).map_err(|_| Fail::Owner)?;
                self.snapshot()?
            }
            result => result?,
        };
        self.apply(fresh)?;
        self.reconcile_calls()
    }

    pub fn apply(&mut self, fresh: Radios) -> Result<()> {
        for slot in Slot::ALL {
            let old = self.radios.get(&slot);
            let new = fresh.get(&slot);
            let index = slot.number() as usize - 1;
            let replaced = matches!((old,new),(Some(a),Some(b)) if a.key!=b.key);
            if let Some(new) = new {
                if old.is_none() || replaced {
                    if new.key.generation != 0 {
                        if new.key.generation <= self.high[index] {
                            return Err(Fail::Stale);
                        }
                        self.high[index] = new.key.generation;
                    }
                } else if old.is_some_and(|previous| {
                    previous.view.modem != new.view.modem || previous.view.sim != new.view.sim
                }) {
                    return Err(Fail::Stale);
                }
            }
            if let Some(prior) = old.filter(|_| {
                replaced || !new.is_some_and(|r| r.view.properties.contains_key(OF_USSD))
            }) {
                self.ussd.withdraw(self.bus, prior.key)?;
            }
            if let Some(prior) = old.filter(|_| {
                replaced || !new.is_some_and(|r| r.view.properties.contains_key(OF_VOICE))
            }) {
                self.calls.withdraw(self.bus, prior)?;
            }
            if let (Some(prior), Some(next)) = (old, new) {
                if !replaced
                    && prior.view.properties.contains_key(OF_MSG)
                    && !next.view.properties.contains_key(OF_MSG)
                {
                    self.messages.withdraw(self.bus, prior)?;
                }
            }
            if let Some(previous) = old.filter(|_| new.is_none() || replaced) {
                self.messages.withdraw(self.bus, previous)?;
                send(
                    self.bus,
                    signal("/", MANAGER, "ModemRemoved").append1(previous.path()),
                )?;
            }
            let Some(current) = new else { continue };
            if old.is_none() || replaced {
                send(
                    self.bus,
                    signal("/", MANAGER, "ModemAdded").append2(current.path(), current.props()),
                )?;
            } else if let Some(previous) = old {
                for (&iface, props) in &current.view.properties {
                    if let Some(prior) = previous.view.properties.get(iface) {
                        for (&name, field) in props {
                            if prior.get(name) != Some(field) {
                                send(
                                    self.bus,
                                    signal(&current.path(), iface, "PropertyChanged")
                                        .append2(name, field.variant()),
                                )?;
                            }
                        }
                    }
                }
            }
        }
        self.radios = fresh;
        Ok(())
    }
}
