// SPDX-License-Identifier: GPL-2.0-or-later
//! UDP or TCP by the wish of the operator. RFC 3261 §18.1.1 leaves the sent
//! protocol of Via to the transport, so it is changed here, on the only way
//! out, and changed back in the answer. The writers of the requests go on
//! choosing by size and see their own Via again.
use crate::{sip, Sensitive};
use std::collections::VecDeque;

const T1: u64 = 500_000_000;
const T2: u64 = 8 * T1;
const LIMIT: u64 = 64 * T1;
/// The call ends after 10 s without an answer, and up to 3.2 s of them went
/// into a connection that did not open. No INVITE leaves after its end.
const INVITE_LIMIT: u64 = 13 * T1;
const MOVED: usize = 64;

/// What the profile of the operator asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Transport {
    /// UDP, and TCP for a request which does not fit into one datagram.
    #[default]
    BySize,
    Udp,
    Tcp,
}

/// The first Via of a message: its place after "SIP/2.0/", and its branch.
fn via(text: &str) -> Option<(usize, &str)> {
    let head = &text[..text.find("\r\n\r\n")?];
    let mut at = 0;
    for line in head.split_inclusive("\r\n") {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim_end();
            if name.eq_ignore_ascii_case("Via") || name.eq_ignore_ascii_case("v") {
                let value = value.trim_start();
                let start = at + (line.len() - value.len());
                let rest = value.strip_prefix("SIP/2.0/")?;
                let first = rest.trim_end().split(',').next()?;
                let branch = first
                    .split(';')
                    .find_map(|p| p.trim().strip_prefix("branch="))?;
                return Some((start + 8, branch.trim()));
            }
        }
        at += line.len();
    }
    None
}

/// The same message with another protocol in its first Via.
fn with_protocol(text: &str, tcp: bool) -> Option<String> {
    let (at, _) = via(text)?;
    let old = text.get(at..at + 3)?;
    let new = if tcp { "TCP" } else { "UDP" };
    (matches!(old, "UDP" | "TCP") && old != new).then(|| {
        let mut out = String::with_capacity(text.len());
        out.push_str(&text[..at]);
        out.push_str(new);
        out.push_str(&text[at + 3..]);
        out
    })
}

struct Moved {
    branch: String,
    method: String,
    /// The writer named TCP. It does not repeat such a request by itself.
    repeat: Option<(Sensitive, u64, u64)>,
    until_ns: u64,
    tcp: bool,
}

/// The requests of one path which left with another protocol.
#[derive(Default)]
pub(crate) struct Carriage {
    moved: VecDeque<Moved>,
}

pub(crate) enum Carried {
    /// Send it as it is.
    Same,
    Changed(Sensitive),
    /// The connection already has it, and a stream loses nothing.
    Repeated,
}

impl Carriage {
    /// connected: the TCP connection which took the earlier ones still runs.
    pub(crate) fn outgoing(
        &mut self,
        wish: Transport,
        now: u64,
        connected: bool,
        message: &[u8],
    ) -> Carried {
        let tcp = match wish {
            Transport::BySize => return Carried::Same,
            Transport::Udp => false,
            Transport::Tcp => true,
        };
        let Ok(text) = std::str::from_utf8(message) else {
            return Carried::Same;
        };
        // An answer goes back the way its request came.
        if text.starts_with("SIP/2.0 ") {
            return Carried::Same;
        }
        let Some(changed) = with_protocol(text, tcp) else {
            return Carried::Same;
        };
        let (_, branch) = via(text).unwrap_or_default();
        let method = text.split(' ').next().unwrap_or_default();
        let changed = Sensitive::new(changed.into_bytes());
        let old = self
            .moved
            .iter()
            .position(|m| m.branch == branch && m.method == method);
        if old.is_some() && tcp && connected && method != "ACK" {
            return Carried::Repeated;
        }
        if let Some(old) = old {
            self.moved.remove(old);
        } else if self.moved.len() == MOVED {
            self.moved.pop_front();
        }
        let repeat = !tcp && method != "ACK";
        let limit = if method == "INVITE" {
            INVITE_LIMIT
        } else {
            LIMIT
        };
        self.moved.push_back(Moved {
            branch: branch.into(),
            method: method.into(),
            repeat: repeat.then(|| (Sensitive::new(changed.to_vec()), now + T1, T1)),
            until_ns: now + limit,
            tcp: !tcp,
        });
        Carried::Changed(changed)
    }

    /// The answer as the writer of the request expects it, and the end of
    /// its repetition.
    pub(crate) fn incoming(&mut self, text: &str) -> Option<String> {
        if self.moved.is_empty() || !text.starts_with("SIP/2.0 ") {
            return None;
        }
        let (_, branch) = via(text)?;
        let method = sip::header(text, "CSeq").split_ascii_whitespace().nth(1)?;
        let moved = self
            .moved
            .iter_mut()
            .find(|m| m.branch == branch && m.method == method)?;
        moved.repeat = None;
        with_protocol(text, moved.tcp)
    }

    /// Unanswered datagrams which are due (RFC 3261 §17.1), and when to come
    /// back.
    pub(crate) fn due(&mut self, now: u64) -> (Vec<Sensitive>, Option<u64>) {
        let (mut out, mut next) = (Vec::new(), None);
        for m in &mut self.moved {
            let Some((bytes, at, interval)) = &mut m.repeat else {
                continue;
            };
            if now >= m.until_ns {
                m.repeat = None;
                continue;
            }
            if now >= *at {
                out.push(Sensitive::new(bytes.to_vec()));
                *interval *= 2;
                if m.method != "INVITE" {
                    *interval = (*interval).min(T2);
                }
                *at = now + *interval;
            }
            let at = (*at).min(m.until_ns);
            next = Some(next.map_or(at, |n: u64| n.min(at)));
        }
        (out, next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(method: &str, protocol: &str, branch: &str) -> String {
        format!(
            "{method} sip:a SIP/2.0\r\nVia: SIP/2.0/{protocol} [2001:db8::1]:5062;branch={branch};rport\r\n\
             CSeq: 1 {method}\r\n\r\nVia: SIP/2.0/{protocol} body"
        )
    }

    fn changed(c: Carried) -> Option<String> {
        match c {
            Carried::Changed(s) => Some(s.text().to_owned()),
            _ => None,
        }
    }

    #[test]
    fn a_stream_gets_each_request_once_and_the_writer_its_own_via_back() {
        let mut c = Carriage::default();
        let ours = request("SUBSCRIBE", "UDP", "z9hG4bKa");
        let theirs = request("SUBSCRIBE", "TCP", "z9hG4bKa").replace("TCP body", "UDP body");
        let out = |c: &mut Carriage, connected, text: &str| {
            c.outgoing(Transport::Tcp, 0, connected, text.as_bytes())
        };
        assert_eq!(changed(out(&mut c, false, &ours)).unwrap(), theirs);
        assert!(matches!(out(&mut c, true, &ours), Carried::Repeated));
        // After the connection was lost it has to go again.
        assert_eq!(changed(out(&mut c, false, &ours)).unwrap(), theirs);
        assert!(c.due(u64::MAX).0.is_empty());
        let answer = |p: &str, b: &str| {
            format!("SIP/2.0 200 OK\r\nv : SIP/2.0/{p} h;received=1;branch={b}\r\nCSeq: 1 SUBSCRIBE\r\n\r\n")
        };
        assert_eq!(
            c.incoming(&answer("TCP", "z9hG4bKa")).unwrap(),
            answer("UDP", "z9hG4bKa")
        );
        assert!(c.incoming(&answer("TCP", "z9hG4bKb")).is_none());
        // Already TCP, or no request at all: nothing to change.
        for text in [&request("INVITE", "TCP", "z9hG4bKc"), &answer("UDP", "x")] {
            assert!(matches!(out(&mut c, true, text), Carried::Same));
        }
        let text = request("INVITE", "UDP", "z9hG4bKd");
        let size = c.outgoing(Transport::BySize, 0, false, text.as_bytes());
        assert!(matches!(size, Carried::Same));
    }

    #[test]
    fn a_long_request_on_udp_is_repeated_until_its_answer() {
        let mut c = Carriage::default();
        let text = request("INVITE", "TCP", "z9hG4bKa");
        let sent = changed(c.outgoing(Transport::Udp, 0, false, text.as_bytes())).unwrap();
        assert!(sent.contains("/UDP [") && sent.ends_with("TCP body"));
        let (mut now, mut times) = (0, vec![]);
        while let (out, Some(next)) = c.due(now) {
            for again in out {
                assert_eq!(again.text(), sent);
                times.push(now / T1);
            }
            now = next;
        }
        assert_eq!(times, [1, 3, 7]);
        for method in ["INVITE", "ACK"] {
            let text = request(method, "TCP", "z9hG4bKb");
            c.outgoing(Transport::Udp, 0, false, text.as_bytes());
        }
        let trying =
            "SIP/2.0 100 Trying\r\nVia: SIP/2.0/UDP h;branch=z9hG4bKb\r\nCSeq: 1 INVITE\r\n\r\n";
        assert!(c.incoming(trying).unwrap().contains("SIP/2.0/TCP h"));
        assert_eq!(c.due(T1).1, None);
    }

    #[test]
    fn the_memory_is_bounded() {
        let mut c = Carriage::default();
        for n in 0..3 * MOVED {
            let text = request("OPTIONS", "UDP", &format!("z9hG4bK{n}"));
            c.outgoing(Transport::Tcp, 0, true, text.as_bytes());
        }
        assert_eq!(c.moved.len(), MOVED);
    }
}
