use crate::{negotiated, profile::session, Binding, Error, Profile, Selection};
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

pub(crate) struct Step {
    pub command: Command,
    pub data: Vec<u8>,
    pub wait: Wait,
    pub required: bool,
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
        }
    }

    fn require(mut self, required: bool) -> Self {
        self.required = required;
        self
    }
}

pub(crate) enum Effect {
    None,
    Start {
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
}

impl Plan {
    fn new(steps: Vec<Step>) -> Self {
        Self {
            binding: None,
            steps: steps.into_iter(),
            effect: Effect::None,
        }
    }

    fn line(profile: &Profile, steps: Vec<Step>, effect: Effect) -> Self {
        Self {
            binding: Some(profile.binding),
            steps: steps.into_iter(),
            effect,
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
    Ok(Plan::line(
        profile,
        steps,
        Effect::Start {
            end: profile.channel.end,
            codec: params.selection,
        },
    ))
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
