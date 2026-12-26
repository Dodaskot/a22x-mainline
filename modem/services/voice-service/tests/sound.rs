//! The codec and the HD mark follow the modem, not the description of the
//! peer: each change of the channel, a hold and the end take them away.
mod support;
use a22x_voice_service::ims::client::MediaFlow::{self, Changing, Running, Stopped};
use support::*;

fn flow(r: &mut Rig, flow: MediaFlow) {
    let u = r.notice(N::Publish(E::Media(flow)), None).unwrap();
    assert!(!u.audio_changed && u.intent.is_none() && u.announce == [None; 2]);
    assert!(r.b.drain().next().is_none(), "the call itself is unchanged");
}
fn seen(r: &Rig, id: Id) -> (Option<u16>, bool) {
    assert!(!r.s.hd(&r.b, id, false), "no HD without a microphone");
    (r.s.audio_rate(&r.b, id), r.s.hd(&r.b, id, true))
}

#[test]
fn hd_needs_a_wideband_channel_with_packets_on_the_active_call() {
    for (owner, other) in [(ONE, TWO), (TWO, ONE)] {
        let mut r = Rig::new(owner, false);
        r.online();
        let id = r.active();
        r.b.drain().for_each(drop);
        assert_eq!(seen(&r, id), (None, false));
        flow(&mut r, Changing);
        // The packets of the other line say nothing about this call.
        r.s.receiving(other, true);
        flow(&mut r, Running(Some(16000)));
        assert_eq!(seen(&r, id), (Some(16000), false), "accepted, no packets");
        r.s.receiving(owner, true);
        assert_eq!(seen(&r, id), (Some(16000), true));
        // The modem misses the packets, then they are back.
        for on in [false, true] {
            r.s.receiving(owner, on);
            assert_eq!(seen(&r, id), (Some(16000), on));
        }
        for on in [true, false] {
            let _ = r.notice(N::Publish(E::PeerHold(on)), None).unwrap();
            assert_eq!(seen(&r, id), (Some(16000), !on));
        }
        // Another codec in the middle of the conversation.
        flow(&mut r, Changing);
        assert_eq!(seen(&r, id), (None, false));
        r.s.receiving(owner, true);
        flow(&mut r, Running(Some(8000)));
        assert_eq!(seen(&r, id), (Some(8000), false));
        flow(&mut r, Running(None));
        assert_eq!(seen(&r, id), (None, false));
        flow(&mut r, Stopped);
        assert_eq!(seen(&r, id), (None, false));
        // A receipt of an earlier card is not about this one.
        let old = Binding {
            generation: owner.generation + 1,
            ..owner
        };
        flow(&mut r, Running(Some(16000)));
        r.s.receiving(old, true);
        assert_eq!(seen(&r, id), (Some(16000), false));
    }
}

#[test]
fn two_calls_of_a_line_never_share_a_mark() {
    let mut r = Rig::new(ONE, true);
    let a = r.group();
    let b = r.waiting();
    r.b.drain().for_each(drop);
    flow(&mut r, Running(Some(16000)));
    r.s.receiving(ONE, true);
    assert_eq!(
        (seen(&r, a), seen(&r, b)),
        ((Some(16000), true), (None, false))
    );
    // The user takes the waiting call, whose codec is narrow.
    flow(&mut r, Changing);
    let _ = r.leg(A, LegState::Held, None);
    let _ = r.leg(B, LegState::Active, None);
    r.b.drain().for_each(drop);
    flow(&mut r, Running(Some(8000)));
    r.s.receiving(ONE, true);
    assert_eq!(
        (seen(&r, a), seen(&r, b)),
        ((None, false), (Some(8000), false))
    );
    // Back again: the first call has its own codec, after its own packets.
    flow(&mut r, Changing);
    let _ = r.leg(B, LegState::Held, None);
    let _ = r.leg(A, LegState::Active, None);
    r.b.drain().for_each(drop);
    flow(&mut r, Running(Some(16000)));
    assert_eq!(
        (seen(&r, a), seen(&r, b)),
        ((Some(16000), false), (None, false))
    );
    r.s.receiving(ONE, true);
    assert_eq!(seen(&r, a), (Some(16000), true));
}

#[test]
fn a_circuit_call_never_names_a_codec() {
    let mut r = Rig::new(ONE, false);
    r.online();
    flow(&mut r, Running(Some(16000)));
    r.s.receiving(ONE, true);
    let _ = r.frame(1, &[2, 2, 3]).unwrap();
    let _ = r.frame(2, &[2, 6, 2, 1, 0, 0, 7, 2, 1, 0, 0, 0]).unwrap();
    let id = r.s.active(&r.b).expect("a circuit conversation").1;
    assert_eq!(seen(&r, id), (None, false));
}
