mod common;
use common::*;
use ims_call_out::*;
use std::net::Ipv6Addr;

#[test]
fn preference_and_spelling_survive_duplicate_mappings() {
    let body = "M=AUDIO 900 RTP/AVP 128 -1 +1 0000 01 1 77 09 07\na=rtpmap:01 other\nA=RTPMAP:1 AMR-WB/16000\na=rtpmap:01 aMr/8000/1 extra\na=fmtp:01 x\na=fmtp:01 y\na=rtpmap:77 telephone-event/16000\na=rtpmap:09 TELEPHONE-event/8000\na=rtpmap:07 telephone-event/8000\n";
    assert_eq!(
        audio_codec(body).unwrap(),
        AudioCodec {
            pt: "01",
            mapping: "aMr/8000/1",
            rate: 8000,
            fmtp: Some("y"),
            dtmf: Some("09"),
        }
    );
    let selected = audio_codec(WB).unwrap();
    assert_eq!(
        (selected.pt, selected.dtmf, selected.rate),
        ("99", Some("101"), 16000)
    );
    assert_eq!(audio_codec(NB).unwrap().pt, "000");
}

#[test]
fn bare_cr_ends_the_offer_and_does_not_override_the_last_nonempty_fmtp() {
    let body = concat!(
        "m=audio 4800 RTP/AVP 000\ra=x-note:extra 111\n",
        "a=rtpmap:000 AMR/8000\na=rtpmap:111 telephone-event/8000\n",
        "a=fmtp:000 mode-set=1,3\ra=x-note:tail\n",
        "a=fmtp:000 \rmode-set=8\n",
    );
    let codec = audio_codec(body).unwrap();
    assert_eq!((codec.dtmf, codec.fmtp), (None, Some("mode-set=1,3")));
    for (slot, sid) in [(Slot::One, 0), (Slot::Two, 8)] {
        let media = negotiated(&profile(slot, 1), body, false).unwrap();
        assert_eq!(media.selection.unwrap().mode_mask, 0x0a);
        assert_eq!(media.dtmf, [sid, 1, 2, 3, 4, 5]);
    }
    let unoffered = "m=audio 4800 RTP/AVP 9\ra=x-note:extra 99\na=rtpmap:99 AMR/8000";
    assert_eq!(audio_codec(unoffered), Err(Error::UnsupportedCodec));
}

#[test]
fn invalid_transport_tokens_and_unbounded_input() {
    for s in [
        "",
        "m=video 1 RTP/AVP 1",
        "m=audio 9 RTP/SAVP 1",
        "m=audio 9 RTP/AVP ",
    ] {
        assert_eq!(audio_codec(s), Err(Error::UnsupportedTransport));
    }
    for s in [
        "m=audio 1 RTP/AVP +1\na=rtpmap:1 AMR/8000",
        "m=audio 1 RTP/AVP 1\na=rtpmap:1 AMR/8000/2",
        "m=audio 1 RTP/AVP 1\na=rtpmap:1  AMR/8000",
        "m=audio 1 RTP/AVP 128\na=rtpmap:128 AMR/8000",
    ] {
        assert_eq!(audio_codec(s), Err(Error::UnsupportedCodec));
    }
    for bad in ["\0", "é", &"x".repeat(32769)] {
        assert_eq!(audio_codec(bad), Err(Error::InvalidSdp));
    }
}

#[test]
fn endpoint_requires_sip_separator_ipv6_and_adjacent_rtcp_port() {
    let body = format!("c=IN IP6 {}\r\n{WB}", PEER.0);
    assert_eq!(sdp_remote(&body), None);
    assert_eq!(
        sdp_remote(&format!("c=IN IP6 ::1\r\n\r\n{body}")),
        Some(PEER)
    );
    assert_eq!(sdp_remote(&format!("SIP\n\n{body}")), None);
    for port in ["0", "65535", "99999", "000001", "-1", "+1"] {
        assert_eq!(sdp_endpoint(&body.replace("4800", port)), None);
    }
    for port in [1, 65534] {
        assert_eq!(
            sdp_endpoint(&body.replace("4800", &port.to_string())),
            Some((PEER.0, port))
        );
    }
    for addr in ["192.0.2.1", "bad", "fe80::a%2", "[::1]"] {
        assert_eq!(sdp_endpoint(&format!("c=IN IP6 {addr}\r\n{WB}")), None);
    }
}

#[test]
fn negotiated_media_isolated_by_lane_bandwidth_and_call_direction() {
    for (slot, sid) in [(Slot::One, 0), (Slot::Two, 8)] {
        let p = profile(slot, 0x4321);
        let wb = negotiated(&p, WB, true).unwrap();
        assert_eq!(
            wb.selection,
            Some(Selection {
                payload: 99,
                rate: 16000,
                mode_mask: 0x109,
                event: Some(101)
            })
        );
        assert_eq!(wb.codec[0], sid);
        assert_eq!(wb.codec[6], 99);
        assert_eq!(&wb.codec[26..29], &[9, 1, 99]);
        assert_eq!(wb.dtmf, [sid, 101, 0, 0x80, 0x3e, 101]);
        assert_eq!(wb.rtcp, [sid, 0x33, 255, 255, 255, 255, 123, 0, 0, 0, 255]);
        let nb = negotiated(&p, NB, false).unwrap();
        assert_eq!(nb.selection.unwrap().mode_mask, 255);
        assert_eq!(nb.codec[1], 0xdd);
        assert_eq!(nb.dtmf, [sid, 111, 0, 0x40, 0x1f, 111]);
        assert_eq!(nb.rtcp, [sid, 0, 0x91, 5, 0, 0, 0xdb, 1, 0, 0, 0xaa]);
        let body = NB.replace("000 111", "000") + "b=RS:4294967296\nb=RR:00000000001\n";
        let fallback = negotiated(&p, &body, false).unwrap();
        assert_eq!(fallback.dtmf, [sid, 1, 2, 3, 4, 5]);
        assert_eq!(fallback.rtcp, nb.rtcp);
    }
}

#[test]
fn mode_sets_and_input_rejection_happen_before_dispatch() {
    let p = profile(Slot::Two, 1);
    for modes in ["8", "1,", ",0", "5,,2", "11"] {
        let body = format!("{NB}a=fmtp:000 mode-set={modes}\n");
        assert!(matches!(
            media_start(&p, LOCAL, PEER, Some(&body), true, false),
            Err(Error::UnsupportedMode)
        ));
    }
    for port in [0, u16::MAX] {
        assert!(matches!(
            media_start(&p, LOCAL, (PEER.0, port), None, false, false),
            Err(Error::InvalidPort)
        ));
    }
    assert!(matches!(
        ims_state(Registration::SetRegistered(false), 1 << 48),
        Err(Error::InvalidTimestamp)
    ));
    for number in ["\n", "π", &"0".repeat(256)] {
        assert!(matches!(
            call_list(number, Some(1), false),
            Err(Error::InvalidNumber)
        ));
    }
}

#[test]
fn carrier_lookup_and_profile_validation() {
    for home in [Some("missing"), None] {
        let c = channel_profile(TEMPLATES, home, &[("visited", 123)]).unwrap();
        assert_eq!(&c.tail, &[10, 0, 0]);
        assert_eq!(&c.reset[45..], &[0, 0]);
        assert_eq!(&c.end[45..], &[0, 0]);
    }
    for outside in [-1, 65536] {
        assert!(matches!(
            channel_profile(TEMPLATES, Some("home"), &[("home", outside)]),
            Err(Error::InvalidProfile)
        ));
    }
    let valid = TEMPLATES;
    for t in [
        Templates {
            media_reset: "00<mno>",
            ..valid
        },
        Templates {
            media_end: "0<mno>",
            ..valid
        },
        Templates {
            media_tail: "AA<mno>",
            ..valid
        },
        Templates {
            media_tail: "zz<mno>",
            ..valid
        },
        Templates {
            call_info: "<local><local>",
            ..valid
        },
        Templates {
            call_info: "00",
            ..valid
        },
        Templates {
            codec: "00",
            ..valid
        },
        Templates {
            codec_nb: "0",
            ..valid
        },
        Templates { dtmf: "", ..valid },
        Templates {
            rtcp: "00",
            ..valid
        },
        Templates {
            rtcp_mt: "00",
            ..valid
        },
    ] {
        assert!(matches!(
            Profile::from_hex(owner(Slot::One), t, None, &[]),
            Err(Error::InvalidProfile)
        ));
    }
}

#[test]
fn the_audio_stream_has_the_last_word_about_its_address() {
    let body = |session: &str, audio: &str| {
        format!("v=0\r\n{session}t=0 0\r\nm=audio 4800 RTP/AVP 96\r\n{audio}m=video 9 RTP/AVP 97\r\nc=IN IP6 2001:db8::3\r\n")
    };
    let (six, four) = ("c=IN IP6 2001:db8::2\r\n", "c=IN IP4 192.0.2.2\r\n");
    let four_ip: Ipv6Addr = "::ffff:192.0.2.2".parse().unwrap();
    assert_eq!(sdp_endpoint(&body(six, "")), Some(PEER));
    assert_eq!(sdp_endpoint(&body(four, "")), Some((four_ip, 4800)));
    assert_eq!(sdp_endpoint(&body(six, four)), Some((four_ip, 4800)));
    assert_eq!(sdp_endpoint(&body(four, six)), Some(PEER));
    assert_eq!(sdp_endpoint(&body("", "")), None);
    assert_eq!(sdp_endpoint(&body("c=IN IP4 0.0.0.0\r\n", "")), None);
}

#[test]
fn the_modem_gets_an_ipv4_channel_as_stock_packs_it() {
    let ip = |v: &str| v.parse::<Ipv6Addr>().unwrap();
    let (local, peer) = (ip("::ffff:10.20.30.40"), ip("::ffff:192.0.2.2"));
    let templates = Templates {
        call_info: "02<local>33",
        ..TEMPLATES
    };
    for (slot, sid) in [(Slot::One, 0), (Slot::Two, 8)] {
        let build = |t| Profile::from_hex(owner(slot), t, None, &[]).unwrap();
        let p = build(templates);
        let plan = media_start(&p, local, (peer, 4800), Some(WB), false, true).unwrap();
        let mut steps = Vec::new();
        Driver::new(slot).drive(plan, |intent| {
            steps.push((intent.command, intent.data.to_vec()));
            Verdict::Accepted
        });
        // Version 1, four bytes, the rest of both fields zero.
        let mut info = vec![1, 10, 20, 30, 40];
        info.resize(17, 0);
        info.push(0x33);
        assert_eq!(steps[0], (Command::CallInfo, info));
        let mut channel = vec![sid, 3, 0xd3, 4, 0xc1, 0x12, 0xd2, 4, 0xc0, 0x12];
        for octets in [[192, 0, 2, 2], [10, 20, 30, 40]] {
            channel.push(1);
            channel.extend(octets);
            channel.extend([0; 12]);
        }
        // Tail of the template, and no carrier code.
        channel.extend([0x0a, 0, 0]);
        assert_eq!(steps[2], (Command::Channel, channel));
        // Never two versions, and never a template without a version.
        for (a, b) in [(LOCAL, peer), (local, PEER.0)] {
            let mixed = media_start(&p, a, (b, 4800), Some(WB), false, true);
            assert!(matches!(mixed, Err(Error::InvalidAddress)));
        }
        let old = media_start(&build(TEMPLATES), local, (peer, 4800), None, false, true);
        assert!(matches!(old, Err(Error::InvalidProfile)));
    }
}
