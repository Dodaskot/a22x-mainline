//! SMS observations on the owning modem. Keep only the announced ID list,
//! binding, state and reference. No message content is cached here.
use crate::{
    api::child,
    bus::{modem, signal, value, ObjectPath, Props, EXT, MESSAGING, PROPS, ROOT, SMS},
};
use a22x_telephony::{
    backend::{Backend, Direction, Id, Object, SmsState, State},
    subscription::Binding,
};
use dbus::Message;
use std::collections::BTreeMap;

#[cfg(test)]
#[path = "sms_publication_tests.rs"]
mod tests;

pub(super) const STORAGE_ME: u32 = 2;

/// Supplied only after checking that the current inbox owns this exact ID.
pub(super) struct Stored<'a> {
    pub timestamp: Option<&'a str>,
    pub data: Option<&'a [u8]>,
}

pub(super) fn project(
    fields: &mut Props,
    direction: Direction,
    state: SmsState,
    stored: Option<Stored<'_>>,
) {
    fields.insert("State".into(), value(state.mm()));
    let report = fields.get("PduType").and_then(|v| v.0.as_u64()) == Some(3);
    if !report && (direction != Direction::Outgoing || state != SmsState::Sent) {
        fields.insert("MessageReference".into(), value(0u32));
    }
    if let Some(row) = stored.filter(|_| direction == Direction::Incoming) {
        fields.insert("Storage".into(), value(STORAGE_ME));
        if let Some(stamp) = row.timestamp {
            fields.insert("Timestamp".into(), value(stamp.to_owned()));
        }
        if let Some(data) = row.data {
            fields.insert("Data".into(), value(data.to_vec()));
        }
    }
}

struct Entry {
    owner: Binding,
    path: ObjectPath,
    state: SmsState,
    reference: Option<u8>,
    /// DeliveryState last announced; None while no report matched.
    delivery: Option<u8>,
}

#[derive(Default)]
pub(super) struct Published {
    rows: BTreeMap<Id, Entry>,
    // D18 update() compares the actual public value on each modem. Several
    // removals can share the same final filtered Messages list in one poll.
    lists: [Option<(Binding, Vec<Id>)>; 2],
}

fn changed(path: &str, interface: &str, fields: Props) -> Message {
    signal(path, PROPS, "PropertiesChanged").append3(interface, fields, Vec::<String>::new())
}

impl Published {
    /// Validate the original Send after publication and before releasing
    /// its reply. A completed object may already have been deleted. Neither
    /// a cached path nor a receipt on another object can stand in for it.
    pub(super) fn sent<'a>(
        &self,
        owner: Binding,
        request: &Message,
        id: Id,
        reference: u8,
        backend: &'a Backend,
        queue: &a22x_sms_core::State,
    ) -> Option<&'a Object> {
        let target = match (request.interface().as_deref(), request.member().as_deref()) {
            (Some(SMS), Some("Send")) => request.path()?,
            (Some(EXT), Some("Invoke")) if request.path().as_deref() == Some(ROOT) => {
                // Pending separately revalidates the public authority epoch.
                let (line, epoch, target, method) =
                    request.read4::<ObjectPath, u64, ObjectPath, &str>().ok()?;
                if line != modem(owner.slot) || epoch == 0 || method != "Send" {
                    return None;
                }
                target
            }
            _ => return None,
        };
        let (current, ids) = self.lists[owner.slot as usize].as_ref()?;
        if *current != owner || queue.uncertain(owner.slot) {
            return None;
        }
        let entry = self.rows.get(&id)?;
        let object = backend.object(id).ok()?;
        (entry.owner == owner
            && entry.path == target
            && ids.contains(&id)
            && entry.state == SmsState::Sent
            && entry.reference == Some(reference)
            && object.owner == owner
            && object.direction == Direction::Outgoing
            && object.state == State::Sms(SmsState::Sent)
            && object.sms_reference == Some(reference)
            && queue.state(backend, id) == Ok(SmsState::Sent))
        .then_some(object)
    }

    /// Use the same filtered path list as Messaging.List. A hidden object or
    /// a retired generation cannot announce a child on a replacement modem.
    pub(super) fn membership(
        &mut self,
        current: Option<Binding>,
        owner: Binding,
        id: Id,
        added: Option<Direction>,
        mut paths: Vec<ObjectPath>,
    ) -> Option<Vec<Message>> {
        if owner.generation == 0 {
            return None;
        }
        let path = modem(owner.slot);
        let prior_list = &mut self.lists[owner.slot as usize];
        let object = child(id, State::Sms(SmsState::Draft));
        let event = match added {
            Some(direction) => {
                if current != Some(owner) || !paths.contains(&object) || self.rows.contains_key(&id)
                {
                    return None;
                }
                let incoming = direction == Direction::Incoming;
                // Added exposes the original state already. Do not invent
                // a transition from Draft to Received for incoming objects.
                let initial = if incoming {
                    SmsState::Received
                } else {
                    SmsState::Draft
                };
                self.rows.insert(
                    id,
                    Entry {
                        owner,
                        path: object.clone(),
                        state: initial,
                        reference: None,
                        delivery: None,
                    },
                );
                signal(&path, MESSAGING, "Added").append2(object, incoming)
            }
            None => {
                let prior = self.rows.get(&id)?;
                if prior.owner != owner || current == Some(owner) && paths.contains(&object) {
                    return None;
                }
                self.rows.remove(&id);
                if current != Some(owner) {
                    if prior_list.as_ref().is_some_and(|(line, _)| *line == owner) {
                        *prior_list = None;
                    }
                    return None;
                }
                signal(&path, MESSAGING, "Deleted").append1(object)
            }
        };
        // The worker can commit several arrivals in one poll. The list
        // received from the backend already includes later arrivals. D18
        // publishes Messages immediately before each individual Added.
        // Keep only children already announced on this exact generation
        // and still visible through the caller's filtered list.
        let visible: BTreeMap<&str, Id> = self
            .rows
            .iter()
            .filter(|(_, row)| row.owner == owner)
            .map(|(&id, row)| (&*row.path, id))
            .collect();
        let mut ids = Vec::with_capacity(paths.len());
        paths.retain(|p| {
            if let Some(&id) = visible.get(&**p) {
                ids.push(id);
                true
            } else {
                false
            }
        });
        let mut signals = Vec::with_capacity(2);
        if prior_list
            .as_ref()
            .is_none_or(|(line, old)| *line != owner || old != &ids)
        {
            *prior_list = Some((owner, ids));
            let fields = Props::from([("Messages".into(), value(paths))]);
            signals.push(changed(&path, MESSAGING, fields));
        }
        signals.push(event);
        Some(signals)
    }

    /// Compare MM values. Several internal terminal states map to the
    /// same public zero, and an unchanged reference is not a new receipt.
    pub(super) fn status(&mut self, object: &Object, state: SmsState) -> Option<Message> {
        // A batch can include the entire inbox. Received messages are
        // already announced by Added and have no outgoing state machine.
        if object.direction != Direction::Outgoing || state == SmsState::Received {
            return None;
        }
        let entry = self.rows.get_mut(&object.id)?;
        let (owner, listed) = self.lists[object.owner.slot as usize].as_ref()?;
        if entry.owner != object.owner || *owner != object.owner || !listed.contains(&object.id) {
            return None;
        }
        let State::Sms(native) = object.state else {
            return None;
        };
        // A matched status report changes only DeliveryState, never State.
        if native == SmsState::Sent
            && state == SmsState::Sent
            && entry.state == SmsState::Sent
            && object.delivery_status != entry.delivery
        {
            entry.delivery = object.delivery_status;
            let status = entry.delivery?;
            let fields = Props::from([("DeliveryState".into(), value(u32::from(status)))]);
            return Some(changed(&entry.path, SMS, fields));
        }
        // A queued follower can be Sending or already refused while the
        // native object is still a draft. Other callbacks must agree with
        // the actual object. An uncertain ticket may be reconciled later.
        use SmsState::{Draft, Failed, Sending, Sent, Uncertain};
        if !(native == state || native == Draft && matches!(state, Sending | Failed))
            || !matches!(
                (entry.state, state),
                (Draft, _)
                    | (Sending, Sending | Sent | Failed | Uncertain)
                    | (Uncertain, Sent | Failed)
            )
        {
            return None;
        }
        let mut fields = Props::new();
        if entry.state.mm() != state.mm() {
            fields.insert("State".into(), value(state.mm()));
        }
        entry.state = state;
        if state == Sent {
            // Keep the first terminal witness, including Some(0). A late
            // receipt cannot change it or turn reconciliation into a Send.
            entry.reference = object.sms_reference;
            if let Some(reference) = entry.reference.filter(|r| *r != 0) {
                fields.insert("MessageReference".into(), value(u32::from(reference)));
            }
        }
        (!fields.is_empty()).then(|| changed(&entry.path, SMS, fields))
    }
}
