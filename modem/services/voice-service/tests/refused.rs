//! The gap of a single IMS call: the line answers a second caller with 486 by
//! itself. The service still leaves exactly one record on that line.
mod support;
use support::*;

#[test]
fn a_caller_refused_by_the_same_line_leaves_one_missed_record() {
    for owner in [ONE, TWO] {
        for multi in [false, true] {
            for number in [Some("+5555"), None, Some("anonymous")] {
                let mut r = Rig::new(owner, multi);
                r.epoch = Some(17);
                r.online();
                let a = r.active();
                r.b.drain().for_each(drop);
                let event = E::CallerRefused(number.map(str::to_owned));
                let u = r.notice(N::Publish(event), None).unwrap();
                let seen = u.missed.expect("one missed caller");
                let expected = number.filter(|n| n.starts_with('+')).unwrap_or("");
                assert_eq!((seen.owner, seen.number.as_str()), (owner, expected));
                // No action, no object change and no change of the audio.
                assert!(u.announce == [None; 2] && u.intent.is_none() && u.reply.is_none());
                assert!(!u.audio_changed && u.cancel_tones.is_none() && u.automatic.is_none());
                assert!(r.b.drain().next().is_none());
                assert_eq!(r.s.active(&r.b), Some((owner, a)));
                // The end of the conversation adds no second record.
                let t = token(r.req(R::Hangup(a)).unwrap());
                assert!(r.write(t).missed.is_none());
            }
        }
    }
}
