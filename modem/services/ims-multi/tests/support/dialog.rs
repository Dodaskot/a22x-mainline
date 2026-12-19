use a22x_ims_multi::Handoff;

pub fn sdp(peer: u8, version: u64, mode: &str) -> String {
    format!("v=0\r\no=- {peer} {version} IN IP6 2001:db8::{peer}\r\ns=-\r\nc=IN IP6 2001:db8::{peer}\r\nt=0 0\r\nm=audio 6000 RTP/AVP 96\r\na=rtpmap:96 AMR/8000\r\na={mode}\r\n")
}

pub fn primary() -> Handoff {
    let common = "From: <sip:a@example.invalid>;tag=a\r\nTo: <sip:b@example.invalid>";
    let transaction = "Via: SIP/2.0/UDP [2001:db8::1]:5060;branch=z9hG4bKfirst\r\nCall-ID: first\r\nCSeq: 1 INVITE\r\n";
    Handoff::Outgoing {
        invite: format!("INVITE sip:b@example.invalid SIP/2.0\r\n{transaction}{common}\r\n\r\n"),
        answer: format!("SIP/2.0 200 OK\r\n{transaction}{common};tag=b\r\nContact: <sip:b@example.invalid>\r\n\r\n"),
        ack: format!("ACK sip:b@example.invalid SIP/2.0\r\n{common};tag=b\r\nCall-ID: first\r\nCSeq: 1 ACK\r\n\r\n"),
        local_sdp: sdp(1, 1, "sendrecv"),
        peer_body: sdp(2, 1, "sendrecv"),
        cseq: 1,
        local_routes: vec!["<sip:proxy.invalid;lr>".into()],
        number: String::new(),
        local_identity: "sip:a@example.invalid".into(),
    }
}

pub fn incoming(extra: &str) -> String {
    let offer = sdp(3, 1, "sendrecv");
    format!("INVITE sip:a@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::3]:5060;branch=z9hG4bKin\r\nCall-ID: other\r\nCSeq: 8 INVITE\r\nFrom: <sip:0000@example.invalid>;tag=c\r\nTo: <sip:a@example.invalid>\r\nContact: <sip:c@example.invalid>\r\n{extra}Content-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{offer}",offer.len())
}
