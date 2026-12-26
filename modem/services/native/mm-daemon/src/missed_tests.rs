// SPDX-License-Identifier: GPL-2.0-or-later
//! A caller hidden by another conversation, seen from the client's bus.
//! Private bus, private datagram and synthetic frames. No device.
use super::*;
use crate::{
    startup_tests,
    transport::Configuration,
    voice_fixture::{cs, gate, ims, Event as Voice, Outcome, Request, E, N},
};
use std::{
    fs,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, PermissionsExt},
        net::UnixDatagram,
    },
};

const RING: &[u8] = &[2, 2, 3];
const ROW: &[u8] = &[
    2, 6, 2, 1, 0, 0, 9, 2, 5, 0, 4, 0x10, b'5', b'5', b'5', b'5',
];
const LEFT: &[u8] = &[2, 5, 3, 0, 0, 9, 4];
const TALK: &[u8] = &[2, 6, 2, 1, 0, 0, 7, 2, 1, 0, 0, 0];

struct Bench<'a> {
    m: Manager<'a>,
    bus: &'a startup_tests::Fixture,
    now: u64,
}

impl Bench<'_> {
    fn apply(&mut self, owner: Binding, event: Voice<'_>) {
        self.now += 1;
        let u = self
            .m
            .work
            .voice
            .observe(&mut self.m.backend, owner, self.now, event)
            .unwrap();
        let busy = u.automatic;
        self.m.work.voice_update(u).unwrap();
        if let Some(op) = busy {
            // The daemon prepares the refusal at once and hands it over.
            let serial = self.m.work.next_serial().unwrap();
            let u = self
                .m
                .work
                .voice
                .prepare(
                    &mut self.m.backend,
                    owner,
                    serial,
                    self.now,
                    Request::Automatic(op),
                )
                .unwrap();
            let Some(a22x_voice_service::Intent::Ims(t)) = u.intent else {
                panic!("expected a refusal");
            };
            let _ = self
                .m
                .work
                .voice
                .take_ims(&self.m.backend, t, self.now)
                .unwrap();
            self.apply(
                owner,
                Voice::Handoff {
                    token: t,
                    outcome: Outcome::Confirmed,
                },
            );
        }
    }
    fn frame(&mut self, owner: Binding, bytes: &[u8]) {
        let f = cs::wire::Frame::new(self.now + 1, bytes).unwrap();
        self.apply(owner, Voice::Cs(cs::Event::Frame(f)));
    }
    fn worker(&mut self, owner: Binding, kind: N) {
        let n = ims::Notice {
            binding: owner,
            serial: None,
            operation: None,
            kind,
        };
        self.apply(owner, Voice::Ims(&n));
    }
    fn calls(&self, owner: Binding) -> Vec<Id> {
        self.m
            .backend
            .objects()
            .filter(|o| o.owner == owner && matches!(o.state, State::Call(..)))
            .map(|o| o.id)
            .collect()
    }
    /// (interface or member, path of the emitting object, announced child)
    fn sent(&mut self) -> Result<Vec<(String, String)>> {
        self.m.publish()?;
        self.bus.owner.channel().flush();
        // One harmless marker ends the bounded read.
        self.bus
            .owner
            .channel()
            .send(Message::new_signal("/marker", "test.Marker", "Done")?)
            .map_err(|_| "private marker")?;
        self.bus.owner.channel().flush();
        let until = crate::mm_wait::Deadline::after(|| Duration::from_secs(3))?;
        let mut seen = vec![];
        loop {
            let (msg, _) = crate::mm_wait::wait(self.bus.observer.channel(), until, &[])?;
            let msg = msg.ok_or("private signal timeout")?;
            match msg.member().as_deref() {
                Some("Done") => return Ok(seen),
                Some(name @ ("CallAdded" | "CallDeleted")) => {
                    let child = msg.read1::<ObjectPath>().unwrap();
                    seen.push((format!("{name} {}", msg.path().unwrap()), child.to_string()));
                }
                Some("PropertiesChanged") => {
                    let (_, fields) = msg.read2::<String, dbus::arg::PropMap>()?;
                    if let Some(v) = fields.get(HELD_BY_PEER) {
                        let on = v.0.as_u64() == Some(1);
                        seen.push((
                            format!("{HELD_BY_PEER} {on}"),
                            msg.path().unwrap().to_string(),
                        ));
                    }
                    for name in [AUDIO_RATE, HD_VOICE] {
                        if let Some(v) = fields.get(name) {
                            let v = v.0.as_u64().unwrap();
                            seen.push((format!("{name} {v}"), msg.path().unwrap().to_string()));
                        }
                    }
                }
                _ => (),
            }
        }
    }
}

fn bench(check: impl Fn(&mut Bench<'_>, [Binding; 2]) -> Result<()>) -> Result<()> {
    for order in [[Slot::One, Slot::Two], [Slot::Two, Slot::One]] {
        let bus = startup_tests::Fixture::new()?;
        crate::ownership::claim(&bus.owner, &[MM], None)?;
        bus.observer.add_match_no_cb(&format!(
            "type='signal',sender='{}'",
            bus.owner.unique_name()
        ))?;
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("m{}-{n}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        let peer = UnixDatagram::bind(root.join("peer.sock"))?;
        fs::set_permissions(root.join("peer.sock"), fs::Permissions::from_mode(0o600))?;
        let mut m = Manager::new(
            &bus.owner,
            fs::metadata(&root)?.uid(),
            Some(Configuration::Datagram(&root)),
            None,
            41_333_789_012,
        )?;
        m.update(startup_tests::ready(), false)?;
        m.work.voice.set_gate(gate());
        for slot in Slot::ALL {
            let owner = m.backend.line(slot).owner;
            m.work
                .voice
                .registration(owner, true, false, false)
                .unwrap();
        }
        let owners = order.map(|slot| m.backend.line(slot).owner);
        let mut bench = Bench {
            m,
            bus: &bus,
            now: 0,
        };
        check(&mut bench, owners)?;
        drop(bench);
        // No command for either call may have reached the transport.
        peer.set_nonblocking(true)?;
        assert_eq!(
            peer.recv(&mut [0; 64]).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        drop(peer);
        fs::remove_dir_all(&root)?;
    }
    Ok(())
}

fn talking(t: &mut Bench<'_>, a: Binding) -> Result<Id> {
    t.frame(a, RING);
    t.frame(a, TALK);
    let id = t.calls(a)[0];
    assert_eq!(t.sent()?.len(), 1);
    assert_eq!(t.m.work.voice.active(&t.m.backend), Some((a, id)));
    Ok(id)
}

fn flag(t: &Bench<'_>, id: Id) -> Option<bool> {
    let view = t.m.object_view(t.m.backend.object(id).unwrap());
    let missed = view[CALL].get("A22xMissed")?;
    Some(missed.0.as_u64() == Some(1))
}

#[test]
fn a_hidden_caller_is_announced_once_as_missed_on_the_called_line() -> Result<()> {
    for worker in [false, true] {
        bench(|t, [a, b]| {
            let talk = talking(t, a)?;
            for round in 0..2 {
                if worker {
                    if round == 0 {
                        t.worker(b, N::Publish(E::Ready));
                    }
                    t.worker(b, N::Voice(E::Incoming(Some("+5555".into()))));
                    t.worker(b, N::Voice(E::Ended("busy".into())));
                } else {
                    t.frame(b, RING);
                    t.frame(b, ROW);
                    t.frame(b, RING);
                    assert!(t.sent()?.is_empty() && t.calls(b).is_empty());
                    t.frame(b, LEFT);
                }
                let signals = t.sent()?;
                let ids = t.calls(b);
                assert_eq!(ids.len(), 1, "one record for one hidden caller");
                let id = ids[0];
                let o = t.m.backend.object(id).unwrap();
                assert_eq!(o.state, State::Call(CallState::Ended, Reason::Ended));
                assert_eq!((o.owner, o.number.as_str()), (b, "+5555"));
                assert_eq!(flag(t, id), Some(true));
                assert_eq!(flag(t, talk), Some(false));
                assert_eq!(
                    signals,
                    [(
                        format!("CallAdded {}", modem(b.slot)),
                        call_path(id).to_string()
                    )]
                );
                // The conversation keeps its state, audio owner and line.
                assert_eq!(t.m.work.voice.active(&t.m.backend), Some((a, talk)));
                assert!(t.sent()?.is_empty());
                t.m.backend.delete(b, id).unwrap();
                assert_eq!(
                    t.sent()?,
                    [(
                        format!("CallDeleted {}", modem(b.slot)),
                        call_path(id).to_string()
                    )]
                );
            }
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn a_call_that_ends_before_its_announcement_is_still_missed() -> Result<()> {
    bench(|t, [a, _]| {
        t.frame(a, RING);
        t.frame(a, ROW);
        t.frame(a, LEFT);
        let signals = t.sent()?;
        let id = t.calls(a)[0];
        assert_eq!(flag(t, id), Some(true));
        assert_eq!(
            signals,
            [(
                format!("CallAdded {}", modem(a.slot)),
                call_path(id).to_string()
            )]
        );
        assert!(t.sent()?.is_empty());
        Ok(())
    })
}

#[test]
fn a_presented_or_answered_call_is_never_marked_missed() -> Result<()> {
    bench(|t, [a, _]| {
        for answered in [false, true] {
            t.frame(a, RING);
            if answered {
                // Another endpoint took it within the same turn.
                t.frame(a, TALK);
            } else {
                t.frame(a, ROW);
                assert_eq!(t.sent()?.len(), 1);
            }
            t.frame(a, &[2, 5, 3, 0, 0, if answered { 7 } else { 9 }, 4]);
            assert!(t
                .sent()?
                .iter()
                .all(|(name, _)| !name.starts_with("CallAdded")));
            let id = t.calls(a)[0];
            assert_eq!(flag(t, id), Some(false));
            t.m.backend.delete(a, id).unwrap();
            t.sent()?;
        }
        Ok(())
    })
}

/// A client can show that the other side holds the call.
#[test]
fn a_hold_by_the_peer_is_a_property_of_its_call_alone() -> Result<()> {
    bench(|t, [a, b]| {
        t.worker(a, N::Publish(E::Ready));
        t.worker(a, N::Publish(E::Registered));
        t.worker(a, N::Voice(E::Incoming(Some("+5555".into()))));
        t.worker(a, N::Voice(E::Active));
        let id = t.calls(a)[0];
        assert_eq!(t.m.work.voice.active(&t.m.backend), Some((a, id)));
        t.sent()?;
        let shown = |t: &Bench<'_>| {
            let view = t.m.object_view(t.m.backend.object(id).unwrap());
            view[CALL][HELD_BY_PEER].0.as_u64()
        };
        t.worker(b, N::Publish(E::PeerHold(true)));
        assert_eq!((shown(t), t.sent()?.len()), (Some(0), 0));
        for on in [true, false] {
            t.worker(a, N::Publish(E::PeerHold(on)));
            t.worker(a, N::Publish(E::PeerHold(on)));
            assert_eq!(shown(t), Some(u64::from(on)));
            assert_eq!(
                t.sent()?,
                [(format!("{HELD_BY_PEER} {on}"), call_path(id).to_string())]
            );
            assert_eq!(t.m.work.voice.active(&t.m.backend), Some((a, id)));
        }
        Ok(())
    })
}

/// A client learns each codec once. Without the voice helper of this phone
/// no wideband codec is shown as HD.
#[test]
fn the_codec_of_a_call_is_published_and_leaves_with_its_channel() -> Result<()> {
    use a22x_voice_service::ims::client::MediaFlow;
    bench(|t, [a, b]| {
        t.worker(a, N::Publish(E::Ready));
        t.worker(a, N::Publish(E::Registered));
        t.worker(a, N::Voice(E::Incoming(Some("+5555".into()))));
        t.worker(a, N::Voice(E::Active));
        let id = t.calls(a)[0];
        t.sent()?;
        let shown = |t: &Bench<'_>| {
            let view = t.m.object_view(t.m.backend.object(id).unwrap());
            [AUDIO_RATE, HD_VOICE].map(|name| view[CALL][name].0.as_u64())
        };
        t.worker(b, N::Publish(E::Media(MediaFlow::Running(Some(16000)))));
        assert_eq!((shown(t), t.sent()?.len()), ([Some(0), Some(0)], 0));
        for (flow, rate) in [
            (MediaFlow::Running(Some(16000)), 16000),
            (MediaFlow::Changing, 0),
            (MediaFlow::Running(Some(8000)), 8000),
            (MediaFlow::Stopped, 0),
        ] {
            t.worker(a, N::Publish(E::Media(flow)));
            t.worker(a, N::Publish(E::Media(flow)));
            t.m.work.voice.receiving(a, true);
            assert_eq!(shown(t), [Some(rate), Some(0)]);
            let signal = (format!("{AUDIO_RATE} {rate}"), call_path(id).to_string());
            assert_eq!(t.sent()?, [signal]);
        }
        Ok(())
    })
}

#[test]
fn a_caller_refused_on_the_same_line_is_missed_during_the_conversation() -> Result<()> {
    bench(|t, [a, b]| {
        let talk = talking(t, a)?;
        t.worker(a, N::Publish(E::Ready));
        for number in ["+5555", ""] {
            let caller = (!number.is_empty()).then(|| number.to_owned());
            t.worker(a, N::Publish(E::CallerRefused(caller)));
            let signals = t.sent()?;
            let ids = t.calls(a);
            assert_eq!((ids.len(), t.calls(b).len()), (2, 0));
            let id = *ids.iter().find(|id| **id != talk).unwrap();
            assert_eq!(t.m.backend.object(id).unwrap().number, number);
            assert_eq!((flag(t, id), flag(t, talk)), (Some(true), Some(false)));
            assert_eq!(
                signals,
                [(
                    format!("CallAdded {}", modem(a.slot)),
                    call_path(id).to_string()
                )]
            );
            assert_eq!(t.m.work.voice.active(&t.m.backend), Some((a, talk)));
            t.m.backend.delete(a, id).unwrap();
            t.sent()?;
        }
        Ok(())
    })
}

/// A rule of the user, seen by a client: silence while the caller waits, one
/// record without an alert, and the next caller rings as always.
#[test]
fn a_blocked_caller_is_a_record_and_never_a_ringing_call() -> Result<()> {
    use a22x_telephony::backend::screening::{Call as Verdict, Peer, Rule, Scope};
    for callback in [false, true] {
        bench(|t, [a, b]| {
            let rule = Rule {
                call: Some(Verdict::Reject),
                sms: None,
            };
            t.m.backend
                .set_incoming_rule(Scope::Global, Peer::Address("+5555"), rule)
                .unwrap();
            for owner in [a, b] {
                t.worker(owner, N::Publish(E::Ready));
                t.worker(owner, N::Publish(E::Registered));
            }
            if callback {
                t.worker(b, N::Publish(E::EmergencyCallback));
                t.sent()?;
            }
            t.worker(a, N::Voice(E::Incoming(Some("+5555".into()))));
            let signals = t.sent()?;
            let id = t.calls(a)[0];
            let added = |owner: Binding, id: Id| {
                let path = call_path(id).to_string();
                [(format!("CallAdded {}", modem(owner.slot)), path)]
            };
            assert_eq!(signals, added(a, id));
            let State::Call(phase, _) = t.m.backend.object(id).unwrap().state else {
                panic!("not a call");
            };
            if callback {
                assert_eq!(phase, CallState::Incoming);
                return Ok(());
            }
            assert_eq!((phase, flag(t, id)), (CallState::Ended, Some(false)));
            let marked = |t: &Bench<'_>, id: Id| {
                let view = t.m.object_view(t.m.backend.object(id).unwrap());
                view[CALL][BLOCKED].0.as_u64() == Some(1)
            };
            assert!(marked(t, id));
            t.worker(a, N::Voice(E::Ended("busy".into())));
            assert!(t.sent()?.is_empty() && t.calls(a).len() == 1);
            for (owner, number) in [(b, "+4444"), (a, "+4444")] {
                t.worker(owner, N::Voice(E::Incoming(Some(number.into()))));
                let next = *t.calls(owner).last().unwrap();
                assert_eq!(t.sent()?, added(owner, next));
                t.worker(owner, N::Voice(E::Ended("remote".into())));
                t.sent()?;
                assert!(!marked(t, next));
            }
            Ok(())
        })?;
    }
    Ok(())
}
