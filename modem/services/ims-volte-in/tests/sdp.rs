use a22x_ims_volte_in::{answer_sdp, Error, Session};
use ims_call_out::{audio_codec, sdp_endpoint, RTP};

fn session(n: u16) -> Session {
    Session {
        me: std::net::Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, n),
        sdp_id: u64::from(n) * 10,
        sdp_ver: 1,
    }
}

#[test]
fn offer_order_drives_codec_and_dtmf_clocks() {
    let common = concat!(
        "b=AS:049\r\nb=AS:52\r\n",
        "a=rtpmap:116 AmR-WB/16000/1\r\na=fmtp:116 mode-set=0,3,7\r\n",
        "a=rtpmap:96 AMR/8000\r\na=fmtp:96 octet-align=1\r\n",
        "a=rtpmap:110 telephone-event/8000\r\na=rtpmap:111 TELEPHONE-EVENT/16000\r\n",
        "a=rtpmap:112 telephone-event/16000\r\na=fmtp:111 0-16\r\n"
    );
    for n in [1, 2] {
        let mut s = session(n);
        for (i, (pts, pt, mapping, fmtp, event, rate)) in [
            (
                "0 116 96 110 112 111",
                "116",
                "AmR-WB/16000/1",
                "mode-set=0,3,7",
                "112",
                16000,
            ),
            (
                "111 96 110 116",
                "96",
                "AMR/8000",
                "octet-align=1",
                "110",
                8000,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let offer = format!("m=audio 6543 RTP/AVP {pts}\r\n{common}");
            let answer = answer_sdp(&mut s, &offer, false).unwrap();
            let me = s.me;
            let id = s.sdp_id;
            let ver = i + 1;
            assert_eq!(
                answer,
                format!(
                    "v=0\r\no=- {id} {ver} IN IP6 {me}\r\ns=-\r\nc=IN IP6 {me}\r\nt=0 0\r\n\
                 m=audio {RTP} RTP/AVP {pt} {event}\r\nb=AS:049\r\na=rtpmap:{pt} {mapping}\r\n\
                 a=fmtp:{pt} {fmtp}\r\na=rtpmap:{event} telephone-event/{rate}\r\n\
                 a=fmtp:{event} 0-15\r\na=ptime:20\r\na=maxptime:240\r\na=sendrecv\r\n"
                )
            );
            assert_eq!(s.sdp_ver, ver as u64 + 1);
            assert_eq!(audio_codec(&answer), audio_codec(&offer));
            assert_eq!(sdp_endpoint(&answer), Some((me, RTP)));
        }
    }
}

#[test]
fn independent_origins_and_qos_matrix() {
    let mut sims = [session(1), session(2)];
    for local in [false, true] {
        for peer in [false, true] {
            for s in &mut sims {
                let mut offer = String::from(
                    "m=audio 2000 RTP/AVP 096 101\na=rtpmap:096 AMR/8000/1\na=rtpmap:101 telephone-event/16000\na=des:qos mandatory local sendrecv\n"
                );
                if peer {
                    offer.push_str("a=curr:qos local sendrecv\n");
                }
                let previous = s.sdp_ver;
                let answer = answer_sdp(s, &offer, local).unwrap();
                assert!(
                    answer.contains(&format!("o=- {} {previous} IN IP6 {}\r\n", s.sdp_id, s.me))
                );
                assert!(answer.contains("RTP/AVP 096\r\n"));
                assert!(!answer.contains("telephone-event"));
                assert_eq!(answer.contains("a=curr:qos local sendrecv\r\n"), local);
                assert_eq!(answer.contains("a=curr:qos remote sendrecv\r\n"), peer);
                assert_eq!(answer.contains("a=conf:qos remote sendrecv\r\n"), !peer);
                assert_eq!(answer.matches("a=des:qos mandatory ").count(), 2);
                assert!(answer.ends_with("a=sendrecv\r\n"));
            }
        }
    }
    assert_eq!(sims[0].sdp_ver, 5);
    assert_eq!(sims[1].sdp_ver, 5);
}

#[test]
fn no_version_consumption_on_errors() {
    let mut s = session(1);
    let valid = "m=audio 9000 RTP/AVP 96\na=rtpmap:96 AMR/8000\n";
    for offer in [
        "",
        "m=audio 9000 RTP/SAVP 96\na=rtpmap:96 AMR/8000\n",
        "m=audio 9000 RTP/AVP 128\na=rtpmap:128 AMR/8000\n",
        "m=audio 9000 RTP/AVP 96\na=rtpmap:96 AMR/8000/2\n",
        &format!("{valid}a=fmtp:96 text\rfake\n"),
        &format!("{valid}a=fmtp:96 x\0bad\n"),
        &format!("{valid}a=fmtp:96 {}", "x".repeat(32768)),
    ] {
        assert!(answer_sdp(&mut s, offer, true).is_err());
        assert_eq!(s.sdp_ver, 1);
    }
    s.sdp_ver = u64::MAX;
    assert_eq!(answer_sdp(&mut s, valid, true), Err(Error::TooMany));
    assert_eq!(s.sdp_ver, u64::MAX);
}

#[test]
fn media_planner_accepts_the_negotiated_answer_on_both_slots() {
    use ims_call_out::{negotiated, Binding, Profile, Selection, Slot, Templates};

    // In-memory zeroed profile with the required bandwidth marker. No profile
    // file, carrier data or modem executor is involved.
    let codec = "00".repeat(29);
    let channel = format!("{}<mno>", "00".repeat(45));
    let templates = Templates {
        call_info: "<local>",
        codec: &codec,
        codec_nb: &codec,
        dtmf: "00",
        rtcp: "91050000db010000",
        rtcp_mt: "0000000000000000",
        media_reset: &channel,
        media_tail: "00<mno>",
        media_end: &channel,
    };
    for slot in Slot::ALL {
        let binding = Binding {
            slot,
            generation: 1,
        };
        let profile = Profile::from_hex(binding, templates, None, &[]).unwrap();
        let mut s = session(u16::from(slot.number()));
        for (rate, pt, event, codec, modes, mask) in [
            (16000, 116, 111, "AMR-WB/16000/1", "0,3,8", 0x109),
            (8000, 96, 110, "AMR/8000", "0,7", 0x81),
        ] {
            let offer = format!(
                "m=audio 2304 RTP/AVP {pt} {event}\r\na=rtpmap:{pt} {codec}\r\n\
                 a=fmtp:{pt} mode-set={modes};octet-align=1\r\na=rtpmap:{event} telephone-event/{rate}\r\n"
            );
            let answer = answer_sdp(&mut s, &offer, true).unwrap();
            let params = negotiated(&profile, &answer, true).unwrap();
            assert_eq!(
                params.selection,
                Some(Selection {
                    payload: pt,
                    rate,
                    mode_mask: mask,
                    event: Some(event)
                })
            );
            assert_eq!(params.codec[0], if slot == Slot::One { 0 } else { 8 });
        }
    }
}

#[test]
fn an_ipv4_session_answers_in_ipv4_and_only_to_ipv4() {
    let mut s = session(1);
    s.me = "::ffff:10.20.30.40".parse().unwrap();
    let offer = |address: &str| {
        format!(
            "v=0\r\no=- 1 1 IN {address}\r\ns=-\r\nc=IN {address}\r\nt=0 0\r\n\
             m=audio 6000 RTP/AVP 96\r\na=rtpmap:96 AMR/8000/1\r\na=sendrecv\r\n"
        )
    };
    let answer = answer_sdp(&mut s, &offer("IP4 10.0.0.9"), true).unwrap();
    assert!(answer.contains(" IN IP4 10.20.30.40\r\ns=-\r\nc=IN IP4 10.20.30.40\r\n"));
    assert!(!answer.contains("IP6") && !answer.contains("::"));
    let update = |s: &mut Session, address: &str| {
        a22x_ims_volte_in::answer_update(s, &offer(address), &answer)
    };
    assert!(update(&mut s, "IP4 10.0.0.9").is_ok());
    // The modem has one IP version for both ends of its channel.
    assert_eq!(update(&mut s, "IP6 2001:db8::9"), Err(Error::Unsupported));
    // The old way to hold names no address at all.
    assert!(update(&mut s, "IP4 0.0.0.0").is_ok());
    let again = a22x_ims_volte_in::offer_again(&mut s, &answer.replace("sendrecv", "sendonly"));
    assert!(again.unwrap().contains(" IN IP4 10.20.30.40\r\n"));
}
