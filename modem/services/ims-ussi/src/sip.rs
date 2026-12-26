//! USSI-specific SIP fields and requests. Transaction matching and header
//! boundaries are shared with the rest of the IMS worker.
use crate::{wire, xml, Error, Registration, Transport};
use a22x_ims_core::{
    address::{self, host},
    header, headers, headers_with_compact, transaction_key, MAX_HEADER,
};
use std::{fmt::Write, net::Ipv6Addr};

pub(crate) const CONTENT: &str = "application/vnd.3gpp.ussd+xml";
pub(crate) const PACKAGE: &str = "g.3gpp.ussd";
const ACCEPT: &str = "Accept: application/sdp, multipart/mixed, application/vnd.3gpp.ussd+xml\r\n";
const ALLOW: &str = "Allow: INVITE,ACK,CANCEL,BYE,INFO,OPTIONS\r\n";
const RECV: &str = "Recv-Info: g.3gpp.ussd\r\n";

fn ip(text: &str) -> Result<Ipv6Addr, Error> {
    text.parse().map_err(|_| Error::InvalidSip)
}

fn valid_header(value: &str) -> bool {
    !value.is_empty() && !value.bytes().any(|b| matches!(b, 0..=8 | 10..=31 | 127))
}

pub(crate) fn one<'a>(
    message: &'a str,
    name: &'static str,
    optional: bool,
) -> Result<&'a str, Error> {
    let mut items = headers_with_compact(message, name);
    match items.next() {
        Some(value) if valid_header(value) && items.next().is_none() => Ok(value),
        None if optional => Ok(""),
        _ => Err(Error::InvalidSip),
    }
}

fn parameter<'a>(field: &'a str, key: &str) -> Option<&'a str> {
    let (name, value) = field.trim_start().split_once('=')?;
    name.eq_ignore_ascii_case(key).then_some(value)
}

pub(crate) fn tag(value: &str) -> Option<&str> {
    let tail = value.rsplit('>').next()?;
    let mut tags = tail.split(';').filter_map(|field| {
        let v = parameter(field, "tag")?.split(char::is_whitespace).next()?;
        ((1..=200).contains(&v.len())
            && v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".!%*_+~'-".contains(&b)))
        .then_some(v)
    });
    let result = tags.next()?;
    tags.next().is_none().then_some(result)
}

pub(crate) fn branch(message: &str) -> Option<&str> {
    let via = headers_with_compact(message, "Via")
        .next()?
        .split(',')
        .next()?;
    let mut branches = via.split(';').filter_map(|field| {
        let v = parameter(field, "branch")?.split([' ', '\t']).next()?;
        (!v.is_empty()).then_some(v)
    });
    let result = branches.next()?;
    branches.next().is_none().then_some(result)
}

pub(crate) fn sequence(value: &str, method: &str) -> Option<u32> {
    let (seq, name) = value.split_once([' ', '\t'])?;
    if !(1..=10).contains(&seq.len())
        || !seq.bytes().all(|b| b.is_ascii_digit())
        || name.trim_start_matches([' ', '\t']) != method
        || method.is_empty()
        || !method.bytes().all(|b| b.is_ascii_uppercase())
    {
        return None;
    }
    seq.parse::<u32>().ok().filter(|n| *n < 1 << 31)
}

pub(crate) fn before_parameters(value: &str) -> &str {
    value.split(';').next().unwrap_or_default().trim()
}

pub(crate) fn content(message: &str) -> Result<(&str, &str), Error> {
    let body = message.split_once("\r\n\r\n").map_or("", |(_, body)| body);
    let size = one(message, "Content-Length", true)?;
    if !size.is_empty()
        && (size.len() > 6
            || !size.bytes().all(|b| b.is_ascii_digit())
            || size.parse::<usize>().ok() != Some(body.len()))
    {
        return Err(Error::InvalidSip);
    }
    Ok((before_parameters(one(message, "Content-Type", true)?), body))
}

pub(crate) fn accepted(message: &str) -> Result<bool, Error> {
    let (kind, body) = content(message)?;
    let mut offers = body
        .split(['\r', '\n'])
        .filter(|line| line.starts_with("m="));
    let mut fields = offers.next().unwrap_or_default().split_whitespace();
    Ok(kind.eq_ignore_ascii_case("application/sdp")
        && fields.next() == Some("m=audio")
        && fields.next() == Some("0")
        && fields.next() == Some("RTP/AVP")
        && fields.next().is_some()
        && offers.next().is_none()
        && headers(message, "Recv-Info")
            .flat_map(|h| h.split(','))
            .any(|v| v.trim().eq_ignore_ascii_case(PACKAGE)))
}

pub(crate) fn contact(message: &str) -> Option<&str> {
    let field = headers_with_compact(message, "Contact").next()?;
    let (left, rest) = field.split_once('<')?;
    let (uri, right) = rest.split_once('>')?;
    let (scheme, address) = uri.split_once(':')?;
    (!left.contains('>')
        && !right.contains(['<', '>'])
        && (scheme.eq_ignore_ascii_case("sip") || scheme.eq_ignore_ascii_case("sips"))
        && !address.is_empty()
        && !uri.contains(['<', '>'])
        && !uri.contains(char::is_whitespace)
        && valid_header(uri))
    .then_some(uri)
}

/// Reverse the Record-Route sequence, taking care of quoted display names and
/// escaped quotes. An unfinished quoted tail is ignored by the reference.
pub(crate) fn routes(message: &str) -> Result<Vec<String>, Error> {
    let mut result = Vec::new();
    for line in headers(message, "Record-Route") {
        let mut start = 0;
        let (mut quoted, mut escaped) = (false, false);
        for (i, c) in line.char_indices() {
            if escaped {
                escaped = false;
            } else if quoted && c == '\\' {
                escaped = true;
            } else if c == '"' {
                quoted = !quoted;
            } else if !quoted && c == ',' {
                result.push(line[start..i].trim().to_owned());
                start = i + 1;
            }
        }
        if !quoted {
            result.push(line[start..].trim().to_owned());
        }
    }
    if result.iter().any(|v| !valid_header(v)) {
        return Err(Error::InvalidSip);
    }
    result.reverse();
    Ok(result)
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(out, "{b:02x}").unwrap();
    }
    out
}

/// Transaction identity is enough to match a final. Never retain the XML body
/// of a sent INFO or the multipart INVITE for retransmission.
pub(crate) fn transaction(request: &str) -> String {
    let (cid, cseq, via) = transaction_key(request);
    format!("Via: {via}\r\nCall-ID: {cid}\r\nCSeq: {cseq}\r\n\r\n")
}

pub(crate) struct Origin {
    pub(crate) cid: String,
    pub(crate) local_tag: String,
    pub(crate) branch: String,
    pub(crate) target: String,
    local: String,
    initial_routes: Vec<String>,
    port: u16,
    security: String,
}

#[derive(Clone, Copy)]
pub(crate) struct Peer<'a> {
    pub(crate) to: &'a str,
    pub(crate) uri: &'a str,
    pub(crate) routes: &'a [String],
}

pub(crate) enum Request<'a> {
    Invite { extra: &'a str, body: &'a str },
    Cancel,
    NegativeAck(&'a str),
    Ack(Peer<'a>),
    Bye(Peer<'a>),
    Info(Peer<'a>, &'a str),
}

impl Origin {
    pub(crate) fn invite(dial: &str, io: &mut impl Transport) -> Result<(Self, String), Error> {
        if !wire::valid_dial(dial) {
            return Err(Error::InvalidText);
        }
        // Independent random fields: 128-bit Call-ID, 80-bit local tag and
        // branch, 31-bit SDP session ID, and 128-bit MIME boundary.
        let mut random = [0; 56];
        io.random(&mut random)?;
        let reg = io.registration().ok_or(Error::Unavailable)?;
        if reg.domain.is_empty()
            || !reg
                .domain
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
            || [reg.identity, reg.me, reg.pcscf, reg.server, reg.contact]
                .iter()
                .any(|s| !valid_header(s))
            || reg.routes.iter().any(|s| !valid_header(s))
        {
            return Err(Error::InvalidSip);
        }
        let cid = format!("{}@a22x", hex(&random[..16]));
        let local_tag = hex(&random[16..26]);
        let branch = format!("z9hG4bK{}", hex(&random[26..36]));
        let sid = u32::from_be_bytes(random[36..40].try_into().unwrap()) & 0x7fff_ffff;
        let boundary = format!("a22x-{}", hex(&random[40..]));
        let mut initial_routes = Vec::with_capacity(1 + reg.routes.len());
        initial_routes.push(format!(
            "<sip:{}:{};lr>",
            host(ip(reg.pcscf)?),
            reg.proxy_port
        ));
        initial_routes.extend_from_slice(reg.routes);
        let target = format!(
            "sip:{};phone-context={}@{};user=dialstring",
            dial.replace('#', "%23"),
            reg.domain,
            reg.domain
        );
        let local = format!("<{}>;tag={local_tag}", reg.identity);
        let origin = Self {
            cid,
            local_tag,
            branch,
            target,
            local,
            initial_routes,
            port: reg.port,
            security: reg.server.to_owned(),
        };

        // One inactive zero-port SDP offer. USSI neither opens media nor
        // reserves QoS, and it never performs a synchronous cell lookup.
        let me = address::sdp(ip(reg.me)?);
        let xml = xml::text(dial)?;
        let body = format!("--{boundary}\r\nContent-Type: application/sdp\r\n\r\n\
            v=0\r\no=- {sid} 1 IN {me}\r\ns=-\r\nc=IN {me}\r\nt=0 0\r\n\
            m=audio 0 RTP/AVP 96\r\na=rtpmap:96 AMR/8000/1\r\na=inactive\r\n\r\n\
            --{boundary}\r\nContent-Type: {CONTENT}\r\nContent-Disposition: render;handling=optional\r\n\r\n\
            {xml}\r\n--{boundary}--\r\n");
        let extra = format!(
            "P-Preferred-Identity: <{}>\r\n\
            Accept-Contact: *;+g.3gpp.icsi-ref=\"urn%3Aurn-7%3A3gpp-service.ims.icsi.mmtel\"\r\n\
            {ALLOW}{ACCEPT}{RECV}Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n",
            reg.identity
        );
        let invite = origin.request(
            io,
            Request::Invite {
                extra: &extra,
                body: &body,
            },
            1,
        )?;
        Ok((origin, invite))
    }

    pub(crate) fn request(
        &self,
        io: &mut impl Transport,
        request: Request<'_>,
        seq: u32,
    ) -> Result<String, Error> {
        let original = matches!(
            request,
            Request::Invite { .. } | Request::Cancel | Request::NegativeAck(_)
        );
        let fresh;
        let branch = if original {
            &self.branch
        } else {
            let mut random = [0; 10];
            io.random(&mut random)?;
            fresh = format!("z9hG4bK{}", hex(&random));
            &fresh
        };
        let Registration {
            me,
            port,
            server,
            contact,
            ..
        } = io.registration().ok_or(Error::Unavailable)?;
        let (port, server) = if original {
            (self.port, self.security.as_str())
        } else {
            (port, server)
        };
        let me = host(ip(me)?);
        if !valid_header(server) {
            return Err(Error::InvalidSip);
        }
        let (method, peer, extra, body) = match request {
            Request::Invite { extra, body } => ("INVITE", None, extra, body),
            Request::Cancel => ("CANCEL", None, "", ""),
            Request::NegativeAck(_) => ("ACK", None, "", ""),
            Request::Ack(peer) => ("ACK", Some(peer), "", ""),
            Request::Bye(peer) => ("BYE", Some(peer), "", ""),
            Request::Info(peer, body) => ("INFO", Some(peer),
                "Info-Package: g.3gpp.ussd\r\nContent-Type: application/vnd.3gpp.ussd+xml\r\nContent-Disposition: Info-Package\r\n", body),
        };
        let uri = peer.map_or(self.target.as_str(), |p| p.uri);
        let routes = peer
            .filter(|p| !p.routes.is_empty())
            .map_or(self.initial_routes.as_slice(), |p| p.routes);
        let mut msg = String::with_capacity(512 + body.len() + extra.len());
        write!(msg, "{method} {uri} SIP/2.0\r\nVia: SIP/2.0/UDP {me}:{port};branch={branch};rport\r\nMax-Forwards: 70\r\n").unwrap();
        for path in routes {
            write!(msg, "Route: {path}\r\n").unwrap();
        }
        write!(msg, "From: {}\r\nTo: ", self.local).unwrap();
        match request {
            Request::NegativeAck(to) => msg.push_str(to),
            _ => match peer {
                Some(p) => msg.push_str(p.to),
                None => write!(msg, "<{}>", self.target).unwrap(),
            },
        }
        write!(msg, "\r\nCall-ID: {}\r\nCSeq: {seq} {method}\r\n", self.cid).unwrap();
        if method == "INVITE" {
            write!(msg, "Contact: {contact}\r\n").unwrap();
        }
        write!(msg, "Security-Verify: {server}\r\n").unwrap();
        if !matches!(request, Request::Cancel | Request::NegativeAck(_)) {
            msg.push_str("Require: sec-agree\r\nProxy-Require: sec-agree\r\n");
        }
        write!(msg, "{extra}Content-Length: {}\r\n\r\n", body.len()).unwrap();
        if msg.len() > MAX_HEADER {
            return Err(Error::InvalidSip);
        }
        msg.push_str(body);
        Ok(msg)
    }
}

/// Construct the exact server-direction answer, so retransmissions can replay
/// it byte-for-byte without reapplying a dialog transition.
pub(crate) fn reply(request: &str, code: u16) -> Result<String, Error> {
    let (reason, extra) = match code {
        200 => ("OK", ""),
        400 => ("Bad Request", ""),
        405 => ("Method Not Allowed", ALLOW),
        415 => ("Unsupported Media Type", ACCEPT),
        469 => ("Bad Info Package", RECV),
        481 => ("Call/Transaction Does Not Exist", ""),
        491 => ("Request Pending", ""),
        500 => ("CSeq Out of Order", ""),
        _ => return Err(Error::InvalidSip),
    };
    let mut msg = format!("SIP/2.0 {code} {reason}\r\n");
    for name in ["Via", "Record-Route"] {
        for value in headers_with_compact(request, name) {
            if !valid_header(value) {
                return Err(Error::InvalidSip);
            }
            write!(msg, "{name}: {value}\r\n").unwrap();
        }
    }
    for name in ["From", "To", "Call-ID", "CSeq"] {
        let value = headers_with_compact(request, name)
            .next()
            .unwrap_or_default();
        if !value.is_empty() && !valid_header(value) {
            return Err(Error::InvalidSip);
        }
        write!(msg, "{name}: {value}\r\n").unwrap();
    }
    write!(msg, "{extra}Content-Length: 0\r\n\r\n").unwrap();
    Ok(msg)
}

pub(crate) fn cseq(message: &str) -> &str {
    header(message, "CSeq")
}
