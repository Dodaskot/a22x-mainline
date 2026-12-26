//! One public provider snapshot per MM owner. Properties and signals share
//! the same two committed rows. No file or bus lookup occurs in a getter.
use super::{Binding, Interfaces, Manager, Props, Radio, Result, Slot};
use crate::bus::{card, modem, signal, sim, value, PROPS, REG, SIM};
use a22x_ims_live_ports::DialPlan;
use a22x_profile_native::Status;
use std::sync::Arc;

#[path = "operator_labels.rs"]
mod labels;
use labels::{Label, Labels, Observation, ServingCode};

#[derive(Default)]
pub(super) struct Operators {
    plan: Option<Arc<DialPlan>>,
    rows: [Labels; 2],
}

#[cfg(not(feature = "guest"))]
impl Operators {
    /// One public index for both SIMs and the voice dispatcher. Never
    /// cache a subscription, a serving code or a selected HOME here.
    pub(super) fn refresh(&mut self, data: &mut crate::data::Controller) -> Option<&Arc<DialPlan>> {
        self.plan = data.operator_plan(self.plan.as_ref());
        self.plan.as_ref()
    }
}

/// One confirmed public observation for this poll only. The caller must
/// supply None when registration and the sample cannot be paired. No
/// measurement, subscriber field or raw network report enters this port.
#[derive(Clone, Copy)]
pub(super) struct Serving<'a> {
    pub(super) owner: Binding,
    /// Authority epoch at the actual observation, never supplied by a
    /// later consumer from the current MM generation.
    pub(super) epoch: u64,
    pub(super) radio: Radio,
    pub(super) code: &'a str,
    pub(super) preferred: Option<&'a str>,
}

impl Observation {
    fn from_radio(owner: Binding, epoch: u64, radio: Radio) -> Self {
        Self {
            owner,
            epoch,
            state: radio.status,
            registration: radio.registration,
            access: radio.access,
            packet: radio.packet,
            packet_code: radio.packet_code,
            circuit: radio.circuit,
        }
    }
}

fn fields(label: &Label, previous: Option<&Label>, code: &str) -> Props {
    let (network, name) = match previous {
        Some(old) => label.changes(old),
        None => (Some(label.code.as_str()), Some(label.name.as_str())),
    };
    let mut out = Props::new();
    if let Some(network) = network {
        out.insert(code.into(), value(network.to_owned()));
    }
    if let Some(name) = name {
        out.insert("OperatorName".into(), value(name.to_owned()));
    }
    out
}

impl Manager<'_> {
    fn operator_observation(&self, slot: Slot, radio: Radio) -> Option<Observation> {
        if radio.card != Status::Ready || self.published_radio(slot) != Some(radio) {
            return None;
        }
        let owner = self.authority_binding(slot)?;
        let epoch = self.authority.epoch(slot as usize, owner.generation)?;
        Some(Observation::from_radio(owner, epoch, radio))
    }

    fn operator_labels(&self, slot: Slot, serving: Option<Serving<'_>>) -> Option<Labels> {
        let radio = self.published_radio(slot)?;
        let current = self.operator_observation(slot, radio)?;
        let plan = self.operators.plan.as_deref()?;
        // HOME was already resolved by the profile owner for this exact
        // binding. A confirmed, possibly six-digit result is not a new
        // prefix search and must not be shortened or inferred from roaming.
        #[cfg(not(feature = "guest"))]
        let home = self
            .data
            .as_ref()
            .and_then(|data| data.label_home(current.owner));
        #[cfg(feature = "guest")]
        let home: Option<a22x_profile_service::Home> = None;
        Some(Labels::new(
            plan,
            current,
            home.as_ref().map(|h| h.as_str()),
            serving.filter(|s| s.radio == radio).map(|s| ServingCode {
                observation: Observation::from_radio(s.owner, s.epoch, s.radio),
                code: s.code,
                preferred: s.preferred,
            }),
        ))
    }

    pub(super) fn operator_card(&self, slot: Slot, radio: Radio) -> Interfaces {
        let mut out = card(slot);
        let label = self
            .operator_observation(slot, radio)
            .and_then(|sample| self.operators.rows[slot as usize].sim(sample));
        if let (Some(label), Some(properties)) = (label, out.get_mut(SIM)) {
            properties.extend(fields(label, None, "OperatorIdentifier"));
        }
        // The name is the card's own service provider name, or none.
        if let Some(properties) = out.get_mut(SIM) {
            properties.insert("OperatorName".into(), value(self.card_name(slot)));
            #[cfg(all(feature = "service", not(feature = "guest")))]
            for (name, group) in ["Gid1", "Gid2"].into_iter().zip(self.card_groups(slot)) {
                properties.insert(name.into(), value(group));
            }
        }
        out
    }

    /// The one voicemail number which the public catalogue gives for the
    /// home network of this card. Two different numbers are no answer.
    #[cfg(not(feature = "guest"))]
    pub(super) fn provider_mailbox(&self, slot: Slot) -> Option<&str> {
        let radio = self.published_radio(slot)?;
        let current = self.operator_observation(slot, radio)?;
        let label = self.operators.rows[slot as usize].sim(current)?;
        self.operators.plan.as_deref()?.voicemail(&label.code)
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn card_groups(&self, slot: Slot) -> [Vec<u8>; 2] {
        self.books.groups(self.backend.line(slot).owner)
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn card_name(&self, slot: Slot) -> String {
        self.books.name(self.backend.line(slot).owner).to_owned()
    }

    #[cfg(any(not(feature = "service"), feature = "guest"))]
    fn card_name(&self, _slot: Slot) -> String {
        String::new()
    }

    pub(super) fn operator_modem(&self, slot: Slot, radio: Radio, out: &mut Interfaces) {
        let label = self
            .operator_observation(slot, radio)
            .and_then(|sample| self.operators.rows[slot as usize].network(sample));
        if let (Some(label), Some(properties)) = (label, out.get_mut(REG)) {
            properties.extend(fields(label, None, "OperatorCode"));
        }
    }

    /// Call immediately after successful data polling, even if Radio is
    /// unchanged. Both labels can change independently of registration.
    pub(super) fn announce_live_operators(
        &mut self,
        source: &mut crate::source::Source,
    ) -> Result<()> {
        #[cfg(not(feature = "guest"))]
        {
            let request = (|| {
                let radio = self.published_radio(Slot::One)?;
                let current = self.operator_observation(Slot::One, radio)?;
                Some(crate::source::operator::Request {
                    owner: current.owner,
                    epoch: current.epoch,
                    radio,
                    home: self.data.as_ref()?.primary_label_home(current.owner)?,
                })
            })();
            let code = source.primary_operator(request);
            let serving = request.zip(code.as_ref()).map(|(r, code)| Serving {
                owner: r.owner,
                epoch: r.epoch,
                radio: r.radio,
                code: code.as_str(),
                preferred: None,
            });
            // The n086 reports ring is fed by channel 193 only.
            self.announce_operators([serving, None])
        }
        #[cfg(feature = "guest")]
        {
            let _ = source;
            self.announce_operators([None; 2])
        }
    }

    pub(super) fn announce_operators(&mut self, serving: [Option<Serving<'_>>; 2]) -> Result<()> {
        #[cfg(not(feature = "guest"))]
        if let Some(data) = self.data.as_mut() {
            self.operators.refresh(data);
        } else {
            self.operators.plan = None;
        }
        let rows = Slot::ALL.map(|slot| {
            self.operator_labels(slot, serving[slot as usize])
                .unwrap_or_default()
        });
        for slot in Slot::ALL {
            let current = self
                .published_radio(slot)
                .and_then(|radio| self.operator_observation(slot, radio))
                .filter(|o| o.registered());
            if let Some(o) = current {
                let country = rows[slot as usize].country;
                self.backend.emergency_country(o.owner, country);
            }
        }
        let previous = std::mem::replace(&mut self.operators.rows, rows);
        for slot in Slot::ALL {
            if self.published_radio(slot).is_none() {
                continue;
            }
            let i = slot as usize;
            let current = &self.operators.rows[i];
            let blank = Labels::default();
            // The replacement object was introduced with empty attributes.
            // Reannounce even an identical brand on a new binding.
            let before = if self
                .authority_binding(slot)
                .is_some_and(|b| !previous[i].belongs_to(b))
            {
                &blank
            } else {
                &previous[i]
            };
            for (path, interface, delta) in [
                (sim(slot), SIM, {
                    // The SIM's name comes from the card, not from the index.
                    let mut delta = fields(&current.sim, Some(&before.sim), "OperatorIdentifier");
                    delta.remove("OperatorName");
                    delta
                }),
                (
                    modem(slot),
                    REG,
                    fields(&current.network, Some(&before.network), "OperatorCode"),
                ),
            ] {
                if !delta.is_empty() {
                    self.send(signal(&path, PROPS, "PropertiesChanged").append3(
                        interface,
                        delta,
                        Vec::<String>::new(),
                    ))?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbus::arg::ArgType;

    #[test]
    fn only_standard_changed_string_fields_are_emitted() {
        let old = Label {
            code: "00101".into(),
            name: "Before".into(),
        };
        let same = fields(&old, Some(&old), "OperatorCode");
        assert!(same.is_empty());
        let next = Label {
            code: "00101".into(),
            name: "After".into(),
        };
        let rename = fields(&next, Some(&old), "OperatorCode");
        assert_eq!(rename.len(), 1);
        assert_eq!(rename["OperatorName"].0.as_str(), Some("After"));
        let empty = fields(&Label::default(), Some(&next), "OperatorIdentifier");
        assert_eq!(empty.len(), 2);
        for key in ["OperatorIdentifier", "OperatorName"] {
            assert_eq!(empty[key].0.arg_type(), ArgType::String);
            assert_eq!(empty[key].0.as_str(), Some(""));
        }
        let full = fields(&old, None, "OperatorCode");
        assert_eq!(full.len(), 2);
        assert_eq!(full["OperatorCode"].0.as_str(), Some("00101"));
    }
}
