// SPDX-License-Identifier: GPL-2.0-or-later
//! Two in-memory subscriptions. The service must not convert an observation
//! into another command, receipt, public object or authority change.
use super::{calls, PeerNotes, Work};
use crate::voice_fixture::{Rig, E, ONE, TWO};
use calls::PeerCollision::*;

#[test]
fn the_same_consumer_observes_cs_and_ims_without_announcing_a_call() {
    for (a, b) in [(ONE, TWO), (TWO, ONE)] {
        let mut r = Rig::new(b, false);
        r.epoch = Some(17);
        r.online();
        r.owner = a;
        r.online();
        let id = r.active();
        r.b.drain().for_each(drop);
        r.owner = b;
        let ring = r.frame(1, &[2, 2, 3]).unwrap();
        let duplicate = r.frame(2, &[2, 2, 3]).unwrap();
        let worker = r.send(E::Incoming(None));
        let repeated = r.send(E::Incoming(None));
        assert_eq!(worker.automatic, Some(calls::Automatic::Busy));
        assert_eq!(ring.peer_collision, Some(CsRingBlocked));
        assert_eq!(worker.peer_collision, Some(ImsBusyPlanned));
        assert!(duplicate.peer_collision.is_none() && repeated.peer_collision.is_none());
        let mut work = Work::new(None);
        work.voice = r.s;
        work.authority_changed = false;
        work.voice_result(ring, None).unwrap();
        work.voice_result(duplicate, None).unwrap();
        work.voice_update(worker).unwrap();
        work.voice_update(repeated).unwrap();
        assert_eq!(work.peer_notes.cs_ring, 1);
        assert_eq!(work.peer_notes.cs_list, 0);
        assert_eq!(work.peer_notes.ims_planned, 1);
        assert!(work.completed.is_empty() && work.announce.is_empty());
        assert!(!work.authority_changed && work.inventory.is_none());
        assert_eq!(work.voice.list(&r.b, a).unwrap(), [id]);
        assert!(work.voice.list(&r.b, b).unwrap().is_empty());
        assert_eq!(work.voice.active(&r.b), Some((a, id)));
        assert!(r.b.drain().next().is_none());
    }
}

#[test]
fn a_busy_action_alone_cannot_count_as_a_peer_indication() {
    use calls::Automatic::{Busy, EnableMulti};

    for cause in [
        None,
        Some(ImsBusyPlanned),
        Some(CsRingBlocked),
        Some(CsListBlocked),
    ] {
        for automatic in [None, Some(Busy), Some(EnableMulti)] {
            let mut u = calls::Update {
                peer_collision: cause,
                automatic,
                ..Default::default()
            };
            let expected = match (cause, automatic) {
                (Some(ImsBusyPlanned), Some(Busy)) => cause,
                (Some(CsRingBlocked | CsListBlocked), None) => cause,
                _ => None,
            };
            assert_eq!(PeerNotes::observation(&u), expected);
            u.audio_changed = true;
            assert_eq!(PeerNotes::observation(&u), None);
        }
    }
}

#[test]
fn notes_are_static_separate_and_do_not_wrap_or_survive_restart() {
    let mut notes = PeerNotes::default();
    for (cause, label) in [
        (CsRingBlocked, "peer CS ring withheld"),
        (CsListBlocked, "peer CS roster withheld"),
        (ImsBusyPlanned, "peer IMS indication, busy planned"),
    ] {
        assert_eq!(notes.record(cause), Some(label));
        for _ in 0..=u8::MAX {
            assert_eq!(notes.record(cause), None);
        }
        assert_eq!(PeerNotes::default().record(cause), Some(label));
    }
    assert_eq!(
        [notes.cs_ring, notes.cs_list, notes.ims_planned],
        [u8::MAX; 3]
    );
}
