//! Strict v1 framing. Legacy stdout is scoped by the owning process.
//! The private action stream also authenticates the binding in every frame.
use super::*;
use a22x_ims_ussi::wire as ussi;
use a22x_ims_worker::wire::{address, positive, Control, MAX_COMMANDS, MAX_LINE};
use a22x_ussd_core as mm;

pub fn validate_frame(line: String) -> Result<String, Error> {
    if line.len() >= MAX_LINE || !line.bytes().all(|b| matches!(b, 32..=126)) {
        return Err(Error::InvalidArgs);
    }
    Ok(line + "\n")
}
fn number(s: &str) -> bool {
    let digits = s.strip_prefix('+').unwrap_or(s);
    (1..=32).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
}
/// A caller without a usable number stays anonymous but keeps its mark.
fn reported(text: &str) -> Option<String> {
    let (caller, forwarded) = crate::caller(Some(text));
    let known = caller.filter(|n| number(n));
    let mark = |on, text| if on { text } else { "" };
    let conference = mark(crate::conference(Some(text)), crate::CONFERENCE);
    let forwarded = mark(forwarded, crate::FORWARDED);
    Some(format!("{}{conference}{forwarded}", known.unwrap_or(""))).filter(|t| !t.is_empty())
}
fn detail(s: &str) -> bool {
    (1..=48).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b':' | b'_' | b'+'))
}
fn id(s: &str) -> Result<u64, Error> {
    positive(s).ok_or(Error::Protocol)
}
fn split(s: &str) -> Result<(&str, &str), Error> {
    s.split_once(' ').ok_or(Error::Protocol)
}
fn bit(value: &str) -> Result<bool, Error> {
    match value {
        "1" => Ok(true),
        "0" => Ok(false),
        _ => Err(Error::Protocol),
    }
}

impl LegKey {
    pub fn valid(self) -> bool {
        matches!(self.position, 1..=3) && (1..1_000_000_000_000_000_000).contains(&self.serial)
    }
    fn parse(value: &str) -> Result<Self, Error> {
        let (p, v) = value.split_once('-').ok_or(Error::Protocol)?;
        let position = match p {
            "1" => 1,
            "2" => 2,
            "3" => 3,
            _ => return Err(Error::Protocol),
        };
        let key = Self {
            position,
            serial: id(v)?,
        };
        key.valid().then_some(key).ok_or(Error::Protocol)
    }
}
impl MultiAction {
    fn name(self) -> &'static str {
        match self {
            Self::Hold => "hold",
            Self::Accept => "accept",
            Self::Replace => "replace",
            Self::Drop => "drop",
        }
    }
}
impl LegState {
    fn name(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Waiting => "waiting",
            Self::Held => "held",
            Self::Dialing => "dialing",
            Self::Alerting => "alerting",
            Self::Joined => "joined",
            Self::Ended => "ended",
            Self::Failed => "failed",
        }
    }
}
impl Fallback {
    fn name(self) -> &'static str {
        match self {
            Self::NotRegistered => "not-registered",
            Self::NotFullNumber => "not-a-full-number",
            Self::IncomingCollision => "incoming-collision",
        }
    }
}

fn ussi_command<'a>(cmd: &UssiCommand<'a>, now: u64) -> Result<String, Error> {
    let deadline = |ms: u64| {
        if ms <= now / 1_000_000 || ms > (now / 1_000_000).saturating_add(31_000) {
            Err(Error::Timeout)
        } else {
            Ok(ms)
        }
    };
    let command = match *cmd {
        UssiCommand::Start {
            cookie,
            token,
            deadline_ms,
            text,
        } => ussi::Command::Start {
            cookie,
            token,
            deadline_ms: deadline(deadline_ms)?,
            text,
        },
        UssiCommand::Reply {
            cookie,
            token,
            deadline_ms,
            text,
        } => ussi::Command::Reply {
            cookie,
            token,
            deadline_ms: deadline(deadline_ms)?,
            text,
        },
        UssiCommand::Cancel { cookie, token } => ussi::Command::Cancel { cookie, token },
    };
    command.encode().map_err(|_| Error::InvalidArgs)
}
fn ussi_event(line: &str) -> Result<UssiEvent, Error> {
    Ok(match ussi::Event::decode(line) {
        Ok(ussi::Event::Ready { cookie, mode }) => UssiEvent::Ready {
            cookie,
            mode: match mode {
                ussi::Mode::Online => mm::Mode::Online,
                ussi::Mode::Exempt => mm::Mode::Exempt,
            },
        },
        Ok(ussi::Event::Need { token, text }) => UssiEvent::Need { token, text },
        Ok(ussi::Event::Result { token, text }) => UssiEvent::Result { token, text },
        Ok(ussi::Event::Error { token, reason }) => UssiEvent::Error {
            token,
            reason: match reason {
                ussi::Reason::Busy => mm::Reason::Busy,
                ussi::Reason::Cancelled => mm::Reason::Cancelled,
                ussi::Reason::Expired => mm::Reason::Expired,
                ussi::Reason::Protocol => mm::Reason::Protocol,
                ussi::Reason::Failed => mm::Reason::Failed,
                ussi::Reason::Unsupported => mm::Reason::Unsupported,
                ussi::Reason::Lost => mm::Reason::Lost,
                ussi::Reason::Network(code) => mm::Reason::Network(code),
            },
        },
        Err(_) => UssiEvent::Invalid {
            token: ussi::event_token(line).ok_or(Error::Protocol)?,
        },
    })
}
pub fn command(cmd: &Command<'_>, serial: u64, now_ns: u64) -> Result<String, Error> {
    validate_frame(match cmd {
        Command::Dial(n) if number(n) => format!("call @{serial} {n}"),
        Command::Answer => "answer".into(),
        Command::Busy => "busy".into(),
        Command::Hangup => "hangup".into(),
        Command::EnableMulti => "multi enable".into(),
        Command::DropAll => "multi drop-all".into(),
        Command::DialLeg(n) if number(n) => format!("multi dial {n}"),
        Command::Join(uri) if address(uri) => format!("multi join {uri}"),
        Command::Multi { action, key } if key.valid() => {
            format!("multi {} {}-{}", action.name(), key.position, key.serial)
        }
        Command::Ussi(cmd) => ussi_command(cmd, now_ns)?,
        _ => return Err(Error::InvalidArgs),
    })
}
fn report(value: &Report<'_>) -> Result<String, Error> {
    Ok(match value {
        Report::Incoming(None) => "incoming".into(),
        Report::Incoming(Some(n)) if reported(n).as_deref() == Some(*n) => {
            format!("incoming {n}")
        }
        Report::Progress => "progress".into(),
        Report::Ringing => "ringing".into(),
        Report::Active => "active".into(),
        Report::Ended(cause) if detail(cause) => format!("ended {cause}"),
        Report::Fallback(f) if *f != Fallback::IncomingCollision => {
            format!("fallback {}", f.name())
        }
        Report::MultiDone => "multi done".into(),
        Report::MultiRefused(cause) if detail(cause) => format!("multi refused {cause}"),
        Report::Leg {
            key,
            state,
            detail: d,
        } if key.valid()
            && d.is_none_or(|value| {
                detail(value) && (*state != LegState::Waiting || number(value))
            }) =>
        {
            let mut line = format!("multi {}-{} {}", key.position, key.serial, state.name());
            if let Some(value) = d {
                line.push(' ');
                line.push_str(value)
            }
            line
        }
        _ => return Err(Error::InvalidArgs),
    })
}
pub fn observation(owner: Binding, event: &Observation<'_>) -> Result<String, Error> {
    let body = match event {
        Observation::Network(n) => match n.session {
            None => format!("network {} -", u8::from(n.lte)),
            Some(s) => format!(
                "network {} {} {} {}",
                u8::from(n.lte),
                s.local(),
                s.primary(),
                s.backup().map_or_else(|| "-".into(), |p| p.to_string())
            ),
        },
        Observation::Complete { ticket, result } => {
            if ticket.owner != owner {
                return Err(Error::Stale);
            }
            let result = match (ticket.kind, result) {
                (Kind::Initial | Kind::Refresh, ResultOf::Granted(g))
                    if g.lifetime > 0 && (!g.sole_aor || g.subscribe) =>
                {
                    format!(
                        "grant {} {} {} {}",
                        g.lifetime,
                        g.peer,
                        u8::from(g.sole_aor),
                        u8::from(g.subscribe)
                    )
                }
                (Kind::Withdraw, ResultOf::Withdrawn) => "withdrawn".into(),
                (Kind::Confirm, ResultOf::Confirmed) => "confirmed".into(),
                (_, ResultOf::Refused) => "refused".into(),
                (Kind::Refresh, ResultOf::Later) => "later".into(),
                (_, ResultOf::Unknown) => "unknown".into(),
                _ => return Err(Error::InvalidArgs),
            };
            format!("complete {} {result}", ticket.serial)
        }
        Observation::Removed {
            epoch,
            event,
            matches,
        } => format!("removed {epoch} {} {}", event.as_str(), u8::from(*matches)),
        Observation::Incoming { epoch } => format!("incoming {epoch}"),
        Observation::Unannounced { dialog } => format!("unannounced {dialog}"),
        Observation::Inviting { dialog } => format!("inviting {dialog}"),
        Observation::Voice { dialog, report: r } => format!("voice {dialog} {}", report(r)?),
        Observation::Ussi { epoch, event } => {
            if matches!(event, WireUssi::Need {text,..} | WireUssi::Result {text,..} if text.len() > 2048)
            {
                return Err(Error::TooMany);
            }
            let line = event.encode();
            if ussi::Event::decode(&line).as_ref().ok() != Some(*event) {
                return Err(Error::InvalidArgs);
            }
            format!("ussi {epoch} {line}")
        }
        Observation::Error { epoch } => format!("error {epoch}"),
        Observation::Failure {
            epoch,
            dialog,
            cause,
        } => {
            let dialog = dialog.map_or_else(|| "-".into(), |n| n.to_string());
            format!("failure {epoch} {dialog} {}", cause.code())
        }
    };
    validate_frame(format!(
        "{} {} {body}",
        owner.slot.number(),
        owner.generation
    ))
}
fn loss(word: &str) -> Result<Loss, Error> {
    match word {
        "deactivated" => Ok(Loss::Deactivated),
        "rejected" => Ok(Loss::Rejected),
        "unregistered" => Ok(Loss::Unregistered),
        _ => Err(Error::Protocol),
    }
}
fn reason(word: &str) -> Result<Reason, Error> {
    if let Some(cause) = word.strip_prefix("reg-") {
        return loss(cause).map(Reason::Removed);
    }
    [
        Reason::Stopped,
        Reason::NoRegistration,
        Reason::Expired,
        Reason::RefreshFailed,
        Reason::SessionChanged,
        Reason::SessionLost,
        Reason::Error,
    ]
    .into_iter()
    .find(|r| r.as_str() == word)
    .ok_or(Error::Protocol)
}
fn call_event(detail_line: &str) -> Result<CallEvent, Error> {
    Ok(match detail_line {
        "progress" => CallEvent::Progress,
        "ringing" => CallEvent::Ringing,
        "active" => CallEvent::Active,
        "fallback not-registered" => CallEvent::Fallback(Fallback::NotRegistered),
        "fallback not-a-full-number" => CallEvent::Fallback(Fallback::NotFullNumber),
        "fallback incoming-collision" => CallEvent::Fallback(Fallback::IncomingCollision),
        word if word.strip_prefix("ended ").is_some_and(detail) => {
            CallEvent::Ended(word[6..].into())
        }
        _ => return Err(Error::Protocol),
    })
}
pub fn legacy(line: &str) -> Result<EventKind, Error> {
    let (word, args) = line.split_once(' ').unwrap_or((line, ""));
    Ok(match word {
        "registered" if args.is_empty() => EventKind::Registered,
        "unregistered" if args == "crashed" => EventKind::Fault(Fault::WorkerCrash),
        "unregistered" => EventKind::Unregistered(reason(args)?),
        "incoming" => EventKind::Incoming(reported(args)),
        "active" if args.is_empty() => EventKind::Active,
        "ended" if detail(args) => EventKind::Ended(args.into()),
        "out" => {
            let (dial, event) = split(args)?;
            EventKind::Outgoing {
                dial: id(dial)?,
                event: call_event(event)?,
            }
        }
        "multi" if args == "ready" => EventKind::MultiReady,
        "multi" if args == "done" => EventKind::MultiDone,
        "multi" if args.strip_prefix("refused ").is_some_and(detail) => {
            EventKind::MultiRefused(args[8..].into())
        }
        "multi" => {
            let (key, rest) = split(args)?;
            let (status, value) = rest
                .split_once(' ')
                .map_or((rest, None), |(state, text)| (state, Some(text)));
            let state = match status {
                "active" => LegState::Active,
                "held" => LegState::Held,
                "waiting" => LegState::Waiting,
                "dialing" => LegState::Dialing,
                "alerting" => LegState::Alerting,
                "joined" => LegState::Joined,
                "failed" => LegState::Failed,
                "ended" => LegState::Ended,
                _ => return Err(Error::Protocol),
            };
            // A waiting leg can carry an anonymous caller. Keep the bounded
            // one-token frame and the dialog key checks, but never publish
            // invalid caller text or abort the stream because of the number.
            let value = match (state, value) {
                (LegState::Waiting, Some(s))
                    if (1..=48).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_graphic()) =>
                {
                    number(s).then_some(s)
                }
                (_, Some(s)) if !detail(s) => return Err(Error::Protocol),
                _ => value,
            };
            EventKind::Leg {
                key: LegKey::parse(key)?,
                state,
                detail: value.map(str::to_owned),
            }
        }
        "ussi" => EventKind::Ussi(ussi_event(line)?),
        _ => return Err(Error::Protocol),
    })
}

pub struct Batch {
    pub epoch: u64,
    pub usable: bool,
    pub voice: bool,
    pub expected: usize,
    pub commands: Vec<String>,
}
pub enum Parsed {
    Event(EventKind),
    Batch(Batch),
    Command { epoch: u64, line: String },
    Cancel(u64),
}
fn voice(line: &str) -> Result<Voice, Error> {
    Ok(match line {
        "answer" => Voice::Control(Control::Answer),
        "busy" => Voice::Control(Control::Busy),
        "hangup" => Voice::Control(Control::Hangup),
        "quit" => Voice::Quit,
        "session-lost" => Voice::SessionLost,
        "multi drop-all" => Voice::Multi("drop-all".into()),
        _ => {
            let (cmd, value) = split(line)?;
            match cmd {
                "dial" => {
                    let (multi, n) = split(value)?;
                    if !number(n) {
                        return Err(Error::Protocol);
                    }
                    Voice::Dial {
                        number: n.into(),
                        multi: bit(multi)?,
                    }
                }
                "incoming" => Voice::Incoming { multi: bit(value)? },
                "removed" => Voice::BindingRemoved(loss(value)?),
                "multi"
                    if value.strip_prefix("dial ").is_some_and(number)
                        || value.strip_prefix("join ").is_some_and(address) =>
                {
                    Voice::Multi(value.into())
                }
                "multi" => {
                    let (op, key) = split(value)?;
                    LegKey::parse(key)?;
                    if !matches!(op, "hold" | "accept" | "replace" | "drop") {
                        return Err(Error::Protocol);
                    }
                    Voice::Multi(value.into())
                }
                _ => return Err(Error::Protocol),
            }
        }
    })
}

/// No fallback slot, every worker frame must repeat the generation.
pub fn action(owner: Binding, line: &str) -> Result<Parsed, Error> {
    let (slot, rest) = split(line)?;
    let (generation, body) = split(rest)?;
    if id(slot)? != u64::from(owner.slot.number()) || id(generation)? != owner.generation {
        return Err(Error::Stale);
    }
    let (op, args) = body.split_once(' ').unwrap_or((body, ""));
    let event = match op {
        "ready" if args == "1" => EventKind::Ready,
        "voice" => {
            let (key, value) = split(args)?;
            EventKind::Voice {
                dialog: id(key)?,
                action: voice(value)?,
            }
        }
        "permit" => EventKind::Permit { dialog: id(args)? },
        "deny" => EventKind::Deny { dialog: id(args)? },
        "decline" => {
            let (epoch, code) = split(args)?;
            EventKind::Decline {
                epoch: id(epoch)?,
                code: match code {
                    "480" => 480,
                    "486" => 486,
                    _ => return Err(Error::Protocol),
                },
            }
        }
        "ussi" => {
            let (epoch, rest) = split(args)?;
            let epoch = if epoch == "0" { 0 } else { id(epoch)? };
            let (op, rest) = split(rest)?;
            match op {
                "reset" => EventKind::ResetUssi {
                    epoch,
                    withdraw: bit(rest)?,
                },
                "batch" => {
                    let (usable, rest) = split(rest)?;
                    let (voice, count) = split(rest)?;
                    let expected = usize::try_from(id(count)?).map_err(|_| Error::TooMany)?;
                    if expected > MAX_COMMANDS {
                        return Err(Error::TooMany);
                    }
                    return Ok(Parsed::Batch(Batch {
                        epoch,
                        usable: bit(usable)?,
                        voice: bit(voice)?,
                        expected,
                        commands: Vec::with_capacity(expected),
                    }));
                }
                "command" if rest.len() <= 1100 && ussi::token(rest).is_some() => {
                    return Ok(Parsed::Command {
                        epoch,
                        line: rest.into(),
                    })
                }
                _ => return Err(Error::Protocol),
            }
        }
        "cancel" => return Ok(Parsed::Cancel(id(args)?)),
        "alarm-unavailable" if args.is_empty() => EventKind::AlarmUnavailable,
        _ => EventKind::Registration(registration(owner, body)?),
    };
    Ok(Parsed::Event(event))
}
fn registration(owner: Binding, body: &str) -> Result<Action, Error> {
    let mut fields = body.split(' ');
    let mut next = || fields.next().ok_or(Error::Protocol);
    let epoch = |s: &str| if s == "0" { Ok(0) } else { id(s) };
    let value = match next()? {
        "start" => Action::ApplicationStart,
        "clear" => Action::ClearRegistered,
        "exchange" => {
            let serial = id(next()?)?;
            let kind = match next()? {
                "initial" => Kind::Initial,
                "refresh" => Kind::Refresh,
                "withdraw" => Kind::Withdraw,
                _ => return Err(Error::Protocol),
            };
            let requested = match (kind, next()?) {
                (Kind::Initial | Kind::Refresh, "7200") => 7200,
                (Kind::Withdraw, "0") => 0,
                _ => return Err(Error::Protocol),
            };
            let deadline_ns = id(next()?)?;
            let addr = |s: &str| s.parse().map_err(|_| Error::Protocol);
            let local = addr(next()?)?;
            let primary = addr(next()?)?;
            let backup = match next()? {
                "-" => None,
                s => Some(addr(s)?),
            };
            Action::Exchange {
                ticket: Ticket {
                    owner,
                    serial,
                    kind,
                },
                session: Session::new(local, primary, backup).ok_or(Error::Protocol)?,
                requested,
                deadline_ns,
            }
        }
        "subscribe" => Action::Subscribe {
            epoch: id(next()?)?,
        },
        "confirm" => Action::Confirm {
            ticket: Ticket {
                owner,
                serial: id(next()?)?,
                kind: Kind::Confirm,
            },
            deadline_ns: id(next()?)?,
        },
        "registered" => Action::Registered {
            epoch: id(next()?)?,
        },
        "unregistered" => Action::Unregistered {
            epoch: epoch(next()?)?,
            reason: reason(next()?)?,
        },
        "close" => Action::Close {
            epoch: epoch(next()?)?,
            stopped: bit(next()?)?,
        },
        "hold" => {
            let lease = match next()? {
                "radio" => Lease::Radio,
                "exchange" => Lease::Exchange,
                _ => return Err(Error::Protocol),
            };
            if next()? != "45" {
                return Err(Error::Protocol);
            }
            Action::Lease(lease)
        }
        "release" => Action::Lease(Lease::Release),
        "marker-fault" => Action::MarkerFault,
        _ => return Err(Error::Protocol),
    };
    if fields.next().is_some() {
        return Err(Error::Protocol);
    }
    Ok(value)
}

#[cfg(test)]
mod caller_tests {
    use super::*;

    #[test]
    fn a_forwarded_caller_keeps_its_mark_with_or_without_a_number() {
        for (text, number, forwarded) in [
            ("456", Some("456"), false),
            ("+456;forwarded", Some("+456"), true),
            (";forwarded", None, true),
        ] {
            let line = report(&Report::Incoming(Some(text))).unwrap();
            assert_eq!(line, format!("incoming {text}"));
            let Ok(EventKind::Incoming(seen)) = legacy(&line) else {
                panic!("an incoming call");
            };
            assert_eq!(crate::caller(seen.as_deref()), (number, forwarded));
        }
        for (text, number, forwarded) in [
            ("456;conference", Some("456"), false),
            (";conference", None, false),
            ("+456;conference;forwarded", Some("+456"), true),
        ] {
            let line = report(&Report::Incoming(Some(text))).unwrap();
            let Ok(EventKind::Incoming(seen)) = legacy(&line) else {
                panic!("an incoming call");
            };
            assert_eq!(seen.as_deref(), Some(text));
            assert_eq!(crate::caller(seen.as_deref()), (number, forwarded));
            assert!(crate::conference(seen.as_deref()));
        }
        assert!(!crate::conference(Some("456;forwarded")) && !crate::conference(None));
        // Damaged text never reaches MM, but the mark is no part of it.
        for (line, seen) in [
            ("incoming", None),
            ("incoming hidden", None),
            ("incoming 456;other", None),
            ("incoming 456;forwarded;forwarded", Some(";forwarded")),
            ("incoming hidden;forwarded", Some(";forwarded")),
        ] {
            let Ok(EventKind::Incoming(value)) = legacy(line) else {
                panic!("an incoming call");
            };
            assert_eq!(value.as_deref(), seen, "{line}");
        }
        assert!(report(&Report::Incoming(Some("hidden;forwarded"))).is_err());
        assert!(report(&Report::Incoming(Some(""))).is_err());
    }
}
