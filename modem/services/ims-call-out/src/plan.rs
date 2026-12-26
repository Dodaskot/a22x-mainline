use crate::{
    negotiated, profile::session, sound::Sound, state::Verdict, Binding, Error, Profile, Selection,
};
use std::net::Ipv6Addr;

/// Only the control operations used by the IMS call path are representable.
/// The caller owns transport. These types do not produce executable commands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u16)]
pub enum Command {
    CallList = 0x0206,
    Channel = 0x1601,
    Codec = 0x1602,
    Media = 0x1603,
    Dtmf = 0x1604,
    Rtcp = 0x1605,
    CallInfo = 0x1606,
    Registration = 0x1608,
    Network = 0x1609,
    Timestamp = 0x160a,
    Status = 0x1611,
    Activity = 0x1612,
    Access = 0x1619,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Registration {
    ApplicationStart,
    SetRegistered(bool),
    /// The explicit service stop also returns the status to idle.
    ApplicationStop {
        stopped: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Wait {
    Immediate,
    Delay,
    Verdict { quick: bool },
}

impl Wait {
    /// Delay after an empty poll, indexed from zero. The owner can instead
    /// deliver verdicts as they arrive, without timer polling.
    pub fn poll_delay_ns(self, empty_polls: u32) -> Option<u64> {
        match self {
            Self::Verdict { quick: true } if empty_polls < 16 => Some(1_000_000),
            Self::Verdict { quick: true } if empty_polls < 22 => Some(4_000_000),
            Self::Verdict { .. } => Some(20_000_000),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub(crate) struct Step {
    pub command: Command,
    pub data: Vec<u8>,
    pub wait: Wait,
    pub required: bool,
    /// Ends a channel in front of its new start.
    pub closes: bool,
}

impl Step {
    fn new(command: Command, data: impl Into<Vec<u8>>) -> Self {
        let wait = match command {
            Command::Status | Command::CallList => Wait::Delay,
            _ => Wait::Verdict { quick: false },
        };
        Self {
            command,
            data: data.into(),
            wait,
            required: false,
            closes: false,
        }
    }

    fn require(mut self, required: bool) -> Self {
        self.required = required;
        self
    }

    fn closing(mut self) -> Self {
        self.closes = true;
        self
    }
}

#[derive(Clone)]
pub(crate) enum Effect {
    None,
    Configure {
        end: [u8; 47],
        pair: std::sync::Arc<()>,
    },
    Receive {
        codec: Option<Selection>,
        pair: std::sync::Arc<()>,
    },
    Start {
        incoming: bool,
        end: [u8; 47],
        codec: Option<Selection>,
    },
    Stop {
        strict: bool,
    },
}

/// Single-use, prevalidated series. Each step is handed out exactly once.
#[must_use]
pub struct Plan {
    pub(crate) binding: Option<Binding>,
    pub(crate) steps: std::vec::IntoIter<Step>,
    pub(crate) effect: Effect,
    /// Answers to the steps in front of a plan which goes on after a step
    /// that was not sent. Only the executor writes them.
    pub(crate) done: Vec<(Command, Verdict)>,
    /// What the last step of a start means, for an executor on this side.
    pub(crate) sound: Option<Box<Sound>>,
}

impl Plan {
    /// Commands which only describe a state to the modem. The conversation
    /// itself does not depend on any of them.
    pub fn describes_state(&self) -> bool {
        matches!(self.effect, Effect::None)
            && self.steps.as_slice().iter().all(|s| {
                matches!(
                    s.command,
                    Command::CallList | Command::Activity | Command::Status
                )
            })
    }

    /// The call list of a call which is there: ringing, dialling or active,
    /// not its end.
    pub fn shows_call(&self) -> bool {
        matches!(
            self.steps.as_slice(),
            [Step { command: Command::CallList, data, .. }] if data.first() == Some(&1)
        )
    }

    /// Split the initial incoming answer, never a reconfiguration or a stop.
    /// All six prerequisites remain mandatory. A confirmed answer allows
    /// the peer to send RTP. The last step belongs to this exact setup.
    pub fn stage_answer(mut self) -> Result<(Self, Self), Error> {
        let Effect::Start {
            end,
            codec,
            incoming: true,
        } = self.effect
        else {
            return Err(Error::InvalidEvent);
        };
        let binding = self.binding.ok_or(Error::Stale)?;
        if self.steps.len() != 7 || !self.steps.as_slice().iter().all(|s| s.required) {
            return Err(Error::InvalidEvent);
        }
        let start = self.steps.next_back().ok_or(Error::InvalidEvent)?;
        if start.command != Command::Media || start.data != [1, session(binding.slot), 3, 1] {
            return Err(Error::InvalidEvent);
        }
        let pair = std::sync::Arc::new(());
        let sound = self.sound.take();
        self.effect = Effect::Configure {
            end,
            pair: pair.clone(),
        };
        Ok((
            self,
            Self {
                binding: Some(binding),
                effect: Effect::Receive { codec, pair },
                steps: vec![start].into_iter(),
                done: vec![],
                sound,
            },
        ))
    }

    /// Put the end of the running channel in front of this start, once.
    pub(crate) fn stop_first(&mut self, binding: Binding, end: Option<[u8; 47]>) {
        let (Effect::Start { end: own, .. } | Effect::Configure { end: own, .. }) = self.effect
        else {
            return;
        };
        let end = end.unwrap_or(own);
        let Some(info) = self.steps.as_slice().first().cloned() else {
            return;
        };
        if info.command != Command::CallInfo {
            return;
        }
        let mut steps = vec![
            Step::new(Command::Media, [2, session(binding.slot), 3, 1])
                .require(true)
                .closing(),
            Step::new(Command::Channel, end).require(true).closing(),
            // The same way from one conversation to the next as on a change
            // between two calls: the voice activity ends and begins anew.
            Step::new(Command::Activity, [0]).require(true).closing(),
            info,
            Step::new(Command::Activity, [1]).require(true),
        ];
        steps.extend(self.steps.as_slice().iter().cloned());
        self.steps = steps.into_iter();
    }

    /// This plan takes sound away from the modem. It is owed to the modem and
    /// not to a call, so it is not given up with one.
    pub fn closes(&self) -> bool {
        matches!(self.effect, Effect::Stop { .. })
    }

    /// This plan prepares or starts the sound of a call.
    pub fn opens(&self) -> bool {
        !self.closes()
            && self
                .steps
                .as_slice()
                .iter()
                .any(|s| s.command == Command::CallInfo || s.command == Command::Media)
    }

    /// The rest of a channel whose client is gone. A session which has
    /// already stopped is not stopped twice.
    pub(crate) fn settle(binding: Binding, running: bool, end: Option<[u8; 47]>) -> Self {
        let mut steps = vec![];
        if running {
            steps.push(Step::new(Command::Media, [2, session(binding.slot), 3, 1]));
        }
        if let Some(end) = end {
            steps.push(Step::new(Command::Channel, end));
        }
        steps.push(Step::new(Command::Activity, [0]));
        Self {
            binding: Some(binding),
            steps: steps.into_iter(),
            effect: Effect::Stop { strict: true },
            done: vec![],
            sound: None,
        }
    }

    fn new(steps: Vec<Step>) -> Self {
        Self {
            binding: None,
            steps: steps.into_iter(),
            effect: Effect::None,
            done: vec![],
            sound: None,
        }
    }

    fn line(profile: &Profile, steps: Vec<Step>, effect: Effect) -> Self {
        Self {
            binding: Some(profile.binding),
            steps: steps.into_iter(),
            effect,
            done: vec![],
            sound: None,
        }
    }
}

pub(crate) fn timestamp(now_ms: u64) -> Result<[u8; 10], Error> {
    if now_ms >= 1 << 48 {
        return Err(Error::InvalidTimestamp);
    }
    let mut time = [0; 10];
    time[0] = 2;
    time[1..7].copy_from_slice(&now_ms.to_le_bytes()[..6]);
    Ok(time)
}

/// Milliseconds are supplied by the wall clock only for SetRegistered(false).
/// Refresh the timestamp at dispatch with [crate::Intent::stamp] to account
/// for time spent awaiting the preceding network acknowledgement.
/// State machine deadlines use a separate monotonic boottime clock.
pub fn ims_state(event: Registration, now_ms: u64) -> Result<Plan, Error> {
    use Command::*;
    let steps = match event {
        crate::Registration::ApplicationStart => {
            vec![Step::new(Registration, [0, 0, 0, 0, 6, 0x20])]
        }
        crate::Registration::SetRegistered(false) => {
            vec![
                Step::new(Network, [1, 0]),
                Step::new(Timestamp, timestamp(now_ms)?),
                Step::new(Activity, [0]),
                Step::new(Status, [1]),
                Step::new(Access, [1, 0xff, 4]),
            ]
        }
        crate::Registration::SetRegistered(true) => vec![
            Step::new(Access, [2, 0xff, 4]),
            Step::new(Status, [2]),
            Step::new(Registration, [1, 3, 0, 0, 6, 0]).require(true),
        ],
        crate::Registration::ApplicationStop { stopped } => {
            let mut steps = vec![Step::new(Registration, [0, 0, 0, 0, 6, 2])];
            if stopped {
                steps.push(Step::new(Status, [2]));
            }
            steps
        }
    };
    Ok(Plan::new(steps))
}

/// The owner supplies a validated dial string. A cleared list has no number.
pub fn call_list(number: &str, state: Option<u8>, incoming: bool) -> Result<Plan, Error> {
    let data = match state {
        None => vec![0],
        Some(state) => {
            if !number.is_ascii() || number.bytes().any(|c| c.is_ascii_control()) {
                return Err(Error::InvalidNumber);
            }
            let count = u8::try_from(number.len()).map_err(|_| Error::InvalidNumber)?;
            let mut data = Vec::with_capacity(9 + number.len());
            data.extend_from_slice(&[
                1,
                0,
                1,
                0,
                if incoming { 2 } else { 1 },
                state,
                0,
                count,
                0x81,
            ]);
            data.extend_from_slice(number.as_bytes());
            data
        }
    };
    let mut step = Step::new(Command::CallList, data);
    if incoming && state == Some(5) {
        step.wait = Wait::Immediate;
    }
    Ok(Plan::new(vec![step]))
}

pub fn idle() -> Plan {
    Plan::new(vec![Step::new(Command::Status, [2])])
}

pub fn activity(active: bool) -> Plan {
    Plan::new(vec![Step::new(Command::Activity, [u8::from(active)])])
}

/// Both incoming paths require positive acknowledgments. A missing verdict
/// in the original poller is a refusal even outside its strict mode.
pub fn incoming_prepare(profile: &Profile, local: Ipv6Addr, _strict: bool) -> Plan {
    let mut steps = vec![
        Step::new(Command::CallInfo, profile.call_info(local)),
        Step::new(Command::Activity, [1]),
    ];
    for step in &mut steps {
        step.required = true;
        step.wait = Wait::Verdict { quick: true };
    }
    Plan::line(profile, steps, Effect::None)
}

pub fn outgoing_prepare(profile: &Profile, local: Ipv6Addr) -> Plan {
    Plan::line(
        profile,
        vec![
            Step::new(Command::Status, [3]),
            Step::new(Command::CallInfo, profile.call_info(local)),
            Step::new(Command::Activity, [1]),
        ],
        Effect::None,
    )
}

/// Validate and construct every parameter before the first dispatch. Legacy
/// outgoing calls tolerate negative verdicts. The final report preserves them.
pub fn media_start(
    profile: &Profile,
    local: Ipv6Addr,
    remote: (Ipv6Addr, u16),
    body: Option<&str>,
    incoming: bool,
    strict: bool,
) -> Result<Plan, Error> {
    let endpoint = profile.endpoint(local, remote)?;
    let params = match body {
        Some(text) if !text.is_empty() => negotiated(profile, text, incoming)?,
        _ => profile.defaults(),
    };
    let sid = session(profile.binding.slot);
    let mut steps = vec![
        Step::new(Command::CallInfo, profile.call_info(local)),
        Step::new(Command::Channel, profile.channel.reset),
        Step::new(Command::Channel, endpoint),
        Step::new(Command::Codec, params.codec),
        Step::new(Command::Dtmf, params.dtmf),
        Step::new(Command::Rtcp, params.rtcp),
        Step::new(Command::Media, [1, sid, 3, 1]),
    ];
    for step in &mut steps {
        step.required = incoming || strict;
    }
    let sound = Sound::new(local, remote, params.selection, body, incoming);
    let mut plan = Plan::line(
        profile,
        steps,
        Effect::Start {
            incoming,
            end: profile.channel.end,
            codec: params.selection,
        },
    );
    plan.sound = Some(Box::new(sound));
    Ok(plan)
}

/// The retained channel deletion data is substituted by State at dispatch,
/// never when this plan is built. It survives a partially refused start.
pub fn media_stop(profile: &Profile, strict: bool) -> Plan {
    let sid = session(profile.binding.slot);
    let steps = vec![
        Step::new(Command::Media, [2, sid, 3, 1]),
        Step::new(Command::Channel, profile.default_end()),
        Step::new(Command::Activity, [0]),
    ];
    Plan::line(profile, steps, Effect::Stop { strict })
}
