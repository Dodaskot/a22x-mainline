//! Passive net_mode1_v1 / net_mode2_v1 observations. No I/O, requests,
//! retries, preference writes, service grants or access-technology inference.
use super::{Modes, Pair, Reading, Unavailable};
use crate::{Binding, Slot};

mod change;
pub use change::{AuthorizedSet, GetReceipt, SetReceipt, VerifiedSet};

/// A reply can be published through the inclusive five-second boundary.
pub const FRESH_NS: u64 = 5_000_000_000;
const SET_ACK: u16 = 0x8000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    None,
    Wait,
    Reply,
    Expired,
    Ambiguous,
    Unconfirmed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    None,
    Get,
    Set,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fault {
    Malformed,
    Binding,
    Boundary,
    Clock,
    Expired,
    Identifier,
    Replay,
    FaultsChanged,
    NotGetReply,
    UnknownMode,
    Authorization,
    NotSetAck,
    SetMismatch,
}

/// Independently checked by the owner at each end of the observation.
/// The card counters are not the public per-slot generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Witness {
    pub owner: Binding,
    pub run_ns: u64,
    pub card_epoch: u64,
    pub card_event: u64,
}

/// One complete LF-terminated record paired with its external witness.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Sample<'a> {
    pub witness: Witness,
    pub line: &'a [u8],
}

/// Selects which *previous* record the owner has admitted as a boundary.
/// These choices never authorize issuing a GET or SET.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Boundary {
    #[default]
    InitialOrGet,
    /// Requires a separate decision by the existing operation owner.
    AuthorizedExpiredGet,
    /// The previous record must be a fresh, successful SET acknowledgement.
    VerifySet,
}

/// Data fields of a validated line. No field by itself confirms CurrentModes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Record {
    pub slot: Slot,
    pub run_ns: u64,
    pub card_epoch: u64,
    pub card_event: u64,
    pub id: u64,
    pub seq: u8,
    pub phase: Phase,
    pub kind: Kind,
    pub requested: u8,
    pub value: Option<u16>,
    pub sent_ns: u64,
    pub active_ns: u64,
    pub received_ns: u64,
    pub faults: u64,
}

fn number(text: &str) -> Result<u64, Fault> {
    if text.is_empty()
        || text.len() > 20
        || text.len() > 1 && text.starts_with('0')
        || !text.bytes().all(|c| c.is_ascii_digit())
    {
        return Err(Fault::Malformed);
    }
    text.parse::<u64>()
        .ok()
        .filter(|&v| v != u64::MAX)
        .ok_or(Fault::Malformed)
}

impl Record {
    /// Parse only the exact ASCII v1 field order. The maximal canonical line
    /// fits within 512 bytes, even with 20 digits in every u64 counter.
    pub fn parse(line: &[u8]) -> Result<Self, Fault> {
        let bad = Fault::Malformed;
        if line.len() > 512 || !line.is_ascii() {
            return Err(bad);
        }
        let text = std::str::from_utf8(line).map_err(|_| bad)?;
        let mut fields = text.strip_suffix('\n').ok_or(bad)?.split(' ');
        let mut field = |key: &str| fields.next().and_then(|f| f.strip_prefix(key)).ok_or(bad);
        if field("version=")? != "1" {
            return Err(bad);
        }
        let slot = match (field("slot=")?, field("channel=")?) {
            ("1", "193") => Slot::One,
            ("2", "195") => Slot::Two,
            _ => return Err(bad),
        };
        let run_ns = number(field("run_ns=")?)?;
        let card_epoch = number(field("card_epoch=")?)?;
        let card_event = number(field("card_event=")?)?;
        if run_ns == 0 || card_epoch == 0 || card_event == 0 {
            return Err(bad);
        }
        let id = number(field("id=")?)?;
        let seq = u8::try_from(number(field("seq=")?)?).map_err(|_| bad)?;
        if seq == u8::MAX {
            return Err(bad);
        }
        let phase = match field("phase=")? {
            "0" => Phase::None,
            "1" => Phase::Wait,
            "2" => Phase::Reply,
            "3" => Phase::Expired,
            "4" => Phase::Ambiguous,
            "5" => Phase::Unconfirmed,
            _ => return Err(bad),
        };
        let kind = match field("type=")? {
            "0" => Kind::None,
            "2" => Kind::Get,
            "3" => Kind::Set,
            _ => return Err(bad),
        };
        let requested = u8::try_from(number(field("requested=")?)?).map_err(|_| bad)?;
        let value = match field("value=")? {
            "-1" => None,
            raw => Some(u16::try_from(number(raw)?).map_err(|_| bad)?),
        };
        let sent_ns = number(field("sent_ns=")?)?;
        let active_ns = number(field("active_ns=")?)?;
        let received_ns = number(field("received_ns=")?)?;
        let faults = number(field("faults=")?)?;
        if fields.next().is_some()
            || (phase == Phase::Reply) != value.is_some()
            || (id == 0) != (phase == Phase::None)
            || (id == 0) != (kind == Kind::None)
            || (kind != Kind::Set && requested != 0)
            || (kind == Kind::Get && value.is_some_and(|v| v > 255))
            || (id == 0
                && (seq != 0 || sent_ns != 0 || active_ns != 0 || received_ns != 0 || faults != 0))
        {
            return Err(bad);
        }
        Ok(Self {
            slot,
            run_ns,
            card_epoch,
            card_event,
            id,
            seq,
            phase,
            kind,
            requested,
            value,
            sent_ns,
            active_ns,
            received_ns,
            faults,
        })
    }

    fn matches(self, witness: Witness) -> bool {
        witness.owner.generation != 0
            && self.slot == witness.owner.slot
            && self.run_ns == witness.run_ns
            && self.card_epoch == witness.card_epoch
            && self.card_event == witness.card_event
    }

    fn check_reply_time(self, at: u64) -> Result<(), Fault> {
        if self.sent_ns == 0
            || self.sent_ns > self.active_ns
            || self.active_ns >= self.received_ns
            || self.received_ns > at
            || at == u64::MAX
        {
            return Err(Fault::Clock);
        }
        if at - self.sent_ns > FRESH_NS {
            return Err(Fault::Expired);
        }
        Ok(())
    }
}

/// A GET reports the actual pair even when a preceding acknowledged SET
/// requested a different CP value. A mismatch never generates a retry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Confirmation {
    pub pair: Pair,
    pub set_matches: Option<bool>,
}

#[must_use]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Update {
    /// An invalid observation may revoke an older selected mode.
    pub changed: Option<Pair>,
    pub result: Result<Confirmation, Fault>,
}

#[derive(Default)]
pub(super) struct Cursor {
    enabled: bool,
    witness: Option<Witness>,
    last_id: u64,
    now_ns: u64,
    expires_ns: Option<u64>,
    last_get: Option<Record>,
    pending: Option<SetReceipt>,
    last_serial: u64,
}

impl Cursor {
    pub(super) fn enabled(&self) -> bool {
        self.enabled
    }

    fn verify(
        &mut self,
        owner: Binding,
        before: Sample<'_>,
        after: Sample<'_>,
        now: u64,
        boundary: Boundary,
    ) -> Result<Confirmation, Fault> {
        self.enabled = true;
        self.last_get = None;
        self.pending = None;
        self.expires_ns = None;
        if before.witness.owner != owner || self.witness.is_some_and(|w| w != before.witness) {
            return Err(Fault::Binding);
        }
        let base = Record::parse(before.line)?;
        if !base.matches(before.witness) {
            return Err(Fault::Binding);
        }
        if now < self.now_ns || now == u64::MAX {
            return Err(Fault::Clock);
        }
        if base.id < self.last_id {
            return Err(Fault::Replay);
        }
        let expected = base
            .id
            .checked_add(1)
            .filter(|id| *id != u64::MAX)
            .ok_or(Fault::Identifier)?;
        self.witness = Some(before.witness);
        self.now_ns = now;
        // Final observations consume the expected id, including failures.
        // Never turn a later corrected line for that id into a second result.
        self.last_id = expected;
        if after.witness != before.witness {
            return Err(Fault::Binding);
        }
        let reply = Record::parse(after.line)?;
        if !reply.matches(after.witness) {
            return Err(Fault::Binding);
        }
        if reply.id != expected {
            self.last_id = self.last_id.max(reply.id);
            return Err(Fault::Identifier);
        }
        if reply.faults != base.faults {
            return Err(Fault::FaultsChanged);
        }
        if reply.kind != Kind::Get || reply.phase != Phase::Reply {
            return Err(Fault::NotGetReply);
        }
        reply.check_reply_time(now)?;
        let value = reply.value.ok_or(Fault::NotGetReply)?;
        let set_matches = match (boundary, base.phase, base.kind) {
            (Boundary::InitialOrGet, Phase::None, Kind::None) => None,
            (Boundary::InitialOrGet, Phase::Reply, Kind::Get) => {
                base.check_reply_time(reply.sent_ns)?;
                None
            }
            (Boundary::AuthorizedExpiredGet, Phase::Reply, Kind::Get) => {
                // A captured Reply may age while the owner is idle. It is
                // only the predecessor id, never a current mode observation.
                base.check_reply_time(base.received_ns)?;
                if reply.sent_ns.saturating_sub(base.sent_ns) <= FRESH_NS {
                    return Err(Fault::Boundary);
                }
                None
            }
            (Boundary::AuthorizedExpiredGet, Phase::Expired, Kind::Get) => {
                if base.sent_ns == 0
                    || reply.sent_ns.saturating_sub(base.sent_ns) <= FRESH_NS
                    || (base.active_ns != 0 && base.sent_ns > base.active_ns)
                    || (base.received_ns != 0
                        && (base.active_ns == 0 || base.active_ns >= base.received_ns))
                    || base.active_ns > reply.sent_ns
                    || base.received_ns > reply.sent_ns
                {
                    return Err(Fault::Boundary);
                }
                None
            }
            (Boundary::VerifySet, Phase::Reply, Kind::Set) if base.value == Some(SET_ACK) => {
                base.check_reply_time(now)?;
                if reply.sent_ns <= base.received_ns {
                    return Err(Fault::Clock);
                }
                Some(value == u16::from(base.requested))
            }
            _ => return Err(Fault::Boundary),
        };
        let allowed = match value {
            1 => 2,
            3 => 6,
            11 => 14,
            75 => 30,
            _ => return Err(Fault::UnknownMode),
        };
        self.last_get = Some(reply);
        self.expires_ns = Some(reply.sent_ns.saturating_add(FRESH_NS + 1));
        Ok(Confirmation {
            pair: (allowed, 0),
            set_matches,
        })
    }
}

impl Modes {
    /// Resolve a single completed observation. Do not feed periodic copies of
    /// a receipt here. A missing or malformed final result cannot be replayed.
    pub fn observe_n086(
        &mut self,
        before: Sample<'_>,
        after: Sample<'_>,
        now_boot_ns: u64,
        boundary: Boundary,
    ) -> Update {
        let old = self.current();
        let result = self
            .extension
            .verify(self.owner, before, after, now_boot_ns, boundary);
        self.reading = match result {
            Ok(confirmed) => Reading::Confirmed(confirmed.pair),
            Err(Fault::Expired) => Reading::Unavailable(Unavailable::Expired),
            Err(Fault::Malformed | Fault::UnknownMode) => {
                Reading::Unavailable(Unavailable::InvalidReport)
            }
            Err(_) => Reading::Unavailable(Unavailable::Indeterminate),
        };
        let current = self.current();
        Update {
            changed: (old != current).then_some(current),
            result,
        }
    }

    /// Check the exact binding and freshness immediately before using the
    /// n086 readback. An unbound legacy selection is not n086 evidence.
    pub fn confirmed_at(&self, owner: Binding, now_boot_ns: u64) -> Option<Pair> {
        if owner == self.owner
            && now_boot_ns >= self.extension.now_ns
            && now_boot_ns < self.extension.expires_ns?
        {
            if let Reading::Confirmed(pair) = self.reading {
                return Some(pair);
            }
        }
        None
    }

    /// First invalid BOOTTIME nanosecond. Use the existing owner scheduler.
    pub fn mode_expiry_ns(&self) -> Option<u64> {
        self.extension.expires_ns
    }

    /// Revoke a readback after expiry or clock regression. The unextended
    /// MM publication remains unchanged if there is no n086 observation.
    pub fn expire_n086(&mut self, now_boot_ns: u64) -> Option<Pair> {
        let deadline = self.extension.expires_ns?;
        if now_boot_ns < self.extension.now_ns || now_boot_ns >= deadline {
            return self.invalidate_n086();
        }
        self.extension.now_ns = now_boot_ns;
        None
    }

    /// Source lost, resume or another interruption. Keep consumed ids.
    /// Drop the entire Modes instance when the owner or card is replaced.
    pub fn invalidate_n086(&mut self) -> Option<Pair> {
        self.extension.last_get = None;
        self.extension.pending = None;
        self.extension.expires_ns.take()?;
        let previous = self.current();
        self.reading = Reading::Unavailable(Unavailable::Expired);
        let current = self.current();
        (previous != current).then_some(current)
    }
}
