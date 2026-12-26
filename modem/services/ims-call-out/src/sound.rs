//! The sound of a call in words, for an executor on the application
//! processor. The commands of the modem carry the same in its own layout.
use crate::Selection;
use std::net::Ipv6Addr;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Sound {
    pub local: Ipv6Addr,
    pub remote: (Ipv6Addr, u16),
    /// None: no description, so nothing is known about the codec.
    pub codec: Option<Selection>,
    /// RFC 4867 octet-align=1. The other form is the default.
    pub aligned: bool,
    /// Frames of 20 ms in one packet.
    pub frames: u8,
    /// Without both b=RS:0 and b=RR:0.
    pub reports: bool,
    pub send: bool,
    pub receive: bool,
    /// Of an incoming call.
    pub incoming: bool,
}

fn number(line: &str, name: &str) -> Option<u32> {
    let rest = line.strip_prefix(name)?;
    let end = rest.bytes().take_while(u8::is_ascii_digit).count();
    rest[..end].parse().ok()
}

impl Sound {
    /// body is the description of the peer for an outgoing call, and our own
    /// answer for an incoming one. A direction there is the one of its owner.
    pub(crate) fn new(
        local: Ipv6Addr,
        remote: (Ipv6Addr, u16),
        codec: Option<Selection>,
        body: Option<&str>,
        own: bool,
    ) -> Self {
        let mut out = Self {
            local,
            remote,
            codec,
            aligned: false,
            frames: 1,
            reports: true,
            send: true,
            receive: true,
            incoming: own,
        };
        let (mut streams, mut bandwidth) = (0, [None; 2]);
        for line in body.unwrap_or_default().lines() {
            streams += usize::from(line.starts_with("m="));
            // Before the first stream it is said for the whole session.
            if streams > 1 {
                break;
            }
            for (value, name) in bandwidth.iter_mut().zip(["b=RS:", "b=RR:"]) {
                *value = number(line, name).or(*value);
            }
            if let Some(ms) = number(line, "a=ptime:") {
                out.frames = (ms / 20).clamp(1, 12) as u8;
            }
            let way = match line.trim_end() {
                "a=sendrecv" => Some((true, true)),
                "a=sendonly" => Some((true, false)),
                "a=recvonly" => Some((false, true)),
                "a=inactive" => Some((false, false)),
                _ => None,
            };
            if let Some((sends, hears)) = way {
                (out.send, out.receive) = if own { (sends, hears) } else { (hears, sends) };
            }
            let format = line.strip_prefix("a=fmtp:").and_then(|l| l.split_once(' '));
            if let Some((_, terms)) =
                format.filter(|(id, _)| codec.is_some_and(|c| id.parse() == Ok(c.payload)))
            {
                out.aligned = terms
                    .split(';')
                    .any(|t| t.trim().eq_ignore_ascii_case("octet-align=1"));
            }
        }
        out.reports = bandwidth != [Some(0); 2];
        out
    }
}
