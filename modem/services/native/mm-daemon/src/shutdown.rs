// SPDX-License-Identifier: GPL-2.0-or-later
//! SIGTERM ends normal dispatch. No activation, recovery, new subscription
//! or retry may run here. A clean exit is distinct from an unresolved exit.
use super::*;
use crate::{mm_wait, source::Source};

// Original IMS worker grace intervals are 65s to TERM and 12s to KILL.
// Bound the complete drain, including reaping, against CLOCK_BOOTTIME. The
// time which a call got for its end counts, too.
const LIMIT_NS: u64 = 80_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Ims { begin: bool },
    Audio,
}

#[derive(Default)]
struct Drain {
    /// When the stop was asked for, if that was before the first step.
    asked: Option<u64>,
    start: Option<u64>,
    last: u64,
    audio: bool,
    ims: bool,
}

impl Drain {
    fn tick(&mut self, now: u64) -> Result<bool> {
        let first = self.start.is_none();
        let start = *self.start.get_or_insert(now);
        let since = self.asked.map_or(start, |asked| asked.min(start));
        if now == 0 || now < self.last || now.saturating_sub(since) >= LIMIT_NS {
            return Err("unconfirmed stop deadline".into());
        }
        self.last = now;
        Ok(first)
    }

    fn advance(&mut self, now: u64, mut perform: impl FnMut(Step) -> Result<bool>) -> Result<bool> {
        let begin = self.tick(now)?;
        if !self.ims {
            self.ims = perform(Step::Ims { begin })?;
        }
        if !self.audio {
            self.audio = perform(Step::Audio)?;
        }
        Ok(self.audio && self.ims)
    }
}

fn unchanged(before: Lines, current: Lines) -> bool {
    let identity = |lines: Lines| lines.map(|r| r.map(|r| (r.owner, r.status.unlocked())));
    identity(before) == identity(current)
}

/// The time for the BYE and the end of the sound channel. An update of the
/// service must not wait for a network which does not answer.
const CALL_END_NS: u64 = 2_500_000_000;

impl Manager<'_> {
    /// Whether the stop has to wait for the end of a call over IMS, which the
    /// first question asks for. The service runs as always meanwhile.
    pub(crate) fn calls_end_first(&mut self) -> bool {
        let Ok(now) = a22x_ims_runtime::clock().map(|c| c.boot_ns) else {
            return false;
        };
        let since = match self.stop_asked {
            Some(since) => since,
            None => {
                self.stop_asked = Some(now);
                if !self.work.end_ims_calls(&mut self.backend) {
                    return false;
                }
                crate::note("the service stops, its call over IMS ends first");
                now
            }
        };
        self.work.ims_voice_pending(&self.backend) && now.saturating_sub(since) < CALL_END_NS
    }

    fn stop_sample(&self, source: &mut Source) -> Result<Lines> {
        let (current, tray) = source
            .publication()
            .map_err(|_| "stop epoch ended")?
            .split();
        if !unchanged(self.radios, current) || !self.sims.same_tray(tray) {
            return Err("stop binding changed".into());
        }
        Ok(current)
    }

    fn stop_rights(&self, source: &mut Source) -> Result<()> {
        let p = self.policy.ok_or("stop owner")?;
        if !p.operational() || !p.permit_write(self.connection, None) {
            return Err("stop permission ended".into());
        }
        self.stop_sample(source)?;
        Ok(())
    }

    /// Fatal IMS poll only. Do not enter the normal drain, reopen a
    /// transport, settle the focus marker or dispatch any further work.
    pub(super) fn finish_aborted_ringback(&mut self, source: &mut Source) {
        let Some(mut audio) = self.work.audio.take() else {
            return;
        };
        let stopped = audio.finish_aborted_ringback(|owner| {
            let line = self.backend.line(owner.slot);
            self.work.failed_ims_reaped(owner)
                && self.ims.queue().uncertain()
                && self.ims.holds(owner)
                && self.authority_binding(owner.slot) == Some(owner)
                && line.owner == owner
                && line.state.unlocked()
                && self.confirm_transport_owner().is_ok()
                && self.stop_rights(source).is_ok()
        });
        self.work.audio = Some(audio);
        if let Some(ok) = stopped {
            crate::note(if ok {
                "fatal IMS exit: local voice and ringback ended"
            } else {
                "fatal IMS exit: local ringback unresolved"
            });
        }
    }

    fn stopped(&mut self, lines: Lines) -> Result<()> {
        if let Some(data) = self.data.as_mut() {
            // NM may already be stopped. Discard only its read-only
            // background survey, keeping all ordinary retirement checks.
            if data.retire_survey().is_err() || !data.retiring_idle() {
                crate::stage("retiring-data");
                #[cfg(not(test))]
                eprintln!(
                    "a22x-modemd: data busy at stop mask={:#x}",
                    data.busy_parts()
                );
                return Err("data busy".into());
            }
        }
        self.passive(lines)?;
        if !self.work.completed.is_empty()
            || !self.work.announce.is_empty()
            || self.backend.unresolved().is_some()
            || !self.work.mms_idle()
            || self.modes.as_ref().is_some_and(|m| !m.idle())
        {
            return Err("unconfirmed stop".into());
        }
        self.work
            .io()
            .and_then(|io| io.journal_idle())
            .map_err(|_| "unconfirmed journal".into())
    }

    pub(crate) fn shutdown(
        &mut self,
        source: &mut Source,
        mut message: Option<Message>,
    ) -> Result<()> {
        let policy = self.policy.ok_or("stop owner")?;
        let mut drain = Drain {
            asked: self.stop_asked,
            ..Default::default()
        };
        loop {
            if let Some(m) = message.take() {
                policy.watch(self.connection, &m, || self.generations())?;
                if m.msg_type() == MessageType::MethodCall && !m.get_no_reply() {
                    self.send(failure("WrongState").to_message(&m))?;
                }
            }
            policy.current(self.connection)?;
            let current = self.stop_sample(source)?;
            if !policy.operational() {
                // In particular, never turn ConfirmRetirement into a request
                // for an effect after oFono has already released its name.
                return self.stopped(current);
            }
            if !self.pending.is_empty()
                || !self.work.no_foreground_call(&self.backend)
                || self.backend.unresolved().is_some()
            {
                return Err("operation in progress at shutdown".into());
            }
            let now = a22x_ims_runtime::clock().map_err(|_| "stop clock")?.boot_ns;
            if drain.advance(now, |step| {
                self.stop_rights(source)?;
                match step {
                    Step::Ims { begin } => {
                        self.ims_turn(source, |live, turn| live.shutdown(turn, begin))
                    }
                    Step::Audio => crate::audio::shutdown(&mut self.work)
                        .map_err(|_| "audio stop unresolved".into()),
                }
            })? {
                policy.current(self.connection)?;
                let lines = self.stop_sample(source)?;
                return self.stopped(lines);
            }
            let deadline = mm_wait::Deadline::after(|| {
                self.wait()
                    .clamp(Duration::from_millis(1), Duration::from_millis(20))
            })?;
            let (next, _) = mm_wait::wait(self.connection.channel(), deadline, &self.ims_fds())?;
            message = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{source::Witness, startup_tests::ready};

    #[test]
    fn shutdown_waits_for_both_sides_without_restarting_either() {
        for audio_first in [true, false] {
            let mut drain = Drain::default();
            let mut steps = Vec::new();
            for now in 1..=3 {
                let complete = drain
                    .advance(now, |step| {
                        steps.push(step);
                        Ok(now == 2 || (step == Step::Audio) == audio_first)
                    })
                    .unwrap();
                assert_eq!(complete, now > 1);
            }
            assert_eq!(
                steps,
                [
                    Step::Ims { begin: true },
                    Step::Audio,
                    if audio_first {
                        Step::Ims { begin: false }
                    } else {
                        Step::Audio
                    }
                ]
            );
        }
    }

    #[test]
    fn denial_or_expiry_cannot_grant_the_next_stop() {
        let mut drain = Drain::default();
        let result = drain.advance(1, |step| {
            assert_eq!(step, Step::Ims { begin: true });
            Err("stop refused".into())
        });
        assert!(result.is_err());
        for limit in [0, 98, 99 + LIMIT_NS, u64::MAX] {
            let mut drain = Drain::default();
            assert!(!drain.advance(99, |_| Ok(false)).unwrap());
            assert!(drain.advance(limit, |_| panic!("late operation")).is_err());
        }
        // The end of a call is part of the same time, not in front of it.
        for (waited, late) in [(CALL_END_NS, false), (CALL_END_NS + 1, true)] {
            let mut drain = Drain {
                asked: Some(1),
                ..Default::default()
            };
            assert!(!drain.advance(1 + waited, |_| Ok(false)).unwrap());
            let last = waited + LIMIT_NS - CALL_END_NS;
            assert_eq!(drain.advance(last, |_| Ok(true)).is_err(), late);
        }
    }

    #[test]
    fn teardown_distinguishes_a_new_binding_from_a_radio_change() {
        let base = ready();
        for i in 0..2 {
            let mut lines = base;
            let radio = lines[i].as_mut().unwrap();
            radio.quality = (25, true);
            radio.status = LineState::Roaming;
            assert!(unchanged(base, lines));
            lines[i].as_mut().unwrap().status = LineState::Pin;
            assert!(!unchanged(base, lines));
            lines[i] = None;
            assert!(!unchanged(base, lines));
            lines[i] = base[i];
            match &mut lines[i].as_mut().unwrap().owner {
                Witness::Primary(epoch) => *epoch += 1,
                Witness::Secondary(generation) => generation.serial += 1,
            }
            assert!(!unchanged(base, lines));
        }
    }
}
