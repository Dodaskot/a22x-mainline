use crate::{address, Error, Mode, Request, Response};
use std::fmt::Write;
use std::net::Ipv6Addr;
use std::sync::Arc;

/// One immutable calling identity. Input fields contain values, never header
/// names, trailing line breaks or entire messages. The worker supplies fresh
/// randomness for each call and a source of 48-bit branch suffixes.
pub struct Session {
    pub me: Ipv6Addr,
    /// Via sent-by port. This is the UE's protected server port.
    pub port: u16,
    pub pcscf: Ipv6Addr,
    pub proxy_port: u16,
    pub routes: Vec<String>,
    pub identity: String,
    pub contact: String,
    pub server: String,
    pub pani: Option<String>,
    pub rtp_port: u16,
    pub sdp_id: u64,
    pub call_id: u64,
    pub from_tag: u32,
    pub fresh_branch: fn() -> u64,
}

pub fn offer_sdp(me: Ipv6Addr, sdp_id: u64, rtp: u16) -> String {
    let me = address::sdp(me);
    format!(
        concat!(
            "v=0\r\no=- {} 1 IN {}\r\ns=-\r\nc=IN {}\r\nt=0 0\r\n",
            "m=audio {} RTP/AVP 116 96 111 110\r\nb=AS:49\r\n",
            "a=rtpmap:116 AMR-WB/16000/1\r\na=fmtp:116 mode-change-capability=2;max-red=0\r\n",
            "a=rtpmap:96 AMR/8000/1\r\na=fmtp:96 mode-change-capability=2;max-red=0\r\n",
            "a=rtpmap:111 telephone-event/16000\r\na=fmtp:111 0-15\r\n",
            "a=rtpmap:110 telephone-event/8000\r\na=fmtp:110 0-15\r\n",
            "a=ptime:20\r\na=maxptime:240\r\na=sendrecv\r\n"
        ),
        sdp_id, me, me, rtp
    )
}

pub(crate) fn field(value: &str) -> bool {
    !value.is_empty() && !value.bytes().any(|b| (b < 32 && b != b'\t') || b == 127)
}

/// The group consumes the complete answer, including its original SDP.
/// Expand just the dialog header aliases that the outgoing reader accepts.
pub(crate) fn outgoing_headers(message: &str) -> String {
    let (head, rest) = message.split_at(message.find("\r\n\r\n").unwrap_or(message.len()));
    let mut lines = head.split("\r\n");
    let mut out = String::with_capacity(message.len());
    out.push_str(lines.next().unwrap_or_default());
    for line in lines {
        out.push_str("\r\n");
        let Some((name, value)) = line.split_once(':') else {
            out.push_str(line);
            continue;
        };
        let key = name.trim_end_matches([' ', '\t']);
        let expanded = match key.as_bytes() {
            [b'i' | b'I'] => "Call-ID",
            [b'f' | b'F'] => "From",
            [b't' | b'T'] => "To",
            [b'v' | b'V'] => "Via",
            [b'm' | b'M'] => "Contact",
            _ if ["Call-ID", "From", "To", "Via", "Contact", "CSeq"]
                .iter()
                .any(|full| key.eq_ignore_ascii_case(full)) =>
            {
                key
            }
            _ => name,
        };
        out.push_str(expanded);
        out.push(':');
        out.push_str(value);
    }
    out.push_str(rest);
    out
}

pub(crate) fn tag(value: &str) -> bool {
    (1..=256).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!%*+.~_`'-".contains(&b))
}

pub(crate) struct Dialog {
    pub tag: String,
    uri: String,
    routes: Vec<String>,
}

impl Dialog {
    pub fn from_response(r: &Response<'_>, target: &str) -> Result<Self, Error> {
        let remote_tag = r.to_tag.filter(|t| tag(t)).ok_or(Error::InvalidMessage)?;
        let uri = r.contact_uri.unwrap_or(target);
        if !field(uri)
            || uri.contains([' ', '\t', '<', '>'])
            || !r.record_routes.iter().all(|route| field(route))
        {
            return Err(Error::InvalidMessage);
        }
        Ok(Self {
            tag: remote_tag.to_owned(),
            uri: uri.to_owned(),
            routes: r
                .record_routes
                .iter()
                .rev()
                .map(|x| x.trim().to_owned())
                .collect(),
        })
    }
}

/// Keep the initial Via and security agreement fixed for CANCEL and refusal ACK.
pub(crate) struct Wire {
    session: Session,
    pub tcp: bool,
    current_path: Option<(u16, String, String)>,
    pub call_id: String,
    pub from_tag: String,
    pub target: String,
    pub invite_branch: String,
    pub offer: String,
    persistent: bool,
}

pub(crate) enum Method<'a> {
    Invite,
    Cancel,
    RefusalAck(&'a str),
    Ack(&'a Dialog),
    Bye(&'a Dialog),
    Prack(Option<&'a Dialog>, u32),
    Refresh(&'a Dialog, &'a str),
    /// In-dialog OPTIONS (RFC 5057 probe): no body, no session timer lines.
    Probe(&'a Dialog),
}

pub(crate) struct Packet {
    pub bytes: Arc<str>,
    pub branch: String,
}

impl Wire {
    pub fn new(mut session: Session, target: String, mode: Mode) -> Result<Self, Error> {
        let persistent = mode != Mode::Standalone;
        if session.port == 0
            || session.proxy_port == 0
            || !(1..=65534).contains(&session.rtp_port)
            || !field(&session.identity)
            || !field(&session.contact)
            || !field(&session.server)
            || session
                .pani
                .as_deref()
                .is_some_and(|p| !p.is_empty() && !field(p))
            || !session.routes.iter().all(|r| field(r))
        {
            return Err(Error::InvalidSession);
        }
        session.routes.insert(
            0,
            format!(
                "<sip:{}:{};lr>",
                address::host(session.pcscf),
                session.proxy_port
            ),
        );
        let mut wire = Self {
            tcp: false,
            call_id: format!("{:x}@a22x", session.call_id),
            from_tag: format!("{:x}", session.from_tag),
            target,
            invite_branch: branch(&session),
            offer: offer_sdp(session.me, session.sdp_id, session.rtp_port),
            persistent,
            current_path: None,
            session,
        };
        // RFC 3261 §18.1.1 reserves 200 bytes on the 1400-byte IMS link.
        // The access owner can still insert a serving-cell header after
        // rendering. Its longest form fits within this reservation below.
        const SAFE_DATAGRAM: usize = 1400 - 200;
        const CELL_HEADER: usize =
            "\r\nP-Access-Network-Info: 3GPP-E-UTRAN-FDD;utran-cell-id-3gpp=".len() + 6 + 4 + 7;
        let extra = if persistent && wire.session.pani.as_deref().is_none_or(str::is_empty) {
            CELL_HEADER
        } else {
            0
        };
        // The INVITE branch is already fixed. All messages in the same
        // transaction and dialog retain the chosen transport.
        wire.tcp = wire.render(Method::Invite, 1).bytes.len() + extra >= SAFE_DATAGRAM;
        Ok(wire)
    }

    pub fn change_path(&mut self, port: u16, contact: &str, server: &str) -> Result<(), Error> {
        if port == 0 || !field(contact) || !field(server) {
            return Err(Error::InvalidSession);
        }
        self.current_path = Some((port, contact.to_owned(), server.to_owned()));
        Ok(())
    }

    fn contact(&self) -> &str {
        self.current_path
            .as_ref()
            .map_or(&self.session.contact, |path| &path.1)
    }

    /// The endpoint, unless it has another IP version than this side. The
    /// modem channel takes one version for both.
    pub fn reachable(&self, remote: Option<crate::Endpoint>) -> Option<crate::Endpoint> {
        remote.filter(|(ip, _)| address::same_version(*ip, self.session.me))
    }

    pub fn routes(&self) -> &[String] {
        &self.session.routes
    }

    pub fn identity(&self) -> &str {
        &self.session.identity
    }

    pub fn render(&self, method: Method<'_>, seq: u32) -> Packet {
        let s = &self.session;
        let (name, dialog, original) = match method {
            Method::Invite => ("INVITE", None, true),
            Method::Cancel => ("CANCEL", None, true),
            Method::RefusalAck(_) => ("ACK", None, true),
            Method::Ack(d) => ("ACK", Some(d), false),
            Method::Bye(d) => ("BYE", Some(d), false),
            Method::Prack(d, _) => ("PRACK", d, false),
            Method::Refresh(d, _) => ("UPDATE", Some(d), false),
            Method::Probe(d) => ("OPTIONS", Some(d), false),
        };
        let to_tag = match method {
            Method::RefusalAck(t) => t,
            _ => dialog.map_or("", |d| d.tag.as_str()),
        };
        let target = dialog.map_or(&self.target, |d| &d.uri);
        let routes = dialog
            .filter(|d| !d.routes.is_empty())
            .map_or(&s.routes, |d| &d.routes);
        let (port, server) = match &self.current_path {
            Some((port, _, server)) if !original => (*port, server),
            _ => (s.port, &s.server),
        };
        let branch = if original {
            self.invite_branch.clone()
        } else {
            branch(s)
        };
        let mut out = String::with_capacity(if matches!(method, Method::Invite) {
            1536
        } else {
            512
        });
        let (proto, rport) = if self.tcp {
            ("TCP", "")
        } else {
            ("UDP", ";rport")
        };
        write!(out, "{name} {target} SIP/2.0\r\nVia: SIP/2.0/{proto} {}:{port};branch={branch}{rport}\r\nMax-Forwards: 70\r\n", address::host(s.me)).unwrap();
        for route in routes {
            write!(out, "Route: {route}\r\n").unwrap();
        }
        write!(
            out,
            "From: <{}>;tag={}\r\nTo: <{}>",
            s.identity, self.from_tag, self.target
        )
        .unwrap();
        if !to_tag.is_empty() {
            write!(out, ";tag={to_tag}").unwrap();
        }
        write!(
            out,
            "\r\nCall-ID: {}\r\nCSeq: {seq} {name}\r\nContact: {}\r\n",
            self.call_id,
            self.contact()
        )
        .unwrap();
        let body = match method {
            Method::Invite => {
                write!(out, "P-Preferred-Identity: <{}>\r\n", s.identity).unwrap();
                out.push_str(concat!(
                    "P-Preferred-Service: urn:urn-7:3gpp-service.ims.icsi.mmtel\r\n",
                    "Accept-Contact: *;+g.3gpp.icsi-ref=\"urn%3Aurn-7%3A3gpp-service.ims.icsi.mmtel\"\r\n"
                ));
                let pani = s.pani.as_deref().unwrap_or("");
                if !self.persistent || !pani.is_empty() {
                    write!(out, "P-Access-Network-Info: {pani}\r\n").unwrap();
                }
                out.push_str(concat!(
                    "Supported: 100rel,timer\r\nSession-Expires: 1800\r\n",
                    "Allow: INVITE,ACK,CANCEL,BYE,UPDATE,PRACK,OPTIONS\r\n",
                    // RFC 5009. Stock sends it for every carrier.
                    "P-Early-Media: supported\r\n"
                ));
                self.offer.as_str()
            }
            Method::Prack(_, rseq) => {
                write!(out, "RAck: {rseq} 1 INVITE\r\n").unwrap();
                ""
            }
            Method::Refresh(_, seconds) => {
                write!(
                    out,
                    "Supported: timer\r\nSession-Expires: {seconds};refresher=uac\r\n"
                )
                .unwrap();
                ""
            }
            _ => "",
        };
        write!(out, "Security-Verify: {server}\r\n").unwrap();
        if !self.persistent || !matches!(method, Method::Cancel | Method::RefusalAck(_)) {
            out.push_str("Proxy-Require: sec-agree\r\nRequire: sec-agree\r\n");
        }
        out.push_str("User-Agent: A22x\r\n");
        finish(&mut out, body);
        Packet {
            bytes: out.into(),
            branch,
        }
    }

    pub fn reply(
        &self,
        request: &Request<'_>,
        other: bool,
        contact: bool,
        timer: bool,
        body: &str,
    ) -> String {
        let status = if other {
            "481 Call/Transaction Does Not Exist"
        } else {
            "200 OK"
        };
        self.answer(status, request, contact, timer, body)
    }

    /// A refusal inside the dialog. The call itself is not touched.
    pub fn refuse(&self, status: &str, request: &Request<'_>) -> String {
        self.answer(status, request, false, false, "")
    }

    fn answer(
        &self,
        status: &str,
        request: &Request<'_>,
        contact: bool,
        timer: bool,
        body: &str,
    ) -> String {
        let mut out = format!("SIP/2.0 {status}\r\n");
        for via in request.vias {
            write!(out, "Via: {via}\r\n").unwrap();
        }
        write!(
            out,
            "From: {}\r\nTo: {}\r\nCall-ID: {}\r\nCSeq: {}\r\n",
            request.from, request.to, request.call_id, request.cseq
        )
        .unwrap();
        if contact {
            write!(out, "Contact: {}\r\n", self.contact()).unwrap();
        }
        if timer {
            if let Some(value) = request.session_expires {
                // RFC 4028 section 9: the answer names the refresher, also
                // when the request leaves the choice to us.
                let named = value.split(';').skip(1).any(|part| {
                    let name = part.split('=').next().unwrap_or_default().trim();
                    name.eq_ignore_ascii_case("refresher")
                });
                let by = if named { "" } else { ";refresher=uac" };
                write!(out, "Require: timer\r\nSession-Expires: {value}{by}\r\n").unwrap();
            }
        }
        finish(&mut out, body);
        out
    }
}

fn finish(out: &mut String, body: &str) {
    if !body.is_empty() {
        out.push_str("Content-Type: application/sdp\r\n");
    }
    write!(out, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
}

fn branch(session: &Session) -> String {
    format!(
        "z9hG4bK{:x}",
        (session.fresh_branch)() & 0x0000_ffff_ffff_ffff
    )
}
