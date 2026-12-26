use a22x_ims_core::{address::*, *};
use std::net::Ipv6Addr;

fn ip(text: &str) -> Ipv6Addr {
    text.parse().unwrap()
}

#[test]
fn each_version_has_its_own_spelling_and_comes_back() {
    let (six, four) = (ip("2001:db8::1"), ip("::ffff:192.0.2.1"));
    assert_eq!(host(six), "[2001:db8::1]");
    assert_eq!(host(four), "192.0.2.1");
    assert_eq!(sdp(six), "IP6 2001:db8::1");
    assert_eq!(sdp(four), "IP4 192.0.2.1");
    for a in [six, four] {
        assert_eq!(from_host(&host(a)), Some(a));
        assert_eq!(from_sdp(&sdp(a)), Some(a));
        assert_eq!(from_sdp(&format!("{} x", sdp(a))), Some(a));
        assert!(usable(a) && same_version(a, a));
    }
    assert!(!same_version(six, four));
    for bad in [
        "[192.0.2.1]",
        "[::ffff:192.0.2.1]",
        "2001:db8::1",
        "[2001:db8::1",
        "a.example",
        "",
    ] {
        assert!(from_host(bad).is_none(), "{bad}");
    }
    for bad in [
        "IP4 0.0.0.0",
        "IP4 224.2.1.1/127",
        "IP4 127.0.0.1",
        "IP4 255.255.255.255",
        "IP4 2001:db8::1",
        "IP6 192.0.2.1",
        "IP6 ::ffff:192.0.2.1",
        "IP5 1",
        "",
    ] {
        assert!(from_sdp(bad).is_none(), "{bad}");
    }
}

#[test]
fn a_registration_over_ipv4_names_and_finds_its_own_binding() {
    let (local, peer) = (ip("::ffff:10.20.30.40"), ip("::ffff:10.0.0.5"));
    let own = contact("001010123456789", local, 5062).unwrap();
    assert!(own.starts_with("<sip:001010123456789@10.20.30.40:5062>;audio;"));
    let fields = RegisterFields {
        registrar: None,
        home: "00101",
        user: "001010123456789",
        local,
        policy: VoicePolicy::default(),
        call_id: "a@a22x",
        tag: "1",
        sequence: 1,
        branch: 7,
        expires: 7200,
        client: "x",
    };
    let text = fields.prefix(RegisterPath::Offer).unwrap();
    assert!(text.contains("\r\nVia: SIP/2.0/UDP 10.20.30.40:5060;branch=z9hG4bK7;rport\r\n"));
    assert!(!text.contains("::ffff"));
    let answered = |contact: &str| {
        format!(
            "SIP/2.0 200 OK\r\nVia: SIP/2.0/UDP 10.20.30.40:5060;branch=z9hG4bK7\r\n\
             Contact: {contact};expires=600\r\n\r\n"
        )
    };
    assert_eq!(binding_lifetime(&answered(&own), &own, 7200), Ok(600));
    let other = own.replace("10.20.30.40", "10.20.30.41");
    assert_eq!(
        binding_lifetime(&answered(&other), &own, 7200),
        Err(Error::BindingMissing)
    );
    let metadata = RegisterMetadata {
        domain: "ims.mnc001.mcc001.3gppnetwork.org",
        local,
        via_port: 5060,
        contact: &own,
        call_id: "a@a22x",
        sequence: 1,
        branch: 7,
        expires: 7200,
    };
    assert!(metadata.render().unwrap().contains("@10.20.30.40:5062>"));
    assert!(metadata.public_headers(1).is_ok());
    assert!(registered_device(
        "00101",
        true,
        "ims.mnc001.mcc001.3gppnetwork.org",
        peer,
        &[peer]
    )
    .unwrap());
}
