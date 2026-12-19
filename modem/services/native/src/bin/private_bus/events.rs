//! Object publication and withdrawal on the same connection as method replies.
use super::{
    bus::*,
    view::{mm_state, of_child, of_modem_props, Node},
    Adapter,
};
use a22x_telephony::{
    backend::{CallState, Change, Direction, Id, SmsState, State},
    subscription::{Line, Slot},
};
use dbus::Message;

fn changed(path: &str, iface: &str, props: Props) -> Message {
    signal(path, PROPS, "PropertiesChanged").append3(iface, props, Vec::<String>::new())
}

fn property(path: &str, iface: &str, key: &str, v: Value) -> Message {
    signal(path, iface, "PropertyChanged").append2(key, v)
}

fn of_removed(slot: Slot, id: Id, state: State) -> Message {
    let (iface, member) = match state {
        State::Call(_, _) => (OF_VOICE, "CallRemoved"),
        State::Sms(_) => (OF_MSG, "MessageRemoved"),
    };
    signal(&of_modem(slot), iface, member).append1(of_object(slot, id, state))
}

impl Adapter {
    fn line_changed(&self, out: &mut Vec<Message>, old: Line, new: Line) {
        let slot = old.owner.slot;
        let radio = of_modem(slot);
        let path = modem(slot);
        let replaced = old.owner != new.owner;
        if old.state.visible() && (replaced || !new.state.visible()) {
            let names: Vec<_> = self.modem_interfaces(old).into_keys().collect();
            out.push(signal(ROOT, OM, "InterfacesRemoved").append2(path.clone(), names));
            out.push(signal("/", MANAGER, "ModemRemoved").append1(radio.clone()));
        }
        if !new.state.visible() {
            return;
        }
        let mut current = self.modem_interfaces(new);
        if replaced || !old.state.visible() {
            out.push(signal(ROOT, OM, "InterfacesAdded").append2(path, current));
            out.push(signal("/", MANAGER, "ModemAdded").append2(radio, of_modem_props(new)));
            return;
        }
        let old_state = mm_state(old.state);
        let new_state = mm_state(new.state);
        if let Some(mut modem) = current.remove(MODEM) {
            modem.retain(|key, _| {
                matches!(
                    key.as_str(),
                    "State" | "AccessTechnologies" | "UnlockRequired"
                )
            });
            out.push(changed(&path, MODEM, modem));
        }
        if let Some(mut registration) = current.remove(REG) {
            registration.retain(|key, _| key == "RegistrationState");
            out.push(changed(&path, REG, registration));
        }
        if old_state != new_state {
            out.push(signal(&path, MODEM, "StateChanged").append3(old_state, new_state, 0u32));
        }
        if !old.state.unlocked() && new.state.unlocked() {
            out.push(signal(ROOT, OM, "InterfacesAdded").append2(path, current));
        }
        let mut projected = self.interfaces(Node::Radio(slot));
        let affected = if old.state.unlocked() != new.state.unlocked() {
            &[
                (OF_SIM, "PinRequired"),
                (OF_MODEM, "Online"),
                (OF_MODEM, "Interfaces"),
                (OF_MODEM, "Features"),
            ][..]
        } else if new.state.unlocked() {
            &[(OF_NETWORK, "Status"), (OF_NETWORK, "Technology")][..]
        } else {
            &[(OF_SIM, "PinRequired")][..]
        };
        for &(iface, name) in affected {
            if let Some(v) = projected
                .get_mut(iface)
                .and_then(|props| props.remove(name))
            {
                out.push(property(&radio, iface, name, v));
            }
        }
    }

    fn announce_call(&self, out: &mut Vec<Message>, slot: Slot, id: Id, state: State) {
        if let Some((_, properties)) = self.engine.object(id).ok().and_then(of_child) {
            out.push(
                signal(&of_modem(slot), OF_VOICE, "CallAdded")
                    .append2(of_object(slot, id, state), properties),
            );
        }
    }

    fn list_change(
        &self,
        out: &mut Vec<Message>,
        slot: Slot,
        id: Id,
        state: State,
        added: Option<Direction>,
    ) {
        let path = modem(slot);
        let child = mm_object(id, state);
        let (iface, key) = match state {
            State::Call(_, _) => (VOICE, "Calls"),
            State::Sms(_) => (MESSAGING, "Messages"),
        };
        out.push(changed(
            &path,
            iface,
            properties! {key=>self.paths(slot,state.service())},
        ));
        match (state, added) {
            (State::Call(s, _), Some(_)) => {
                out.push(signal(&path, VOICE, "CallAdded").append1(child));
                if matches!(s, CallState::Incoming | CallState::Waiting) {
                    self.announce_call(out, slot, id, state);
                }
            }
            (State::Sms(_), Some(direction)) => {
                let received = direction == Direction::Incoming;
                out.push(signal(&path, MESSAGING, "Added").append2(child, received));
                if received {
                    if let Ok(object) = self.engine.object(id) {
                        let info = properties! {"Sender"=>object.number.clone()};
                        out.push(
                            signal(&of_modem(slot), OF_MSG, "IncomingMessage")
                                .append2(object.text.clone().unwrap_or_default(), info),
                        );
                    }
                }
            }
            (State::Call(s, _), None) => {
                out.push(signal(&path, VOICE, "CallDeleted").append1(child));
                if !matches!(s, CallState::Ended | CallState::Draft) {
                    out.push(of_removed(slot, id, state));
                }
            }
            (State::Sms(s), None) => {
                out.push(signal(&path, MESSAGING, "Deleted").append1(child));
                if matches!(s, SmsState::Sending | SmsState::Uncertain) {
                    out.push(of_removed(slot, id, state));
                }
            }
        }
    }

    fn state_change(&self, out: &mut Vec<Message>, slot: Slot, id: Id, old: State, new: State) {
        let mm = mm_object(id, new);
        let of = of_object(slot, id, new);
        match (old, new) {
            (State::Call(before, _), State::Call(after, reason)) => {
                out.push(changed(
                    &mm,
                    CALL,
                    properties! {"State"=>after.mm(),"StateReason"=>reason as i32},
                ));
                out.push(signal(&mm, CALL, "StateChanged").append3(
                    before.mm(),
                    after.mm(),
                    reason as u32,
                ));
                if before == CallState::Draft {
                    if after != CallState::Ended {
                        self.announce_call(out, slot, id, new);
                    }
                } else if let Some(name) = after.ofono() {
                    out.push(property(&of, OF_CALL, "State", value(name.to_owned())));
                    if after == CallState::Ended {
                        out.push(of_removed(slot, id, new));
                    }
                }
            }
            (State::Sms(_), State::Sms(after)) => {
                let mut properties = properties! {"State"=>after.mm()};
                if after == SmsState::Sent {
                    if let Some(reference) =
                        self.engine.object(id).ok().and_then(|o| o.sms_reference)
                    {
                        properties.insert("MessageReference".into(), value(u32::from(reference)));
                    }
                }
                out.push(changed(&mm, SMS, properties));
                match after {
                    SmsState::Sending => {
                        out.push(
                            signal(&of_modem(slot), OF_MSG, "MessageAdded")
                                .append2(of, properties! {"State"=>"pending".to_owned()}),
                        );
                    }
                    SmsState::Sent | SmsState::Failed => {
                        let state = if after == SmsState::Sent {
                            "sent"
                        } else {
                            "failed"
                        };
                        out.push(property(&of, OF_SMS, "State", value(state.to_owned())));
                        out.push(of_removed(slot, id, new));
                    }
                    _ => {}
                }
            }
            _ => unreachable!("object kind is immutable"),
        }
    }

    pub fn publish(&mut self) -> Vec<Message> {
        let mut out = Vec::new();
        let changes: Vec<_> = self.engine.drain().collect();
        for change in changes {
            match change {
                Change::Line { old, new } => {
                    self.line_changed(&mut out, old, new);
                    let mut props = self.telephony();
                    props.retain(|name, _| name == "Lines");
                    out.push(changed(ROOT, TELEPHONY, props));
                }
                Change::Number { id, owner } => {
                    if let Ok(o) = self.engine.object(id) {
                        out.push(changed(
                            &mm_object(id, o.state),
                            CALL,
                            properties! {"Number"=>o.number.clone()},
                        ));
                        out.push(property(
                            &of_object(owner.slot, id, o.state),
                            OF_CALL,
                            "LineIdentification",
                            value(o.number.clone()),
                        ));
                    }
                }
                Change::Added {
                    id,
                    owner,
                    direction,
                    state,
                } => self.list_change(&mut out, owner.slot, id, state, Some(direction)),
                Change::Removed { id, owner, state } => {
                    self.list_change(&mut out, owner.slot, id, state, None)
                }
                Change::State {
                    id,
                    owner,
                    old,
                    new,
                } => self.state_change(&mut out, owner.slot, id, old, new),
            }
        }
        if !self.internal_ofono {
            out.retain(|m| {
                !m.interface()
                    .as_deref()
                    .is_some_and(|name| name.starts_with("org.ofono."))
            });
        }
        out
    }
}
