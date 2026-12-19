//! Explicit synthetic evidence. Kept in this opt-in binary only.
use super::{bus::*, receipt::Receipt, view::Node, Adapter, Script};
use a22x_telephony::{
    backend::{Action, CallState, Outcome},
    subscription::{Binding, Line, LineState, Service, Slot},
    Error,
};
use dbus::Message;

fn line_state(name: &str) -> Option<LineState> {
    Some(match name {
        "absent" => LineState::Absent,
        "pin" => LineState::Pin,
        "puk" => LineState::Puk,
        "searching" => LineState::Searching,
        "home" => LineState::Home,
        "roaming" => LineState::Roaming,
        "offline" => LineState::Offline,
        _ => return None,
    })
}

fn result(name: &str) -> Result<Option<Outcome>, Error> {
    Ok(match name {
        "ok" => Some(Outcome::Confirmed),
        "reject" => Some(Outcome::Rejected),
        "unknown" => Some(Outcome::Unknown),
        "pending" => None,
        _ => return Err(Error::InvalidArgs),
    })
}

fn action(name: &str) -> Result<Action, dbus::MethodErr> {
    Ok(match name {
        "dial" => Action::Start,
        "answer" => Action::Answer,
        "hangup" => Action::Hangup,
        "send" => Action::Send,
        _ => return Err(invalid()),
    })
}

impl Adapter {
    pub fn control(&mut self, req: &Message, method: &str) -> Reply {
        let reply = req.method_return();
        let err = |e| failure(REPLAY, e);
        let owner = |number: u8, generation: u64| -> Result<Binding, dbus::MethodErr> {
            Ok(Binding {
                slot: Slot::try_from(number).map_err(err)?,
                generation,
            })
        };
        match method {
            "SetLine" => {
                let (slot, generation, name) =
                    req.read3::<u8, u64, String>().map_err(|_| invalid())?;
                let line = Line {
                    owner: owner(slot, generation)?,
                    state: line_state(&name).ok_or_else(invalid)?,
                };
                self.engine.update_line(line).map_err(err)?;
                self.expire_status().map_err(err)?;
                if self
                    .script
                    .as_ref()
                    .is_some_and(|s| s.owner.slot == line.owner.slot && s.owner != line.owner)
                {
                    self.script = None;
                }
            }
            "SetDefault" => {
                let (name, slot) = req.read2::<String, u8>().map_err(|_| invalid())?;
                let service = match name.as_str() {
                    "voice" => Service::Voice,
                    "sms" => Service::Messaging,
                    "data" => Service::Data,
                    _ => return Err(invalid()),
                };
                self.engine
                    .prefer(service, Slot::try_from(slot).map_err(err)?);
            }
            "Expect" => {
                let (slot, generation, name, status) = req
                    .read4::<u8, u64, String, String>()
                    .map_err(|_| invalid())?;
                self.journal.ready().map_err(err)?;
                if self.script.is_some() || self.engine.unresolved().is_some() {
                    return Err(err(Error::InProgress));
                }
                let owner = owner(slot, generation)?;
                if self.engine.line(owner.slot).owner != owner {
                    return Err(err(Error::Stale));
                }
                let action = action(&name)?;
                let events = status == "events";
                let outcome = if events {
                    None
                } else {
                    result(&status).map_err(err)?
                };
                if outcome.is_none() && action != Action::Send {
                    return Err(invalid());
                }
                self.script = Some(Script {
                    owner,
                    action,
                    outcome,
                    events,
                });
            }
            "IncomingCall" | "IncomingSms" => {
                let (slot, generation, seq, number) =
                    req.read4::<u8, u64, u64, String>().map_err(|_| invalid())?;
                let text = if method == "IncomingSms" {
                    Some(
                        req.read5::<u8, u64, u64, String, String>()
                            .map_err(|_| invalid())?
                            .4,
                    )
                } else {
                    None
                };
                let id = self
                    .engine
                    .incoming(owner(slot, generation)?, seq, number, text)
                    .map_err(err)?;
                return Ok(reply.append1(mm_object(id, self.engine.object(id).map_err(err)?.state)));
            }
            "Progress" => {
                let (path, name) = req.read2::<ObjectPath, String>().map_err(|_| invalid())?;
                let Some(Node::Mm(id)) = self.node(&path) else {
                    return Err(err(Error::NotFound));
                };
                let owner = self.engine.object(id).map_err(err)?.owner;
                let state = match name.as_str() {
                    "alerting" => CallState::Alerting,
                    "active" => CallState::Active,
                    "ended" => CallState::Ended,
                    _ => return Err(invalid()),
                };
                self.engine.call_progress(owner, id, state).map_err(err)?;
            }
            "SmsEvidence" | "SmsWriteFailed" | "SmsPhase" => {
                return self.status_control(req, method)
            }
            "Resolve" | "ResolvePart" => {
                if self.pending.as_ref().is_some_and(|p| p.events) {
                    return Err(err(Error::InProgress));
                }
                let (serial, part, name) = if method == "ResolvePart" {
                    let (serial, number, name) =
                        req.read3::<u64, u8, String>().map_err(|_| invalid())?;
                    (serial, Some(number), name)
                } else {
                    let (serial, name) = req.read2::<u64, String>().map_err(|_| invalid())?;
                    (serial, None, name)
                };
                let ticket = self
                    .engine
                    .unresolved()
                    .filter(|t| t.serial() == serial)
                    .ok_or_else(|| err(Error::Stale))?;
                match (part, self.engine.sms_progress(ticket)) {
                    (Some(actual), Some((expected, _))) if actual == expected => (),
                    (Some(_), _) => return Err(err(Error::Stale)),
                    (None, Some((_, 2..))) => return Err(err(Error::InvalidArgs)),
                    (None, _) => (),
                }
                let outcome = result(&name).map_err(err)?.ok_or_else(invalid)?;
                let resolved = self.complete(ticket, outcome);
                // A reported network rejection is successful evidence intake.
                // Its failed outcome remains visible to clients.
                if let Err(e) = resolved {
                    if e != Error::Rejected {
                        return Err(err(e));
                    }
                }
            }
            "Recovered" | "Recover" => {
                if self.engine.unresolved().is_some() {
                    return Err(err(Error::InProgress));
                }
                let pending = self
                    .journal
                    .outstanding()
                    .ok_or_else(|| err(Error::NotFound))?;
                if method == "Recovered" {
                    let name = match pending.action {
                        Action::Start => "dial",
                        Action::Answer => "answer",
                        Action::Hangup => "hangup",
                        Action::Send => "send",
                    };
                    return Ok(reply
                        .append3(pending.object, pending.serial, pending.owner.slot.number())
                        .append2(pending.owner.generation, name));
                }
                let (object, serial, slot, generation, name, status): (
                    u64,
                    u64,
                    u8,
                    u64,
                    String,
                    String,
                ) = req.read_all().map_err(|_| invalid())?;
                let receipt = Receipt {
                    object,
                    serial,
                    owner: owner(slot, generation)?,
                    action: action(&name)?,
                };
                if receipt != pending {
                    return Err(err(Error::Stale));
                }
                match result(&status).map_err(err)? {
                    Some(Outcome::Confirmed | Outcome::Rejected) => {
                        self.journal.settle(receipt).map_err(err)?
                    }
                    _ => return Err(err(Error::Timeout)),
                }
            }
            #[cfg(feature = "sms-store")]
            "StoreBatch" | "StoreAdvance" | "StoreCount" => {
                return self
                    .inbox
                    .as_mut()
                    .ok_or_else(|| err(Error::Unsupported))?
                    .control(&mut self.engine, req, method)
            }
            "SmsProgress" => {
                let (serial, number, total) = self
                    .engine
                    .unresolved()
                    .and_then(|t| {
                        self.engine
                            .sms_progress(t)
                            .map(|(n, total)| (t.serial(), n, total))
                    })
                    .unwrap_or((0, 0, 0));
                return Ok(reply.append2(self.sms_parts, serial).append2(number, total));
            }
            "VoiceCounts" => {
                let [create, start, delete] = self.voice_counts;
                return Ok(reply.append3(create, start, delete));
            }
            "SmsCounts" => {
                let [create, send, delete] = self.sms_counts;
                return Ok(reply.append3(create, send, delete));
            }
            "Stats" => {
                return Ok(reply.append2(
                    self.submissions,
                    self.journal.outstanding().map_or(0, |r| r.serial),
                ))
            }
            _ => return Err(err(Error::Unsupported)),
        }
        Ok(reply)
    }
}
