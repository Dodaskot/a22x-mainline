// SPDX-License-Identifier: GPL-2.0-or-later
//! What a call message declares, for the service journal. Only names from the
//! fixed lists below, small numbers and one salted byte leave this module:
//! never an address, a number, a tag, free text or an unknown token.
use crate::{agent::call_method, sip, CallMethod};
use std::fmt::Write as _;

const OPTIONS: [&str; 8] = [
    "100rel",
    "timer",
    "precondition",
    "replaces",
    "histinfo",
    "sec-agree",
    "norefersub",
    "199",
];
const METHODS: [&str; 7] = [
    "INVITE", "UPDATE", "PRACK", "OPTIONS", "INFO", "REFER", "NOTIFY",
];
const PROTOCOLS: [&str; 7] = [
    "SIP",
    "Q.850",
    "RELEASE_CAUSE",
    "FAILURE_CAUSE",
    "EMM",
    "ESM",
    "S1AP-NAS",
];
const EARLY_MEDIA: [&str; 6] = [
    "supported",
    "sendrecv",
    "sendonly",
    "recvonly",
    "inactive",
    "gated",
];
const CODECS: [&str; 7] = [
    "AMR-WB",
    "AMR",
    "EVS",
    "PCMA",
    "PCMU",
    "G722",
    "telephone-event",
];
const QOS: [&str; 4] = ["none", "send", "recv", "sendrecv"];
const DIRECTIONS: [&str; 4] = ["sendrecv", "sendonly", "recvonly", "inactive"];

/// Attributes of a sound stream which can change what an answer has to be.
const TERMS: [&str; 12] = [
    "rtcp",
    "rtcp-mux",
    "rtcp-fb",
    "crypto",
    "fingerprint",
    "ice-ufrag",
    "candidate",
    "group",
    "mid",
    "ssrc",
    "extmap",
    "tcap",
];

fn known(list: &'static [&'static str], value: &str) -> Option<&'static str> {
    let value = value.trim();
    list.iter().find(|k| k.eq_ignore_ascii_case(value)).copied()
}

fn number(value: &str, max: u32) -> Option<u32> {
    let value = value.trim();
    (!value.is_empty() && value.len() <= 6 && value.bytes().all(|b| b.is_ascii_digit()))
        .then(|| value.parse().ok())
        .flatten()
        .filter(|n| *n <= max)
}

/// The known names of all fields with this header, in the order of the list.
fn names(text: &str, header: &str, list: &'static [&'static str]) -> String {
    let mut found = [false; 8];
    for item in sip::headers_with_compact(text, header).flat_map(|v| v.split(',')) {
        if let Some(i) = known(list, item).and_then(|k| list.iter().position(|v| *v == k)) {
            found[i] = true;
        }
    }
    let kept = list.iter().zip(found).filter(|(_, f)| *f).map(|(n, _)| *n);
    kept.collect::<Vec<_>>().join("+")
}

/// Parts between separators. One inside a quoted string is free text, and an
/// open quote keeps everything after it.
fn parts(value: &str, separator: char) -> impl Iterator<Item = &str> {
    let (mut quoted, mut escaped) = (false, false);
    value.split(move |c| {
        let plain = !std::mem::take(&mut escaped);
        match c {
            '"' if plain => quoted = !quoted,
            '\\' if plain && quoted => escaped = true,
            _ => {}
        }
        c == separator && !quoted
    })
}

fn parameter<'a>(value: &'a str, key: &str) -> Option<&'a str> {
    parts(value, ';').skip(1).find_map(|part| {
        let (name, value) = part.split_once('=')?;
        name.trim().eq_ignore_ascii_case(key).then(|| value.trim())
    })
}

/// One byte that tells two dialogs of this run apart and nothing else.
fn mark(text: &str, header: &str, salt: u64) -> Option<u8> {
    let value = sip::headers_with_compact(text, header).next()?;
    let tag = parameter(value.rsplit('>').next()?, "tag").filter(|t| !t.is_empty())?;
    Some(byte(tag, salt))
}

fn byte(value: &str, salt: u64) -> u8 {
    let hash = value.bytes().fold(salt ^ 0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    (hash ^ hash >> 23 ^ hash >> 41) as u8
}

/// One byte each for the address and the port of the sound, and the number of
/// the first codec. A change of one of them moves the channel in the modem.
fn place(out: &mut String, body: &str, salt: u64) {
    let audio = body.split("\nm=").find_map(|m| m.strip_prefix("audio "));
    let address = |part: &str| {
        let line = part.lines().find_map(|l| l.strip_prefix("c="))?;
        Some(byte(line.trim_end().rsplit(' ').next()?, salt))
    };
    let Some(audio) = audio else { return };
    let mut fields = audio.lines().next().unwrap_or_default().split(' ');
    let port = byte(fields.next().unwrap_or_default(), salt);
    let codec = fields.nth(1).and_then(|n| number(n.trim_end(), 127));
    let session = body.split("\nm=").next().unwrap_or_default();
    if let (Some(address), Some(codec)) = (address(audio).or_else(|| address(session)), codec) {
        let _ = write!(out, " at={address:02x}/{port:02x} pt={codec}");
    }
}

fn audio(out: &mut String, body: &str) {
    let mut ours = false;
    let mut streams = 0;
    let mut direction = "";
    // The sender's report on its own side and on the other one (RFC 3312).
    let (mut qos, mut confirm) = ([""; 2], false);
    let (mut codecs, mut octet, mut modes) = ([0u8; CODECS.len()], false, false);
    for line in body.lines().map(str::trim_end) {
        if let Some(media) = line.strip_prefix("m=") {
            streams += 1;
            ours = media.starts_with("audio ");
            if ours {
                let port = media.split(' ').nth(1).unwrap_or_default();
                let _ = write!(out, " audio={}", if port == "0" { "off" } else { "on" });
            }
        } else if let Some(d) = line.strip_prefix("a=").and_then(|v| known(&DIRECTIONS, v)) {
            if ours || streams == 0 {
                direction = d;
            }
        } else if !ours {
            continue;
        } else if let Some(state) = line.strip_prefix("a=curr:qos ") {
            let (side, state) = state.split_once(' ').unwrap_or_default();
            if let Some(i) = ["local", "remote"].iter().position(|s| *s == side) {
                qos[i] = known(&QOS, state).unwrap_or("other");
            }
        } else if line.starts_with("a=conf:qos ") {
            confirm = true;
        } else if let Some(map) = line.strip_prefix("a=rtpmap:") {
            let name = map.split([' ', '/']).nth(1).unwrap_or_default();
            if let Some(i) = CODECS.iter().position(|c| c.eq_ignore_ascii_case(name)) {
                codecs[i] = codecs[i].saturating_add(1);
            }
        } else if line.starts_with("a=fmtp:") {
            octet |= line.contains("octet-align=1");
            modes |= line.contains("mode-set=");
        } else {
            for (label, prefix) in [
                ("ptime", "a=ptime:"),
                ("maxptime", "a=maxptime:"),
                ("as", "b=AS:"),
            ] {
                if let Some(n) = line.strip_prefix(prefix).and_then(|v| number(v, 9999)) {
                    let _ = write!(out, " {label}={n}");
                }
            }
        }
    }
    for (name, count) in CODECS.iter().zip(codecs).filter(|(_, n)| *n != 0) {
        let _ = write!(out, " {name}*{count}");
    }
    if streams > 1 {
        let _ = write!(out, " streams={streams}");
    }
    if qos != [""; 2] {
        let _ = write!(out, " qos={}/{}", qos[0], qos[1]);
    }
    let unspecified = body
        .lines()
        .any(|l| matches!(l.trim_end(), "c=IN IP4 0.0.0.0" | "c=IN IP6 ::"));
    for (label, set) in [
        ("confirm", confirm),
        ("octet-align", octet),
        ("mode-set", modes),
        ("no-address", unspecified),
    ] {
        if set {
            let _ = write!(out, " {label}");
        }
    }
    let mut terms: Vec<&str> = Vec::new();
    for line in body.lines() {
        let name = line.strip_prefix("a=").and_then(|v| v.split(':').next());
        if let Some(term) = name.and_then(|n| known(&TERMS, n)) {
            if !terms.contains(&term) {
                terms.push(term);
            }
        }
    }
    if !terms.is_empty() {
        let _ = write!(out, " terms={}", terms.join("+"));
    }
    // The usual description has one of each.
    let count = |test: &dyn Fn(&str) -> bool| body.lines().filter(|l| test(l)).count();
    let addresses = count(&|l| l.starts_with("c="));
    let directions = count(&|l| {
        l.strip_prefix("a=")
            .is_some_and(|v| known(&DIRECTIONS, v).is_some())
    });
    for (label, n) in [("addresses", addresses), ("directions", directions)] {
        if n > 1 {
            let _ = write!(out, " {label}={n}");
        }
    }
    let _ = write!(
        out,
        " dir={}",
        if direction.is_empty() { "-" } else { direction }
    );
}

/// The shape with the salt of this run.
pub fn run_shape(text: &str, sent: bool) -> Option<String> {
    use std::{hash::BuildHasher, sync::OnceLock};
    static SALT: OnceLock<u64> = OnceLock::new();
    let salt = *SALT.get_or_init(|| std::hash::RandomState::new().hash_one(0u8));
    call_shape(text, sent, salt)
}

/// `sent` tells whose tag names the other side. The salt belongs to this run.
fn call_shape(text: &str, sent: bool, salt: u64) -> Option<String> {
    let (method, code) = call_method(text)?;
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((text, ""));
    // Requests carry their sender in From, responses keep the direction.
    let remote = if sent == (code == 0) { "To" } else { "From" };
    let mut out = String::new();
    match mark(head, remote, salt) {
        Some(m) => write!(out, "{method:?} {code} dialog={m:02x}").ok()?,
        None => write!(out, "{method:?} {code} dialog=-").ok()?,
    }
    for value in sip::headers(head, "Reason").flat_map(|v| parts(v, ',')) {
        let protocol = value.split(';').next().and_then(|p| known(&PROTOCOLS, p));
        let cause = parameter(value, "cause").and_then(|c| number(c.trim_matches('"'), 9999));
        let _ = write!(out, " reason={}:", protocol.unwrap_or("other"));
        let _ = match cause {
            Some(n) => write!(out, "{n}"),
            None => write!(out, "-"),
        };
    }
    for value in sip::headers(head, "Warning") {
        if let Some(n) = value.split(' ').next().and_then(|c| number(c, 999)) {
            let _ = write!(out, " warning={n}");
        }
    }
    if matches!(method, CallMethod::Invite | CallMethod::Update) && code != 100 {
        let expires = sip::headers(head, "Session-Expires")
            .chain(sip::headers(head, "x"))
            .next();
        if let Some(value) = expires {
            let seconds = value.split(';').next().and_then(|s| number(s, 999_999));
            let by = parameter(value, "refresher").and_then(|r| known(&["uac", "uas"], r));
            let _ = write!(out, " timer={}/{}", seconds.unwrap_or(0), by.unwrap_or("-"));
        }
        if let Some(n) = sip::headers(head, "Min-SE")
            .next()
            .and_then(|v| number(v.split(';').next()?, 999_999))
        {
            let _ = write!(out, " min-se={n}");
        }
        for (label, header, list) in [
            ("supported", "Supported", &OPTIONS[..]),
            ("require", "Require", &OPTIONS[..]),
            ("allow", "Allow", &METHODS[..]),
        ] {
            let found = names(head, header, list);
            if !found.is_empty() {
                let _ = write!(out, " {label}={found}");
            }
        }
        for value in sip::headers(head, "P-Early-Media").flat_map(|v| v.split(',')) {
            let _ = write!(
                out,
                " early={}",
                known(&EARLY_MEDIA, value).unwrap_or("other")
            );
        }
        let routes = sip::headers(head, "Record-Route")
            .flat_map(|v| v.split(','))
            .count();
        if routes != 0 {
            let _ = write!(out, " record-routes={routes}");
        }
        if !body.is_empty() {
            audio(&mut out, body);
            place(&mut out, body, salt);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRETS: [&str; 6] = ["private", "+49301", "2001:db8", "tag1", "Gruppe", "5061"];

    fn message(first: &str, cseq: &str, extra: &str, body: &str) -> String {
        format!("{first}\r\nVia: SIP/2.0/TCP [2001:db8::1]:5061;branch=private\r\nFrom: <sip:+49301@private>;tag=tag1\r\nTo: <tel:+49301>;tag=tag2\r\nCall-ID: private\r\nCSeq: {cseq}\r\n{extra}\r\n{body}")
    }

    #[test]
    fn the_reason_of_an_end_is_named_without_its_text() {
        let bye = |extra: &str| {
            let text = message("BYE sip:private@[2001:db8::1] SIP/2.0", "3 BYE", extra, "");
            let shape = call_shape(&text, false, 7).unwrap();
            assert!(SECRETS.iter().all(|s| !shape.contains(s)), "{shape}");
            shape.split_once(' ').unwrap().1.split_once(' ').unwrap().1[7..].to_owned()
        };
        let mark = bye("");
        assert_eq!(mark.len(), 2);
        for (extra, seen) in [
            (
                "Reason: SIP;cause=488;text=\"+49301 private\"\r\n",
                " reason=SIP:488",
            ),
            (
                "Reason: Q.850;cause=\"16\", SIP ;cause=200\r\n",
                " reason=Q.850:16 reason=SIP:200",
            ),
            (
                "reason: RELEASE_CAUSE;cause=2;text=private\r\n",
                " reason=RELEASE_CAUSE:2",
            ),
            ("Reason: private;cause=49301000\r\n", " reason=other:-"),
            (
                "Reason: SIP;text=\"a;cause=4930, SIP;cause=1\\\";cause=2\";cause=488\r\n",
                " reason=SIP:488",
            ),
            (
                "Reason: SIP;text=\"a;cause=4930, SIP;cause=4930\r\n",
                " reason=SIP:-",
            ),
            ("Warning: 305 private \"Gruppe\"\r\n", " warning=305"),
            ("Warning: private\r\n", ""),
        ] {
            assert_eq!(bye(extra), format!("{mark}{seen}"));
        }
    }

    #[test]
    fn a_precondition_shows_who_is_ready() {
        let shape = |qos: &str| {
            let body = format!("v=0\r\nm=audio 5061 RTP/AVP 116\r\n{qos}a=sendrecv\r\n");
            let text = message("SIP/2.0 183 private", "2 INVITE", "", &body);
            call_shape(&text, false, 7).unwrap()["Invite 183 dialog=xx".len()..].to_owned()
        };
        assert_eq!(shape(""), " audio=on dir=sendrecv");
        assert_eq!(
            shape("a=curr:qos local none\r\na=curr:qos remote sendrecv\r\na=des:qos mandatory local sendrecv\r\na=conf:qos remote sendrecv\r\n"),
            " audio=on qos=none/sendrecv confirm dir=sendrecv"
        );
        assert_eq!(
            shape("a=curr:qos local private\r\na=curr:qos private none\r\n"),
            " audio=on qos=other/ dir=sendrecv"
        );
    }

    #[test]
    fn an_offer_shows_its_terms_and_one_byte_of_the_dialog() {
        let body = "v=0\r\no=- 49301 1 IN IP6 2001:db8::1\r\nc=IN IP6 2001:db8::1\r\nm=audio 5061 RTP/AVP 116 96 111\r\nb=AS:49\r\na=rtpmap:116 AMR-WB/16000/1\r\na=fmtp:116 mode-set=0,1,2;private\r\na=rtpmap:96 AMR/8000\r\na=rtpmap:97 private/8000\r\na=rtpmap:111 telephone-event/16000\r\na=ptime:20\r\na=sendonly\r\nm=video 0 RTP/AVP 34\r\na=inactive\r\n";
        let extra = "k: timer, 100rel, private\r\nx: 1800;refresher=uas\r\nMin-SE: 90\r\nAllow: INVITE, UPDATE, private\r\nRecord-Route: <sip:private>, <sip:private>\r\nP-Early-Media: gated, private\r\n";
        let text = message("INVITE sip:private SIP/2.0", "2 INVITE", extra, body);
        let shape = call_shape(&text, false, 7).unwrap();
        let (head, rest) = shape.split_at("Invite 0 dialog=xx".len());
        let (rest, place) = rest.split_once(" at=").unwrap();
        assert!(place.len() == 12 && place.ends_with(" pt=116"), "{place}");
        // Only what moved gets another mark.
        let at = |text: &str| {
            let shape = call_shape(text, false, 7).unwrap();
            shape.split_once(" at=").unwrap().1.to_owned()
        };
        let port = at(&text.replace("audio 5061", "audio 5063"));
        assert!(port[..2] == place[..2] && port[3..5] != place[3..5]);
        let host = at(&text.replace("c=IN IP6 2001:db8::1", "c=IN IP6 2001:db8::2"));
        assert!(host[..2] != place[..2] && host[3..5] == place[3..5]);
        assert_eq!(rest, " timer=1800/uas min-se=90 supported=100rel+timer allow=INVITE+UPDATE early=gated early=other record-routes=2 audio=on as=49 ptime=20 AMR-WB*1 AMR*1 telephone-event*1 streams=2 mode-set directions=2 dir=sendonly");
        assert!(SECRETS.iter().all(|s| !shape.contains(s)), "{shape}");
        // The other side is the same for our response, and not for a request
        // of ours to another tag. Another run gives another byte.
        let ok = text.replacen("INVITE sip:private SIP/2.0", "SIP/2.0 200 OK", 1);
        let same = call_shape(&ok, true, 7).unwrap();
        assert!(same.starts_with(&head.replace(" 0 ", " 200 ")));
        let marks = |sent, salt| call_shape(&text, sent, salt).unwrap()[..18].to_owned();
        assert_ne!(marks(true, 7), head);
        assert!((8..40).any(|salt| marks(false, salt) != head));
        assert_eq!(
            call_shape(&text.replace("2 INVITE", "2 MESSAGE"), false, 7),
            None
        );
    }
}
