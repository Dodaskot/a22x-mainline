// SPDX-License-Identifier: GPL-2.0-or-later
//! Native R screen and HFP admission. No modem operation or bus activation.
mod files;
mod policy;
#[cfg(test)]
mod tests;

pub(crate) use files::{hfp_program, system, Seal};

use crate::bus::{Bus, DBUS, ROOT};
use crate::{invalid, sensor::OUTPUT, Result};
use dbus::arg::{ArgType, Array, Dict, Iter};
use dbus::{Message, Path};

pub const AUTHORITY: &str = "org.a22x.ModemAuthority1";
pub const OTHER: &str = "/org/freedesktop/ModemManager1/Modem/1";
const MODEMS: [&str; 2] = ["/org/freedesktop/ModemManager1/Modem/0", OTHER];
const SIMS: [&str; 2] = [
    "/org/freedesktop/ModemManager1/SIM/0",
    "/org/freedesktop/ModemManager1/SIM/1",
];
const CALL: &str = "/org/freedesktop/ModemManager1/Call/";
const SMS: &str = "/org/freedesktop/ModemManager1/SMS/";
const MAX_OBJECTS: usize = 256;
const SHAPE: &str = "unexpected MM authority snapshot";

// Check the PID supplied by the existing voice parent before opening any
// process handle. The unique name must still be current after pinning.
pub fn initial_owner(bus: &Bus, mm: &str, pid: u32) -> Result<bool> {
    let (uid,): (u32,) = bus.call(DBUS, ROOT, DBUS, "GetConnectionUnixUser", (mm,), 220)?;
    let (actual,): (u32,) = bus.call(DBUS, ROOT, DBUS, "GetConnectionUnixProcessID", (mm,), 220)?;
    Ok(uid == 0 && pid > 1 && actual == pid)
}

type Object = Path<'static>;
type Line = (Object, u32, u64, u32);
type Child = (u32, u64, bool);
type Rows<'a, V> = Dict<'a, Object, V, Iter<'a>>;

pub fn read_calls(msg: &Message) -> Result<Vec<Object>> {
    let mut args = msg.iter_init();
    let mut value = args
        .recurse(ArgType::Variant)
        .ok_or_else(|| invalid(SHAPE))?;
    // Vec<Path> alone would interpret a mismatched array as an empty list.
    // Empty is meaningful on the idle SIM, so require exactly variant(ao).
    if args.next() || value.arg_type() != ArgType::Array || &*value.signature() != "ao" {
        return Err(invalid(SHAPE));
    }
    let paths: Array<'_, Object, Iter<'_>> = value.read().map_err(|_| invalid(SHAPE))?;
    Ok(paths.take(2).collect())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Snapshot {
    lines: Vec<(Object, Line)>,
    children: Vec<(Object, Child)>,
}

impl Snapshot {
    pub fn read(msg: &Message) -> Result<Self> {
        // Dict preserves duplicate keys. Check signatures even for empty
        // arrays, where inspecting an element cannot establish its type.
        let mut it = msg.iter_init();
        if it.read::<u32>().ok() != Some(1)
            || it.arg_type() != ArgType::Array
            || &*it.signature() != "a{o(outu)}"
        {
            return Err(invalid(SHAPE));
        }
        let lines: Rows<'_, Line> = it.read().map_err(|_| invalid(SHAPE))?;
        if it.arg_type() != ArgType::Array || &*it.signature() != "a{o(utb)}" {
            return Err(invalid(SHAPE));
        }
        let children: Rows<'_, Child> = it.read().map_err(|_| invalid(SHAPE))?;
        if it.arg_type() != ArgType::Invalid {
            return Err(invalid(SHAPE));
        }
        let mut snap = Self {
            lines: lines.take(3).collect(),
            children: children.take(MAX_OBJECTS + 1).collect(),
        };
        // D-Bus dictionaries are unordered.
        snap.lines.sort_unstable_by_key(|(_, (_, slot, ..))| *slot);
        snap.children.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        snap.validate()?;
        Ok(snap)
    }

    fn validate(&self) -> Result<()> {
        if self.lines.len() > MODEMS.len() || self.children.len() > MAX_OBJECTS {
            return Err(invalid(SHAPE));
        }
        let mut slots = [false; 2];
        let mut ussd = false;
        for (modem, (sim, slot, generation, flags)) in &self.lines {
            let index = slot
                .checked_sub(1)
                .filter(|i| *i < 2)
                .ok_or_else(|| invalid(SHAPE))? as usize;
            if &**modem != MODEMS[index]
                || &**sim != SIMS[index]
                || std::mem::replace(&mut slots[index], true)
                || *generation == 0
                || flags & !127 != 0
                || (flags & 64 != 0 && flags & 1 == 0)
                || (flags & 8 != 0 && (flags & 4 == 0 || std::mem::replace(&mut ussd, true)))
            {
                return Err(invalid(SHAPE));
            }
        }
        let mut previous = None;
        for (path, (slot, generation, _)) in &self.children {
            // The high and low halves of C's backend Id are both nonzero.
            let raw = path
                .strip_prefix(CALL)
                .or_else(|| path.strip_prefix(SMS))
                .ok_or_else(|| invalid(SHAPE))?;
            let id = raw.parse::<u64>().map_err(|_| invalid(SHAPE))?;
            if !raw.bytes().all(|b| b.is_ascii_digit())
                || raw.starts_with('0')
                || id >> 32 == 0
                || id as u32 == 0
                || previous == Some(path)
                || !self
                    .lines
                    .iter()
                    .any(|(_, (_, s, g, _))| (slot, generation) == (s, g))
            {
                return Err(invalid(SHAPE));
            }
            previous = Some(path);
        }
        Ok(())
    }

    fn earpiece(&self, probe: &impl Probe) -> Result<bool> {
        let mut calls = self
            .children
            .iter()
            .filter(|(path, _)| path.starts_with(CALL));
        let Some((call, (slot, _, false))) = calls.next() else {
            return Ok(false);
        };
        if calls.next().is_some() {
            return Ok(false);
        }
        for (modem, (_, s, _, flags)) in &self.lines {
            // A locked/absent SIM has no authority row or Voice property.
            if flags & 1 == 0 || flags & 32 != 0 {
                return Ok(false);
            }
            let expected = if s == slot {
                std::slice::from_ref(call)
            } else {
                &[]
            };
            if probe.calls(modem)? != expected {
                return Ok(false);
            }
        }
        if probe.state(call)? != 4 {
            return Ok(false);
        }
        for key in OUTPUT {
            if probe.audio(key)? {
                return Ok(false);
            }
        }
        for key in ["HasProximity", "ProximityNear"] {
            if !probe.proximity(key)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

pub trait Probe {
    fn owned(&self) -> Result<()>;
    fn snapshot(&self) -> Result<Snapshot>;
    fn calls(&self, modem: &str) -> Result<Vec<Object>>;
    fn state(&self, call: &str) -> Result<i32>;
    fn audio(&self, key: &str) -> Result<bool>;
    fn proximity(&self, key: &str) -> Result<bool>;
}

pub fn requested(probe: &impl Probe) -> Result<bool> {
    probe.owned()?;
    let before = probe.snapshot()?;
    let grant = before.earpiece(probe)? && before == probe.snapshot()?;
    // A changed owner is terminal even on a negative grant. Signals queued
    // during the round trip are also drained before the lease is written.
    probe.owned()?;
    Ok(grant)
}
