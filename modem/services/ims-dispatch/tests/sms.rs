//! SMS over IMS in the dispatcher of each line. Packets and numbers are
//! synthetic, all writes end in the in-memory port.
#[allow(dead_code)]
mod support;
use a22x_ims_dispatch::{
    adapters::sip::{body, header},
    client::{self, Action},
    sms::{
        engine::Event,
        rp,
        submit::{Act, Line},
    },
    Binding, Error, Input, Outcome, Output, SmsCommand, Source,
};
use support::Test;

const SC: [u8; 7] = [0x91, 0x94, 0x71, 0x00, 0x00, 0x00, 0xf0];
const SUBMIT: [u8; 9] = [0x01, 0, 4, 0x81, 0x21, 0x43, 0, 0, 0];
const YES: Line = Line {
    profile_enabled: true,
    registered_smsip: true,
};

fn online(slot: u8) -> Test {
    let mut t = Test::new(Binding {
        slot: client::Slot::try_from(slot).unwrap(),
        generation: 77,
    });
    t.online();
    t
}

fn message(id: &str, rp: &[u8]) -> String {
    format!(
        "MESSAGE sip:a SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=z9hG4bK{id}\r\n\
         From: <sip:gw.invalid>;tag=1\r\nTo: <sip:a>\r\nCall-ID: {id}\r\nCSeq: 1 MESSAGE\r\n\
         P-Asserted-Identity: <sip:gw.invalid>\r\nContent-Type: {}\r\nContent-Length: {}\r\n\r\n{}",
        body::SMS,
        2 * rp.len(),
        body::hex(rp)
    )
}

fn data(reference: u8) -> Vec<u8> {
    let mut out = vec![1, reference, 7];
    out.extend(SC);
    out.extend([0, 3, 4, 0xff, 0x80]);
    out
}

fn packet(t: &mut Test, text: &str) -> Vec<Output> {
    let epoch = t.d.epoch().unwrap();
    t.now += 1;
    t.take(Input::Packet { epoch, text })
}

fn submit(t: &mut Test, serial: u64) -> Vec<Output> {
    let epoch = t.d.epoch().unwrap_or(1);
    t.take(Input::Sms(SmsCommand::Submit {
        epoch,
        serial,
        centre: SC.into(),
        tpdu: SUBMIT.into(),
    }))
}

fn settled(out: &[Output]) -> Option<(u64, Act)> {
    out.iter().find_map(|o| match o {
        Output::Sms(Event::Settled { serial, act, .. }) => Some((*serial, *act)),
        _ => None,
    })
}

#[test]
fn an_offered_line_takes_a_message_and_reports_it_after_the_disk() {
    for slot in 1..=2 {
        let mut t = online(slot);
        // Without the offer everything is as before: refused, not lost.
        let out = packet(&mut t, &message("before", &data(1)));
        assert!(matches!(out.as_slice(), [Output::Send { .. }]));
        let mut t = online(slot);
        t.d.sms_line(t.binding, true, YES).unwrap();
        let before = t.port.inline.len();
        let out = packet(&mut t, &message("m", &data(9)));
        let [Output::InlineReceipt {
            source: Source::Sms,
            outcome: Outcome::Confirmed,
            ..
        }, Output::Sms(Event::Arrived { token, frame })] = out.as_slice()
        else {
            panic!("no arrival")
        };
        assert!(frame.ends_with(&[4, 0xff, 0x80]));
        assert_eq!(t.port.inline.len(), before + 1);
        let out = t.take(Input::Sms(SmsCommand::Stored {
            token: *token,
            saved: true,
        }));
        assert!(matches!(out.as_slice(), [Output::InlineReceipt { .. }]));
        let (_, source, answer, text) = t.port.inline.last().unwrap();
        assert!(*source == Source::Sms && !answer);
        assert!(text.starts_with("MESSAGE sip:gw.invalid SIP/2.0\r\n"));
        let sent = text.split_once("\r\n\r\n").unwrap().1;
        assert_eq!(body::octets(sent), Some(rp::ack(9)));
        assert_eq!(header(text, "In-Reply-To"), "m");
    }
}

#[test]
fn a_part_leaves_only_on_the_offered_registration_and_never_twice() {
    for slot in 1..=2 {
        let mut t = online(slot);
        assert!(!t.d.sms_ready());
        let before = t.port.inline.len();
        assert_eq!(settled(&submit(&mut t, 4)), Some((4, Act::FallbackNas)));
        t.d.sms_line(t.binding, true, YES).unwrap();
        // An order for an earlier registration.
        let late = t.take(Input::Sms(SmsCommand::Submit {
            epoch: 99,
            serial: 5,
            centre: SC.into(),
            tpdu: SUBMIT.into(),
        }));
        assert_eq!(settled(&late), Some((5, Act::FallbackNas)));
        assert_eq!(t.port.inline.len(), before);
        assert!(t.d.sms_ready());
        assert_eq!(settled(&submit(&mut t, 6)), None);
        assert_eq!(t.port.inline.len(), before + 1);
        // The registration ends while the network has the message.
        let epoch = t.d.epoch().unwrap();
        let out = t.action(Action::Unregistered {
            epoch,
            reason: client::Reason::SessionLost,
        });
        assert_eq!(settled(&out), Some((6, Act::Unknown)));
        assert!(!t.d.sms_ready());
        let out = t.take(Input::Tick);
        assert_eq!(settled(&out), None);
        assert_eq!(t.port.inline.len(), before + 1);
    }
}

#[test]
fn a_refused_write_is_no_message_and_an_unclear_one_is_never_repeated() {
    let mut t = online(1);
    t.d.sms_line(t.binding, true, YES).unwrap();
    t.port.verdict = Outcome::Rejected;
    assert_eq!(settled(&submit(&mut t, 1)), Some((1, Act::FallbackNas)));
    assert!(t.d.uncertain().is_none());
    t.port.verdict = Outcome::Unknown;
    assert_eq!(settled(&submit(&mut t, 2)), Some((2, Act::Unknown)));
    // The line is fenced as after any other unclear write.
    assert!(t.d.uncertain().is_some());
    let again = t.d.step(
        t.binding,
        t.now,
        0,
        Input::Sms(SmsCommand::Stored {
            token: 1,
            saved: true,
        }),
        &mut t.port,
    );
    assert!(matches!(again, Err(Error::WrongState | Error::InProgress)));
}
