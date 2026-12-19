// SPDX-License-Identifier: MIT
//! One optional, read-only lifecycle per MM connection. No active SIM
//! services or bus ownership are inferred from the presentation state.
#[path = "signal.rs"]
mod signal;
pub use signal::*;

use crate::{
    read, selection, Double, Error, Fault, Health, Intent, Mode, Node, Observation, Publication,
    Publisher, Read, ReadOnlySlot2, Record, Source, Update, Value,
};

pub struct Sidecar {
    pub(crate) state: ReadOnlySlot2,
    pub(crate) gate: crate::local::Gate,
    pub(crate) verified_health: Option<Health>,
    output: Publication,
    warned: bool,
}
impl Sidecar {
    pub fn new(mode: Mode, selected: &str) -> Self {
        let state = match mode {
            Mode::Card => ReadOnlySlot2::card(),
            Mode::V1 => ReadOnlySlot2::v1(),
            Mode::V2 => ReadOnlySlot2::v2(),
            Mode::Local => ReadOnlySlot2::local(selection(selected).ok()),
        };
        Self {
            state,
            gate: Default::default(),
            verified_health: None,
            output: Publication::default(),
            warned: false,
        }
    }
    pub fn legacy(name: &str) -> Result<Self, Error> {
        match name {
            "card" => Ok(Self::new(Mode::Card, "")),
            "v1" => Ok(Self::new(Mode::V1, "")),
            _ => Err(Error::InvalidArgs),
        }
    }
    pub fn state(&self) -> &ReadOnlySlot2 {
        &self.state
    }
    pub fn output(&self) -> &Publication {
        &self.output
    }
    pub fn warned(&self) -> bool {
        self.warned
    }
    pub fn get(&self, path: &str, iface: &str, key: &str) -> Option<Value> {
        self.output.objects().get(path, iface, key)
    }
    pub fn interrupt(&mut self, sink: &mut impl Publisher) -> Result<(), Error> {
        self.verified_health = None;
        let _ = self.state.interrupt();
        self.output.withdraw(self.state.mode() == Mode::Local, sink)
    }

    pub(crate) fn apply(&mut self, update: Update, sink: &mut impl Publisher) -> Result<(), Error> {
        if update.withdraw {
            self.output
                .withdraw(self.state.mode() == Mode::Local, sink)?;
        }
        match update.intent {
            Intent::Publish(view) => self.output.publish(self.state.bus(), view, sink),
            Intent::Revise(view) => self.output.revise(view, true, sink),
            Intent::None => Ok(()),
            Intent::Resample { .. } => Err(Error::Protocol),
        }
    }

    /// The caller provides a distinct nonzero serial per connection.
    /// Dropped generation, malformed input or publication failure never
    /// leaves an owner bound to a previous display.
    pub fn poll(
        &mut self,
        bus: u64,
        health: Health,
        source: &mut impl Source,
        sink: &mut impl Publisher,
    ) {
        let mode = self.state.mode();
        if self.turn(bus, health, source, sink).is_err() {
            let _ = self.interrupt(sink);
            if matches!(mode, Mode::Card | Mode::V1) && !self.warned {
                self.warned = true;
                sink.warning();
            }
        }
        if mode == Mode::Local {
            sink.inbox_valid();
        }
    }

    fn turn(
        &mut self,
        bus: u64,
        health: Health,
        source: &mut impl Source,
        sink: &mut impl Publisher,
    ) -> Result<(), Error> {
        let mode = self.state.mode();
        let Some(startup) = health
            .generation(matches!(mode, Mode::V2 | Mode::Local))
            .filter(|_| bus != 0)
        else {
            return self.interrupt(sink);
        };
        match mode {
            Mode::Card | Mode::V1 => {
                if bus != self.state.bus() || startup != self.state.startup() {
                    self.interrupt(sink)?;
                    self.state.reset_legacy(bus, startup);
                }
                let sample = match read(source, mode, startup) {
                    Ok(Some(Record::V1(s))) => Some(s),
                    Ok(Some(Record::Card(c))) => Some(self.state.remember(c)),
                    _ => None,
                };
                if let Some(sample) = sample {
                    let update = self.state.legacy(sample);
                    self.apply(update, sink)?;
                } else {
                    self.interrupt(sink)?;
                }
                self.warned = false;
                Ok(())
            }
            Mode::V2 => {
                let Some(pair) = pair(source, startup, health, None).ok().flatten() else {
                    return self.interrupt(sink);
                };
                let update = self.state.observe(bus, health, Read::V2(pair));
                self.apply(update, sink)
            }
            Mode::Local => {
                let mut row = crosscheck(source, health);
                if matches!(row, Err(Fault::Pending)) {
                    // One passive, connection-scoped defer. Never resubmit a command.
                    if self.state.bus() != 0
                        && (self.state.bus() != bus || self.state.startup() != startup)
                        || !source.defer(bus, startup, 24_000_000)
                    {
                        return self.interrupt(sink);
                    }
                    row = crosscheck(source, health);
                }
                let Some(value) = row.ok().flatten() else {
                    return self.interrupt(sink);
                };
                let update = self.state.local_sample(bus, startup, value);
                if self.state.current().is_none() {
                    return self.interrupt(sink);
                }
                self.verified_health = Some(health);
                self.apply(update, sink)
            }
        }
    }
}

fn pair(
    source: &mut impl Source,
    startup: u32,
    health: Health,
    card: Option<(&mut [u8; 513], &mut usize)>,
) -> Result<Option<Double>, Fault> {
    let Some(Record::V2(first)) = read(source, Mode::V2, startup)? else {
        return Ok(None);
    };
    if let Some((buf, len)) = card {
        *len = source.read(Node::Cards, buf)?.ok_or(Fault::NoData)?;
        if *len > buf.len() || !buf[..*len].is_ascii() {
            return Err(Fault::InvalidText);
        }
    }
    let Some(Record::V2(last)) = read(source, Mode::V2, startup)? else {
        return Ok(None);
    };
    // Both independent post-read guards have already matched the startup.
    Ok(Some(Double {
        first,
        after_first: health,
        last,
        after_last: health,
    }))
}

pub fn crosscheck(source: &mut impl Source, health: Health) -> Result<Option<Observation>, Fault> {
    let Some(startup) = health.generation(true) else {
        return Ok(None);
    };
    let mut card = [0; 513];
    let mut len = 0;
    let Some(pair) = pair(source, startup, health, Some((&mut card, &mut len)))? else {
        return Ok(None);
    };
    Ok(pair.crosscheck(health, &card[..len]).ok())
}
