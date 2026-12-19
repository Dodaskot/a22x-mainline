// SPDX-License-Identifier: GPL-2.0-or-later
//! SIGTERM ends normal dispatch. No activation, recovery, new subscription
//! or retry may run here. A clean exit is distinct from an unresolved exit.
use super::*;
use crate::{mm_wait, source::Source};

// Original IMS worker grace intervals are 65s to TERM and 12s to KILL.
// Bound the complete drain, including reaping, against CLOCK_BOOTTIME.
const LIMIT_NS: u64 = 80_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Ims { begin: bool },
    Audio,
}

#[derive(Default)]
struct Drain {
    start: Option<u64>,
    last: u64,
    audio: bool,
    ims: bool,
}

impl Drain {
    fn tick(&mut self, now: u64) -> Result<bool> {
        let first = self.start.is_none();
        let start = *self.start.get_or_insert(now);
        if now == 0 || now < self.last || now.saturating_sub(start) >= LIMIT_NS {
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

impl Manager<'_> {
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

    fn stopped(&mut self, lines: Lines) -> Result<()> {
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
        let mut drain = Drain::default();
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
