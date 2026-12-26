// SPDX-License-Identifier: GPL-2.0-or-later
//! Trial changes of what an initial INVITE declares, and of the probe that
//! follows in the call, for one question at a
//! time: does the network treat the call differently? Empty by default, and
//! the message then leaves byte for byte as the dialog wrote it.
use crate::sip;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct InviteTerms {
    /// Leave out the session timer, as our answer to an incoming call does.
    pub no_timer: bool,
    /// Name ourselves as the side that refreshes the session.
    pub refresher: bool,
    pub early_media: bool,
    /// Withhold our own probe of a running call. The call then takes it for
    /// lost, which keeps the call, and a dead one is not noticed.
    pub no_options: bool,
    /// Offer resource preconditions (RFC 3312) as stock does for its German
    /// carriers, but with our side ready from the start. The modem brings
    /// the voice bearer up later and does not tell us, so this is a claim
    /// for a trial and never a default.
    pub precondition: bool,
    /// Say that we understand the end of one early dialog (RFC 6228).
    pub early_end: bool,
    /// Open no connection of our own, so that a long request takes the way
    /// it has without one. The network is not touched.
    pub no_connection: bool,
}

/// One audio stream in both directions is all this term knows to extend.
const DUPLEX: &str = "a=sendrecv\r\n";
const READY: &str = "a=curr:qos local sendrecv\r\na=curr:qos remote none\r\n\
    a=des:qos mandatory local sendrecv\r\na=des:qos optional remote sendrecv\r\n";

impl InviteTerms {
    /// Words of the administrator's file. One unknown word voids all of them.
    /// A build without the feature "trials" knows no words at all.
    pub fn parse(text: &str) -> Self {
        let mut terms = Self::default();
        if !cfg!(any(test, feature = "trials")) {
            return terms;
        }
        for word in text.split_ascii_whitespace() {
            match word {
                "no-timer" => terms.no_timer = true,
                "refresher" => terms.refresher = true,
                "early-media" => terms.early_media = true,
                "no-options" => terms.no_options = true,
                "precondition" => terms.precondition = true,
                "199" => terms.early_end = true,
                "no-connection" => terms.no_connection = true,
                _ => return Self::default(),
            }
        }
        terms
    }

    pub(crate) fn withholds(self, message: &[u8]) -> bool {
        self.no_options
            && message.starts_with(b"OPTIONS ")
            && std::str::from_utf8(message)
                .is_ok_and(|text| sip::header(text, "To").contains(";tag="))
    }

    /// None if this message stays as it is.
    pub(crate) fn apply(self, message: &[u8]) -> Option<Vec<u8>> {
        let service = b"INVITE urn:service:";
        if self == Self::default()
            || !message.starts_with(b"INVITE ")
            || message
                .get(..service.len())
                .is_some_and(|m| m.eq_ignore_ascii_case(service))
        {
            return None;
        }
        let text = std::str::from_utf8(message).ok()?;
        let (head, body) = text.split_once("\r\n\r\n")?;
        if sip::header(head, "To").contains(";tag=") {
            return None;
        }
        let offer = (self.precondition && !body.contains("a=curr:qos"))
            .then(|| body.split_once(DUPLEX))
            .flatten()
            .filter(|(_, rest)| rest.is_empty())
            .map(|(kept, _)| format!("{kept}{READY}{DUPLEX}"));
        let body = offer.as_deref().unwrap_or(body);
        let mut out = String::with_capacity(text.len() + 256);
        for line in head.split("\r\n") {
            match line.split_once(':').map(|(name, _)| name) {
                Some("Session-Expires") if self.no_timer => continue,
                Some("Session-Expires") if self.refresher && !line.contains(';') => {
                    out.push_str(line);
                    out.push_str(";refresher=uac");
                }
                Some("Supported") if self.no_timer || offer.is_some() || self.early_end => {
                    let kept = line["Supported:".len()..].split(',').map(str::trim);
                    let kept = kept.filter(|v| !(self.no_timer && *v == "timer"));
                    let added = offer.is_some().then_some("precondition");
                    let ended = self.early_end.then_some("199");
                    let all: Vec<_> = kept.chain(added).chain(ended).collect();
                    out.push_str("Supported: ");
                    out.push_str(&all.join(","));
                }
                Some("Content-Length") => {
                    if self.early_media && sip::header(head, "P-Early-Media").is_empty() {
                        out.push_str("P-Early-Media: supported\r\n");
                    }
                    match &offer {
                        Some(body) => out.push_str(&format!("Content-Length: {}", body.len())),
                        None => out.push_str(line),
                    }
                }
                _ => out.push_str(line),
            }
            out.push_str("\r\n");
        }
        out.push_str("\r\n");
        out.push_str(body);
        Some(out.into_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INVITE: &str = "INVITE sip:b SIP/2.0\r\nTo: <sip:b>\r\nSupported: 100rel,timer\r\nSession-Expires: 1800\r\nContent-Length: 4\r\n\r\nv=0\n";

    #[test]
    fn only_our_probe_inside_a_call_is_withheld() {
        let probe = b"OPTIONS sip:b SIP/2.0\r\nTo: <sip:b>;tag=x\r\n\r\n";
        let terms = InviteTerms::parse("no-options\n");
        assert!(terms.withholds(probe));
        assert!(!InviteTerms::parse("no-timer").withholds(probe));
        for other in [
            &b"OPTIONS sip:b SIP/2.0\r\nTo: <sip:b>\r\n\r\n"[..],
            b"BYE sip:b SIP/2.0\r\nTo: <sip:b>;tag=x\r\n\r\n",
            b"SIP/2.0 200 OK\r\nTo: <sip:b>;tag=x\r\nCSeq: 1 OPTIONS\r\n\r\n",
        ] {
            assert!(!terms.withholds(other));
        }
        assert_eq!(terms.apply(INVITE.as_bytes()).unwrap(), INVITE.as_bytes());
    }

    #[test]
    fn the_offer_of_a_ready_side_keeps_everything_else() {
        let terms = InviteTerms::parse("precondition");
        let body = "v=0\r\nm=audio 1234 RTP/AVP 116\r\na=ptime:20\r\na=sendrecv\r\n";
        let invite = |body: &str| {
            INVITE.split_once("Content-Length").unwrap().0.to_owned()
                + &format!("Content-Length: {}\r\n\r\n{body}", body.len())
        };
        let sent = terms.apply(invite(body).as_bytes()).unwrap();
        let expected = "v=0\r\nm=audio 1234 RTP/AVP 116\r\na=ptime:20\r\n\
            a=curr:qos local sendrecv\r\na=curr:qos remote none\r\n\
            a=des:qos mandatory local sendrecv\r\na=des:qos optional remote sendrecv\r\n\
            a=sendrecv\r\n";
        assert_eq!(
            String::from_utf8(sent).unwrap(),
            invite(expected).replace("100rel,timer", "100rel,timer,precondition")
        );
        // An offer of another form promises nothing, in no part of it.
        for other in ["", "v=0\r\na=sendonly\r\n", expected] {
            let text = invite(other);
            assert_eq!(terms.apply(text.as_bytes()).unwrap(), text.as_bytes());
        }
        let sos = invite(body).replacen("sip:b", "urn:service:sos", 1);
        assert_eq!(terms.apply(sos.as_bytes()), None);
    }

    #[test]
    fn only_named_terms_of_the_first_invite_change() {
        let run = |words: &str| {
            InviteTerms::parse(words)
                .apply(INVITE.as_bytes())
                .map(|b| String::from_utf8(b).unwrap())
        };
        for none in ["", "\n", "private", "no-timer private"] {
            assert_eq!(run(none), None);
        }
        assert_eq!(
            run("no-timer\n").unwrap(),
            INVITE
                .replace("100rel,timer", "100rel")
                .replace("Session-Expires: 1800\r\n", "")
        );
        assert_eq!(
            run("refresher").unwrap(),
            INVITE.replace(": 1800", ": 1800;refresher=uac")
        );
        assert_eq!(
            run("early-media").unwrap(),
            INVITE.replace(
                "Content-Length",
                "P-Early-Media: supported\r\nContent-Length"
            )
        );
        assert_eq!(
            run("199").unwrap(),
            INVITE.replace("100rel,timer", "100rel,timer,199")
        );
        let known = INVITE.replace("Supported", "P-Early-Media: supported\r\nSupported");
        let sent = InviteTerms::parse("early-media").apply(known.as_bytes());
        assert_eq!(sent.unwrap(), known.as_bytes());
        let all = InviteTerms::parse("early-media no-timer refresher 199");
        for other in [
            INVITE.replace("<sip:b>", "<sip:b>;tag=x"),
            INVITE.replacen("INVITE", "ACK", 1),
            INVITE.replacen("sip:b", "urn:service:sos", 1),
            "SIP/2.0 200 OK\r\n\r\n".into(),
        ] {
            assert_eq!(all.apply(other.as_bytes()), None);
        }
    }
}
