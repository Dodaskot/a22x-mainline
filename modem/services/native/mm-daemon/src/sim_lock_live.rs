// SPDX-License-Identifier: GPL-2.0-or-later
//! The bus and the module's node around `sim_lock`.
use super::{failure, invalid, Binding, Manager, Message, MethodErr, Radio, Result, Slot};
use crate::bus::{refused, MM};
use crate::controls::{Secret, PIN, PUK, READY};
use crate::sim_lock::{Act, End, Locks, Port, Refusal, Row, Sent, State, Word};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const NODE: &str = "sys/kernel/debug/a22x_sms/sim_lock_v1";
/// While nobody waits: a card does not change faster than a person can act.
const READ_NS: u64 = 300_000_000;
/// A card which has just opened is read by everybody. A change in between
/// would spoil these readings, but no line may wait longer than this.
const STARTS_NS: u64 = 15_000_000_000;
type Answer<T> = std::result::Result<T, MethodErr>;

#[derive(Default)]
pub(super) struct SimLocks {
    locks: Locks,
    waiting: [Option<Message>; 2],
    read_at: u64,
    /// The generation of each open line, and since when.
    opened: [Option<(u64, u64)>; 2],
    #[cfg(test)]
    pub(super) lab: Option<lab::Modem>,
}

/// The tries left and the setting of one card, for the bus.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) struct Shown {
    pub(super) enabled: Option<bool>,
    pub(super) pin: Option<u32>,
    pub(super) puk: Option<u32>,
    pub(super) blocked: bool,
}

/// The text of the module, and its one way in.
trait Lane {
    fn text(&self) -> Option<String>;
    fn put(&mut self, frame: &[u8]) -> Sent;
}

struct Node<'a> {
    root: &'a Path,
    uid: u32,
}

impl Node<'_> {
    fn open(&self, write: bool) -> Option<File> {
        let file = OpenOptions::new()
            .write(write)
            .read(!write)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(self.root.join(NODE))
            .ok()?;
        let meta = file.metadata().ok()?;
        (meta.is_file() && meta.uid() == self.uid && meta.mode() & 0o7777 == 0o600).then_some(file)
    }
}

impl Lane for Node<'_> {
    fn text(&self) -> Option<String> {
        let mut text = String::new();
        self.open(false)?
            .take(1025)
            .read_to_string(&mut text)
            .ok()?;
        (text.len() <= 1024).then_some(text)
    }

    fn put(&mut self, frame: &[u8]) -> Sent {
        let Some(mut file) = self.open(true) else {
            return Sent::Gone;
        };
        match file.write(frame) {
            Ok(n) if n == frame.len() => Sent::Yes,
            Err(e) => match e.raw_os_error() {
                Some(libc::EBUSY | libc::EAGAIN | libc::ETIMEDOUT) => Sent::Busy,
                Some(libc::ESTALE | libc::EPERM | libc::EINVAL) => Sent::Gone,
                _ => Sent::Doubt,
            },
            _ => Sent::Doubt,
        }
    }
}

impl Port for &mut dyn Lane {
    fn write(&mut self, frame: &[u8]) -> Sent {
        self.put(frame)
    }
}

fn equipment(name: &str, reason: &str) -> MethodErr {
    (format!("{MM}.Error.MobileEquipment.{name}"), reason).into()
}

/// The codes as checked digits. Nothing else may hold them.
fn arguments(m: &Message, method: &str) -> Option<(Act, Secret, Option<Secret>)> {
    let pin = |text| Secret::digits(text, 4..=8);
    Some(match method {
        "SendPin" => (Act::Pin, pin(m.read1::<&str>().ok()?)?, None),
        "SendPuk" => {
            let (puk, new) = m.read2::<&str, &str>().ok()?;
            (Act::Puk, Secret::digits(puk, 8..=8)?, Some(pin(new)?))
        }
        "EnablePin" => {
            let (code, on) = m.read2::<&str, bool>().ok()?;
            (if on { Act::On } else { Act::Off }, pin(code)?, None)
        }
        "ChangePin" => {
            let (old, new) = m.read2::<&str, &str>().ok()?;
            (Act::Change, pin(old)?, Some(pin(new)?))
        }
        _ => return None,
    })
}

fn action(method: &str) -> &'static str {
    match method {
        "SendPin" => "PIN entry",
        "SendPuk" => "PUK entry",
        "EnablePin" => "PIN on or off",
        "ChangePin" => "PIN change",
        _ => "request",
    }
}

/// Before anything was sent, whoever refused it. Nothing of the arguments:
/// the reason is one of our own fixed texts.
pub(super) fn note_refusal(m: &Message, error: &MethodErr) {
    let (Some(path), Some(method)) = (m.path(), m.member()) else {
        return;
    };
    let slot = Slot::ALL.into_iter().find(|&s| *path == *super::sim(s));
    let name = error.errorname();
    let name = name.rsplit_once('.').map_or(&**name, |(_, name)| name);
    eprintln!(
        "a22x-modemd: SIM{} {} refused, nothing sent: {name}, {}",
        slot.map_or(0, Slot::number),
        action(&method),
        error.description()
    );
}

/// The report of the module and the line speak of the same card.
fn agrees(row: &Row, radio: Radio) -> bool {
    match row.state {
        State::Ready => radio.unlock == READY && radio.status.unlocked(),
        State::AsksPin => radio.unlock == PIN,
        State::AsksPuk => radio.unlock == PUK,
        State::Blocked => !radio.status.unlocked(),
        _ => false,
    }
}

impl Manager<'_> {
    fn with_lane<T>(&mut self, run: impl FnOnce(&mut Locks, &mut dyn Lane) -> T) -> Option<T> {
        #[cfg(test)]
        if let Some(modem) = &mut self.sim_locks.lab {
            return Some(run(&mut self.sim_locks.locks, modem));
        }
        let root: PathBuf = self.policy?.profile.root.clone();
        let uid = self.uid;
        Some(run(
            &mut self.sim_locks.locks,
            &mut Node { root: &root, uid },
        ))
    }

    fn read_locks(&mut self) {
        let read = self.with_lane(|locks, lane| {
            let rows = lane.text().and_then(|text| crate::sim_lock::rows(&text));
            locks.observe(rows);
        });
        if read.is_none() {
            self.sim_locks.locks.observe(None);
        }
    }

    pub(super) fn sim_locks_waiting(&self) -> bool {
        self.sim_locks.locks.waiting()
    }

    pub(super) fn sim_locks_listening(&self) -> bool {
        self.sim_locks.locks.listening()
    }

    /// Before every use, so that a card which has just changed counts. With
    /// an older module there is only the way which `controls_live` has.
    pub(super) fn sim_locks_known(&mut self) -> bool {
        self.read_locks();
        self.sim_locks.locks.known()
    }

    pub(super) fn sim_lock_shown(&self, slot: Slot, radio: Radio) -> Option<Shown> {
        let row = self.sim_locks.locks.row(slot)?;
        Some(if agrees(row, radio) {
            Shown {
                enabled: row.enabled,
                pin: row.pin,
                puk: row.puk,
                blocked: row.state == State::Blocked,
            }
        } else {
            Shown::default()
        })
    }

    /// Every refusal is here, before anything has gone to the modem.
    pub(super) fn sim_lock_request(&mut self, m: &Message, slot: Slot) -> Answer<()> {
        let method = m.member().ok_or_else(invalid)?;
        let (act, first, second) = arguments(m, &method)
            .ok_or_else(|| refused("InvalidArgs", "a PIN has 4 to 8 digits, a PUK has 8"))?;
        if self.flight_mode() {
            return Err(refused("WrongState", "the radio is off (flight mode)"));
        }
        let Some((owner, radio)) = self.sim_evidence(slot) else {
            return Err(refused("WrongState", "no usable card"));
        };
        if self.sim_lock_call() {
            return Err(refused("InProgress", "a call is under way"));
        }
        let row = self.sim_locks.locks.row(slot);
        if row.is_some_and(|row| row.state != State::Blocked && !agrees(row, radio)) {
            return Err(refused("WrongState", "the card is just changing"));
        }
        let clock = a22x_n084_io::clock().map_err(|_| failure("Failed"))?;
        if radio.unlock == READY {
            if let Some(why) = self.sim_line_busy(owner, radio, clock.boot_ns) {
                return Err(refused("InProgress", why));
            }
        }
        let kept = super::controls_live::keep(m)?;
        let codes = [Some(&first), second.as_ref()];
        let begun = self
            .with_lane(|locks, mut lane| locks.begin(slot, act, codes, clock.boot_ns, &mut lane))
            .ok_or_else(|| failure("Unsupported"))?;
        begun.map_err(|refusal| match refusal {
            Refusal::Busy(why) => refused("InProgress", why),
            Refusal::State(why) => refused("WrongState", why),
            Refusal::Blocked => equipment("SimWrong", "the card is blocked for good"),
        })?;
        eprintln!(
            "a22x-modemd: SIM{} {}: sent to the card once",
            slot.number(),
            act.name()
        );
        self.sim_locks.waiting[slot as usize] = Some(kept);
        Ok(())
    }

    fn sim_lock_call(&self) -> bool {
        self.work.ims_voice_pending(&self.backend) || !self.work.no_foreground_call(&self.backend)
    }

    /// Why this open card has to wait. Neither a registered VoLTE client nor
    /// anything of the other SIM is a reason.
    fn sim_line_busy(&self, owner: Binding, radio: Radio, now: u64) -> Option<&'static str> {
        let slot = owner.slot;
        if let Some(why) = self.work.line_work(&self.backend, slot) {
            return Some(why);
        }
        if self.pending.values().any(|p| p.on(slot)) {
            return Some("this SIM has other work");
        }
        let since = self.sim_locks.opened[slot as usize].filter(|(g, _)| *g == owner.generation);
        let starts = !radio.status.registered()
            && since.is_none_or(|(_, at)| now.saturating_sub(at) < STARTS_NS);
        starts.then_some("the SIM has just started, a few seconds more")
    }

    /// Once per service turn, and it holds up no other work of the turn.
    pub(super) fn sim_locks_turn(&mut self, now: u64) -> Result<()> {
        if !self.sim_locks_listening() && now.saturating_sub(self.sim_locks.read_at) < READ_NS {
            return Ok(());
        }
        self.sim_locks.read_at = now;
        if !self.sim_locks_known() {
            // The module is gone, and with it every answer.
            for slot in Slot::ALL {
                if let Some(m) = self.sim_locks.waiting[slot as usize].take() {
                    self.sim_locks.locks = Locks::default();
                    self.answer(&m, Err(refused("Timeout", "the modem has gone")))?;
                }
            }
            return Ok(());
        }
        let lines = Slot::ALL.map(|slot| self.sim_evidence(slot));
        for (seen, line) in self.sim_locks.opened.iter_mut().zip(lines) {
            let line = line.filter(|(_, radio)| radio.unlock == READY);
            *seen = line.map(|(owner, _)| match *seen {
                Some((g, at)) if g == owner.generation => (g, at),
                _ => (owner.generation, now),
            });
        }
        let radios = lines.map(|line| line.map(|(_, radio)| radio));
        let open = radios.map(|r| r.is_some_and(|r| r.unlock == READY));
        let idle = !self.sim_lock_call() && !self.flight_mode();
        let quiet = lines.map(|line| {
            line.is_some_and(|(owner, radio)| {
                radio.unlock != READY || idle && self.sim_line_busy(owner, radio, now).is_none()
            })
        });
        let say = |slot: Slot, act: Option<Act>, word| {
            let what = act.map_or("tries left", Act::name);
            let said = match word {
                Word::Silent => "no answer of the modem".into(),
                // The first ones a phone has ever shown us.
                Word::Code(code) => format!("the modem answers {code:#06x}, no name for it"),
            };
            eprintln!("a22x-modemd: SIM{} {what}: {said}", slot.number());
        };
        let ends = self
            .with_lane(|locks, mut lane| locks.step(open, quiet, now, &mut lane, say))
            .unwrap_or([None; 2]);
        for (slot, end) in Slot::ALL.into_iter().zip(ends) {
            let Some((act, end)) = end else { continue };
            eprintln!(
                "a22x-modemd: SIM{} {}: {}",
                slot.number(),
                act.name(),
                told(end)
            );
            // Whoever asks next must see the new state before the answer.
            self.read_locks();
            self.announce_radio()?;
            self.publish_line_status()?;
            if let Some(m) = self.sim_locks.waiting[slot as usize].take() {
                self.answer(&m, result(end))?;
            }
        }
        Ok(())
    }
}

fn told(end: End) -> &'static str {
    match end {
        End::Done => "done",
        End::Wrong => "the code is wrong",
        End::NeedsPuk => "refused, the card asks for its PUK now",
        End::Blocked => "refused, the card is blocked for good",
        End::Failure => "the card does not work",
        End::NoCard => "no card",
        End::Kept => "the card has kept its setting",
        End::Refused => "not accepted, the card is as it was before",
        End::Unknown => "sent, but nobody knows whether the card took it",
    }
}

fn result(end: End) -> Answer<()> {
    Err(match end {
        End::Done => return Ok(()),
        End::Wrong => equipment("IncorrectPassword", "Incorrect PIN or PUK"),
        End::NeedsPuk => equipment("SimPuk", "the card asks for its PUK"),
        End::Blocked => equipment("SimWrong", "the card is blocked for good"),
        End::Failure => equipment("SimFailure", "the card does not work"),
        End::NoCard => equipment("SimNotInserted", "no card"),
        End::Kept => refused("Failed", "the card has kept its setting"),
        End::Refused => refused("Failed", "not accepted, the card is as it was before"),
        End::Unknown => refused("Timeout", "sent, but no clear answer"),
    })
}

#[cfg(test)]
#[path = "sim_lock_live_tests.rs"]
pub(crate) mod lab;
