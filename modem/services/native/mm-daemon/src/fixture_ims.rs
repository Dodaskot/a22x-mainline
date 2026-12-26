//! Two synthetic IMS workers for the private voice fixture. The daemon's own
//! dispatch, journal and publication run unchanged above them. Commands leave
//! as datagrams of the test peer. This module is absent in service builds.
use super::*;
use a22x_ims_runtime::{
    client::{CallEvent, LegKey, LegState, MultiAction},
    Kind,
};

const EPOCH: u64 = 1;
/// First datagram kind and first operation code of this module.
pub(crate) const KIND: u8 = 32;
/// The one code which is no notice of a worker: the conference server.
pub(crate) const SERVER: u16 = 16;

fn action(name: MultiAction) -> &'static str {
    match name {
        MultiAction::Hold => "hold",
        MultiAction::Accept => "accept",
        MultiAction::Replace => "replace",
        MultiAction::Drop => "drop",
    }
}

/// "1-50 held manual", as the worker writes it.
fn leg(text: &str) -> Option<EventKind> {
    let mut words = text.splitn(3, ' ');
    let (position, serial) = words.next()?.split_once('-')?;
    let state = match words.next()? {
        "active" => LegState::Active,
        "waiting" => LegState::Waiting,
        "held" => LegState::Held,
        "dialing" => LegState::Dialing,
        "alerting" => LegState::Alerting,
        "joined" => LegState::Joined,
        "ended" => LegState::Ended,
        "failed" => LegState::Failed,
        _ => return None,
    };
    let key = LegKey {
        position: position.parse().ok()?,
        serial: serial.parse().ok()?,
    };
    Some(EventKind::Leg {
        key,
        state,
        detail: words.next().map(str::to_owned),
    })
}

#[derive(Clone, Copy)]
struct Line {
    owner: Binding,
    registration: Option<u64>,
    local: Option<Receipt>,
    multi: bool,
}

pub(crate) struct Write {
    pub(crate) owner: Binding,
    pub(crate) serial: u64,
    pub(crate) code: u8,
    pub(crate) number: String,
}

#[derive(Default)]
pub(super) struct Lab {
    lines: [Option<Line>; 2],
    issued: u64,
    registrations: u64,
    writes: Vec<Write>,
}

impl Lab {
    fn line(&self, b: Binding) -> Option<Line> {
        self.lines[b.slot as usize].filter(|l| l.owner == b)
    }
    pub(super) fn binding(&self, slot: Slot) -> Option<Binding> {
        self.lines[slot as usize].map(|l| l.owner)
    }
    pub(super) fn worker(&self, b: Binding) -> Option<u64> {
        self.line(b).map(|_| EPOCH)
    }
    pub(super) fn registration(&self, b: Binding) -> Option<u64> {
        self.line(b)?.registration
    }
    pub(super) fn readiness(&self, b: Binding) -> Option<Readiness> {
        let line = self.line(b)?;
        let registered = line.registration.is_some();
        Some(Readiness {
            worker: true,
            registered,
            voice: registered,
            multi: line.multi,
            ..Readiness::default()
        })
    }
    pub(super) fn submit(
        &mut self,
        b: Binding,
        serial: u64,
        value: Command<'_>,
        admit: impl FnOnce(Attempt) -> Result<()>,
    ) -> Result<Receipt> {
        let ready = self.readiness(b).ok_or(Error::Stale)?;
        let (kind, code, number) = match value {
            Command::Dial(n) if ready.voice => (Kind::Dial, KIND, n.to_owned()),
            Command::Answer if ready.voice => (Kind::Answer, KIND + 1, String::new()),
            Command::Hangup => (Kind::Hangup, KIND + 2, String::new()),
            Command::Busy => (Kind::Busy, KIND + 3, String::new()),
            Command::EnableMulti => (Kind::EnableMulti, KIND + 4, String::new()),
            Command::Multi { action: a, key } if ready.multi => {
                let text = format!("{} {}-{}", action(a), key.position, key.serial);
                (Kind::Multi, KIND + 5, text)
            }
            Command::DialLeg(n) if ready.multi => (Kind::Multi, KIND + 6, n.to_owned()),
            Command::Join(uri) if ready.multi => (Kind::Multi, KIND + 7, uri.to_owned()),
            Command::DropAll if ready.multi => (Kind::DropAll, KIND + 8, String::new()),
            _ => return Err(Error::WrongState),
        };
        admit(Attempt {
            binding: b,
            serial,
            kind,
        })?;
        self.issued += 1;
        let receipt = Receipt {
            key: Key {
                binding: b,
                serial: self.issued,
            },
            serial: Some(serial),
            delivery: Delivery::Written,
        };
        self.lines[b.slot as usize]
            .as_mut()
            .ok_or(Error::Stale)?
            .local = Some(receipt);
        self.writes.push(Write {
            owner: b,
            serial,
            code,
            number,
        });
        Ok(receipt)
    }
    pub(super) fn local(&mut self, b: Binding, serial: u64, receipt: Receipt) -> Result<Update> {
        let line = self.lines[b.slot as usize].as_mut().ok_or(Error::Stale)?;
        if line.owner != b || line.local.take() != Some(receipt) || receipt.serial != Some(serial) {
            return Err(Error::Stale);
        }
        Ok(Update {
            completed: vec![Completion {
                worker_epoch: EPOCH,
                operation: Operation::Pipe(receipt.key),
                serial: Some(serial),
                result: ResultOf::Pipe(receipt.delivery),
            }],
            ..Update::default()
        })
    }
    pub(super) fn retire(&mut self, b: Binding) -> bool {
        let known = self.line(b).is_some();
        if known {
            self.lines[b.slot as usize] = None;
        }
        known
    }
}

impl Controller {
    pub(crate) fn lab_writes(&mut self) -> Vec<Write> {
        std::mem::take(&mut self.lab.writes)
    }

    /// `code` names one fixed notice. `tag` is the serial of the dial.
    pub(crate) fn lab_notice(
        &mut self,
        owner: Binding,
        code: u16,
        tag: u64,
        text: &str,
    ) -> Result<Event> {
        let i = owner.slot as usize;
        let said = (!text.is_empty()).then(|| text.to_owned());
        let outgoing = |event| NoticeKind::Voice(EventKind::Outgoing { dial: tag, event });
        let before = self.lab.registration(owner);
        let kind = match code {
            1 => {
                self.lab.lines[i] = Some(Line {
                    owner,
                    registration: None,
                    local: None,
                    multi: false,
                });
                NoticeKind::Publish(EventKind::Ready)
            }
            2 => {
                self.lab.registrations += 1;
                let epoch = self.lab.registrations;
                let line = self.lab.lines[i].as_mut().ok_or(Error::Stale)?;
                line.registration = Some(epoch);
                NoticeKind::Publish(EventKind::Registered)
            }
            3 => {
                let line = self.lab.lines[i].as_mut().ok_or(Error::Stale)?;
                line.registration = None;
                NoticeKind::Withdraw(EventKind::Unregistered(client::Reason::Stopped))
            }
            4 => NoticeKind::Voice(EventKind::Incoming(said)),
            5 => NoticeKind::Voice(EventKind::Active),
            6 => NoticeKind::Voice(EventKind::Ended(text.to_owned())),
            7 => outgoing(CallEvent::Progress),
            8 => outgoing(CallEvent::Ringing),
            9 => outgoing(CallEvent::Active),
            10 => outgoing(CallEvent::Ended(text.to_owned())),
            11 => NoticeKind::Publish(EventKind::PeerHold(text == "on")),
            12 => {
                self.lab.lines[i].as_mut().ok_or(Error::Stale)?.multi = true;
                NoticeKind::Publish(EventKind::MultiReady)
            }
            13 => NoticeKind::Voice(leg(text).ok_or(Error::Protocol)?),
            14 => NoticeKind::Voice(EventKind::MultiRefused(text.to_owned())),
            15 => NoticeKind::Voice(EventKind::MultiDone),
            _ => return Err(Error::Protocol),
        };
        self.lab.line(owner).ok_or(Error::Stale)?;
        let route = if code == 3 {
            Route::Withdraw
        } else {
            Route::Voice
        };
        Ok(Event {
            worker_epoch: EPOCH,
            registration_epoch: self.lab.registration(owner).or(before),
            route,
            notice: Notice {
                binding: owner,
                serial: ((7..=10).contains(&code) || code >= 12 && tag != 0).then_some(tag),
                operation: None,
                kind,
            },
        })
    }
}
