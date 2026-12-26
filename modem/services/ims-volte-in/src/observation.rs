//! Public, field-free observations for one incoming offer. Diagnostics never
//! authorize a CANCEL, choose a deadline or retain the packet's free text.
use crate::sip::unquoted_parts;
use std::fmt;
use std::fmt::Display;

mod date;
pub use date::offer_age;

// Legacy diagnostic fields are literal names. In particular a long Via
// wins over v here. The transaction matcher uses actual wire order.
fn fields<'a>(message: &'a str, name: &'static str) -> impl Iterator<Item = &'a str> {
    let head = message.split_once("\r\n\r\n").map_or(message, |(h, _)| h);
    head.lines().filter_map(move |line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

fn header<'a>(message: &'a str, name: &'static str) -> &'a str {
    fields(message, name).next().unwrap_or_default()
}

/// Whether the INVITE says that another number forwarded this call to us:
/// a Diversion header (RFC 5806), or an entry of History-Info (RFC 7044)
/// with one of the forwarding causes of 3GPP TS 24.604. A History-Info of an
/// ordinary call only lists the called number and has no cause.
pub(crate) fn forwarded(invite: &str) -> bool {
    const CAUSES: [&str; 7] = ["302", "404", "408", "480", "486", "487", "503"];
    if fields(invite, "Diversion").any(|v| !v.is_empty()) {
        return true;
    }
    fields(invite, "History-Info").any(|value| {
        let value = value.to_ascii_lowercase().replace("%3b", ";");
        let value = value.replace("%3d", "=");
        value.split(";cause=").skip(1).any(|rest| {
            let end = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            CAUSES.contains(&&rest[..end])
        })
    })
}

/// Whether the caller is the server of a conference: the feature parameter
/// `isfocus` (RFC 4579) of the Contact itself, not of its address.
pub(crate) fn conference(invite: &str) -> bool {
    ["Contact", "m"]
        .into_iter()
        .flat_map(|name| fields(invite, name))
        .flat_map(|value| unquoted_parts(value, ','))
        .any(|contact| {
            let own = contact.rsplit_once('>').map_or(contact, |(_, rest)| rest);
            unquoted_parts(own, ';').skip(1).any(|p| {
                let name = p.split_once('=').map_or(p, |(name, _)| name);
                name.trim().eq_ignore_ascii_case("isfocus")
            })
        })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cause {
    #[default]
    None,
    Single(u16),
    Multiple,
}

impl Display for Cause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("none"),
            Self::Single(code) => code.fmt(f),
            Self::Multiple => f.write_str("multiple"),
        }
    }
}

fn reasons(value: &str, sip: &mut Cause, q850: &mut Cause) {
    for item in unquoted_parts(value, ',') {
        let mut parts = unquoted_parts(item, ';');
        let protocol = parts.next().unwrap_or_default();
        let (found, range) = if protocol.eq_ignore_ascii_case("sip") {
            (&mut *sip, 100..=699)
        } else if protocol.eq_ignore_ascii_case("q.850") {
            (&mut *q850, 1..=127)
        } else {
            continue;
        };
        for part in parts {
            let Some((key, raw)) = part.split_once('=') else {
                continue;
            };
            let raw = raw.trim_start();
            if !key.trim_end().eq_ignore_ascii_case("cause")
                || !(1..=3).contains(&raw.len())
                || !raw.bytes().all(|b| b.is_ascii_digit())
            {
                continue;
            }
            if let Ok(code) = raw.parse::<u16>() {
                if range.contains(&code) {
                    *found = match *found {
                        Cause::None => Cause::Single(code),
                        Cause::Single(old) if code == old => *found,
                        _ => Cause::Multiple,
                    };
                }
            }
        }
    }
}

/// Collapse repeated numeric causes. A quoted comma or semicolon never
/// starts another reason, and headers inside the body are ignored.
pub fn cancel_codes(message: &str) -> (Cause, Cause) {
    let head = message.split_once("\r\n\r\n").map_or(message, |(h, _)| h);
    let mut lines = head.split("\r\n").peekable();
    let (mut sip, mut q850) = (Cause::None, Cause::None);
    while let Some(line) = lines.next() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if !name.eq_ignore_ascii_case("Reason") {
            continue;
        }
        let mut joined = std::borrow::Cow::Borrowed(value);
        while let Some(next) = lines.next_if(|line| line.starts_with([' ', '\t'])) {
            joined.to_mut().push(' ');
            joined
                .to_mut()
                .push_str(next.trim_start_matches([' ', '\t']));
        }
        reasons(&joined, &mut sip, &mut q850);
    }
    (sip, q850)
}

fn via(message: &str) -> Option<(&str, &str)> {
    let long = header(message, "Via");
    let value = if long.is_empty() {
        header(message, "v")
    } else {
        long
    };
    let top = unquoted_parts(value, ',').next()?;
    let mut params = unquoted_parts(top, ';');
    let (protocol, sent_by) = params.next()?.split_once([' ', '\t'])?;
    let sent_by = sent_by.trim_start_matches([' ', '\t']);
    if !protocol.get(..8)?.eq_ignore_ascii_case("SIP/2.0/")
        || protocol.len() == 8
        || !protocol[8..].bytes().all(|b| b.is_ascii_alphanumeric())
        || sent_by.is_empty()
        || sent_by.contains(char::is_whitespace)
    {
        return None;
    }
    let mut branches = params.filter_map(|part| {
        let (name, value) = part.split_once('=').unwrap_or((part, ""));
        name.trim()
            .eq_ignore_ascii_case("branch")
            .then(|| value.trim())
    });
    let branch = branches.next()?;
    (branches.next().is_none() && branch.starts_with("z9hG4bK")).then_some((sent_by, branch))
}

fn cseq(message: &str, method: &str) -> Option<u64> {
    let (n, token) = header(message, "CSeq").split_once([' ', '\t'])?;
    if n.len() > 10
        || !n.bytes().all(|b| b.is_ascii_digit())
        || token.trim_start_matches([' ', '\t']) != method
    {
        return None;
    }
    n.parse().ok()
}

/// Diagnostic correspondence only. See matches_cancel for the actual
/// transaction and singleton-header checks.
pub fn cancel_relation(invite: &str, cancel: &str) -> &'static str {
    let (Some((a, first)), Some((b, last)), Some(start), Some(end)) = (
        via(invite),
        via(cancel),
        cseq(invite, "INVITE"),
        cseq(cancel, "CANCEL"),
    ) else {
        return "unknown";
    };
    if !a.eq_ignore_ascii_case(b) || first != last {
        "via-differs"
    } else if start != end {
        "cseq-differs"
    } else {
        "same"
    }
}

/// The local receive stamp and optional age from the same clock sample.
#[derive(Clone, Copy)]
pub struct Timing {
    pub received_ns: u64,
    pub age_ns: Option<u64>,
}

pub fn arrival(timing: Option<Timing>) -> Option<u64> {
    let timing = timing?;
    timing.received_ns.checked_sub(timing.age_ns?)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Millis(Option<u32>);

impl Millis {
    fn new(ns: Option<u64>) -> Self {
        Self(
            ns.filter(|n| *n < 60_000_000_000)
                .map(|n| (n / 1_000_000) as u32),
        )
    }
    fn between(end: Option<u64>, start: Option<u64>) -> Self {
        Self::new(
            end.zip(start)
                .and_then(|(end, start)| end.checked_sub(start)),
        )
    }
}
impl Display for Millis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(ms) => ms.fmt(f),
            None => f.write_str("unknown"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MtTiming([Millis; 6]);

impl Display for MtTiming {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [rx, dispatch, ring, notify, end, last] = self.0;
        write!(f, "MT timing ms invite_rx {rx} invite_dispatch {dispatch} ring {ring} notify {notify} cancel_rx {end} cancel_dispatch {last}")
    }
}

pub fn report_mt_timing(
    invite: Option<Timing>,
    cancel: Option<Timing>,
    at_offer: Option<u64>,
    at_cancel: Option<u64>,
    sent: Option<u64>,
    notified: Option<u64>,
) -> MtTiming {
    let delay = |stamp: Option<Timing>, called: Option<u64>| {
        let stamp = stamp.filter(|_| called.is_some());
        (
            Millis::new(stamp.and_then(|t| t.age_ns)),
            Millis::between(called, stamp.map(|t| t.received_ns)),
        )
    };
    let (rx, dispatch) = delay(invite, at_offer);
    let (end, last) = delay(cancel, at_cancel);
    MtTiming([
        rx,
        dispatch,
        Millis::between(sent, at_offer),
        Millis::between(notified, sent),
        end,
        last,
    ])
}

#[derive(Default, Clone, Copy)]
pub struct Milestones {
    pub trying_boot: Option<u64>,
    pub prepare_boot: Option<u64>,
    pub prepared_boot: Option<u64>,
    pub ring_boot: Option<u64>,
    pub notified_boot: Option<u64>,
    pub cancel_arrival: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Offer {
    delays: [Millis; 4],
    reliable: bool,
    preconditions: bool,
    history: bool,
    date: &'static str,
}

impl Display for Offer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [trying, prepare, ring, cancel] = self.delays;
        write!(f, "MT offer ms trying {trying} prepare {prepare} rx_to_ring {ring} rx_to_cancel {cancel} reliable {} preconditions {} history {} date {}",
            u8::from(self.reliable), u8::from(self.preconditions), u8::from(self.history), self.date)
    }
}

pub fn report_offer(
    invite: &str,
    timing: Option<Timing>,
    wall_seconds: Option<f64>,
    at_offer: Option<u64>,
    st: &Milestones,
    reliable: bool,
    preconditions: bool,
) -> Offer {
    let start = arrival(timing);
    Offer {
        delays: [
            Millis::between(st.trying_boot, at_offer),
            Millis::between(st.prepared_boot, st.prepare_boot),
            Millis::between(st.ring_boot, start),
            Millis::between(st.cancel_arrival, start),
        ],
        reliable,
        preconditions,
        history: ["History-Info", "Diversion"]
            .into_iter()
            .any(|name| !header(invite, name).is_empty()),
        date: offer_age(invite, wall_seconds),
    }
}
