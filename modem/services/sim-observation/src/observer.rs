// SPDX-License-Identifier: MIT
use super::{
    decimal, slot2_card, slot2_card_exact, slot2_follows, slot2_objects, slot2_v1, CardKey,
    CardSnapshot, Display, Error, Observation, Sample,
};

/// Health fields from one bounded, validated state read. A missing mandatory
/// field or malformed record is Read::Lost. Legacy formats omit blocked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Health {
    pub first_ms: u32,
    pub blocked: Option<u32>,
    pub error: i32,
    pub stop: u32,
    pub finished: u32,
}
impl Health {
    pub fn generation(self, v2: bool) -> Option<u32> {
        (self.first_ms != 0
            && self.error == 0
            && self.stop == 0
            && self.finished == 0
            && (!v2 || self.blocked == Some(0)))
        .then_some(self.first_ms)
    }
}

/// Observations in read order, with a separate guard following each one.
#[derive(Clone, Copy)]
pub struct Double {
    pub first: Observation,
    pub after_first: Health,
    pub last: Observation,
    pub after_last: Health,
}
impl Double {
    fn checked(self, startup: u32) -> bool {
        self.after_first.generation(true) == Some(startup)
            && self.after_last.generation(true) == Some(startup)
            && (self.first.key().run_ns / 1_000_000) as u32 == startup
            && slot2_follows(self.first.sample(), self.last.sample())
    }
    /// The caller obtained the two-row independent record in between
    /// snapshots. A matching status alone never replaces exact equality.
    pub fn crosscheck(self, health: Health, card: &[u8]) -> Result<Observation, Error> {
        let startup = health.generation(true).ok_or(Error::Stale)?;
        let independent = slot2_card(card)?;
        let sample = self.last.sample();
        if self.first != self.last
            || !self.checked(startup)
            || independent.status != sample.status()
            || sample.key().card_event == 0
            || slot2_objects(independent).is_none()
        {
            return Err(Error::Stale);
        }
        Ok(self.last)
    }
}
pub enum Read<'a> {
    Single {
        row: &'a [u8],
        after: Health,
    },
    V2(Double),
    Local {
        pair: Double,
        card: &'a [u8],
    },
    /// One passive recheck only, scoped to the same connection and startup.
    Deferred,
    Lost,
}

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum Intent {
    None,
    Publish(Display),
    Revise(Display),
    Resample { startup: u32, delay_ns: u64 },
}

#[must_use]
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub struct Update {
    /// Withdraw dependent surfaces and pending operations before any new
    /// publication. This does not allocate or restore a service binding.
    pub withdraw: bool,
    pub intent: Intent,
}
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Mode {
    Card,
    V1,
    V2,
    Local,
}

/// Narrow observation-only adapter for legacy UI clients. Use State for
/// owner-checked service evidence. The two paths never share permissions.
pub struct ReadOnlySlot2 {
    mode: Mode,
    selection: Option<CardKey>,
    bus: u64,
    startup: u32,
    previous: Option<Sample>,
    card_label: Option<&'static str>,
    highest: Option<Observation>,
    floor: Option<u64>,
    interrupted: bool,
    published: Option<Display>,
    deferred: Option<(u64, u32)>,
}
impl ReadOnlySlot2 {
    pub(crate) fn new(mode: Mode, selection: Option<CardKey>) -> Self {
        Self {
            mode,
            selection,
            bus: 0,
            startup: 0,
            previous: None,
            card_label: None,
            highest: None,
            floor: None,
            interrupted: false,
            published: None,
            deferred: None,
        }
    }

    pub fn card() -> Self {
        Self::new(Mode::Card, None)
    }
    pub fn v1() -> Self {
        Self::new(Mode::V1, None)
    }
    pub fn v2() -> Self {
        Self::new(Mode::V2, None)
    }
    pub fn local(selection: Option<CardKey>) -> Self {
        Self::new(
            Mode::Local,
            selection.filter(|key| {
                [key.run_ns, key.epoch, key.card_event]
                    .into_iter()
                    .all(|n| !matches!(n, 0 | u64::MAX))
            }),
        )
    }
    pub fn mode(&self) -> Mode {
        self.mode
    }
    pub fn bus(&self) -> u64 {
        self.bus
    }
    pub fn startup(&self) -> u32 {
        self.startup
    }
    pub fn previous(&self) -> Option<Sample> {
        self.previous
    }
    pub fn previous_label(&self) -> Option<&'static str> {
        self.previous.map(|s| {
            self.card_label
                .unwrap_or_else(|| crate::status_label(s.status))
        })
    }
    pub fn highest(&self) -> Option<Observation> {
        self.highest
    }
    pub fn floor(&self) -> Option<u64> {
        self.floor
    }
    pub fn selection(&self) -> Option<CardKey> {
        self.selection
    }
    pub fn shown(&self) -> Option<Sample> {
        self.previous.filter(|_| self.published.is_some())
    }
    pub fn display(&self) -> Option<Display> {
        self.published
    }
    pub fn interrupted(&self) -> bool {
        self.interrupted
    }
    pub(crate) fn revoke_selection(&mut self) {
        self.interrupted = true;
    }
    pub(crate) fn confirm_local(&mut self, current: Observation) -> Update {
        self.highest = Some(current);
        self.show(
            Sample::after(current.sample(), current.key().card_event),
            false,
        )
    }
    /// Only a live, independently crosschecked local observation.
    pub fn current(&self) -> Option<Observation> {
        self.highest.filter(|_| {
            self.mode == Mode::Local && self.published.is_some() && self.deferred.is_none()
        })
    }
    /// The initial selection is an exact immutable anchor. It never silently
    /// follows card replacement, withdrawal or a different MM connection.
    pub fn selected(&self) -> Option<Observation> {
        self.current()
            .filter(|o| !self.interrupted && self.selection == Some(o.key()))
    }
    pub fn interrupt(&mut self) -> Update {
        self.deferred = None;
        match self.mode {
            Mode::V2 => {
                self.floor = None;
                self.previous = None;
            }
            Mode::Local => {
                if let Some(old) = self.highest {
                    self.interrupted = true;
                    self.floor = Some(old.sample().events());
                }
            }
            Mode::V1 | Mode::Card => (),
        }
        Update {
            withdraw: self.published.take().is_some(),
            intent: Intent::None,
        }
    }

    /// The owner uses a distinct nonzero connection serial per connection.
    /// On publication failure, call interrupt before accepting another read.
    pub fn observe(&mut self, bus: u64, health: Health, read: Read<'_>) -> Update {
        let Some(startup) = health
            .generation(matches!(self.mode, Mode::V2 | Mode::Local))
            .filter(|_| bus != 0)
        else {
            return self.interrupt();
        };
        let deferred = self.deferred.take();
        if deferred.is_some_and(|id| id != (bus, startup)) {
            return self.interrupt();
        }
        match (self.mode, read) {
            (Mode::Card | Mode::V1, Read::Single { row, after }) => {
                let reset = self.bus != bus || self.startup != startup;
                if reset {
                    self.reset_legacy(bus, startup);
                }
                if after.generation(false) != Some(startup) {
                    return self.interrupt();
                }
                let parsed = if self.mode == Mode::Card {
                    slot2_card_exact(row).map(|c| self.remember(c))
                } else {
                    slot2_v1(row)
                };
                let Ok(sample) = parsed else {
                    return self.interrupt();
                };
                if reset {
                    self.show(sample, true)
                } else {
                    self.legacy(sample)
                }
            }
            (Mode::V2, Read::V2(pair)) => self.v2_pair(bus, startup, pair),
            (Mode::Local, Read::Local { pair, card }) => {
                let Ok(value) = pair.crosscheck(health, card) else {
                    return self.interrupt();
                };
                self.local_sample(bus, startup, value)
            }
            (Mode::Local, Read::Deferred)
                if deferred.is_none()
                    && (self.bus == 0 || self.bus == bus && self.startup == startup) =>
            {
                self.deferred = Some((bus, startup));
                Update {
                    withdraw: false,
                    intent: Intent::Resample {
                        startup,
                        delay_ns: 24_000_000,
                    },
                }
            }
            _ => self.interrupt(),
        }
    }

    pub(crate) fn remember(&mut self, card: CardSnapshot) -> Sample {
        self.card_label = Some(card.label());
        card.sample()
    }

    /// Observe a decoded legacy row after verifying its generation.
    pub(crate) fn legacy(&mut self, sample: Sample) -> Update {
        if self.mode == Mode::V1 && self.previous.is_some_and(|p| !v1_follows(p, sample)) {
            return self.interrupt();
        }
        self.show(sample, false)
    }

    pub(crate) fn reset_legacy(&mut self, bus: u64, startup: u32) {
        self.bus = bus;
        self.startup = startup;
        self.previous = None;
        self.card_label = None;
    }

    fn show(&mut self, sample: Sample, reset: bool) -> Update {
        let old = self.previous.replace(sample);
        let replace = reset
            || old.is_some_and(|prior| {
                prior.epoch != sample.epoch
                    || self.mode == Mode::Card && sample.events < prior.events
            });
        let mut next = slot2_objects(sample);
        if self.mode == Mode::Local {
            if let Some(view) = &mut next {
                view.capabilities = 4;
            }
        }
        let prior = self.published;
        self.published = next;
        let withdraw = prior.is_some() && (next.is_none() || replace);
        let intent = match next {
            Some(view) if prior.is_none() || withdraw => Intent::Publish(view),
            Some(view) if prior != next || old != Some(sample) => Intent::Revise(view),
            _ => Intent::None,
        };
        Update { withdraw, intent }
    }

    fn v2_pair(&mut self, bus: u64, startup: u32, pair: Double) -> Update {
        let old = self.highest;
        let a = pair.first.sample();
        let b = pair.last.sample();
        if !pair.checked(startup)
            || old.is_some_and(|o| {
                a.key().run_ns < o.key().run_ns
                    || a.key().run_ns == o.key().run_ns && !slot2_follows(o.sample(), a)
            })
        {
            return self.interrupt();
        }
        let reset = self.floor.is_none()
            || self.bus != bus
            || old.is_none_or(|o| o.key().run_ns != a.key().run_ns);
        self.highest = Some(pair.last);
        if reset {
            self.floor = Some(a.events());
            self.previous = None;
            self.bus = bus;
            self.startup = startup;
        }
        let floor = self.floor.unwrap_or(a.events());
        if b.key().card_event <= floor || slot2_objects(Sample::after(b, 0)).is_none() {
            self.previous = None;
            return Update {
                withdraw: self.published.take().is_some(),
                intent: Intent::None,
            };
        }
        // A visible card's event is at or after its epoch boundary.
        // Filter on the newer witness even inside a previously admitted epoch.
        let replaced = old.is_some_and(|o| o.key() != b.key());
        self.show(Sample::after(b, b.key().card_event), reset || replaced)
    }

    pub(crate) fn local_sample(&mut self, bus: u64, startup: u32, value: Observation) -> Update {
        let old = self.highest;
        if self.bus != 0 && self.bus != bus
            || old.is_some_and(|o| !slot2_follows(o.sample(), value.sample()))
        {
            return self.interrupt();
        }
        let replaced = old.is_some_and(|o| o.key() != value.key());
        if replaced {
            self.interrupted = true;
        }
        self.bus = bus;
        self.startup = startup;
        self.highest = Some(value);
        let floor = *self.floor.get_or_insert(value.sample().events());
        self.show(
            Sample::after(value.sample(), floor.max(value.key().card_event)),
            replaced,
        )
    }
}
fn v1_follows(old: Sample, new: Sample) -> bool {
    new.epoch >= old.epoch
        && new.events >= old.events
        && new.epoch - old.epoch <= new.events - old.events
        && (new.events != old.events || new == old)
        && (new.epoch != old.epoch || new.status == old.status)
}

pub fn selection(text: &str) -> Result<CardKey, Error> {
    let mut parts = text.split(',');
    let mut field = || {
        parts
            .next()
            .and_then(decimal)
            .filter(|n| !matches!(*n, 0 | u64::MAX))
            .ok_or(Error::InvalidArgs)
    };
    let key = CardKey {
        run_ns: field()?,
        epoch: field()?,
        card_event: field()?,
    };
    if parts.next().is_some() {
        return Err(Error::InvalidArgs);
    }
    Ok(key)
}
