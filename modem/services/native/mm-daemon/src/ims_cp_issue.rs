//! The scheduler transfers an action, never a permission to write later.
//! Consume it in the same MM turn with a fresh card, network and owner check.
use super::{air, media, Error, Lane, Network, Ports, Process, Result, Routes, Sample, ACTIVE_NS};
use crate::service::ims_live::{now, peer_slot, Check, Running, Turn};
use crate::service::Work;
use a22x_ims_runtime::service::dispatch::cp;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Need {
    Line,
    Registration,
    Media,
    /// The end of a sound channel. It only needs the card which had the call.
    /// Neither a registration nor a network can be asked for it: both may
    /// have gone with the call, and the modem still has the channel.
    End,
}

fn need(intent: &cp::Intent) -> Need {
    use cp::Command::*;
    if intent.closes {
        return Need::End;
    }
    match (intent.command, intent.data.as_slice()) {
        (Registration, [0, 0, 0, 0, 6, 32 | 2])
        | (Network, [1, 0])
        | (Access, [1, 255, 4])
        | (Status, [1 | 2])
        | (Activity, [0])
        | (Timestamp, _) => Need::Line,
        (Registration, _) | (Access, _) => Need::Registration,
        _ => Need::Media,
    }
}

/// The start of a sound which waits for the voice helper of its call. On
/// 25.12.2026 two of them had died, and the modem never answered the start.
/// An incoming call is different: its helper is only started by the written
/// pickup, see `Service::prepare_receive`, and waits for nothing here.
pub(super) fn voiceless(intent: &cp::Intent, ready: bool) -> bool {
    !ready && intent.sound.as_ref().is_some_and(|s| !s.incoming)
}

pub(super) fn ends_sound(intent: &cp::Intent) -> bool {
    intent.command == cp::Command::Media && intent.data.first() == Some(&2)
}

/// A pause between the end of a session and its next start. The one time that
/// both came within 0.2 s, on 24.12.2026, the modem never answered the start
/// and ended with an exception. That this was the reason is not proven.
const PAUSE_NS: u64 = 500_000_000;

pub(super) fn too_soon(intent: &cp::Intent, stopped: Option<u64>, now_ns: u64) -> bool {
    intent.command == cp::Command::Media
        && !intent.closes
        && !ends_sound(intent)
        && stopped.is_some_and(|at| now_ns.saturating_sub(at) < PAUSE_NS)
}

/// A turn can dispatch the peer's next command after its codec response.
/// The previous sample can expire while waiting. A matching read covers
/// this send alone and never renews the cached lane or the IMS grant.
fn control_window(
    lane: &Lane,
    required: Need,
    at: u64,
    read: impl FnOnce() -> Result<Sample>,
) -> Result<(u64, Option<Network>)> {
    let previous = lane
        .sampled_ns
        .filter(|&when| when != 0 && when <= at)
        .ok_or(Error::Stale)?;
    if required == Need::End {
        // Its line is confirmed right in front of the write.
        return Ok((at.checked_add(ACTIVE_NS).ok_or(Error::Stale)?, None));
    }
    if required != Need::Media {
        let end = previous
            .checked_add(ACTIVE_NS)
            .filter(|&end| at < end)
            .ok_or(Error::Stale)?;
        return Ok((end, lane.network(at)));
    }

    let end = at.checked_add(ACTIVE_NS).ok_or(Error::Stale)?;
    let witness = lane.witness.as_ref().ok_or(Error::Stale)?;
    let current = read()?;
    if current.owner() != lane.owner || !witness.unchanged_for_idle(&current) {
        return Err(Error::Stale);
    }
    let network = lane.line.sent().filter(|n| n.lte && n.session.is_some());
    Ok((end, network))
}

/// A command which took longer than this names its steps in the journal.
const SLOW_NS: u64 = 60_000_000;

fn slow(slot: a22x_ims_runtime::Slot, intent: &cp::Intent, at: u64, steps: [u64; 3], done: u64) {
    #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
    {
        let ms = |from: u64, to: u64| to.saturating_sub(from) / 1_000_000;
        eprintln!(
            "a22x-modemd: IMS command SIM{} {:?} step {} slow: look={}ms record={}ms check={}ms write={}ms",
            slot.number(),
            intent.command,
            intent.token.step,
            ms(at, steps[0]),
            ms(steps[0], steps[1]),
            ms(steps[1], steps[2]),
            ms(steps[2], done)
        );
    }
    #[cfg(any(not(feature = "service"), feature = "guest", test))]
    let _ = (slot, intent, at, steps, done);
}

/// The line was read again right in front of the write, behind the record.
/// So the time of the command begins there. The disk had taken all of it on
/// 24.12.2026, and the end of a call never reached the modem.
fn command_end(first: u64, until: u64, [from, read]: [u64; 2]) -> Result<u64> {
    let end = from
        .checked_add(ACTIVE_NS)
        .ok_or(Error::Stale)?
        .max(first)
        .min(until);
    if read >= end {
        return Err(Error::Timeout);
    }
    Ok(end)
}

fn proof(need: Need, current: Process, granted: bool, installed: bool, usable: bool) -> bool {
    if !current.accepts(current.owner, current.worker) || current.worker == 0 {
        return false;
    }
    match need {
        Need::Line | Need::End => true,
        Need::Registration => granted,
        Need::Media => granted && installed && usable && current.registered,
    }
}

impl Routes {
    pub(in crate::service::ims_live) fn sec_scan(
        &mut self,
        scan: crate::wire::ims_cp_receipt::Scan,
    ) {
        self.control.scan(scan);
    }

    pub(in crate::service::ims_live) fn sec(&mut self, event: &crate::transport::Event) {
        if !self.failed {
            self.control.sec(self.current, self.lane.as_ref(), event);
        }
    }

    pub(in crate::service::ims_live) fn submit_control(
        &mut self,
        turn: &mut Turn<'_>,
        ports: &mut Ports,
        running: Option<&Running>,
    ) -> Result<()> {
        if self.failed {
            return Ok(());
        }
        if !self.claims.idle() {
            self.claims.flush(turn.work.io()?)?;
        }
        let current = self.current;
        let lane = self.lane.as_ref();
        if let Some(air) = lane.and_then(|l| l.air.clone()) {
            return self.perform(&air);
        }
        let voiced = |work: &Work, owner| {
            let audio = work.audio.as_ref();
            audio.is_none_or(|a| a.speech_ready(owner))
        };
        if let Some(p) = current.filter(|_| self.control.waits()) {
            self.control
                .settle_start(voiced(turn.work, p.owner), now()?);
        }
        let mut pickup = None;
        let mut stopped = self.stopped;
        self.control.take(current, lane, |serial, intent| {
            // Only stage names and command classes. Never log the payload
            // of a call list or any value read from the subscription.
            let _slot = intent.binding.slot.number();
            let _command = intent.command;
            let blocked = |_stage: &'static str| {
                #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
                eprintln!("a22x-modemd: IMS command SIM{_slot} {_command:?} denied {_stage}");
            };
            let p = current.ok_or(Error::Stale)?;
            let l = lane.ok_or(Error::Stale)?;
            let r = running.ok_or(Error::Stale)?;
            if p.owner != intent.binding
                || !p.accepts(l.owner, l.worker)
                || !r.current(p, turn.selection())
                || turn.work.ims_process_for(p.owner.slot)? != Some(p)
                || turn.scheduler.fault()
                || !turn.scheduler.journal().idle()
                || !turn.policy.permit_write(turn.bus, None)
            {
                blocked("authority");
                return Err(Error::Stale);
            }
            let witness = l.witness.as_ref().ok_or(Error::Stale)?;
            let check = Check {
                policy: turn.policy,
                bus: turn.bus,
                source: turn.source,
                lines: turn.lines,
                prefs: r.selection.prefs,
                air: None,
            };
            let required = need(intent);
            // No sound on top of the rest of another call, on neither SIM.
            let opens = matches!(intent.command, cp::Command::CallInfo | cp::Command::Media);
            let peer = peer_slot(p.owner.slot);
            if opens && !intent.closes && turn.work.sound_keeps_out(turn.b, peer) {
                blocked("other sound");
                return Err(Error::InProgress);
            }
            if voiceless(intent, voiced(turn.work, p.owner)) {
                blocked("no speech yet");
                return Err(Error::InProgress);
            }
            let at = now()?;
            if too_soon(intent, stopped, at) {
                blocked("just stopped");
                return Err(Error::InProgress);
            }
            let mut observed = false;
            let (first, network) = control_window(l, required, at, || {
                let current = check.read(p.owner)?;
                observed = true;
                Ok(current)
            })
            .inspect_err(|_| blocked(if observed { "changed" } else { "observation" }))?;
            #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
            if required == Need::Media && l.sampled_ns.is_some_and(|t| at - t >= ACTIVE_NS) {
                eprintln!(
                    "a22x-modemd: IMS command SIM{} {:?} step {} sample rechecked",
                    p.owner.slot.number(),
                    intent.command,
                    intent.token.step
                );
            }
            let mut granted = false;
            let mut usable = false;
            let mut until = u64::MAX;
            if matches!(required, Need::Registration | Need::Media) {
                let grant = self.grant.ok_or(Error::Rejected)?;
                let owner = grant.scope.binding;
                let epoch = grant.scope.registration_epoch;
                let session = network.and_then(|n| n.session).ok_or_else(|| {
                    blocked("session");
                    Error::Stale
                })?;
                if owner != p.owner
                    || grant.scope.worker_epoch != p.worker
                    || epoch == 0
                    || p.registration != Some(epoch)
                    || grant.until <= at
                {
                    blocked("grant");
                    return Err(Error::Stale);
                }
                granted = self
                    .wire
                    .with(|active| Ok(grant.current(active, session, at)))?
                    == Some(true);
                until = grant.until;
                ports.advance(at)?;
                usable = ports.usable(owner, epoch);
            }
            if !proof(
                required,
                p,
                granted,
                self.voice == media::Installation::Installed,
                usable,
            ) {
                return Err(Error::Rejected);
            }
            let incoming = required == Need::Media && intent.is_pickup();
            let mut steps = [now()?; 3];
            let sent = self
                .claims
                .submit(turn.work.io()?, p.worker, serial, intent, |io| {
                    steps[1] = now()?;
                    if required == Need::End {
                        check.confirm_card(io, p.owner)
                    } else {
                        witness.confirm(&check, io, p.owner)
                    }
                    .inspect_err(|_| blocked("witness"))?;
                    steps[2] = now()?;
                    command_end(first, until, [steps[1], steps[2]])
                })
                .inspect_err(|_| blocked("submit"));
            let done = now()?;
            if done.saturating_sub(at) >= SLOW_NS {
                slow(p.owner.slot, intent, at, steps, done);
            }
            let sent = sent?;
            if ends_sound(intent) {
                stopped = Some(done);
            }
            if incoming && sent.0 == a22x_n084_io::Delivery::Written {
                pickup = Some((p, at));
            }
            Ok(sent)
        })?;
        self.stopped = stopped;
        if let Some((p, at)) = pickup.filter(|(p, _)| self.control.written_pickup() == Some(*p)) {
            let _prepared = turn
                .work
                .voice
                .prepare_receive(turn.b, p.owner, p.worker, at);
            #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
            eprintln!(
                "a22x-modemd: IMS command receive SIM{} staged={_prepared}",
                p.owner.slot.number()
            );
        }
        Ok(())
    }
}

impl Routes {
    /// The same step for a line over Wi-Fi. Nothing is written to the modem,
    /// so none of its journals and grants are asked: the plan came from the
    /// worker of this line, and its lane is checked by take().
    pub(super) fn perform(&mut self, air: &air::Shared) -> Result<()> {
        let mut answer = None;
        self.control
            .take(self.current, self.lane.as_ref(), |_, intent| {
                let mut air = air.borrow_mut();
                answer = Some(air.perform(intent));
                Ok((a22x_n084_io::Delivery::Written, air.step()))
            })?;
        match answer {
            Some(air::Answer::Now(done)) => self.control.settle(done),
            _ if self.control.waits() => {
                // The plan has its own limit for a start without an answer.
                if let Some(done) = air.borrow_mut().verdict.take() {
                    self.control.settle(done);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a22x_ims_runtime::{Binding, Phase, Slot};

    #[test]
    fn a_slow_codec_receipt_needs_a_new_unchanged_media_sample() {
        use crate::engine::ims_signaling::fixture_line;
        use a22x_ims_runtime as rt;
        for slot in Slot::ALL {
            let owner = Binding {
                slot,
                generation: 3,
            };
            let mut routes = Routes::default();
            routes.attach(fixture_line(owner), 7).unwrap();
            let read = || Ok(Sample::fixture(owner, 2, 0));
            routes
                .observe(read().unwrap(), 7, "00101", 1, |_| {
                    Ok(Some(rt::Receipt {
                        key: rt::Key {
                            binding: owner,
                            serial: 1,
                        },
                        serial: Some(8),
                        delivery: rt::Delivery::Written,
                    }))
                })
                .unwrap();
            let lane = routes.lane.as_ref().unwrap();
            for now in [1 + ACTIVE_NS, 1 + ACTIVE_NS + 2_000_000] {
                assert!(lane.network(now).is_none());
                let (until, network) = control_window(lane, Need::Media, now, read).unwrap();
                assert_eq!(until, now + ACTIVE_NS);
                assert!(network.unwrap().session.is_some());
                assert!(lane.network(now).is_none());
                assert_eq!(lane.sampled_ns, Some(1));
                // The end of a channel does not even look at the network.
                let end = control_window(lane, Need::End, now, || panic!());
                assert_eq!(end.map(|(until, _)| until), Ok(now + ACTIVE_NS));
                for kind in [Need::Line, Need::Registration] {
                    assert!(control_window(lane, kind, now, || panic!()).is_err());
                }
                assert!(control_window(lane, Need::Media, now, || Err(Error::Stale)).is_err());
                assert!(
                    control_window(lane, Need::Media, now, || Ok(Sample::fixture(owner, 4, 0)))
                        .is_err()
                );
                let changed = Binding {
                    generation: 4,
                    ..owner
                };
                assert!(
                    control_window(lane, Need::Media, now, || Ok(Sample::fixture(
                        changed, 2, 0
                    )))
                    .is_err()
                );
            }
            assert!(control_window(lane, Need::Media, 0, || panic!()).is_err());
            assert!(control_window(lane, Need::Media, u64::MAX, read).is_err());
        }
    }

    /// Steps of 24.12.2026: the look, 150 ms on the disk, then the check.
    #[test]
    fn the_time_of_a_command_begins_behind_its_record() {
        const MS: u64 = 1_000_000;
        let at = 1000 * MS;
        for disk in [0, 100, 150, 400, 1000, 5000] {
            let from = at + disk * MS;
            let end = command_end(at + ACTIVE_NS, u64::MAX, [from, from + 3 * MS]);
            assert_eq!(end, Ok(from + ACTIVE_NS), "{disk}");
            // The check itself has the same limit as before.
            let slow = command_end(at + ACTIVE_NS, u64::MAX, [from, from + ACTIVE_NS]);
            assert_eq!(slow, Err(Error::Timeout));
            // Nothing outlives the grant.
            let late = command_end(at + ACTIVE_NS, at, [from, from + MS]);
            assert_eq!(late, Err(Error::Timeout));
        }
        assert!(command_end(1, u64::MAX, [u64::MAX, 1]).is_err());
    }

    /// Its registration, network and client side may be gone with the call.
    #[test]
    fn the_end_of_a_channel_needs_only_its_card() {
        for slot in Slot::ALL {
            let owner = Binding {
                slot,
                generation: 1,
            };
            let mut state = cp::State::new(owner);
            state.inherit(state.channel().started());
            let plan = state.settle().unwrap();
            let intent = state.prepare(owner, 1, 1, plan).unwrap();
            assert!(need(&intent) == Need::End);
            let p = Process {
                owner,
                worker: 7,
                phase: Phase::Running,
                ready: true,
                registered: false,
                registration: None,
            };
            assert!(proof(Need::End, p, false, false, false));
            assert!(!proof(Need::Media, p, false, false, false));
        }
    }

    #[test]
    fn registration_and_media_require_independent_proof() {
        for slot in Slot::ALL {
            for bits in 0..32 {
                let flag = |n: u8| (bits as u8) & (1 << n) != 0;
                let p = Process {
                    owner: Binding {
                        slot,
                        generation: 1,
                    },
                    worker: 7,
                    phase: Phase::Running,
                    ready: flag(0),
                    registered: flag(1),
                    registration: Some(3),
                };
                let accept = |n| proof(n, p, flag(2), flag(3), flag(4));
                assert_eq!(accept(Need::Line), flag(0));
                assert_eq!(accept(Need::Registration), flag(0) && flag(2));
                assert_eq!(accept(Need::Media), bits == 31);
            }
        }
    }

    #[test]
    fn no_profile_can_be_claimed_from_an_application_status() {
        use cp::Command::*;
        let mut i = cp::Intent {
            outgoing_start: None,
            closes: false,
            sound: None,
            binding: Binding {
                slot: Slot::Two,
                generation: 2,
            },
            token: cp::Token {
                serial: 12,
                step: 0,
            },
            command: Registration,
            wait: cp::Wait::Verdict { quick: false },
            data: vec![0, 0, 0, 0, 6, 32],
        };
        assert!(need(&i) == Need::Line);
        i.data = vec![1, 3, 0, 0, 6, 0];
        assert!(need(&i) == Need::Registration);
        for op in [
            CallList, Codec, Rtcp, CallInfo, Dtmf, Media, Channel, Activity,
        ] {
            i.command = op;
            assert!(need(&i) == Need::Media);
        }
    }
}
