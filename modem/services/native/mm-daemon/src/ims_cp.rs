//! One CP reservation per MM turn. The enclosing owner retains authority
//! over the actual write. A private pipe receipt never enters this buffer.
use super::{rt, Dispatch, Error, Feed, Lane, Process, Record, Result};
use crate::{engine::ims_scheduler::Action, transport::Event, wire::ims_cp_receipt};
use a22x_n084_io::Delivery;
use rt::{
    service::dispatch::cp::{self, Command},
    NoticeKind, Operation, Output,
};

/// Only non-CP work may continue to signaling. Check both copies of the
/// operation even for a mislabeled payload, before any SIP state is created.
fn control(d: &Dispatch, process: Process, lane: &Lane) -> Result<bool> {
    let s = d.action.stamp;
    let NoticeKind::Action(Output::Cp(intent)) = &d.notice.kind else {
        if matches!(s.operation, Some(Operation::Cp { .. }))
            || matches!(d.notice.operation, Some(Operation::Cp { .. }))
        {
            return Err(Error::Protocol);
        }
        return Ok(false);
    };
    let Some(Operation::Cp { key, step }) = s.operation else {
        return Err(Error::Protocol);
    };
    // Queue::reserve checked Execute and the serial floor. Recheck the
    // current line and worker at the point of handoff. CP has its own
    // timers and may legitimately have no registration epoch yet.
    if lane.owner.generation == 0
        || lane.worker == 0
        || !process.accepts(lane.owner, lane.worker)
        || s.binding != lane.owner
        || s.worker_epoch != lane.worker
        || s.registration_epoch != process.registration
        || s.registration_epoch == Some(0)
        || (process.registered && process.registration.is_none())
        || d.action.deadline_ns.is_some()
        || d.action.mm_serial <= s.worker_epoch
        || d.action.mm_serial > i64::MAX as u64
        || s.serial
            .is_some_and(|n| n <= s.worker_epoch || n >= d.action.mm_serial)
        || d.notice.binding != s.binding
        || d.notice.serial != s.serial
        || d.notice.operation != s.operation
        || key.binding != s.binding
        || key.serial == 0
        || intent.binding != s.binding
        || intent.token.serial != key.serial
        || intent.token.step != step
    {
        return Err(Error::Stale);
    }

    // Classification only. The authorized executor checks the typed command
    // and its data at entry. Neither VoiceList nor ImsTone is a fallback.
    match intent.command {
        Command::CallList
        | Command::Channel
        | Command::Codec
        | Command::Media
        | Command::Dtmf
        | Command::Rtcp
        | Command::CallInfo
        | Command::Registration
        | Command::Network
        | Command::Timestamp
        | Command::Status
        | Command::Activity
        | Command::Access => Ok(true),
    }
}

/// Keep the direct SIP entry closed even if a caller bypasses Pending.
pub(super) fn signaling(d: Dispatch, process: Process, lane: &Lane) -> Result<Dispatch> {
    if control(&d, process, lane)? {
        return Err(Error::Unsupported);
    }
    Ok(d)
}

struct Reserved {
    action: Action,
    intent: cp::Intent,
    process: Process,
    sample: u64,
}

struct Verdict {
    action: Action,
    token: cp::Token,
    process: Process,
    sample: u64,
    command: Command,
    floor: u32,
    clip: Option<ims_cp_receipt::Clip>,
}

#[derive(Default)]
pub(super) struct Pending {
    last: Option<Action>,
    queued: Option<Reserved>,
    result: Option<Feed<'static>>,
    verdict: Option<Verdict>,
    // Own the sanitized prefix only while the returned feed borrows it.
    held: Option<ims_cp_receipt::Clip>,
    uncertain: bool,
}

/// One line for each command of a call. Names and steps, never its data.
fn tell(_what: std::fmt::Arguments<'_>) {
    #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
    eprintln!("a22x-modemd: IMS command {_what}");
}

impl Pending {
    pub(super) fn ready(&self) -> bool {
        self.result.is_some() || self.verdict.as_ref().is_some_and(|v| v.clip.is_some())
    }

    pub(super) fn idle(&self) -> bool {
        !self.uncertain && self.queued.is_none() && self.result.is_none() && self.verdict.is_none()
    }

    /// Queue::reserve already advances the global floor. Retain the last
    /// CP identity across input consumption and completion on this route.
    fn fresh(&self, action: Action, token: cp::Token) -> bool {
        let Some(last) = self.last else {
            return token.step == 0;
        };
        let old = last.stamp;
        let next = action.stamp;
        if action.mm_serial <= last.mm_serial || next.worker_epoch < old.worker_epoch {
            return false;
        }
        if next.worker_epoch != old.worker_epoch {
            return token.step == 0;
        }
        let Some(Operation::Cp { key, step }) = old.operation else {
            return false;
        };
        next.binding == old.binding
            && ((token.serial > key.serial && token.step == 0)
                || (token.serial == key.serial && step.checked_add(1) == Some(token.step)))
    }

    /// Only a non-CP dispatch is returned. None means that this buffer
    /// consumed the reservation. It promises no delivery or modem verdict.
    pub(super) fn handoff(
        &mut self,
        d: Dispatch,
        process: Process,
        lane: &Lane,
    ) -> Result<Option<Dispatch>> {
        if self.uncertain {
            return Err(Error::Aborted);
        }
        if !control(&d, process, lane)? {
            return Ok(Some(d));
        }
        if !self.idle() {
            return Err(Error::InProgress);
        }
        let sample = lane.sampled_ns.filter(|n| *n != 0).ok_or(Error::Stale)?;
        let NoticeKind::Action(Output::Cp(intent)) = d.notice.kind else {
            return Err(Error::Protocol);
        };
        if !self.fresh(d.action, intent.token) {
            return Err(Error::Stale);
        }
        self.last = Some(d.action);
        self.held = None;
        self.queued = Some(Reserved {
            action: d.action,
            intent,
            process,
            sample,
        });
        Ok(None)
    }

    fn failed(&mut self, action: Action, token: cp::Token) {
        self.result = Some(Feed::Result {
            action,
            input: rt::Input::Cp(cp::Event::SendFailed(token)),
        });
    }

    /// Per the executor contract Err proves no write was entered. It must
    /// return Unknown on any possible write without an exact disposition.
    pub(super) fn take(
        &mut self,
        process: Option<Process>,
        lane: Option<&Lane>,
        submit: impl FnOnce(u64, &mut cp::Intent) -> Result<(Delivery, u32)>,
    ) -> Result<()> {
        let Some(Reserved {
            action,
            mut intent,
            process: original,
            sample,
        }) = self.queued.take()
        else {
            return Ok(());
        };
        if self.uncertain || self.result.is_some() || self.verdict.is_some() {
            return Err(Error::Aborted);
        }
        let token = intent.token;
        if process != Some(original)
            || !lane.is_some_and(|l| {
                original.accepts(l.owner, l.worker) && l.sampled_ns == Some(sample)
            })
        {
            self.failed(action, token);
            return Ok(());
        }
        let command = intent.command;
        let wait = intent.wait;
        let (delivery, floor) = match submit(action.mm_serial, &mut intent) {
            Ok(pair) => {
                tell(format_args!("{command:?} step {} {:?}", token.step, pair.0));
                pair
            }
            Err(_e) => {
                tell(format_args!(
                    "{command:?} step {} not sent {_e:?}",
                    token.step
                ));
                self.failed(action, token);
                return Ok(());
            }
        };
        // Timestamp data may be refreshed at submission. Identity may not.
        if delivery == Delivery::Unknown
            || intent.binding != original.owner
            || intent.token != token
            || intent.command != command
            || intent.wait != wait
        {
            self.uncertain = true;
            self.result = Some(Feed::Unknown(action));
            return Ok(());
        }
        self.result = Some(Feed::Result {
            action,
            input: rt::Input::Cp(cp::Event::Sent {
                token,
                before_seq: floor.into(),
            }),
        });
        if matches!(wait, cp::Wait::Verdict { .. }) {
            self.verdict = Some(Verdict {
                action,
                token,
                process: original,
                sample,
                command,
                floor,
                clip: None,
            });
        }
        Ok(())
    }

    /// The first eligible SEC response can arrive before MM consumes Sent.
    /// A later network sample may refresh this same worker while waiting.
    pub(super) fn sec(&mut self, process: Option<Process>, lane: Option<&Lane>, event: &Event) {
        let Some(v) = &mut self.verdict else { return };
        if v.clip.is_none()
            && process == Some(v.process)
            && lane.is_some_and(|l| {
                v.process.accepts(l.owner, l.worker) && l.sampled_ns.is_some_and(|n| n >= v.sample)
            })
        {
            v.clip = ims_cp_receipt::clip(event, v.process.owner, v.command, v.floor);
        }
    }

    pub(super) fn input(&mut self) -> Option<Feed<'_>> {
        self.held = None;
        if let Some(result) = self.result.take() {
            return Some(result);
        }
        self.held = Some(self.verdict.as_mut()?.clip.take()?);
        let v = self.verdict.take()?;
        Some(Feed::Result {
            action: v.action,
            input: rt::Input::Cp(cp::Event::Record {
                token: v.token,
                line: self.held.as_ref()?.line(),
            }),
        })
    }

    /// A routine sample refresh also suspends the lane. It cannot revoke
    /// a receipt for a write already entered, or authorize another attempt.
    pub(super) fn suspend(&mut self) {
        if let Some(r) = self.queued.take() {
            self.failed(r.action, r.intent.token);
        }
    }

    pub(super) fn observe(&mut self, record: &Record) -> Result<()> {
        let Some(last) = self.last else { return Ok(()) };
        match record {
            Record::Unknown(a) if *a == last => {
                tell(format_args!("{:?} unknown", last.stamp.operation));
                self.uncertain = true
            }
            Record::Complete(c)
                if c.worker_epoch == last.stamp.worker_epoch
                    && Some(c.operation) == last.stamp.operation
                    && c.serial.is_none() => {}
            _ => return Ok(()),
        }
        self.queued = None;
        self.result = None;
        self.verdict = None;
        self.held = None;
        if self.uncertain {
            Err(Error::Aborted)
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
#[path = "ims_cp_tests.rs"]
mod tests;
