// SPDX-License-Identifier: GPL-2.0-or-later
//! PipeWire graph policy. Only a NoPair outcome permits trying the virtual
//! source. Bad JSON or missing graph structure must fail before recording.

use crate::json::{self, Value};
use std::collections::HashMap;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    NoPair,
}

use Error::{Invalid, NoPair};
type Result<T> = std::result::Result<T, Error>;
pub type Serials = [u64; 4];

const NODE: &str = "PipeWire:Interface:Node";
const DEVICE: &str = "PipeWire:Interface:Device";
const PORT: &str = "PipeWire:Interface:Port";
const LINK: &str = "PipeWire:Interface:Link";

fn number(value: Option<&Value<'_>>) -> Result<u64> {
    let digits = match value.ok_or(Invalid)? {
        Value::Text(s) => s.as_ref(),
        Value::Number(s) => s,
        _ => return Err(NoPair),
    };
    if digits.len() > 20 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(NoPair);
    }
    digits
        .parse::<u64>()
        .ok()
        .filter(|n| (1..u64::MAX).contains(n))
        .ok_or(NoPair)
}

fn props<'r, 'a>(row: &'r Value<'a>) -> Result<&'r Value<'a>> {
    match row.get("info").and_then(|i| i.get("props")) {
        Some(p @ Value::Object(_)) => Ok(p),
        _ => Err(Invalid),
    }
}

fn disabled(value: Option<&Value<'_>>) -> bool {
    match value {
        None | Some(Value::False) => true,
        Some(Value::Text(s)) => s == "false",
        // In the reference, false also compares equal to numeric zero.
        Some(Value::Number(s)) => s.parse::<f64>() == Ok(0.0),
        _ => false,
    }
}

impl Value<'_> {
    fn label(&self, key: &str) -> Option<&str> {
        self.get(key)?.text()
    }

    fn accepts(&self, key: &str, expected: u64) -> Result<bool> {
        match self.get(key) {
            None => Ok(true),
            value => Ok(number(value)? == expected),
        }
    }
}

pub struct Graph<'a> {
    rows: Vec<Value<'a>>,
    /// The address of the headset the person chose.
    wanted: Option<&'a str>,
}

impl<'a> Graph<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self> {
        let rows = json::parse(bytes).ok_or(Invalid)?;
        Ok(Self { rows, wanted: None })
    }

    pub fn choose(mut self, address: Option<&'a str>) -> Self {
        self.wanted = address;
        self
    }

    /// Whether this node belongs to the chosen headset. Without a choice any
    /// device will do except a watch, which must not take the voice alone.
    fn eligible(&self, p: &Value<'_>) -> bool {
        let Some(wanted) = self.wanted else {
            return !self.watch(p);
        };
        if let Some(address) = p.label("api.bluez5.address") {
            return address.eq_ignore_ascii_case(wanted);
        }
        p.label("node.name").is_some_and(|name| {
            let name = name.replace('_', ":").to_ascii_uppercase();
            name.contains(&wanted.to_ascii_uppercase())
        })
    }

    /// Class of Device: major class wearable, minor class wrist watch.
    fn watch(&self, p: &Value<'_>) -> bool {
        let Ok(id) = number(p.get("device.id")) else {
            return false;
        };
        self.rows(DEVICE)
            .filter(|row| number(row.get("id")) == Ok(id))
            .filter_map(|row| props(row).ok()?.label("api.bluez5.class"))
            .filter_map(|s| u32::from_str_radix(s.strip_prefix("0x")?, 16).ok())
            .any(|class| (class >> 8) & 0x1f == 7 && (class >> 2) & 0x3f == 1)
    }

    fn rows(&self, kind: &'static str) -> impl Iterator<Item = &Value<'a>> {
        self.rows
            .iter()
            .filter(move |r| r.label("type") == Some(kind))
    }

    fn port_serial(&self, node: u64, direction: &str) -> Result<u64> {
        let mut serial = None;
        let mut multiple = false;
        for row in self.rows(PORT) {
            let p = props(row)?;
            if number(p.get("node.id"))? != node
                || p.label("port.direction") != Some(direction)
                || !disabled(p.get("port.monitor"))
                || !disabled(p.get("port.control"))
            {
                continue;
            }
            if p.label("audio.channel") != Some("MONO")
                || p.label("format.dsp") != Some("32 bit float mono audio")
            {
                return Err(NoPair);
            }
            let candidate = number(p.get("object.serial"))?;
            // Finish validating the ports before treating a count mismatch
            // as recoverable. A missing required property must still abort.
            multiple |= serial.replace(candidate).is_some();
        }
        serial.filter(|_| !multiple).ok_or(NoPair)
    }

    pub fn pair(&self) -> Result<Serials> {
        let mut groups = HashMap::new();
        for node in self.rows(NODE) {
            let p = props(node)?;
            // WirePlumber 0.5 may put the SCO source behind a virtual input.
            let slot = match p.label("media.class") {
                Some("Audio/Source" | "Audio/Source/Internal") => 0,
                Some("Audio/Sink") => 1,
                _ => continue,
            };
            if !p
                .label("api.bluez5.codec")
                .is_some_and(|s| s.eq_ignore_ascii_case("msbc"))
                || !matches!(
                    p.label("api.bluez5.profile"),
                    Some("headset-head-unit" | "headset-head-unit-msbc")
                )
                || p.get("device.api")
                    .is_some_and(|v| v.text() != Some("bluez5"))
                || !p.accepts("audio.channels", 1)?
                || !p.accepts("audio.rate", 16000)?
                || node.get("info").and_then(|i| i.label("state")) == Some("error")
                || !self.eligible(p)
            {
                continue;
            }
            let id = number(p.get("device.id"))?;
            let group = groups.entry(id).or_insert([None, None]);
            if group[slot].replace(node).is_some() {
                return Err(NoPair);
            }
        }
        // With two headsets, each with its own complete mSBC pair, use the one
        // connected last (the newest sink object), as Android does. A pair is
        // never assembled from two devices, and a half pair is never chosen.
        let mut complete: Vec<_> = groups
            .into_values()
            .filter_map(|[src, dst]| Some((src?, dst?)))
            .collect();
        if complete.len() > 1 {
            let mut ranked = Vec::with_capacity(complete.len());
            for (src, dst) in complete {
                ranked.push((number(props(dst)?.get("object.serial"))?, src, dst));
            }
            ranked.sort_by_key(|row| row.0);
            let last = ranked.pop().ok_or(NoPair)?;
            if ranked.last().is_some_and(|r| r.0 == last.0) {
                return Err(NoPair);
            }
            complete = vec![(last.1, last.2)];
        }
        let (src, dst) = complete.pop().ok_or(NoPair)?;
        let sid = number(src.get("id"))?;
        let did = number(dst.get("id"))?;
        if sid == did {
            return Err(NoPair);
        }

        for row in self.rows(NODE) {
            number(row.get("id"))?;
            props(row)?;
        }
        // Other sounds of the session may play to the headset as well: a key
        // tone, a message, music which has not paused yet. PipeWire mixes them,
        // and they end by themselves. Only the headset must not hear itself.
        for link in self.rows(LINK) {
            let info = link.get("info").ok_or(Invalid)?;
            let out = number(info.get("output-node-id"))?;
            let input = number(info.get("input-node-id"))?;
            if out == sid && input == did {
                return Err(NoPair);
            }
        }

        let serials = [
            number(props(src)?.get("object.serial"))?,
            self.port_serial(sid, "out")?,
            number(props(dst)?.get("object.serial"))?,
            self.port_serial(did, "in")?,
        ];
        for (i, serial) in serials.iter().enumerate() {
            if serials[..i].contains(serial) {
                return Err(NoPair);
            }
        }
        Ok(serials)
    }

    pub fn headset_input(&self) -> Result<&str> {
        let mut found = Vec::new();
        for node in self.rows(NODE) {
            let p = props(node)?;
            if p.label("media.class") != Some("Audio/Source") {
                continue;
            }
            if let Some(name) = p
                .label("node.name")
                .filter(|n| n.starts_with("bluez_input."))
                .filter(|_| self.eligible(p))
            {
                found.push((p.get("object.serial"), name));
            }
        }
        // One source needs no order. Several are ordered by their object
        // serial; without distinct serials the choice would be a guess.
        let name = match found.len() {
            1 => found[0].1,
            _ => {
                let mut ranked = Vec::with_capacity(found.len());
                for (serial, name) in found {
                    ranked.push((number(serial).map_err(|_| NoPair)?, name));
                }
                ranked.sort_by_key(|row| row.0);
                let last = ranked.pop().ok_or(NoPair)?;
                if ranked.last().is_some_and(|r| r.0 == last.0) {
                    return Err(NoPair);
                }
                last.1
            }
        };
        if !name.chars().all(crate::printable::printable) {
            return Err(NoPair);
        }
        Ok(name)
    }
}
