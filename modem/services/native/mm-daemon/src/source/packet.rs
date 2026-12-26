//! Read-only IPC0 packet witness in n119 state. Its event numbers belong to
//! D17, not sim-card-status. Keep the two namespaces separate.
use super::{clock, state_field, Primary};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Evidence {
    Legacy,
    Unavailable,
    Known(Packet),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Packet {
    run: u64,
    owner: u32,
    epoch: u64,
    boundary: u64,
    card: u64,
    card_ns: u64,
    event: u64,
    ns: u64,
    latest: u64,
    raw_state: u8,
    raw_act: u8,
    pub code: u8,
    pub act: u8,
}

fn number(value: &str) -> Option<u64> {
    if !value.bytes().all(|c| c.is_ascii_digit()) || value.len() > 1 && value.starts_with('0') {
        return None;
    }
    value.parse().ok()
}

#[cfg(not(feature = "guest"))]
pub(super) fn counter(raw: &str) -> Option<u32> {
    let n: u32 = number(raw)?.try_into().ok()?;
    (n != u32::MAX).then_some(n)
}

impl Packet {
    fn parse(text: &str) -> Option<Self> {
        let field = |key| number(state_field(text, key)?);
        let mut rows = text
            .split_terminator('\n')
            .filter(|line| line.contains("ps1_"));
        let mut words = rows.next()?.split(' ');
        if rows.next().is_some() || !text.ends_with('\n') {
            return None;
        }
        let mut next = |key| number(words.next()?.strip_prefix(key)?);
        if next("ps1_v=")? != 1 || next("ps1_valid=")? != 1 {
            return None;
        }
        let p = Packet {
            run: next("ps1_run=")?,
            owner: next("ps1_owner=")?.try_into().ok()?,
            epoch: next("ps1_epoch=")?,
            boundary: next("ps1_boundary=")?,
            card: next("ps1_card=")?,
            card_ns: next("ps1_card_ns=")?,
            event: next("ps1_event=")?,
            ns: next("ps1_ns=")?,
            latest: next("ps1_latest=")?,
            raw_state: field("state")?.try_into().ok()?,
            raw_act: field("act")?.try_into().ok()?,
            code: next("ps1_code=")?.try_into().ok()?,
            act: next("ps1_act=")?.try_into().ok()?,
        };
        let mask = field("registered")?;
        if words.next().is_some()
            || p.run == 0
            || p.run != field("d17d_run")?
            || p.run != field("d17e_run")?
            || !(1..u32::MAX).contains(&p.owner)
            || p.epoch == 0
            || p.epoch > p.boundary
            || p.boundary > p.card
            || p.card >= p.event
            || p.event > p.latest
            || p.latest == u64::MAX
            || p.card_ns < p.run
            || p.ns < p.card_ns
            || p.ns == u64::MAX
            || mask & !12 != 0
            || (mask & 8 != 0) != matches!(p.code, 2 | 6)
        {
            return None;
        }
        match field("domain")? {
            2 if p.event < p.latest && (mask & 4 != 0) == matches!(p.raw_state, 2 | 6) => Some(p),
            3 if p.event == p.latest && p.raw_state == p.code && p.raw_act == p.act => Some(p),
            _ => None,
        }
    }

    fn follows(self, old: Self) -> bool {
        if self.latest == old.latest {
            return self == old;
        }
        self.run == old.run
            && self.owner == old.owner
            && self.epoch >= old.epoch
            && (if self.epoch == old.epoch {
                self.boundary == old.boundary
            } else {
                self.boundary > old.latest
            })
            && (if self.card == old.card {
                self.card_ns == old.card_ns
            } else {
                self.card > old.latest && self.card_ns >= old.ns
            })
            && self.latest > old.latest
            && (if self.event == old.event {
                (self.ns, self.code, self.act) == (old.ns, old.code, old.act)
            } else {
                self.event > old.latest && self.ns >= old.ns
            })
    }
}

/// The module answered that it cannot vouch for the packet report at this
/// moment. Unlike a damaged or a missing record this says nothing new.
pub(super) fn withheld(raw: &[u8]) -> bool {
    raw.ends_with(b"\nps1_v=1 ps1_valid=0\n")
}

impl Evidence {
    // Fixed labels for the three reads of a failed continuity check.
    #[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
    pub(super) fn label(self, raw: &[u8]) -> &'static str {
        match self {
            Self::Legacy => "legacy",
            Self::Unavailable if withheld(raw) => "invalid",
            Self::Unavailable => "malformed",
            Self::Known(p) if !matches!(p.code, 2 | 6) => "unregistered",
            Self::Known(p) if p.act == 33 => "lte",
            Self::Known(p) if p.act == 36 => "nr",
            Self::Known(_) => "other",
        }
    }

    pub fn read(text: &str) -> Self {
        if !text.contains("ps1_") {
            return Self::Legacy;
        }
        Packet::parse(text).map_or(Self::Unavailable, Self::Known)
    }

    pub fn timely(self) -> bool {
        match self {
            Self::Known(p) => clock().is_ok_and(|now| p.ns <= now.monotonic_ns),
            _ => true,
        }
    }

    pub fn from_bytes(data: &[u8]) -> Self {
        std::str::from_utf8(data).map_or(Self::Unavailable, Self::read)
    }
}

/// A missing extension cannot restore legacy permissions in the same run.
/// Remember the last accepted high-water mark through ambiguous samples.
#[derive(Default, Clone, Copy)]
pub(super) struct History {
    seen: bool,
    prior: Option<(Packet, Primary)>,
}

impl History {
    #[cfg(not(feature = "guest"))]
    pub(super) fn unchanged(self, first: Evidence, card: Primary) -> bool {
        self.prior.is_some_and(|(old, owner)| {
            owner == card
                && first == Evidence::Known(old)
                && matches!(old.code, 2 | 6)
                && matches!(old.act, 33 | 36)
        })
    }

    /// This narrower witness can retain an existing grant only. All three
    /// observations must continue the same accepted PS registration, even
    /// when a newer CS indication changed the aggregate fields.
    pub(super) fn continuing(self, reports: [Evidence; 3], card: Option<Primary>) -> Option<u8> {
        let (mut previous, accepted) = self.prior?;
        if card != Some(accepted)
            || !matches!(previous.code, 2 | 6)
            || !matches!(previous.act, 33 | 36)
        {
            return None;
        }
        for report in reports {
            let Evidence::Known(p) = report else {
                return None;
            };
            if !p.follows(previous)
                || p.epoch != previous.epoch
                || p.card != previous.card
                || p.code != previous.code
                || p.act != previous.act
            {
                return None;
            }
            previous = p;
        }
        Evidence::Known(previous).timely().then_some(previous.code)
    }

    /// The two reports after a withheld one. They must still show the very
    /// report which was accepted before it: with a newer one the packet
    /// service may have been away in between.
    pub(super) fn unmoved(self, reports: [Evidence; 2], card: Option<Primary>) -> Option<u8> {
        let (old, _) = self.prior?;
        reports
            .iter()
            .all(|r| matches!(r, Evidence::Known(p) if p.event == old.event))
            .then(|| self.continuing([Evidence::Known(old), reports[0], reports[1]], card))
            .flatten()
    }

    /// The module could not vouch for one of the reports, and the others show
    /// the accepted registration, also with newer reports of it. This says
    /// neither that the packet service is there nor that it is gone, so it
    /// keeps an existing grant for a moment only, see `data::Doubt`.
    pub(super) fn doubtful(self, rows: [&[u8]; 3], card: Option<Primary>) -> Option<u8> {
        let (old, accepted) = self.prior?;
        if card != Some(accepted) || !matches!(old.code, 2 | 6) || !matches!(old.act, 33 | 36) {
            return None;
        }
        let mut previous = old;
        let mut open = false;
        for row in rows {
            match Evidence::from_bytes(row) {
                Evidence::Unavailable if withheld(row) => open = true,
                Evidence::Known(p)
                    if p.follows(previous)
                        && (p.epoch, p.card, p.code, p.act)
                            == (old.epoch, old.card, old.code, old.act) =>
                {
                    previous = p;
                }
                _ => return None,
            }
        }
        (open && Evidence::Known(previous).timely()).then_some(old.code)
    }

    pub fn observe(&mut self, evidence: Evidence, current: Option<Primary>) -> bool {
        if evidence == Evidence::Legacy {
            return !self.seen;
        }
        self.seen = true;
        let (Evidence::Known(packet), Some(card)) = (evidence, current) else {
            return true;
        };
        if card.card != super::Status::Ready {
            return false;
        }
        if self.prior.is_some_and(|(old, observed)| {
            !packet.follows(old) || (card != observed && packet.event <= old.latest)
        }) {
            return false;
        }
        self.prior = Some((packet, card));
        true
    }
}
