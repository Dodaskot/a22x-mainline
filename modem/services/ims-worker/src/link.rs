//! Optional private link between the process and its supervisor. Every frame
//! is scoped to the inherited owner. No registration credentials, SIP bodies
//! or device operations exist on this link.
use crate::{
    marker::Store,
    registration::{Action, Grant, Kind, Lease, Loss, ResultOf},
    service::{Failure, Intent, Service, Voice},
    session::{Network, Session},
    wire::{positive, Command, Lines},
    Binding, Clock, Error,
};

fn bit(value: &str) -> Result<bool, Error> {
    match value {
        "1" => Ok(true),
        "0" => Ok(false),
        _ => Err(Error::Protocol),
    }
}
fn split(text: &str) -> Result<(&str, &str), Error> {
    text.split_once(' ').ok_or(Error::Protocol)
}
fn serial(text: &str) -> Result<u64, Error> {
    positive(text).ok_or(Error::Protocol)
}
fn loss(text: &str) -> Result<Loss, Error> {
    Ok(match text {
        "rejected" => Loss::Rejected,
        "deactivated" => Loss::Deactivated,
        "unregistered" => Loss::Unregistered,
        _ => return Err(Error::Protocol),
    })
}
fn network(value: &str) -> Result<Network, Error> {
    let (lte, session) = split(value)?;
    let lte = bit(lte)?;
    let session = if session == "-" {
        None
    } else {
        let (local, others) = split(session)?;
        let (primary, backup) = split(others)?;
        let ip = |s: &str| s.parse().map_err(|_| Error::Protocol);
        let backup = if backup == "-" {
            None
        } else {
            Some(ip(backup)?)
        };
        Some(Session::new(ip(local)?, ip(primary)?, backup).ok_or(Error::Protocol)?)
    };
    Ok(Network { lte, session })
}
fn completion(value: &str) -> Result<ResultOf, Error> {
    Ok(match value {
        "confirmed" => ResultOf::Confirmed,
        "withdrawn" => ResultOf::Withdrawn,
        "refused" => ResultOf::Refused,
        "later" => ResultOf::Later,
        "unknown" => ResultOf::Unknown,
        _ => {
            let (word, value) = split(value)?;
            if word != "grant" {
                return Err(Error::Protocol);
            }
            let (life, value) = split(value)?;
            let (peer, value) = split(value)?;
            let (sole, subscribe) = split(value)?;
            ResultOf::Granted(Grant {
                lifetime: serial(life)?.try_into().map_err(|_| Error::Protocol)?,
                peer: peer.parse().map_err(|_| Error::Protocol)?,
                sole_aor: bit(sole)?,
                subscribe: bit(subscribe)?,
            })
        }
    })
}

/// The supervisor must wait for Permit before the first INVITE attempt.
pub enum Reply {
    Permit(u64),
    Deny(u64),
    Decline(u64, u16),
    None,
}
/// Commands retain priority over protocol effects. A leading radio sample
/// is passive state for that decision, including for a concurrent quit.
/// Never advance a later sample across another observation on its pipe.
pub fn turn<S: Store>(
    service: &mut Service<S>,
    owner: Binding,
    now: Clock,
    commands: Vec<Command>,
    (frames, input): (&mut Lines, &[u8]),
    out: &mut Vec<Intent>,
    mut reply: impl FnMut(Reply) -> Result<(), Error>,
) -> Result<(), Error> {
    if service.registration().owner() != owner {
        return Err(Error::Stale);
    }
    let mut batch = Some(commands);
    frames.feed(input, |line| {
        if line.split(' ').nth(2) != Some("network") {
            if let Some(commands) = batch.take() {
                service.commands(owner, now, commands, out)?;
            }
        }
        match observe(service, now, line, out) {
            Ok(Reply::None) | Err(Error::Stale) => Ok(()),
            Ok(value) => reply(value),
            Err(error) => Err(error),
        }
    })?;
    if let Some(commands) = batch {
        service.commands(owner, now, commands, out)?;
    }
    Ok(())
}

pub fn observe<S: Store>(
    service: &mut Service<S>,
    now: Clock,
    frame: &str,
    out: &mut Vec<Intent>,
) -> Result<Reply, Error> {
    let owner = service.registration().owner();
    let (slot, frame) = split(frame)?;
    let (generation, frame) = split(frame)?;
    if serial(slot)? != u64::from(owner.slot.number()) || serial(generation)? != owner.generation {
        return Err(Error::Stale);
    }
    service.advance(owner, now)?;
    let (op, value) = split(frame)?;
    match op {
        "network" => service.sample(owner, now, network(value)?)?,
        "complete" => {
            let (id, detail) = split(value)?;
            let serial = serial(id)?;
            let ticket = service
                .registration()
                .pending()
                .filter(|t| t.serial == serial)
                .ok_or(Error::Stale)?;
            service.complete(ticket, now, completion(detail)?, out)?;
        }
        "removed" => {
            let (epoch, rest) = split(value)?;
            let (kind, matched) = split(rest)?;
            service.removed(owner, serial(epoch)?, now, loss(kind)?, bit(matched)?, out)?;
        }
        "incoming" => {
            let epoch = serial(value)?;
            if epoch != service.registration().epoch() {
                return Err(Error::Stale);
            }
            if !service.registration().usable() {
                return Ok(Reply::Decline(epoch, 480));
            }
            if service.voice().is_some() {
                return Ok(Reply::Decline(epoch, 486));
            }
            service.incoming(owner, epoch, out)?;
        }
        "unannounced" => service.release_unannounced(owner, serial(value)?)?,
        "inviting" => {
            let id = serial(value)?;
            return match service.inviting(owner, id) {
                Ok(()) => Ok(Reply::Permit(id)),
                Err(Error::WrongState | Error::Stale) => Ok(Reply::Deny(id)),
                Err(e) => Err(e),
            };
        }
        "voice" => {
            let (id, line) = split(value)?;
            service.voice_report(owner, serial(id)?, line, out)?;
        }
        "ussi" => {
            let (epoch, line) = split(value)?;
            service.ussi_report(owner, serial(epoch)?, line, out)?;
        }
        "failure" => {
            let (epoch, rest) = split(value)?;
            let (dialog, cause) = split(rest)?;
            let dialog = if dialog == "-" {
                None
            } else {
                Some(serial(dialog)?)
            };
            service.failure(
                owner,
                now,
                serial(epoch)?,
                dialog,
                Failure::parse(cause)?,
                out,
            )?;
        }
        "error" => {
            if serial(value)? != service.registration().epoch() {
                return Err(Error::Stale);
            }
            service.fail(owner, now, out)?;
        }
        _ => return Err(Error::Protocol),
    }
    Ok(Reply::None)
}

fn action(value: Action) -> String {
    match value {
        Action::ApplicationStart => "start".into(),
        Action::ClearRegistered => "clear".into(),
        Action::Exchange {
            ticket,
            session,
            requested,
            deadline_ns,
        } => {
            let kind = match ticket.kind {
                Kind::Initial => "initial",
                Kind::Refresh => "refresh",
                Kind::Withdraw => "withdraw",
                Kind::Confirm => unreachable!(),
            };
            let backup = session
                .backup()
                .map_or_else(|| "-".into(), |ip| ip.to_string());
            format!(
                "exchange {} {kind} {requested} {deadline_ns} {} {} {backup}",
                ticket.serial,
                session.local(),
                session.primary()
            )
        }
        Action::Confirm {
            ticket,
            deadline_ns,
        } => format!("confirm {} {deadline_ns}", ticket.serial),
        Action::Subscribe { epoch } => format!("subscribe {epoch}"),
        Action::Registered { epoch } => format!("registered {epoch}"),
        Action::Unregistered { epoch, reason } => {
            format!("unregistered {epoch} {}", reason.as_str())
        }
        Action::CancelExchange { ticket } => format!("cancel {}", ticket.serial),
        Action::Close { epoch, stopped } => format!("close {epoch} {}", u8::from(stopped)),
        Action::Lease(Lease::Radio) => "hold radio 45".into(),
        Action::Lease(Lease::Exchange) => "hold exchange 45".into(),
        Action::Lease(Lease::Release) => "release".into(),
        Action::MarkerFault => "marker-fault".into(),
    }
}

/// Calls 'send' once per complete line, without the trailing LF. It must
/// reject partial delivery and never replay a possibly delivered line.
pub fn dispatch<E>(
    owner: Binding,
    intent: Intent,
    mut send: impl FnMut(bool, &str) -> Result<(), E>,
) -> Result<(), E> {
    let mut backend = |value: &str| {
        send(
            false,
            &format!("{} {} {value}", owner.slot.number(), owner.generation),
        )
    };
    match intent {
        Intent::Line(line) => send(true, &line),
        Intent::Registration(act) => backend(&action(act)),
        Intent::Voice { serial, action } => {
            let value = match action {
                Voice::Dial { number, multi } => format!("dial {} {number}", u8::from(multi)),
                Voice::Incoming { multi } => format!("incoming {}", u8::from(multi)),
                Voice::Control(command) => command.as_str().into(),
                Voice::Multi(command) => format!("multi {command}"),
                Voice::SessionLost => "session-lost".into(),
                Voice::Quit => "quit".into(),
                Voice::BindingRemoved(loss) => format!("removed {}", loss.as_str()),
            };
            backend(&format!("voice {serial} {value}"))
        }
        Intent::Ussi {
            epoch,
            usable,
            voice,
            commands,
        } => {
            backend(&format!(
                "ussi {epoch} batch {} {} {}",
                u8::from(usable),
                u8::from(voice),
                commands.len()
            ))?;
            for cmd in commands {
                backend(&format!("ussi {epoch} command {cmd}"))?;
            }
            Ok(())
        }
        Intent::ResetUssi { epoch, withdraw } => {
            backend(&format!("ussi {epoch} reset {}", u8::from(withdraw)))
        }
    }
}
