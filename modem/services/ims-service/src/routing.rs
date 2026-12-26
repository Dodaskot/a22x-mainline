use super::*;
use client::{Event, UssiCommand};

/// Client accepts at most one live request in each of these families.
/// An ambiguous new write must not overwrite an older pending request.
#[derive(Clone, Copy)]
pub(super) enum Family {
    Dial,
    Control,
    Enable,
    Multi,
    Ussi,
    Cancel,
    Unknown,
}
impl Family {
    pub fn command(value: &Command<'_>) -> Self {
        match value {
            Command::Dial(_) => Self::Dial,
            Command::Answer | Command::Busy | Command::Hangup => Self::Control,
            Command::EnableMulti => Self::Enable,
            Command::Multi { .. } | Command::DialLeg(_) | Command::Join(_) | Command::DropAll => {
                Self::Multi
            }
            Command::Ussi(UssiCommand::Cancel { .. }) => Self::Cancel,
            Command::Ussi(_) => Self::Ussi,
        }
    }
}

#[derive(Default)]
pub(super) struct Routes {
    records: [Option<(u64, u64)>; 7],
}

impl Routes {
    pub fn assign(&mut self, family: Family, pipe: u64, serial: u64) {
        self.records[family as usize] = Some((pipe, serial));
    }
    pub fn lookup(&self, pipe: u64) -> Option<u64> {
        self.records
            .iter()
            .flatten()
            .find(|r| r.0 == pipe)
            .map(|r| r.1)
    }
    /// Snapshot the MM attribution before a subsequent request can reuse
    /// the family. Preserve the private ID for the dispatcher's checks.
    pub fn stamp(&self, event: Event) -> Stamped {
        let serial = event.serial.and_then(|n| self.lookup(n));
        let dial = match &event.kind {
            EventKind::Outgoing { dial, .. } => self.lookup(*dial),
            _ => None,
        };
        Stamped {
            event,
            serial,
            dial,
        }
    }
}

pub(super) struct Stamped {
    pub event: Event,
    pub serial: Option<u64>,
    pub dial: Option<u64>,
}

fn voice_final(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::Ended(_)
            | EventKind::MultiDone
            | EventKind::Outgoing {
                event: client::CallEvent::Ended(_),
                ..
            }
            | EventKind::Leg {
                state: client::LegState::Ended,
                ..
            }
    )
}

fn ussi_final(event: &client::UssiEvent) -> bool {
    matches!(
        event,
        client::UssiEvent::Result { .. } | client::UssiEvent::Error { .. }
    )
}

impl Stamped {
    /// The client correlates final messages before retiring either pipe.
    /// No missing private serial may become an unsolicited public event.
    pub(super) fn final_for(&self, owner: Binding) -> bool {
        self.event.binding == owner
            && self.event.serial.is_some() == self.serial.is_some()
            && self.serial != Some(0)
            && match &self.event.kind {
                EventKind::Outgoing { .. } => {
                    self.dial.is_some_and(|id| id != 0)
                        && self.serial.is_some()
                        && voice_final(&self.event.kind)
                }
                EventKind::Ussi(event) => self.serial.is_some() && ussi_final(event),
                kind => voice_final(kind),
            }
    }
}

impl Notice {
    pub(super) fn failed(
        binding: Binding,
        serial: Option<u64>,
        stage: Stage,
        error: Error,
    ) -> Self {
        Self {
            binding,
            serial,
            operation: None,
            kind: NoticeKind::Failed { stage, error },
        }
    }
    pub(super) fn receipt(r: Receipt) -> Self {
        Self {
            binding: r.key.binding,
            serial: r.serial,
            operation: Some(Operation::Pipe(r.key)),
            kind: NoticeKind::Receipt(r),
        }
    }
    pub(super) fn action(binding: Binding, value: Output) -> Self {
        let operation = match &value {
            Output::Prepare { key, .. }
            | Output::Protected { key, .. }
            | Output::Send { key, .. }
            | Output::ControlReceipt { key, .. }
            | Output::InlineReceipt { key, .. } => Some(Operation::Dispatch(*key)),
            Output::Declined(f) => Some(Operation::Dispatch(f.key)),
            Output::Cp(intent) => Some(Operation::Cp {
                key: Key {
                    binding,
                    serial: intent.token.serial,
                },
                step: intent.token.step,
            }),
            _ => None,
        };
        Self {
            binding,
            serial: None,
            operation,
            kind: NoticeKind::Action(value),
        }
    }
    pub(super) fn publish(mut event: Event, serial: Option<u64>, dial_id: Option<u64>) -> Self {
        let binding = event.binding;
        if let EventKind::Outgoing { dial, .. } = &mut event.kind {
            let Some(mm) = dial_id else {
                return Self::failed(binding, serial, Stage::Worker, Error::Stale);
            };
            *dial = mm;
        }
        let kind = match event.kind {
            EventKind::Fault(_) | EventKind::Unregistered(_) | EventKind::Exited { .. } => {
                NoticeKind::Withdraw(event.kind)
            }
            EventKind::Ussi(value) => NoticeKind::Ussi(value),
            EventKind::Outgoing { .. }
            | EventKind::Incoming(_)
            | EventKind::Active
            | EventKind::Ended(_)
            | EventKind::Leg { .. }
            | EventKind::MultiRefused(_)
            | EventKind::MultiDone => NoticeKind::Voice(event.kind),
            _ => NoticeKind::Publish(event.kind),
        };
        Self {
            binding,
            serial,
            kind,
            operation: None,
        }
    }
    pub(super) fn safe_after_revocation(&self) -> bool {
        if self.operation.is_none() {
            match &self.kind {
                NoticeKind::Voice(event) => return voice_final(event),
                NoticeKind::Ussi(event) => return self.serial.is_some() && ussi_final(event),
                _ => {}
            }
        }
        matches!(
            &self.kind,
            NoticeKind::Withdraw(_)
                | NoticeKind::Failed { .. }
                | NoticeKind::Receipt(_)
                | NoticeKind::Action(
                    Output::ControlReceipt { .. }
                        | Output::InlineReceipt { .. }
                        | Output::Cancel { .. }
                        | Output::Sms(_)
                        | Output::Declined(_)
                        | Output::Lease {
                            lease: client::Lease::Release,
                            ..
                        }
                )
        )
    }
}
