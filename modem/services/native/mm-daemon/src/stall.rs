// SPDX-License-Identifier: GPL-2.0-or-later
//! An internet session which is open and carries nothing.
//!
//! The first session after the attach can stay without a single answer
//! although it has an address and the network keeps announcing itself. Only
//! a new session helps, and nothing else asks for one: the modem reports no
//! fault, and NetworkManager only detaches the bearer. This is the rule
//! Android has for it, with narrower limits: our own packets go out, no
//! answer comes, so the session is opened once again.
//!
//! Only counters are compared. A session which ever had an answer is left
//! alone and not read again. Whatever cannot be told apart is no evidence.
use a22x_telephony::subscription::Slot;
use std::collections::BTreeMap;

/// Packets of our own without any answer, as in Android.
const SENT: u64 = 10;
/// How long the answer to them may still come.
const SILENT_MS: u64 = 10_000;
/// The first session of a start with IPv6 alone although both families were
/// asked for: so far each of them stayed silent. Fewer packets are enough,
/// counted from its beginning, and its first answers have this time.
const SUSPECT_SENT: u64 = 5;
const SUSPECT_MS: u64 = 5_000;
/// The least time for the answer to the last of them.
const LAST_MS: u64 = 2_000;
/// So long the service looks at a new session by itself. After that only on
/// turns which happen anyway.
const PACED_MS: u64 = 60_000;
/// One new session per episode, and never one after another.
const SPACING_MS: u64 = 600_000;
/// Then the reason is another one. Until the next start of the modem.
const FAILURES: u8 = 3;

/// One establishment: the module's own times of it and the lane changes.
/// The first time is the start of the modem, the others count from there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Session {
    pub(crate) slot: Slot,
    pub(crate) stamps_ms: [Option<u64>; 5],
    pub(crate) switches: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Counters {
    /// Packets with an address of this session as their source.
    sent: u64,
    /// What reached the interface, and the router announcements in it.
    received: u64,
    announced: u64,
    reopened: u64,
    /// Openings asked for by this service since the last change of the SIM.
    renewed: Option<u64>,
    /// An address of IPv6 only.
    alone6: bool,
    /// IPv6 was configured, but no router ever answered.
    deaf6: bool,
}

impl Counters {
    /// `received` was read before and after the module's own record.
    pub(crate) fn parse(path: &str, received: [&str; 2], slot: Slot) -> Option<Self> {
        let number = |text: &str| {
            (!text.is_empty() && text.len() <= 20 && text.bytes().all(|b| b.is_ascii_digit()))
                .then(|| text.parse::<u64>().ok())
                .flatten()
        };
        let mut fields = BTreeMap::new();
        for word in path.split_ascii_whitespace() {
            let (key, value) = word.split_once('=')?;
            if fields.insert(key, number(value)?).is_some() {
                return None;
            }
        }
        let get = |key| fields.get(key).copied();
        let [before, after] = received.map(|text| number(text.strip_suffix('\n').unwrap_or(text)));
        let v4 = match (get("cfg4")?, get("cfg6")?) {
            (0, 1) => 0,
            (1, 0 | 1) => get("v4")?,
            _ => return None,
        };
        let lane = Some(slot as u64);
        (get("v") == Some(1) && get("lane") == lane && get("phase") == Some(5)).then_some(())?;
        Some(Self {
            sent: get("same6")?.checked_add(v4)?,
            received: before.filter(|_| before == after)?,
            announced: get("ra")?,
            reopened: get("reopen")?,
            renewed: get("renewed"),
            alone6: get("cfg4") == Some(0),
            deaf6: get("cfg6") == Some(1) && get("ra") == Some(0),
        })
    }

    fn follows(&self, old: &Self) -> bool {
        self.reopened == old.reopened
            && self.sent >= old.sent
            && self.received >= old.received
            && self.announced >= old.announced
    }

    fn answered(&self, old: &Self) -> bool {
        self.received - old.received > self.announced - old.announced
    }
}

/// An undisturbed LTE registration of the data SIM with its session open.
/// This record is about SIM1. `second` is what is known about SIM2 when
/// that one has the session.
pub(crate) fn attached(state: &str, second: Option<bool>) -> bool {
    let get = |key: &str| {
        let mut found = state
            .split_ascii_whitespace()
            .filter_map(|word| word.split_once('='))
            .filter(|(k, _)| *k == key);
        found.next().filter(|_| found.next().is_none()).map(|f| f.1)
    };
    let registered = || {
        matches!(get("state"), Some("2" | "6"))
            && get("act") == Some("33")
            && get("registered")
                .and_then(|v| v.parse::<u32>().ok())
                .is_some_and(|mask| mask & 8 != 0)
    };
    second.unwrap_or_else(registered)
        && get("pdn") == Some("5")
        && ["stop", "error", "blocked"]
            .iter()
            .all(|key| get(key) == Some("0"))
}

impl Session {
    fn age_ms(&self, now_ms: u64) -> Option<u64> {
        now_ms.checked_sub(self.stamps_ms[0]?.checked_add(self.stamps_ms[1]?)?)
    }
}

/// What the journal of the phone says about it.
#[derive(Clone, Copy)]
pub(crate) enum Told {
    Again,
    Refused,
    Works,
}

pub(crate) fn told(slot: Slot, what: Told) -> &'static str {
    match (slot, what) {
        (Slot::One, Told::Again) => "SIM1 internet carries nothing, opened again",
        (Slot::Two, Told::Again) => "SIM2 internet carries nothing, opened again",
        (Slot::One, Told::Refused) => "SIM1 internet carries nothing, reopening refused",
        (Slot::Two, Told::Refused) => "SIM2 internet carries nothing, reopening refused",
        (Slot::One, Told::Works) => "SIM1 internet works after reopening",
        (Slot::Two, Told::Works) => "SIM2 internet works after reopening",
    }
}

struct Watch {
    session: Session,
    first: Counters,
    last: Counters,
    /// Since when anything was sent at all.
    sending_ms: Option<u64>,
    /// Since when enough was sent for an answer.
    due_ms: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Wait,
    /// The session carries data. `true` when it is the one opened here.
    Alive(bool),
    Reopen,
}

#[derive(Default)]
pub(crate) struct Stall {
    watch: Option<Watch>,
    /// Nothing more to learn about this one.
    settled: Option<Session>,
    reopened_ms: Option<u64>,
    failures: u8,
    /// The lane change after which these failures were counted.
    failed: u64,
    since: Option<(Session, u64)>,
}

impl Stall {
    /// Any look at this session, also one which cannot judge it.
    pub(crate) fn seen(&mut self, session: Session, now_ms: u64) {
        if self.since.is_none_or(|(old, _)| old != session) {
            self.since = Some((session, now_ms));
        }
    }

    /// Whether the service comes back to this session by itself.
    pub(crate) fn paced(&self, session: Session, now_ms: u64) -> bool {
        self.wants(session)
            && self
                .since
                .is_none_or(|(old, at)| old != session || now_ms.saturating_sub(at) < PACED_MS)
    }

    /// Only an undecided session is worth reading the counters.
    pub(crate) fn wants(&self, session: Session) -> bool {
        self.settled != Some(session)
            && (self.failures < FAILURES || self.failed != session.switches)
    }

    /// Evidence is only good as long as nothing else was going on.
    pub(crate) fn pause(&mut self) {
        self.watch = None;
    }

    /// `dual` tells that both families were asked for. `now_ms` stands
    /// still while the phone sleeps.
    pub(crate) fn observe(
        &mut self,
        session: Session,
        now: Counters,
        dual: bool,
        now_ms: u64,
    ) -> Verdict {
        if !self.wants(session) {
            return Verdict::Wait;
        }
        // The interface starts from zero with the first session only.
        let first = session.switches == 0 && now.reopened == 0;
        let origin = first && now.received > now.announced;
        let watch = match &mut self.watch {
            Some(watch) if watch.session == session && now.follows(&watch.last) => watch,
            other => other.insert(Watch {
                session,
                first: now,
                last: now,
                sending_ms: None,
                due_ms: None,
            }),
        };
        watch.last = now;
        if origin || now.answered(&watch.first) {
            self.watch = None;
            self.settled = Some(session);
            let ours = self.failures > 0;
            self.failures = 0;
            return Verdict::Alive(ours);
        }
        let suspect = dual && (first && now.alone6 || now.deaf6);
        let sent = if suspect && first {
            now.sent
        } else {
            now.sent - watch.first.sent
        };
        if sent == 0 {
            return Verdict::Wait;
        }
        let sending = *watch.sending_ms.get_or_insert(now_ms);
        if sent < if suspect { SUSPECT_SENT } else { SENT } {
            return Verdict::Wait;
        }
        let due = *watch.due_ms.get_or_insert(now_ms);
        let silent = if suspect {
            now_ms.saturating_sub(sending) >= SUSPECT_MS && now_ms.saturating_sub(due) >= LAST_MS
        } else {
            now_ms.saturating_sub(due) >= SILENT_MS
        };
        // The age is the module's own record. It also holds when this
        // service was started anew since the last time.
        // A change of the SIM gives a new session, which may be opened again
        // once without any delay. The module counts from that change on.
        let spaced = self
            .reopened_ms
            .is_none_or(|at| now_ms.saturating_sub(at) >= SPACING_MS)
            && (now.reopened == 0 || session.age_ms(now_ms).is_some_and(|age| age >= SPACING_MS));
        let allowed = match now.renewed {
            Some(0) => true,
            Some(n) => n < u64::from(FAILURES) && spaced,
            None => spaced,
        };
        if silent && allowed {
            Verdict::Reopen
        } else {
            Verdict::Wait
        }
    }

    /// The module took the request, or it is not known whether it did.
    pub(crate) fn reopened(&mut self, session: Session, now_ms: u64) {
        self.watch = None;
        self.settled = Some(session);
        self.reopened_ms = Some(now_ms);
        if self.failed != session.switches {
            (self.failures, self.failed) = (0, session.switches);
        }
        self.failures += 1;
    }

    /// Whether the module itself counts these openings per change of the SIM.
    pub(crate) fn counted(&self) -> bool {
        self.watch
            .as_ref()
            .is_some_and(|w| w.last.renewed.is_some())
    }

    /// An older module cannot do this. Do not ask it again.
    pub(crate) fn unsupported(&mut self, session: Session) {
        self.watch = None;
        self.settled = Some(session);
    }
}

#[cfg(test)]
#[path = "stall_tests.rs"]
mod tests;
