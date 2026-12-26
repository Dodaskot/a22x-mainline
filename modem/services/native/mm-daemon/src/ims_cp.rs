//! One CP reservation per MM turn. The enclosing owner retains authority
//! over the actual write. A private pipe receipt never enters this buffer.
use super::{rt, Dispatch, Error, Feed, Lane, Process, Record, Result};
use crate::{engine::ims_scheduler::Action, transport::Event, wire::ims_cp_receipt};
use a22x_n084_io::{clock, Clock, Delivery};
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

/// An accepted start with a voice needs no packet of the other side: it may be
/// silent. All three end before the plan would, see `ims-call-out`.
const QUIET_NS: u64 = 1_200_000_000;
/// So long an outgoing call goes without its voice helper, which was there.
const MUTE_NS: u64 = 1_300_000_000;
/// The helper of an incoming call is only started by the pickup.
const VOICE_NS: u64 = 4_500_000_000;

/// The end of a sound is owed to the modem by this very client, and to no
/// registration of it. The first command of a new client is such an end, and
/// its registration begins while the modem answers. The answer was dropped
/// for that, and the next client had to begin with the same command again.
fn holds(ends: bool, before: Process, current: Option<Process>) -> bool {
    match current {
        Some(p) if ends => p.owner == before.owner && p.worker == before.worker,
        current => current == Some(before),
    }
}

/// What is known of the start of a sound besides its first packet.
#[derive(Default)]
struct Start {
    /// The modem has accepted it, in a row of the other port.
    accepted: bool,
    since: Option<u64>,
    /// The voice helper is there without a break since then.
    voice: Option<u64>,
}

struct Verdict {
    receive: bool,
    start: Start,
    pickup: bool,
    /// The end of a sound, see `holds`.
    ends: bool,
    action: Action,
    token: cp::Token,
    process: Process,
    sample: u64,
    command: Command,
    floor: u32,
    clip: Option<ims_cp_receipt::Clip>,
    invalid: Option<Seen>,
}

// Observations only. No duration or scan result below grants a verdict,
// resets a timer or feeds a second copy of an event to the driver.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
enum Seen {
    #[default]
    None,
    Process,
    Lane,
    Sample,
    Config,
    Buffered,
    Presented,
}

impl Verdict {
    /// Name the first changed ownership field without exposing identifiers.
    /// Full Process equality still governs all receipt decisions.
    fn changed(&self, current: Option<Process>) -> &'static str {
        let Some(p) = current else { return "absent" };
        let before = self.process;
        if p.owner != before.owner {
            "owner"
        } else if p.worker != before.worker {
            "worker"
        } else if p.phase != before.phase {
            "phase"
        } else if p.ready != before.ready {
            "ready"
        } else if p.registration != before.registration {
            match (before.registration, p.registration) {
                (None, Some(_)) => "epoch-open",
                (Some(_), None) => "epoch-end",
                _ => "epoch-change",
            }
        } else if p.registered != before.registered {
            "registered"
        } else {
            "same"
        }
    }

    fn status(&self, process: Option<Process>, lane: Option<&Lane>) -> Seen {
        if let Some(previous) = self.invalid {
            previous
        } else if !holds(self.ends, self.process, process) {
            Seen::Process
        } else if !lane.is_some_and(|l| self.process.accepts(l.owner, l.worker)) {
            Seen::Lane
        } else if !lane.is_some_and(|l| l.sampled_ns.is_some_and(|n| n >= self.sample)) {
            Seen::Sample
        } else if !self.ends
            && !lane.is_some_and(|l| l.witness.is_some() && l.line.sent().is_some())
        {
            Seen::Config
        } else {
            Seen::Buffered
        }
    }
}

#[derive(Default)]
struct Evidence {
    command: Option<Command>,
    written: Option<Clock>,
    sent_ms: Option<u64>,
    last_scan_ms: Option<u64>,
    complete: u32,
    incomplete: u32,
    queued: u32,
    advanced: bool,
    peer: bool,
    seen: Seen,
    seen_ms: Option<u64>,
    lag_ms: Option<u64>,
}

impl Evidence {
    fn elapsed(&self, now: Option<Clock>) -> Option<u64> {
        Some(now?.boot_ns.checked_sub(self.written?.boot_ns)? / 1_000_000)
    }

    // n111 sec_note records the low 32 bits of monotonic milliseconds.
    // MM admission is on boottime, which includes sleep. Never subtract
    // either timestamp from the other or use this lag for acceptance.
    fn lag(now: Clock, stamp_ms: u32) -> Option<u64> {
        let ms = now.monotonic_ns / 1_000_000;
        let delta = (ms as u32).wrapping_sub(stamp_ms);
        (delta <= i32::MAX as u32 && u64::from(delta) <= ms).then_some(u64::from(delta))
    }

    fn observe(&mut self, seen: Seen, stamp: u32, at: Option<Clock>) {
        self.seen = seen;
        self.seen_ms = self.elapsed(at);
        self.lag_ms = at.and_then(|now| Self::lag(now, stamp));
    }
}

#[derive(Default)]
pub(super) struct Pending {
    last: Option<Action>,
    queued: Option<Reserved>,
    result: Option<Feed<'static>>,
    verdict: Option<Verdict>,
    // Own the sanitized prefix only while the returned feed borrows it.
    held: Option<ims_cp_receipt::Clip>,
    evidence: Evidence,
    uncertain: bool,
    /// The steps of this lane are carried out here and not by a modem.
    local: bool,
}

/// One line for each command of a call. Names and steps, never its data.
fn tell(_what: std::fmt::Arguments<'_>) {
    #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
    eprintln!("a22x-modemd: IMS command {_what}");
}

impl Pending {
    pub(super) fn has_reservation(&self) -> bool {
        self.queued.is_some()
    }

    /// Only between a validated write and presentation of its Sent event.
    /// This does not consume, synthesize or extend a modem verdict.
    pub(super) fn written_pickup(&self) -> Option<Process> {
        let v = self.verdict.as_ref()?;
        (v.receive
            && v.token.step == 0
            && v.invalid.is_none()
            && !self.uncertain
            && matches!(self.result.as_ref(), Some(Feed::Result {
                action, input: rt::Input::Cp(cp::Event::Sent {token,..}),
            }) if *action == v.action && *token == v.token))
        .then_some(v.process)
    }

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
        self.evidence = Evidence::default();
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
        let slot = original.owner.slot.number();
        if !holds(intent.closes, original, process)
            || !lane.is_some_and(|l| {
                original.accepts(l.owner, l.worker) && l.sampled_ns == Some(sample)
            })
        {
            tell(format_args!(
                "SIM{slot} {:?} changed before dispatch",
                intent.command
            ));
            self.failed(action, token);
            return Ok(());
        }
        let command = intent.command;
        self.evidence.command = Some(command);
        let wait = intent.wait;
        let (delivery, floor) = match submit(action.mm_serial, &mut intent) {
            Ok(pair) => {
                tell(format_args!(
                    "SIM{slot} {command:?} step {} {:?}",
                    token.step, pair.0
                ));
                pair
            }
            Err(_e) => {
                tell(format_args!(
                    "SIM{slot} {command:?} step {} not sent {_e:?}",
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
            self.evidence.written = clock().ok();
            self.verdict = Some(Verdict {
                receive: intent.awaits_first_rtp(),
                start: Start::default(),
                pickup: intent.is_pickup(),
                ends: intent.closes,
                action,
                token,
                process: original,
                sample,
                command,
                floor,
                clip: None,
                invalid: None,
            });
        }
        Ok(())
    }

    pub(super) fn carried_out_here(&mut self, here: bool) {
        self.local = here;
    }

    /// The answer to the step which was just carried out without the modem.
    pub(super) fn settle(&mut self, done: bool) {
        let Some(v) = &mut self.verdict else { return };
        if v.clip.is_none() {
            v.clip = ims_cp_receipt::Clip::own(v.process.owner, v.command, v.floor, done);
        }
    }

    /// The modem answers the start of a sound on the port of the other SIM,
    /// whichever that is, and its first packet says the rest. On 25.12.2026
    /// it had accepted one without a voice helper, so no packet came, and the
    /// client was given up for a modem which had answered. No other sound is
    /// open or asked for at this time, so the row belongs to this start.
    /// Without any answer nothing is known, and the plan runs out of time.
    pub(super) fn settle_start(&mut self, voice: bool, now_ns: u64) {
        let Some(v) = &mut self.verdict else { return };
        if !v.receive || !v.start.accepted || v.clip.is_some() {
            return;
        }
        let since = *v.start.since.get_or_insert(now_ns);
        v.start.voice = voice.then(|| v.start.voice.unwrap_or(now_ns));
        let long = |from: u64, limit| now_ns.saturating_sub(from) >= limit;
        let heard = v.start.voice.is_some_and(|from| long(from, QUIET_NS));
        let limit = if v.pickup { VOICE_NS } else { MUTE_NS };
        if !heard && !long(since, limit) {
            return;
        }
        tell(format_args!(
            "SIM{} Media accepted without a packet, {}",
            v.process.owner.slot.number(),
            if heard {
                "goes on"
            } else {
                "and without a voice"
            }
        ));
        v.clip = ims_cp_receipt::Clip::own(v.process.owner, v.command, v.floor, heard);
    }

    /// A step waits for its answer.
    pub(super) fn waits(&self) -> bool {
        self.verdict.as_ref().is_some_and(|v| v.clip.is_none())
    }

    pub(super) fn scan(&mut self, scan: ims_cp_receipt::Scan) {
        use ims_cp_receipt::Scan::*;
        let Some(v) = &self.verdict else { return };
        let e = &mut self.evidence;
        match scan {
            Queued => e.queued = e.queued.saturating_add(1),
            Incomplete => e.incomplete = e.incomplete.saturating_add(1),
            Complete(head) => {
                e.complete = e.complete.saturating_add(1);
                e.advanced |= head > v.floor;
                e.last_scan_ms = e.elapsed(clock().ok());
            }
        }
    }

    /// The first eligible SEC response can arrive before MM consumes Sent.
    /// A later network sample may refresh this same worker while waiting.
    pub(super) fn sec(&mut self, process: Option<Process>, lane: Option<&Lane>, event: &Event) {
        if self.local {
            return;
        }
        let Some(v) = &mut self.verdict else { return };
        if v.clip.as_ref().is_some_and(|c| !c.is_first_rtp()) {
            return;
        }
        let seen = v.status(process, lane);
        if event.owner.slot != v.process.owner.slot {
            // The same command on the other port is never an answer here. Only
            // a start goes without one for long, see `settle_start`.
            let seen = ims_cp_receipt::clip(event, event.owner, v.command, v.floor);
            self.evidence.peer |= seen.is_some();
            v.start.accepted |= v.receive && seen.is_some_and(|c| c.refused().is_none());
        } else if seen == Seen::Buffered {
            // Explicit verdicts in the batch (including refusal) have priority
            // over a receive event. Nothing on the other line grants either.
            let evidence = ims_cp_receipt::clip(event, v.process.owner, v.command, v.floor)
                .or_else(|| {
                    if v.receive && v.clip.is_none() {
                        ims_cp_receipt::received(event, v.process.owner, v.floor)
                    } else {
                        None
                    }
                });
            if let Some(clip) = evidence {
                self.evidence.observe(seen, event.stamp_ms, clock().ok());
                v.clip = Some(clip);
            }
        } else if ims_cp_receipt::matching(event, v.process.owner, v.command, v.floor).is_some() {
            self.evidence.observe(seen, event.stamp_ms, clock().ok());
        }
    }

    // A worker or published network change cannot be undone by receiving
    // the old snapshot again. Keep the original deadline and marker. Even
    // a second matching row cannot replace the invalidated first receipt.
    fn invalidate(&mut self, reason: Seen) {
        if self.local {
            // No older answer can be mistaken for this one, and without one
            // the step would count as lost.
            return;
        }
        let Some(v) = &mut self.verdict else { return };
        v.invalid.get_or_insert(reason);
        if v.clip.take().is_some() {
            self.evidence.seen = reason;
        }
    }

    pub(super) fn reconfigured(&mut self) {
        if self.verdict.as_ref().is_some_and(|v| v.ends) {
            return;
        }
        self.invalidate(Seen::Config);
    }

    pub(super) fn advanced(&mut self, process: Option<Process>) {
        if let Some(v) = (self.verdict.as_ref()).filter(|v| !holds(v.ends, v.process, process)) {
            if v.invalid.is_none() && !self.local {
                tell(format_args!(
                    "SIM{} {:?} process changed={}",
                    v.process.owner.slot.number(),
                    v.command,
                    v.changed(process)
                ));
            }
            self.invalidate(Seen::Process);
        }
    }

    pub(super) fn input_for(
        &mut self,
        process: Option<Process>,
        lane: Option<&Lane>,
    ) -> Option<Feed<'_>> {
        // SEC is observed before the scheduler advances both routes. Recheck
        // before consuming the buffered Record. Sent still belongs to the
        // original action and must be presented exactly once.
        if let Some(v) = self.verdict.as_ref().filter(|v| v.clip.is_some()) {
            let status = v.status(process, lane);
            if status != Seen::Buffered {
                self.invalidate(status);
            }
        }
        self.input()
    }

    fn input(&mut self) -> Option<Feed<'_>> {
        self.held = None;
        if let Some(result) = self.result.take() {
            if self.verdict.is_some() {
                self.evidence.sent_ms = self.evidence.elapsed(clock().ok());
            }
            return Some(result);
        }
        self.held = Some(self.verdict.as_mut()?.clip.take()?);
        let v = self.verdict.take()?;
        self.evidence.seen = Seen::Presented;
        if self.held.as_ref()?.is_first_rtp() {
            tell(format_args!(
                "SIM{} Media first RTP",
                v.process.owner.slot.number()
            ));
        } else {
            let refused = self.held.as_ref()?.refused();
            tell(format_args!(
                "SIM{} {:?} {}",
                v.process.owner.slot.number(),
                v.command,
                match refused {
                    None => "receipt".into(),
                    Some(code) => format!("refused {code:04x}"),
                }
            ));
        }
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
            tell(format_args!(
                "SIM{} {:?} suspended before dispatch",
                r.process.owner.slot.number(),
                r.intent.command
            ));
            self.failed(r.action, r.intent.token);
        }
    }

    pub(super) fn observe(&mut self, record: &Record) -> Result<()> {
        let Some(last) = self.last else { return Ok(()) };
        match record {
            Record::Unknown(a) if *a == last => {
                let e = &self.evidence;
                let step = match last.stamp.operation {
                    Some(Operation::Cp { step, .. }) => Some(step),
                    _ => None,
                };
                tell(format_args!(
                    "SIM{} command={:?} step={:?} unknown elapsed_ms={:?} sent_ms={:?} scans={} incomplete={} queued={} advanced={} last_scan_ms={:?} peer_same_command={} candidate={:?} candidate_ms={:?} mono_lag_ms={:?}",
                    last.stamp.binding.slot.number(), e.command, step, e.elapsed(clock().ok()), e.sent_ms, e.complete,
                    e.incomplete, e.queued, e.advanced, e.last_scan_ms, e.peer, e.seen, e.seen_ms, e.lag_ms
                ));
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
