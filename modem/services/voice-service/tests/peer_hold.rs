//! The other side holds the only call. The call and its audio path stay, the
//! microphone and the display follow, and nothing of it outlives the call.
mod support;
use support::*;

fn holds(r: &mut Rig, on: bool) -> bool {
    let u = r.notice(N::Publish(E::PeerHold(on)), None).unwrap();
    assert!(u.intent.is_none() && u.reply.is_none() && u.missed.is_none());
    assert!(u.announce == [None; 2] && u.automatic.is_none() && u.cancel_tones.is_none());
    assert!(r.b.drain().next().is_none(), "the call itself is unchanged");
    u.audio_changed
}

#[test]
fn a_hold_by_the_peer_marks_only_its_own_live_call() {
    for owner in [ONE, TWO] {
        for incoming in [false, true] {
            let mut r = Rig::new(owner, false);
            r.online();
            // Without a call there is nothing to hold.
            assert!(!holds(&mut r, true));
            let mut dial = None;
            let id = if incoming {
                let id = r.incoming();
                let t = token(r.req(R::Answer(id)).unwrap());
                let _ = r.write(t);
                let _ = r.send(E::Active);
                id
            } else {
                let (id, serial) = r.dial();
                let _ = r.out(serial, CallEvent::Active);
                dial = Some(serial);
                id
            };
            r.b.drain().for_each(drop);
            assert!(!r.s.held_by_peer(&r.b, id));
            for on in [true, false, true] {
                assert!(holds(&mut r, on) && !holds(&mut r, on), "once per change");
                assert_eq!(r.s.held_by_peer(&r.b, id), on);
                let audio = r.s.audio_roster(&r.b).unwrap();
                assert_eq!(audio.calls().peer_hold, on);
                assert_eq!(audio.calls().list.len(), 1);
                assert_eq!(r.s.active(&r.b), Some((owner, id)));
            }
            let t = token(r.req(R::Hangup(id)).unwrap());
            let _ = r.write(t);
            let _ = match dial {
                Some(dial) => r.out(dial, CallEvent::Ended("local".into())),
                None => r.send(E::Ended("local".into())),
            };
            assert!(!r.s.held_by_peer(&r.b, id));
            assert!(!r.s.audio_roster(&r.b).unwrap().calls().peer_hold);
            r.b.drain().for_each(drop);
            let next = r.active();
            assert!(!r.s.held_by_peer(&r.b, next));
            assert!(!r.s.audio_roster(&r.b).unwrap().calls().peer_hold);
        }
    }
}
