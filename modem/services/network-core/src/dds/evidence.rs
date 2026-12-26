//! Passive corroboration of the service observed after one settled data selection.
//! No commands or permission changes. A mode receipt is not a service witness.
use super::executor::Scope;
use crate::Binding;

const MS: u64 = 1_000_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Rat {
    Lte,
    Nr,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Access {
    Lte,
    Nsa,
    Sa,
}

/// Same current packet registration and physical channels. Supply None for
/// missing, conflicting, stale or unrelated measurements. No display hints.
#[derive(Clone, Copy)]
pub struct Serving {
    pub owner: Binding,
    pub packet: Rat,
    pub primary: Rat,
    pub secondary_nr: Option<bool>,
}

impl Serving {
    fn access(self, owner: Binding) -> Option<Access> {
        if self.owner != owner {
            return None;
        }
        match (self.packet, self.primary, self.secondary_nr) {
            (Rat::Lte, Rat::Lte, Some(false)) => Some(Access::Lte),
            (Rat::Lte, Rat::Lte, Some(true)) => Some(Access::Nsa),
            (Rat::Nr, Rat::Nr, None | Some(false)) => Some(Access::Sa),
            _ => None,
        }
    }
}

/// Current voice-capable IMS registration, already validated by its owner.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Voice {
    pub owner: Binding,
    pub worker: u64,
    pub registration: u64,
}

/// All fields must be freshly bracketed by the same scope. The path is the
/// exclusive current cellular default with independently verified traffic,
/// bound to the exact activation epoch. Omit it on handover, VPN or doubt.
#[derive(Clone, Copy)]
pub struct Sample {
    pub scope: Scope,
    pub started_ns: u64,
    pub serving: Option<Serving>,
    pub path: Option<(Binding, u64)>,
    pub voice: [Option<Voice>; 2],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    pub radio: Option<Access>,
    pub data: bool,
    pub voices: [bool; 2],
    /// Three independent samples have the same radio, path and two registrations.
    pub stable: bool,
}

type Streak = (Access, u64, [Option<Voice>; 2]);

pub struct Observer {
    scope: Scope,
    deadline: u64,
    last: Option<Streak>,
    count: u8,
}

impl Observer {
    /// Start with an independently validated scope after settlement. Its serial
    /// stays fixed for the whole observation. No anonymous report can open it.
    pub fn begin(scope: Scope, deadline: u64) -> Option<Self> {
        scope.cut(scope.selected?, deadline).ok()?;
        (scope.now_ns != 0).then_some(Self {
            scope,
            deadline,
            last: None,
            count: 0,
        })
    }

    /// None permanently retires this observer. A new selection needs its own
    /// scope even when it returns to the same slot and network.
    pub fn observe(&mut self, s: Sample) -> Option<View> {
        let now = s.scope.now_ns;
        if now >= self.deadline
            || s.scope
                != (Scope {
                    now_ns: now,
                    ..self.scope
                })
            || s.started_ns <= self.scope.now_ns
            || s.started_ns > now
        {
            self.deadline = 0;
            return None;
        }
        let gap = now - self.scope.now_ns;
        self.scope = s.scope;
        let owner = s.scope.cards[s.scope.selected? as usize];
        let fresh = now - s.started_ns <= 1000 * MS;
        let radio = s.serving.filter(|_| fresh).and_then(|v| v.access(owner));
        let path = s.path.filter(|&(b, n)| fresh && b == owner && n > 0);
        let voices = [0, 1].map(|i| {
            fresh
                && s.voice[i].is_some_and(|v| {
                    v.owner == s.scope.cards[i] && v.worker != 0 && v.registration != 0
                })
        });
        let current = radio
            .zip(path)
            .filter(|_| voices == [true; 2])
            .map(|(access, (_, epoch))| (access, epoch, s.voice));
        self.count = if current.is_none() {
            0
        } else if current == self.last && (300 * MS..=1500 * MS).contains(&gap) {
            self.count.saturating_add(1)
        } else {
            1
        };
        self.last = current;
        Some(View {
            radio,
            data: path.is_some(),
            voices,
            stable: self.count >= 3,
        })
    }
}
