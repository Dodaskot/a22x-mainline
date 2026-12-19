use a22x_ims_adapters::{packet, worker::Error};

fn headers(seq: &str) -> String {
    format!("Via: SIP/2.0/UDP host.invalid;branch=z9hG4bK8\r\nFrom: <sip:a@ims.invalid>;tag=peer\r\nTo: <sip:b@ims.invalid>\r\nCall-ID: mt@ims.invalid\r\nCSeq: {seq}\r\nContent-Length: 0\r\n\r\n")
}

#[test]
fn queued_request_keeps_the_peers_zero_sequence_verbatim() {
    for method in ["INVITE", "ACK", "CANCEL"] {
        for number in ["0", "0000000000", "1", "2147483647"] {
            let seq = format!("{number} {method}");
            let message = format!("{method} sip:b@ims.invalid SIP/2.0\r\n{}", headers(&seq));
            let mut vias = Vec::new();
            let req = packet::request(&message, &mut vias, None).unwrap();
            assert_eq!(req.cseq, seq);
            assert_eq!(req.method, method);
        }
    }
}

#[test]
fn zero_does_not_weaken_local_response_or_request_validation() {
    for seq in [
        "-0 CANCEL",
        "+0 CANCEL",
        "00000000000 CANCEL",
        "2147483648 CANCEL",
        "0 ACK",
        "0 CANCEL extra",
        "0 CANCEL\r\nCSeq: 0 CANCEL",
    ] {
        let message = format!("CANCEL sip:b@ims.invalid SIP/2.0\r\n{}", headers(seq));
        assert!(matches!(
            packet::request(&message, &mut Vec::new(), None),
            Err(Error::Protocol)
        ));
    }
    for seq in ["0 INVITE", "1 INVITE\r\nRSeq: 0"] {
        let response = format!("SIP/2.0 183 Session Progress\r\n{}", headers(seq));
        assert!(matches!(
            packet::response(&response, &mut Vec::new()),
            Err(Error::Protocol)
        ));
    }
    let response = format!(
        "SIP/2.0 183 Session Progress\r\n{}",
        headers("1 INVITE\r\nRSeq: 1")
    );
    assert!(packet::response(&response, &mut Vec::new()).is_ok());
}
