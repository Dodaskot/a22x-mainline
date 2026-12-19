use crate::{plan::Effect, Binding, Command, Error, Plan, Selection, Slot, Wait};

const VERDICT_NS: u64 = 1_500_000_000;
const DELAY_NS: u64 = 50_000_000;
const MAX_STEPS: usize = 7;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Token {
    pub serial: u64,
    pub step: u8,
}

/// Single dispatch, never a retry. The owner captures its sequence watermark
/// immediately before enqueueing, then returns that watermark in Event::Sent.
/// No Debug or Clone implementation exposes payloads to diagnostics.
#[must_use]
pub struct Intent {
    pub binding: Binding,
    pub token: Token,
    pub command: Command,
    pub data: Vec<u8>,
    pub wait: Wait,
}

impl Intent {
    /// Update the registration timestamp just before transport submission.
    /// The owner provides wall-clock milliseconds. Other operations are unchanged.
    pub fn stamp(&mut self, now_ms: u64) -> Result<(), Error> {
        if self.command == Command::Timestamp {
            let time = crate::plan::timestamp(now_ms)?;
            if self.data.len() != time.len() {
                return Err(Error::InvalidEvent);
            }
            self.data.copy_from_slice(&time);
        }
        Ok(())
    }

    pub fn message_type(&self) -> u8 {
        if self.command == Command::Status {
            5
        } else {
            3
        }
    }
}

pub enum Event<'a> {
    Sent { token: Token, before_seq: u64 },
    SendFailed(Token),
    SendUnknown(Token),
    Record { token: Token, line: &'a str },
    Tick(Token),
}

impl Event<'_> {
    fn token(&self) -> Token {
        match self {
            Self::Sent { token, .. }
            | Self::Record { token, .. }
            | Self::SendFailed(token)
            | Self::SendUnknown(token)
            | Self::Tick(token) => *token,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Verdict {
    /// Queue acknowledgement only for operations with no modem verdict.
    Queued,
    Accepted,
    Refused,
    Timeout,
    SendFailed,
    SendUnknown,
    Interrupted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Receipt {
    pub token: Token,
    pub command: Command,
    pub verdict: Verdict,
}

/// The first mandatory failure and every individual result remain visible.
/// A lenient plan can finish without a mandatory failure and still have
/// refused or timed-out steps.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Report {
    pub receipts: [Option<Receipt>; MAX_STEPS],
    pub failure: Option<Receipt>,
}

impl Report {
    pub fn results(&self) -> impl DoubleEndedIterator<Item = &Receipt> {
        self.receipts.iter().flatten()
    }

    pub fn all_ok(&self) -> bool {
        self.results()
            .all(|r| matches!(r.verdict, Verdict::Queued | Verdict::Accepted))
    }
}

#[must_use]
pub enum Update {
    Pending,
    Next(Intent),
    Complete(Report),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MediaState {
    Idle,
    Changing,
    /// None denotes the supplied defaults when SDP was absent.
    Active(Option<Selection>),
    Unconfirmed,
}

#[derive(Clone, Copy)]
enum Phase {
    Dispatch,
    Delay(u64),
    Verdict(u64),
}

struct Pending {
    plan: Plan,
    token: Token,
    command: Command,
    wait: Wait,
    required: bool,
    phase: Phase,
    report: Report,
}

impl Pending {
    fn issue(binding: Binding, mut plan: Plan, token: Token, report: Report) -> (Self, Intent) {
        // Only the fixed, nonempty plans in plan.rs are constructible.
        let step = plan.steps.next().expect("pending plan step");
        let intent = Intent {
            binding,
            token,
            command: step.command,
            data: step.data,
            wait: step.wait,
        };
        let pending = Self {
            plan,
            token,
            command: step.command,
            wait: step.wait,
            required: step.required,
            phase: Phase::Dispatch,
            report,
        };
        (pending, intent)
    }
}

/// Parse a single record provided by the owner. Never accept a stale sequence,
/// a different lane, a non-SET response or a different command.
fn match_record(line: &str, slot: Slot, cutoff: u64, command: Command) -> Option<(u64, Verdict)> {
    let line = line.trim_end_matches(['\r', '\n']);
    if line.contains(['\r', '\n']) {
        return None;
    }
    let mut fields = line.split_ascii_whitespace();
    let seq = fields.next()?;
    if !seq.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let seq = seq.parse::<u64>().ok()?;
    fields.next()?;
    let port = fields.next()?;
    let kind = fields.next()?;
    let data = fields.next()?;
    let lane = if slot == Slot::One { "ipc0" } else { "ipc1" };
    if fields.next().is_some() || seq <= cutoff || port != lane || kind != "8001/2" {
        return None;
    }
    let head = data.get(..10)?;
    if !data.len().is_multiple_of(2)
        || !data.bytes().all(|b| b.is_ascii_hexdigit())
        || head[..4].bytes().any(|b| b.is_ascii_uppercase())
        || &head[4..6] != "03"
        || u16::from_str_radix(&head[..4], 16).ok()? != command as u16
    {
        return None;
    }
    let verdict = if &head[6..] == "0080" {
        Verdict::Accepted
    } else {
        Verdict::Refused
    };
    Some((seq, verdict))
}

/// One state per immutable card generation. Serial numbers strictly increase.
/// The state never reads a clock, polls a device, sleeps, or sends anything.
pub struct State {
    binding: Binding,
    serial: u64,
    now_ns: u64,
    cutoff: u64,
    pending: Option<Pending>,
    media: MediaState,
    channel_end: Option<[u8; 47]>,
}

impl State {
    pub fn new(binding: Binding) -> Self {
        Self {
            binding,
            serial: 0,
            now_ns: 0,
            cutoff: 0,
            pending: None,
            media: MediaState::Idle,
            channel_end: None,
        }
    }

    pub fn media(&self) -> MediaState {
        self.media
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        match self.pending.as_ref()?.phase {
            Phase::Dispatch => None,
            Phase::Delay(deadline) | Phase::Verdict(deadline) => Some(deadline),
        }
    }

    fn check(&self, binding: Binding, now_ns: u64) -> Result<(), Error> {
        if self.binding != binding || binding.generation == 0 || now_ns < self.now_ns {
            Err(Error::Stale)
        } else {
            Ok(())
        }
    }

    pub fn prepare(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        mut plan: Plan,
    ) -> Result<Intent, Error> {
        self.check(binding, now_ns)?;
        if serial <= self.serial || plan.binding.is_some_and(|owner| owner != binding) {
            return Err(Error::Stale);
        }
        if self.pending.is_some() {
            return Err(Error::Busy);
        }
        self.serial = serial;
        self.now_ns = now_ns;
        match plan.effect {
            Effect::Start { end, .. } => {
                self.channel_end = Some(end);
                self.media = MediaState::Changing;
            }
            Effect::Stop { .. } => {
                if let Some(end) = self.channel_end {
                    plan.steps.as_mut_slice()[1].data.copy_from_slice(&end);
                }
                self.media = MediaState::Changing;
            }
            Effect::None => {}
        }
        let report = Report {
            receipts: [None; MAX_STEPS],
            failure: None,
        };
        let (pending, intent) = Pending::issue(binding, plan, Token { serial, step: 0 }, report);
        self.pending = Some(pending);
        Ok(intent)
    }

    pub fn observe(
        &mut self,
        binding: Binding,
        now_ns: u64,
        event: Event<'_>,
    ) -> Result<Update, Error> {
        self.check(binding, now_ns)?;
        let current = self.pending.as_mut().ok_or(Error::Stale)?;
        if current.token != event.token() {
            return Err(Error::Stale);
        }
        let verdict = match (current.phase, event) {
            (Phase::Dispatch, Event::Sent { before_seq, .. }) => {
                self.cutoff = self.cutoff.max(before_seq);
                match current.wait {
                    Wait::Immediate => Some(Verdict::Queued),
                    Wait::Delay => {
                        current.phase = Phase::Delay(now_ns.saturating_add(DELAY_NS));
                        None
                    }
                    Wait::Verdict { .. } => {
                        current.phase = Phase::Verdict(now_ns.saturating_add(VERDICT_NS));
                        None
                    }
                }
            }
            (Phase::Dispatch, Event::SendFailed(_)) => Some(Verdict::SendFailed),
            (Phase::Dispatch, Event::SendUnknown(_)) => Some(Verdict::SendUnknown),
            (Phase::Delay(deadline), Event::Tick(_)) => {
                (now_ns >= deadline).then_some(Verdict::Queued)
            }
            (Phase::Verdict(deadline), Event::Tick(_)) => {
                (now_ns >= deadline).then_some(Verdict::Timeout)
            }
            (Phase::Verdict(deadline), Event::Record { line, .. }) => {
                if now_ns >= deadline {
                    Some(Verdict::Timeout)
                } else if let Some((seq, verdict)) =
                    match_record(line, binding.slot, self.cutoff, current.command)
                {
                    self.cutoff = seq;
                    Some(verdict)
                } else {
                    None
                }
            }
            _ => return Err(Error::InvalidEvent),
        };
        self.now_ns = now_ns;
        match verdict {
            Some(result) => Ok(self.advance(result)),
            None => Ok(Update::Pending),
        }
    }

    fn advance(&mut self, verdict: Verdict) -> Update {
        let Pending {
            plan,
            token,
            command,
            required,
            mut report,
            ..
        } = self.pending.take().expect("step being observed");
        let strict_stop = matches!(plan.effect, Effect::Stop { strict: true });
        let receipt = Receipt {
            token,
            command,
            verdict,
        };
        report.receipts[usize::from(token.step)] = Some(receipt);
        let transport = matches!(verdict, Verdict::SendFailed | Verdict::SendUnknown);
        let failed = transport
            || verdict == Verdict::Interrupted
            || ((required || strict_stop)
                && matches!(verdict, Verdict::Refused | Verdict::Timeout));
        if failed {
            report.failure.get_or_insert(receipt);
        }
        if (!failed || strict_stop) && verdict != Verdict::Interrupted && plan.steps.len() > 0 {
            let next = Token {
                serial: token.serial,
                step: token.step + 1,
            };
            let (pending, intent) = Pending::issue(self.binding, plan, next, report);
            self.pending = Some(pending);
            return Update::Next(intent);
        }
        match plan.effect {
            Effect::Start { codec, .. } => {
                self.media = if report.all_ok() {
                    MediaState::Active(codec)
                } else {
                    MediaState::Unconfirmed
                };
            }
            Effect::Stop { .. } => {
                if verdict != Verdict::Interrupted && (strict_stop || !transport) {
                    self.channel_end = None;
                }
                self.media = if report.all_ok() {
                    MediaState::Idle
                } else {
                    MediaState::Unconfirmed
                };
            }
            Effect::None => {}
        }
        Update::Complete(report)
    }

    /// Abort a pending plan without dispatching any further steps. Delayed
    /// observations and a replay of the consumed serial remain stale.
    pub fn interrupt(&mut self, binding: Binding) -> Result<Option<Report>, Error> {
        self.check(binding, self.now_ns)?;
        if self.pending.is_none() {
            return Ok(None);
        }
        match self.advance(Verdict::Interrupted) {
            Update::Complete(report) => Ok(Some(report)),
            _ => unreachable!("interrupt ends the plan"),
        }
    }
}
