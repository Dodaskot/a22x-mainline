//! The one binary body of our SIP traffic. Every message travels through the
//! service as text, and a lossy decoding destroys an SMS (TS 24.341 sends it
//! as octets). On the network side of the registration owner such a body is
//! octets, on the service side it is lower-case hexadecimal, and
//! Content-Length always counts what is really there. Nothing else changes.
use crate::sip::{headers_with_compact, long_name, MAX_BODY};
use std::fmt::Write;

/// Body type of every SIP MESSAGE carrying an SMS.
pub const SMS: &str = "application/vnd.3gpp.sms";
/// RP-DATA has at most 2 + 12 + 12 + 233 octets. More is no SMS.
pub const MAX_SMS: usize = 512;

fn sms(head: &str) -> bool {
    if !head.starts_with("MESSAGE ") && !head.starts_with("SIP/2.0 ") {
        return false;
    }
    let mut types = headers_with_compact(head, "Content-Type");
    let Some(kind) = types.next() else {
        return false;
    };
    let kind = kind.split(';').next().unwrap_or_default().trim();
    types.next().is_none() && kind.eq_ignore_ascii_case(SMS)
}

fn split(message: &[u8]) -> Option<(&str, &[u8])> {
    let at = message.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
    Some((std::str::from_utf8(&message[..at]).ok()?, &message[at..]))
}

/// The same head with another Content-Length. None if it has not exactly one.
fn resized(head: &str, length: usize) -> Option<String> {
    let mut out = String::with_capacity(head.len() + 4);
    let mut count = 0;
    for line in head.split_inclusive("\r\n") {
        let name = line.split(':').next().unwrap_or_default();
        if line.contains(':') && long_name(name.trim_end()).eq_ignore_ascii_case("Content-Length") {
            count += 1;
            write!(out, "Content-Length: {length}\r\n").ok()?;
        } else {
            out.push_str(line);
        }
    }
    (count == 1).then_some(out)
}

pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(2 * bytes.len());
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

pub fn octets(text: &str) -> Option<Vec<u8>> {
    let digit = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    };
    let bytes = text.as_bytes();
    let (pairs, rest) = bytes.as_chunks::<2>();
    if !rest.is_empty() || bytes.len() > MAX_BODY {
        return None;
    }
    pairs
        .iter()
        .map(|&[high, low]| Some(digit(high)? << 4 | digit(low)?))
        .collect()
}

/// A complete message from the network as the service reads it. A datagram
/// which is longer than its Content-Length has padding (RFC 3261 18.3).
pub fn from_network(message: &[u8]) -> String {
    let converted = split(message)
        .filter(|(head, _)| sms(head))
        .and_then(|(head, body)| {
            let length: usize = headers_with_compact(head, "Content-Length")
                .next()?
                .parse()
                .ok()?;
            let body = body.get(..length).filter(|b| b.len() <= MAX_SMS)?;
            let mut out = resized(head, 2 * body.len())?;
            out.push_str(&hex(body));
            Some(out)
        });
    converted.unwrap_or_else(|| String::from_utf8_lossy(message).into_owned())
}

/// The octets of a message of the service. None if it leaves as it is.
pub fn to_network(message: &[u8]) -> Option<Vec<u8>> {
    let (head, body) = split(message).filter(|(head, _)| sms(head))?;
    let body = octets(std::str::from_utf8(body).ok()?)?;
    let mut out = resized(head, body.len())?.into_bytes();
    out.extend_from_slice(&body);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(kind: &str, body: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "MESSAGE sip:a SIP/2.0\r\nVia: SIP/2.0/UDP h;branch=z9hG4bKa\r\nc: {kind}\r\nl: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn every_octet_of_an_sms_survives_both_directions() {
        let all: Vec<u8> = (0..=255).collect();
        let text = from_network(&packet(SMS, &all));
        assert!(text.contains("\r\nContent-Length: 512\r\n\r\n000102"));
        assert!(!text.contains('\0') && text.is_ascii());
        let back = to_network(text.as_bytes()).unwrap();
        let head = back.len() - all.len();
        assert_eq!(&back[head..], all);
        assert!(back[..head].ends_with(b"Content-Length: 256\r\n\r\n"));
        // A second pass would need octets which are not text.
        assert!(to_network(&back).is_none());
    }

    #[test]
    fn padding_of_a_datagram_is_no_part_of_the_sms_and_a_short_one_is_none() {
        let mut long = packet(SMS, &[1, 0x80, 0xff]);
        long.extend_from_slice(b"\0\0");
        assert!(from_network(&long).ends_with("\r\n\r\n0180ff"));
        let short = packet(SMS, &[1, 2, 3]);
        let cut = from_network(&short[..short.len() - 1]);
        assert!(cut.ends_with("\r\n\r\n\u{1}\u{2}"));
    }

    #[test]
    fn nothing_but_an_sms_is_touched() {
        for kind in ["text/plain", "application/vnd.3gpp.sms2", "application/sdp"] {
            let p = packet(kind, b"abcd");
            assert_eq!(from_network(&p).as_bytes(), p);
            assert_eq!(to_network(&p), None);
        }
        let invite = String::from_utf8(packet(SMS, b"abcd"))
            .unwrap()
            .replacen("MESSAGE", "INVITE", 1);
        assert_eq!(from_network(invite.as_bytes()), invite);
        assert_eq!(to_network(b"\r\n\r\n"), None);
        for bad in ["abc", "0g", "AB"] {
            assert_eq!(octets(bad), None);
        }
        let two = String::from_utf8(packet(SMS, b"ab"))
            .unwrap()
            .replace("l: 2\r\n", "l: 2\r\nContent-Length: 2\r\n");
        assert_eq!(from_network(two.as_bytes()), two);
    }
}
