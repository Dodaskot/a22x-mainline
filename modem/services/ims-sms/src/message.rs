//! SIP MESSAGE of TS 24.341 5.3: one request without a dialog, its answer and
//! the parts of a received one. Values of the network are checked before they
//! are written into a message of ours.
use a22x_ims_core::{self as sip, address, body};
use std::fmt::Write;

/// RFC 3261 18.1.1: a longer request does not go into a datagram.
const DATAGRAM: usize = 1300;

/// The accepted registration, borrowed for one message.
#[derive(Clone, Copy)]
pub struct Registration<'a> {
    pub identity: &'a str,
    pub me: &'a str,
    pub domain: &'a str,
    pub pcscf: &'a str,
    pub server: &'a str,
    pub port: u16,
    pub proxy_port: u16,
    pub routes: &'a [String],
}

/// Random octets of one request: Call-ID, tag and branch.
pub const RANDOM: usize = 36;

pub struct Built {
    pub text: String,
    pub call_id: String,
    pub branch: String,
    /// A stream delivers it once. A datagram has to be repeated.
    pub datagram: bool,
}

fn plain(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 2048
        && value.bytes().all(|b| b == b' ' || b.is_ascii_graphic())
}

fn uri(value: &str) -> bool {
    let known = ["sip:", "sips:", "tel:"].iter().any(|scheme| {
        value
            .get(..scheme.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(scheme))
    });
    known
        && value.len() <= 512
        && value
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'<' | b'>' | b'"' | b',' | b'\\'))
}

/// The service centre of TS 23.040 (type of address and swapped digits) as
/// the public service identity which TS 24.341 5.3.1.2 derives from it. Only
/// an international number names the same centre in every network.
pub fn centre(address: &[u8], domain: &str) -> Option<String> {
    let (&kind, digits) = address.split_first()?;
    if kind & 0x70 != 0x10 || digits.is_empty() || digits.len() > 10 {
        return None;
    }
    let host = !domain.is_empty()
        && domain
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'));
    let mut number = String::new();
    let mut nibbles = digits.iter().flat_map(|b| [b & 15, b >> 4]);
    for nibble in &mut nibbles {
        match nibble {
            0..=9 => number.push(char::from(b'0' + nibble)),
            0xf => break,
            _ => return None,
        }
    }
    (host && number.len() >= 5 && nibbles.next().is_none())
        .then(|| format!("sip:+{number}@{domain};user=phone"))
}

/// `reply_to` is the Call-ID of the MESSAGE which a delivery report answers.
pub fn build(
    reg: &Registration<'_>,
    target: &str,
    reply_to: Option<&str>,
    rp: &[u8],
    random: &[u8; RANDOM],
) -> Option<Built> {
    let me = address::host(reg.me.parse().ok()?);
    let proxy = address::host(reg.pcscf.parse().ok()?);
    if !uri(target)
        || !uri(reg.identity)
        || !plain(reg.server)
        || !reg.routes.iter().all(|r| plain(r))
        || !reply_to.is_none_or(plain)
        || reg.port == 0
        || reg.proxy_port == 0
    {
        return None;
    }
    let call_id = format!("{}@a22x", body::hex(&random[..16]));
    let tag = body::hex(&random[16..26]);
    let branch = format!("z9hG4bK{}", body::hex(&random[26..]));
    let mut rest = format!(
        "{me}:{};branch={branch}@RPORT@\r\nMax-Forwards: 70\r\nRoute: <sip:{proxy}:{};lr>\r\n",
        reg.port, reg.proxy_port
    );
    for route in reg.routes {
        write!(rest, "Route: {route}\r\n").ok()?;
    }
    write!(
        rest,
        "From: <{0}>;tag={tag}\r\nTo: <{target}>\r\nCall-ID: {call_id}\r\nCSeq: 1 MESSAGE\r\n\
         P-Preferred-Identity: <{0}>\r\nRequest-Disposition: no-fork\r\n",
        reg.identity
    )
    .ok()?;
    if let Some(id) = reply_to {
        write!(rest, "In-Reply-To: {id}\r\n").ok()?;
    }
    write!(
        rest,
        "Security-Verify: {}\r\nRequire: sec-agree\r\nProxy-Require: sec-agree\r\n\
         Allow: MESSAGE\r\nContent-Type: {}\r\nContent-Length: {}\r\n\r\n{}",
        reg.server,
        body::SMS,
        2 * rp.len(),
        body::hex(rp)
    )
    .ok()?;
    // On the wire the body has half of its length here.
    let datagram = target.len() + rest.len() - rp.len() + 40 <= DATAGRAM;
    let (protocol, rport) = if datagram {
        ("UDP", ";rport")
    } else {
        ("TCP", "")
    };
    let rest = rest.replacen("@RPORT@", rport, 1);
    let text = format!("MESSAGE {target} SIP/2.0\r\nVia: SIP/2.0/{protocol} {rest}");
    (text.len() <= sip::MAX_HEADER).then_some(Built {
        text,
        call_id,
        branch,
        datagram,
    })
}

fn one<'a>(packet: &'a str, name: &'static str) -> Option<&'a str> {
    let mut values = sip::headers_with_compact(packet, name);
    let value = values.next().filter(|v| plain(v))?;
    values.next().is_none().then_some(value)
}

/// The URI of the first name-addr in a header.
fn address_of(value: &str) -> Option<&str> {
    let inner = match value.split_once('<') {
        Some((_, rest)) => rest.split_once('>')?.0,
        None => value.split([';', ',']).next()?.trim(),
    };
    uri(inner).then_some(inner)
}

/// A received MESSAGE with an SMS body. No Debug: all of it is private.
pub struct Received<'a> {
    pub call_id: &'a str,
    pub reply_to: Option<&'a str>,
    /// Where a report goes: the gateway which the network vouches for.
    pub gateway: Option<&'a str>,
    /// None if the body is not one of ours.
    pub rp: Option<Vec<u8>>,
}

/// None: this request is no SMS and belongs to someone else.
pub fn received(packet: &str) -> Option<Received<'_>> {
    if !packet.starts_with("MESSAGE ") {
        return None;
    }
    let kind = one(packet, "Content-Type")?;
    if !kind
        .split(';')
        .next()
        .is_some_and(|k| k.trim().eq_ignore_ascii_case(body::SMS))
    {
        return None;
    }
    let (_, text) = packet.split_once("\r\n\r\n")?;
    let asserted = sip::headers_with_compact(packet, "P-Asserted-Identity").next();
    Some(Received {
        call_id: one(packet, "Call-ID")?,
        reply_to: one(packet, "In-Reply-To"),
        gateway: asserted
            .and_then(address_of)
            .or_else(|| one(packet, "From").and_then(address_of)),
        rp: body::octets(text),
    })
}

/// One transaction: the same request again has the same three values.
pub fn transaction(packet: &str) -> String {
    let (call, cseq, via) = sip::transaction_key(packet);
    format!("{call}\0{cseq}\0{via}")
}

/// Whether this is an answer to one of our requests at all, and to which.
pub fn answered(packet: &str) -> Option<(u16, &str, &str)> {
    let status = sip::status(packet);
    let method = sip::header(packet, "CSeq").split_ascii_whitespace().nth(1);
    if status == 0 || method != Some("MESSAGE") {
        return None;
    }
    let call = one(packet, "Call-ID").unwrap_or_default();
    let via = sip::headers_with_compact(packet, "Via").next();
    let branch = via
        .and_then(|v| v.split(';').find_map(|p| p.trim().strip_prefix("branch=")))
        .unwrap_or_default();
    Some((status, call, branch))
}

/// Final answer in the order of the request's own Via headers.
pub fn answer(packet: &str, code: u16, reason: &str, tag: &str) -> Option<String> {
    let mut out = format!("SIP/2.0 {code} {reason}\r\n");
    for name in ["Via", "From", "To", "Call-ID", "CSeq"] {
        let mut count = 0;
        for value in sip::headers_with_compact(packet, name) {
            if !plain(value) || out.len() + value.len() > sip::MAX_HEADER {
                return None;
            }
            count += 1;
            let tagged = name == "To" && !value.to_ascii_lowercase().contains(";tag=");
            write!(out, "{name}: {value}").ok()?;
            if tagged {
                write!(out, ";tag={tag}").ok()?;
            }
            out.push_str("\r\n");
        }
        if count == 0 || (count > 1 && name != "Via") {
            return None;
        }
    }
    out.push_str("Content-Length: 0\r\n\r\n");
    Some(out)
}
