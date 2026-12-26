//! What an executor beside the modem learns from the plan of a call.
mod common;
use common::*;
use ims_call_out::*;

/// Every step of a plan which carries sound, with its place.
fn told(plan: Plan) -> Vec<(u8, Sound)> {
    let mut driver = Driver::new(Slot::Two);
    let mut out = Vec::new();
    let report = driver.drive(plan, |intent| {
        if let Some(sound) = &intent.sound {
            assert_eq!((intent.command, intent.data[0]), (Command::Media, 1));
            out.push((intent.token.step, **sound));
        }
        Verdict::Accepted
    });
    assert!(report.all_ok());
    out
}

#[test]
fn the_start_names_both_ends_the_codec_and_its_form() {
    let p = profile(Slot::Two, 1);
    let (step, sound) = told(start(&p, WB, false, true))[0];
    assert_eq!(step, 6);
    assert_eq!((sound.local, sound.remote), (LOCAL, PEER));
    assert_eq!(sound.codec, Some(selection(WB).unwrap()));
    assert!(sound.aligned && sound.reports && sound.send && sound.receive);
    assert_eq!(sound.frames, 1);
    let (_, sound) = told(start(&p, NB, false, true))[0];
    assert!(!sound.aligned && sound.codec.is_some_and(|c| c.rate == 8000));
}

#[test]
fn a_direction_belongs_to_the_side_which_wrote_it() {
    let p = profile(Slot::Two, 1);
    for (word, theirs, ours) in [
        ("sendrecv", (true, true), (true, true)),
        ("sendonly", (false, true), (true, false)),
        ("recvonly", (true, false), (false, true)),
        ("inactive", (false, false), (false, false)),
    ] {
        let body = format!("{WB}a={word}\r\na=ptime:40\r\n");
        for (incoming, way) in [(false, theirs), (true, ours)] {
            let (_, sound) = told(start(&p, &body, incoming, true))[0];
            assert_eq!((sound.send, sound.receive), way, "{word} {incoming}");
            assert_eq!(sound.frames, 2);
        }
    }
}

#[test]
fn the_second_stream_and_another_codec_say_nothing() {
    let p = profile(Slot::Two, 1);
    let body = format!(
        "b=RS:0\r\nb=RR:0\r\n{}a=fmtp:000 mode-set=7\r\na=fmtp:111 octet-align=1\r\nm=video 9 RTP/AVP 34\r\na=inactive\r\n",
        NB.replace('\n', "\r\n")
    );
    let (_, sound) = told(start(&p, &body, false, true))[0];
    assert!(!sound.aligned && !sound.reports && sound.send && sound.receive);
}

#[test]
fn only_the_activation_of_a_staged_answer_and_no_stop_carries_it() {
    let p = profile(Slot::Two, 1);
    let (first, last) = start(&p, WB, true, true).stage_answer().unwrap();
    let mut driver = Driver::new(Slot::Two);
    driver.drive(first, |i| {
        assert!(i.sound.is_none());
        Verdict::Accepted
    });
    let mut seen = 0;
    driver.drive(last, |i| {
        seen += usize::from(i.sound.is_some());
        Verdict::Accepted
    });
    assert_eq!(seen, 1);
    // The stop in front of a second start is no start.
    let mut words = Vec::new();
    driver.drive(start(&p, NB, false, true), |i| {
        words.push((i.command, i.sound.is_some()));
        Verdict::Accepted
    });
    assert_eq!(words[0], (Command::Media, false));
    assert_eq!(words[11], (Command::Media, true));
    assert_eq!(words.iter().filter(|w| w.1).count(), 1);
}
