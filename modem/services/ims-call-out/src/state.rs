use crate::{
    plan::{Effect, Step},
    sound::Sound,
    Binding, Command, Error, Plan, Selection, Slot, Wait,
};

const VERDICT_NS: u64 = 1_500_000_000;
/// The same for the first packet of an answered call. It needs the speech
/// channel, whose helper is started by this very command and can wait for
/// seconds behind the end of another call.
const PICKUP_NS: u64 = 5_000_000_000;
const DELAY_NS: u64 = 50_000_000;
/// The seven of a start, behind the five which end a channel already running
/// and prepare the next one.
pub const MAX_STEPS: usize = 12;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Token {
    pub serial: u64,
    pub step: u8,
}

/// Evidence for the last step of a single outgoing start. Only the plan
/// executor can create it, after six positive responses in this transaction.
pub struct OutgoingStart {
    binding: Binding,
    token: Token,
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
    pub outgoing_start: Option<OutgoingStart>,
    /// Takes sound away from the modem and starts none. It needs neither a
    /// registration nor a network, and it must not wait for either.
    pub closes: bool,
    /// With the step which starts the sound, for an executor which is not
    /// the modem. The commands of the modem already have all of it.
    pub sound: Option<Box<Sound>>,
}

impl Intent {
    /// Either the separate incoming activation or the configured final
    /// outgoing step. Never use a peer's response as a command receipt.
    pub fn awaits_first_rtp(&self) -> bool {
        self.command == Command::Media
            && match &self.outgoing_start {
                None => self.token.step == 0,
                Some(start) => self.binding == start.binding && self.token == start.token,
            }
            && self.data == [1, crate::profile::session(self.binding.slot), 3, 1]
            && matches!(self.wait, Wait::Verdict { quick: false })
    }

    /// Outgoing calls already own the speech path while dialling.
    pub fn is_pickup(&self) -> bool {
        self.outgoing_start.is_none() && self.token.step == 0 && self.awaits_first_rtp()
    }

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
    /// Independent notification from the configured receive channel.
    /// This does not claim that a response to the command was received.
    FirstRtp,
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

impl Verdict {
    fn ok(self) -> bool {
        matches!(self, Self::Queued | Self::Accepted | Self::FirstRtp)
    }
    /// The modem has the command and nothing about it is open.
    fn answered(self) -> bool {
        self.ok() || self == Self::Refused
    }
}

/// The first mandatory failure and every individual result remain visible.
/// A lenient plan can finish without a mandatory failure and still have
/// refused or timed-out steps.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Report {
    pub receipts: Box<[Option<Receipt>; MAX_STEPS]>,
    pub failure: Option<Receipt>,
}

impl Report {
    pub fn results(&self) -> impl DoubleEndedIterator<Item = &Receipt> {
        self.receipts.iter().flatten()
    }

    pub fn all_ok(&self) -> bool {
        self.results().all(|r| r.verdict.ok())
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
    step: Step,
    receive: bool,
    phase: Phase,
    report: Report,
}

impl Pending {
    fn issue(binding: Binding, mut plan: Plan, token: Token, report: Report) -> (Self, Intent) {
        // Only the fixed, nonempty plans in plan.rs are constructible.
        let step = plan.steps.next().expect("pending plan step");
        let setup = [
            Command::CallInfo,
            Command::Channel,
            Command::Channel,
            Command::Codec,
            Command::Dtmf,
            Command::Rtcp,
        ];
        let configured = matches!(
            plan.effect,
            Effect::Start {
                incoming: false,
                ..
            }
        ) && step.command == Command::Media
            && plan.steps.len() == 0
            && report.failure.is_none()
            && {
                let before: Vec<_> = plan
                    .done
                    .iter()
                    .copied()
                    .chain(report.results().map(|r| (r.command, r.verdict)))
                    .collect();
                let stopped = [
                    Command::Media,
                    Command::Channel,
                    Command::Activity,
                    Command::CallInfo,
                    Command::Activity,
                ]
                .map(|c| (c, Verdict::Accepted));
                before
                    .strip_prefix(&stopped)
                    .unwrap_or(&before)
                    .iter()
                    .copied()
                    .eq(setup.map(|command| (command, Verdict::Accepted)))
            };
        let starts = step.command == Command::Media && step.data.first() == Some(&1);
        let closes = matches!(plan.effect, Effect::Stop { .. }) || step.closes;
        let intent = Intent {
            binding,
            token,
            command: step.command,
            data: step.data.clone(),
            wait: step.wait,
            outgoing_start: configured.then_some(OutgoingStart { binding, token }),
            closes,
            sound: plan.sound.clone().filter(|_| starts),
        };
        let receive = (matches!(plan.effect, Effect::Receive { .. }) || configured)
            && intent.awaits_first_rtp();
        let pending = Self {
            plan,
            token,
            step,
            receive,
            phase: Phase::Dispatch,
            report,
        };
        (pending, intent)
    }
}

/// Parse a single record provided by the owner. Never accept a stale sequence,
/// a different lane, a non-SET response or a different command.
fn match_record(
    line: &str,
    slot: Slot,
    cutoff: u64,
    command: Command,
    receive: bool,
) -> Option<(u64, Verdict)> {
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
    let stamp = fields.next()?;
    let port = fields.next()?;
    let kind = fields.next()?;
    let data = fields.next()?;
    let lane = if slot == Slot::One { "ipc0" } else { "ipc1" };
    if fields.next().is_some() || seq <= cutoff || port != lane {
        return None;
    }
    if kind == "1605/3" && command == Command::Media && receive {
        let event = if slot == Slot::One { "0600" } else { "0608" };
        return (data == event
            && seq < u64::from(u32::MAX)
            && stamp.bytes().all(|b| b.is_ascii_digit())
            && stamp.parse::<u32>().is_ok())
        .then_some((seq, Verdict::FirstRtp));
    }
    if kind != "8001/2" {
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
    /// The last sound command the modem can have is a start.
    running: bool,
    /// The end of a channel was asked for and is not confirmed to its last
    /// step. The modem is owed the rest, whatever becomes of the call.
    owed: bool,
    configured: Option<std::sync::Arc<()>>,
    unsent: Option<Plan>,
}

/// What the modem may still have of a sound channel. It outlives the client
/// which started it: a second start of a running channel fails an assertion
/// of the modem and takes both SIMs down.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct ChannelState {
    running: bool,
    owed: bool,
    end: Option<[u8; 47]>,
}

impl ChannelState {
    /// The same with a running channel, for tests of its owners.
    #[doc(hidden)]
    pub fn started(self) -> Self {
        Self {
            running: true,
            ..self
        }
    }

    /// The modem may still have something of a call which is over. Nobody
    /// may start another sound before it is closed. On 24.12.2026 a call
    /// began on such a rest and the modem failed an assertion.
    ///
    /// `over`: the client of this state is gone, so its call is as well.
    pub fn owed(&self, over: bool) -> bool {
        self.owed || over && self.running
    }
}

impl State {
    pub fn channel(&self) -> ChannelState {
        ChannelState {
            running: self.running,
            owed: self.owed,
            end: self.channel_end,
        }
    }

    /// What closes the channel a former client has left, if it left one. No
    /// step of it was answered yet, so all of them are sent.
    pub fn settle(&self) -> Option<Plan> {
        self.owed
            .then(|| Plan::settle(self.binding, self.running, self.channel_end))
    }

    /// Before the first plan of the next client of the same SIM slot.
    pub fn inherit(&mut self, channel: ChannelState) {
        self.running = channel.running;
        self.owed = channel.owed(true);
        self.channel_end = channel.end;
    }

    pub fn new(binding: Binding) -> Self {
        Self {
            binding,
            serial: 0,
            now_ns: 0,
            cutoff: 0,
            pending: None,
            media: MediaState::Idle,
            channel_end: None,
            running: false,
            owed: false,
            configured: None,
            unsent: None,
        }
    }

    /// The last plan from its unsent step on, once. The owner proved that
    /// nothing of this step was written, and each step in front of it has an
    /// answer. Without both there is nothing to take. The rest keeps the
    /// evidence of those answers and needs a new serial like any plan.
    pub fn take_unsent(&mut self) -> Option<Plan> {
        self.unsent.take()
    }

    pub fn media(&self) -> MediaState {
        self.media
    }

    /// The plan in hand closes a channel. See [Plan::closes].
    pub fn closing(&self) -> bool {
        self.pending.as_ref().is_some_and(|p| p.plan.closes())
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
        if let Effect::Receive { pair, .. } = &plan.effect {
            if !self
                .configured
                .as_ref()
                .is_some_and(|p| std::sync::Arc::ptr_eq(p, pair))
            {
                return Err(Error::Stale);
            }
        }
        self.configured = None;
        self.unsent = None;
        self.serial = serial;
        self.now_ns = now_ns;
        if matches!(plan.effect, Effect::Start { .. } | Effect::Configure { .. }) && self.running {
            // A new address or codec inside a conversation. The modem fails an
            // assertion if a running channel is started again; stock stops and
            // deletes it first. Without a confirmed stop nothing starts.
            plan.stop_first(binding, self.channel_end);
        }
        match plan.effect {
            Effect::Start { end, .. } | Effect::Configure { end, .. } => {
                self.channel_end = Some(end);
                self.media = MediaState::Changing;
            }
            Effect::Receive { .. } => self.media = MediaState::Changing,
            Effect::Stop { .. } => {
                // A plan which goes on carries this already.
                if let Some(end) = self.channel_end.filter(|_| plan.done.is_empty()) {
                    let mut steps = plan.steps.as_mut_slice().iter_mut();
                    if let Some(step) = steps.find(|s| s.command == Command::Channel) {
                        step.data.copy_from_slice(&end);
                    }
                }
                self.owed = true;
                self.media = MediaState::Changing;
            }
            Effect::None => {}
        }
        let report = Report {
            receipts: Box::new([None; MAX_STEPS]),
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
                match current.step.wait {
                    Wait::Immediate => Some(Verdict::Queued),
                    Wait::Delay => {
                        current.phase = Phase::Delay(now_ns.saturating_add(DELAY_NS));
                        None
                    }
                    Wait::Verdict { .. } => {
                        let pickup = matches!(current.plan.effect, Effect::Receive { .. });
                        let limit = if pickup { PICKUP_NS } else { VERDICT_NS };
                        current.phase = Phase::Verdict(now_ns.saturating_add(limit));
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
                } else if let Some((seq, verdict)) = match_record(
                    line,
                    binding.slot,
                    self.cutoff,
                    current.step.command,
                    current.receive,
                ) {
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
            step,
            mut report,
            ..
        } = self.pending.take().expect("step being observed");
        let (command, required) = (step.command, step.required);
        if command == Command::Media && verdict != Verdict::SendFailed {
            // A stop without an answer is no proof of silence.
            let start = step.data.first() == Some(&1);
            self.running = start || self.running && !verdict.answered();
            self.owed &= !start;
        }
        if command == Command::Channel && plan.closes() && verdict.answered() {
            // Deleted. Nobody after this plan has to name it again.
            self.channel_end = None;
        }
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
        // A strict stop goes on behind an answer it did not want. Behind a step
        // the modem never got it does not: the channel would be deleted under
        // a session which still runs.
        let onward = strict_stop && verdict != Verdict::SendFailed;
        if (!failed || onward) && verdict != Verdict::Interrupted && plan.steps.len() > 0 {
            let next = Token {
                serial: token.serial,
                step: token.step + 1,
            };
            let (pending, intent) = Pending::issue(self.binding, plan, next, report);
            self.pending = Some(pending);
            return Update::Next(intent);
        }
        let ok = report.all_ok() && plan.done.iter().all(|(_, v)| v.ok());
        let known = plan
            .done
            .iter()
            .map(|(_, v)| *v)
            .chain(report.results().map(|r| r.verdict))
            .filter(|v| !v.answered())
            .eq([Verdict::SendFailed]);
        if verdict == Verdict::SendFailed && known {
            let mut done = plan.done.clone();
            done.extend(
                report
                    .results()
                    .filter(|r| r.token != token)
                    .map(|r| (r.command, r.verdict)),
            );
            let mut steps = vec![step];
            steps.extend(plan.steps.as_slice().iter().cloned());
            self.unsent = Some(Plan {
                binding: plan.binding,
                steps: steps.into_iter(),
                effect: plan.effect.clone(),
                done,
                sound: plan.sound.clone(),
            });
            // The start of an answered call is still the only one which
            // belongs to this configuration.
            if let Effect::Receive { pair, .. } = &plan.effect {
                self.configured = Some(pair.clone());
            }
        }
        match plan.effect {
            Effect::Configure { pair, .. } => {
                if ok {
                    self.configured = Some(pair);
                } else {
                    self.media = MediaState::Unconfirmed;
                }
            }
            Effect::Start { codec, .. } | Effect::Receive { codec, .. } => {
                self.media = if ok {
                    MediaState::Active(codec)
                } else {
                    MediaState::Unconfirmed
                };
            }
            Effect::Stop { .. } => {
                if !matches!(verdict, Verdict::Interrupted | Verdict::SendFailed)
                    && (strict_stop || !transport)
                {
                    self.channel_end = None;
                    self.owed = self.running;
                }
                self.media = if ok {
                    MediaState::Idle
                } else if self.unsent.is_some() {
                    // The rest follows. Until then it still sounds.
                    MediaState::Changing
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
