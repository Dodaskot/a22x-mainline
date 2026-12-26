// SPDX-License-Identifier: GPL-2.0-or-later
//! Two independent subscription bindings and one shared voice resource.
//! All indications and handoffs are in memory. No real worker or transport.
mod support;
use support::*;

const EPOCH: u64 = 17;
const ACTIVE: &[u8] = &[2, 6, 2, 1, 0, 0, 7, 1, 1, 0, 0, 0];
const WAITING: &[u8] = &[2, 6, 2, 2, 0, 0, 7, 1, 1, 0, 0, 0, 0, 0, 8, 0, 6, 0, 0, 0];

fn outgoing(owner: Binding, peer: Binding, ims: bool) -> (Rig, Id, Option<u64>) {
    // Equal worker epochs on two slots are deliberate. Neither an epoch
    // alone nor a repeated network leg identifier can choose the line.
    let mut r = Rig::new(peer, false);
    r.epoch = Some(EPOCH);
    r.online();
    r.owner = owner;
    let (id, dial) = if ims {
        r.online();
        let (id, serial) = r.dial();
        (id, Some(serial))
    } else {
        let id = r.draft();
        let outgoing = ticket(r.req(R::Start(id)).unwrap());
        let _ = r.cs_write(outgoing);
        (id, None)
    };
    assert_eq!(r.state(id), Phase::Dialing);
    r.b.drain().for_each(drop);
    (r, id, dial)
}

fn connected(r: &mut Rig, id: Id, dial: Option<u64>) {
    if let Some(serial) = dial {
        let _ = r.out(serial, CallEvent::Active);
    } else {
        let _ = r.frame(1, ACTIVE).unwrap();
    }
    assert_eq!(r.s.active(&r.b), Some((r.owner, id)));
    r.b.drain().for_each(drop);
}

fn unchanged(r: &mut Rig, owner: Binding, peer: Binding, id: Id, state: Phase) {
    assert_eq!(r.state(id), state);
    assert_eq!(r.s.list(&r.b, owner).unwrap(), [id]);
    assert!(r.s.list(&r.b, peer).unwrap().is_empty());
    assert_eq!(r.s.voice_lane(&r.b, id), Ok(owner));
    assert_eq!(r.s.current_call(&r.b, owner), Ok(Some(id)));
    assert_eq!(r.s.current_call(&r.b, peer), Ok(None));
    assert_eq!(
        r.s.active(&r.b),
        (state == Phase::Active).then_some((owner, id))
    );
    assert!(!r.s.closing() && !r.s.switching());
    assert!(r.b.unresolved().is_none());
    assert_eq!(r.b.drain().count(), 0);
}

#[test]
fn an_incoming_peer_cannot_end_or_take_an_active_call() {
    for (owner, peer) in [(ONE, TWO), (TWO, ONE)] {
        for ims in [false, true] {
            let (mut r, id, serial) = outgoing(owner, peer, ims);
            connected(&mut r, id, serial);
            r.owner = peer;
            let incoming = r.send(E::Incoming(None));
            assert_eq!(incoming.automatic, Some(Automatic::Busy));
            assert_eq!(incoming.peer_collision, Some(PeerCollision::ImsBusyPlanned));
            assert!(incoming.announce == [None; 2] && incoming.cancel_tones.is_none());
            assert!(
                incoming.intent.is_none() && incoming.reply.is_none() && !incoming.audio_changed
            );
            let retry = r.send(E::Incoming(None));
            assert!(retry.automatic.is_none() && retry.peer_collision.is_none());
            assert!(matches!(r.req(R::Hangup(id)), Err(Error::InvalidArgs)));
            unchanged(&mut r, owner, peer, id, Phase::Active);
            let busy = token(r.req(Request::Automatic(Automatic::Busy)).unwrap());
            assert_eq!(busy.binding, peer);
            assert!(matches!(r.start(busy), ims::Command::Busy));
            let _ = r.finish(busy, Outcome::Confirmed);
            assert!(r.req(Request::Automatic(Automatic::Busy)).is_err());
            let _ = r
                .worker(None, N::Voice(E::Ended("remote".into())), Some(busy.serial))
                .unwrap();
            unchanged(&mut r, owner, peer, id, Phase::Active);
            r.owner = owner;
            unchanged(&mut r, owner, peer, id, Phase::Active);
        }
    }
}

#[test]
fn peer_cs_ring_and_roster_never_replace_the_original_leg() {
    for (owner, peer) in [(ONE, TWO), (TWO, ONE)] {
        for ims in [false, true] {
            for state in [Phase::Dialing, Phase::Active] {
                let (mut r, id, serial) = outgoing(owner, peer, ims);
                if state == Phase::Active {
                    connected(&mut r, id, serial);
                }
                r.owner = peer;
                for (seq, event) in [(1, &[2, 2, 3][..]), (2, WAITING)] {
                    let u = r.frame(seq, event).unwrap();
                    assert_eq!(
                        u.peer_collision,
                        (seq == 1).then_some(PeerCollision::CsRingBlocked)
                    );
                    // Only an unanswered call is asked to end, and only once.
                    let gives_way = seq == 1 && state == Phase::Dialing;
                    assert_eq!(u.yielding, gives_way.then_some(Yielding { owner, id }));
                    assert!(u.intent.is_none() && u.automatic.is_none() && u.reply.is_none());
                    assert!(u.announce == [None; 2] && u.cs_transitions == [None; 2]);
                    assert!(u.cancel_tones.is_none() && !u.audio_changed);
                    assert!(matches!(r.frame(seq, event), Err(Error::Stale)));
                    unchanged(&mut r, owner, peer, id, state);
                }
                r.owner = owner;
                if state == Phase::Dialing {
                    connected(&mut r, id, serial);
                }
                unchanged(&mut r, owner, peer, id, Phase::Active);
            }
        }
    }
}

#[test]
fn peer_evidence_needs_a_boundary_before_a_second_notice() {
    use PeerCollision::{CsListBlocked, CsRingBlocked};

    let ring = &[2, 2, 3][..];
    let empty = &[2, 6, 2, 0][..];
    let incomplete = &WAITING[..WAITING.len() - 1];
    for (owner, peer) in [(ONE, TWO), (TWO, ONE)] {
        for ims in [false, true] {
            for (first, reason) in [(WAITING, CsListBlocked), (ring, CsRingBlocked)] {
                let (mut r, id, serial) = outgoing(owner, peer, ims);
                connected(&mut r, id, serial);
                r.owner = peer;
                let frames = [
                    (first, Some(reason)),
                    (WAITING, None),
                    (ring, None),
                    (incomplete, None),
                    (WAITING, None),
                    (empty, None),
                    (WAITING, Some(CsListBlocked)),
                    (ring, None),
                ];
                for (n, (frame, expected)) in frames.into_iter().enumerate() {
                    let u = r.frame(n as u64 + 1, frame).unwrap();
                    assert_eq!(u.peer_collision, expected);
                    assert!(u.intent.is_none() && u.automatic.is_none() && u.reply.is_none());
                    assert!(u.announce == [None; 2] && u.cs_transitions == [None; 2]);
                    assert!(u.cancel_tones.is_none() && !u.audio_changed);
                    unchanged(&mut r, owner, peer, id, Phase::Active);
                }
            }
        }
    }
}

#[test]
fn a_waiting_leg_must_belong_to_the_active_ims_dialog() {
    for (owner, peer) in [(ONE, TWO), (TWO, ONE)] {
        let mut r = Rig::new(peer, true);
        r.epoch = Some(EPOCH);
        r.online();
        r.owner = owner;
        let id = r.group();
        r.b.drain().for_each(drop);
        let waiting = |binding| ims::Notice {
            binding,
            serial: None,
            operation: None,
            kind: N::Voice(E::Leg {
                key: B,
                state: LegState::Waiting,
                detail: None,
            }),
        };
        let other = waiting(peer);
        assert_eq!(r.s.group_target(peer, EPOCH, &other), Err(Error::Stale));
        assert_eq!(r.s.group_target(owner, EPOCH, &other), Err(Error::Stale));
        assert!(matches!(
            r.s.observe_worker(&mut r.b, peer, r.now, EPOCH, Some(id), &other),
            Err(Error::Stale)
        ));
        unchanged(&mut r, owner, peer, id, Phase::Active);
        let own = waiting(owner);
        assert_eq!(r.s.group_target(owner, EPOCH, &own), Ok(None));
        let update =
            r.s.observe_worker(&mut r.b, owner, r.now, EPOCH, None, &own)
                .unwrap();
        let second = update.announce[0].unwrap();
        assert_ne!(second, id);
        assert_eq!(r.s.voice_lane(&r.b, second), Ok(owner));
        assert_eq!(r.state(second), Phase::Waiting);
        assert_eq!(r.s.active(&r.b), Some((owner, id)));
        assert!(r.s.list(&r.b, peer).unwrap().is_empty());
    }
}

#[test]
fn cancelled_or_retired_peer_cannot_send_a_late_busy_on_a_replacement() {
    for (owner, peer) in [(ONE, TWO), (TWO, ONE)] {
        for ims in [false, true] {
            // An unanswered call gives way instead: dial_yields.rs.
            for retired in [false, true] {
                let (mut r, id, dial) = outgoing(owner, peer, ims);
                connected(&mut r, id, dial);
                r.owner = peer;
                let update = r.send(E::Incoming(None));
                assert_eq!(update.automatic, Some(Automatic::Busy));
                let request = || Request::Automatic(Automatic::Busy);
                if retired {
                    let busy = token(r.req(request()).unwrap());
                    let reply = r.s.interrupt(peer).unwrap();
                    assert_eq!(
                        (reply.binding, reply.serial, reply.result),
                        (peer, busy.serial, Err(Error::Aborted))
                    );
                    let next = Binding {
                        generation: peer.generation + 1,
                        ..peer
                    };
                    r.b.update_line(Line {
                        owner: next,
                        state: LineState::Home,
                    })
                    .unwrap();
                    assert!(matches!(r.s.take_ims(&r.b, busy, r.now), Err(Error::Stale)));
                    assert!(r.s.interrupt(peer).is_none());
                } else {
                    let end = r.send(E::Ended("remote".into()));
                    assert!(end.intent.is_none() && end.cancel_tones.is_none());
                    assert!(matches!(r.req(request()), Err(Error::Stale)));
                }
                assert_eq!(r.state(id), Phase::Active);
                assert_eq!(r.s.voice_lane(&r.b, id), Ok(owner));
                assert_eq!(r.s.current_call(&r.b, owner), Ok(Some(id)));
                assert_eq!(r.s.active(&r.b), Some((owner, id)));
                assert!(r.b.unresolved().is_none());
            }
        }
    }
}
