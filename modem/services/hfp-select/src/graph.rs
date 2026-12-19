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

    fn loopback(&self) -> bool {
        self.label("media.class") == Some("Stream/Input/Audio/Internal")
            && self
                .label("node.name")
                .is_some_and(|s| s.starts_with("bluez_capture_internal."))
    }
}

pub struct Graph<'a>(Vec<Value<'a>>);

impl<'a> Graph<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self> {
        json::parse(bytes).map(Self).ok_or(Invalid)
    }

    fn rows(&self, kind: &'static str) -> impl Iterator<Item = &Value<'a>> {
        self.0.iter().filter(move |r| r.label("type") == Some(kind))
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
            {
                continue;
            }
            let id = number(p.get("device.id"))?;
            let group = groups.entry(id).or_insert([None, None]);
            if group[slot].replace(node).is_some() {
                return Err(NoPair);
            }
        }
        if groups.len() != 1 {
            return Err(NoPair);
        }
        let [Some(src), Some(dst)] = groups.into_values().next().ok_or(NoPair)? else {
            return Err(NoPair);
        };
        let sid = number(src.get("id"))?;
        let did = number(dst.get("id"))?;
        if sid == did {
            return Err(NoPair);
        }

        let mut nodes = HashMap::new();
        for row in self.rows(NODE) {
            nodes.insert(number(row.get("id"))?, props(row)?.loopback());
        }
        for link in self.rows(LINK) {
            let info = link.get("info").ok_or(Invalid)?;
            let out = number(info.get("output-node-id"))?;
            let input = number(info.get("input-node-id"))?;
            if out == sid && nodes.get(&input) == Some(&true) {
                continue;
            }
            if [out, input].iter().any(|id| *id == sid || *id == did) {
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
        let mut target = None;
        for node in self.rows(NODE) {
            let p = props(node)?;
            if p.label("media.class") != Some("Audio/Source") {
                continue;
            }
            if let Some(name) = p
                .label("node.name")
                .filter(|n| n.starts_with("bluez_input."))
            {
                if target.replace(name).is_some() {
                    return Err(NoPair);
                }
            }
        }
        let name = target.ok_or(NoPair)?;
        if !name.chars().all(crate::printable::printable) {
            return Err(NoPair);
        }
        Ok(name)
    }
}
