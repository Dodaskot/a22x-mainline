// SPDX-License-Identifier: GPL-2.0-or-later
use crate::bus::{one, Bus, Identity, Port};
use crate::{need, Result, BAD, BUSY, CHANGED};
use dbus::arg::{ArgType, Dict, Iter};
use dbus::{Message, MessageType, Path};
use std::collections::{BTreeMap, BTreeSet};

const ROOT: &str = "/org/freedesktop/ModemManager1";
const EXT: &str = "org.a22x.ModemAuthority1";
const VOICE: &str = "org.freedesktop.ModemManager1.Modem.Voice";
const SIM: &str = "org.freedesktop.ModemManager1.Sim";
const USSD: &str = "org.freedesktop.ModemManager1.Modem.Modem3gpp.Ussd";
const CALL: &str = "org.freedesktop.ModemManager1.Call";
const WRONG_STATE: &str = "org.freedesktop.ModemManager1.Error.Core.WrongState";
const MODEMS: [&str; 2] = [
    "/org/freedesktop/ModemManager1/Modem/0",
    "/org/freedesktop/ModemManager1/Modem/1",
];
const SIMS: [&str; 2] = [
    "/org/freedesktop/ModemManager1/SIM/0",
    "/org/freedesktop/ModemManager1/SIM/1",
];
const CALL_PATH: &str = "/org/freedesktop/ModemManager1/Call/";
const SMS_PATH: &str = "/org/freedesktop/ModemManager1/SMS/";
const IDLE: u32 = 71;
const WAIT_VOICE: u32 = 6;
type Lines<'a> = Dict<'a, Path<'static>, (Path<'static>, u32, u64, u32), Iter<'a>>;
type Children<'a> = Dict<'a, Path<'static>, (u32, u64, bool), Iter<'a>>;

#[derive(PartialEq, Eq)]
pub(super) struct Pair {
    generations: [u64; 2],
    children: BTreeMap<String, usize>,
}
fn index(slot: u32) -> Result<usize> {
    match slot {
        1 => Ok(0),
        2 => Ok(1),
        _ => Err(BAD),
    }
}
fn decode(reply: &Message) -> Result<(Pair, bool)> {
    let mut args = reply.iter_init();
    for sig in ["u", "a{o(outu)}", "a{o(utb)}"] {
        need(
            args.arg_type() != ArgType::Invalid && &*args.signature() == sig,
            BAD,
        )?;
        args.next();
    }
    need(args.arg_type() == ArgType::Invalid, BAD)?;
    // Iterate the wire dictionaries directly. HashMap decoding would
    // silently merge repeated object paths.
    let (version, lines, children): (u32, Lines<'_>, Children<'_>) =
        reply.read3().map_err(|_| BAD)?;
    need(version == 1, BAD)?;
    let mut generations = [0; 2];
    let mut flags = [0; 2];
    for (modem, (sim, slot, token, bits)) in lines {
        let i = index(slot)?;
        need(
            generations[i] == 0 && token != 0 && &*modem == MODEMS[i] && &*sim == SIMS[i],
            BAD,
        )?;
        generations[i] = token;
        flags[i] = bits;
    }
    need(!generations.contains(&0), BAD)?;
    // voice_ready is shared. Any mixed, pending, uncertain or unknown
    // capability combination is a refusal, never a polling condition.
    need(flags == [IDLE; 2] || flags == [WAIT_VOICE; 2], BUSY)?;
    let mut bound = BTreeMap::new();
    for (path, (slot, generation, pending)) in children {
        let i = index(slot)?;
        need(!pending, BUSY)?;
        let suffix = path
            .strip_prefix(CALL_PATH)
            .or_else(|| path.strip_prefix(SMS_PATH))
            .ok_or(BAD)?;
        need(
            suffix.parse::<u64>().is_ok_and(|n| n.to_string() == suffix)
                && generation == generations[i]
                && bound.len() < 4096
                && bound.insert(path.to_string(), i).is_none(),
            BAD,
        )?;
    }
    Ok((
        Pair {
            generations,
            children: bound,
        },
        flags == [IDLE; 2],
    ))
}
impl<P: Port> Bus<P> {
    fn sample(&mut self, peer: &Identity) -> Result<Option<(Pair, bool)>> {
        let req = Message::new_method_call(peer.mm.as_str(), ROOT, EXT, "GetSnapshot")
            .map_err(|_| BAD)?;
        let mut reply = self.exchange(&peer.mm, req)?;
        if reply.msg_type() == MessageType::Error {
            // The R1 MM reports an incomplete *initial* pair as WrongState.
            let _: String = one(&reply)?;
            let e = reply.as_result().err().ok_or(BAD)?;
            need(e.name() == Some(WRONG_STATE), BAD)?;
            return Ok(None);
        }
        decode(&reply).map(Some)
    }
    pub fn wait_for_pair(&mut self, id: &Identity) -> Result<Pair> {
        let mut initial = None;
        loop {
            match self.sample(id)? {
                None => need(initial.is_none(), CHANGED)?,
                Some((pair, ready)) => {
                    if let Some(first) = &initial {
                        need(first == &pair, CHANGED)?;
                    }
                    if ready {
                        return Ok(pair);
                    }
                    initial = Some(pair);
                }
            }
            // No call is repeated after failure, activity, a changed binding,
            // or an ambiguous delivery. Only the two known readiness states
            // above reach the waiting path.
            self.pause()?;
        }
    }
    /// .7 quiet requires voice, SMS, USSD and release-after-answer on
    /// every admitted line, with no bound USSD, busy or uncertain work.
    /// Retirement has no initial readiness window.
    pub fn quiet_pair(&mut self, id: &Identity) -> Result<Pair> {
        let (pair, ready) = self.sample(id)?.ok_or(CHANGED)?;
        need(ready, BUSY)?;
        self.idle(id, &pair)?;
        Ok(pair)
    }
    pub fn confirm(&mut self, id: &Identity, expected: &Pair) -> Result<()> {
        let (actual, ready) = self.sample(id)?.ok_or(CHANGED)?;
        need(ready && actual == *expected, CHANGED)
    }
    pub fn idle(&mut self, id: &Identity, pair: &Pair) -> Result<()> {
        let target = id.mm.as_str();
        let mut seen = BTreeSet::new();
        for i in 0..2 {
            need(self.property::<bool>(target, SIMS[i], SIM, "Active")?, BUSY)?;
            need(
                self.property::<u32>(target, MODEMS[i], USSD, "State")? == 1,
                BUSY,
            )?;
            let m =
                Message::new_method_call(target, MODEMS[i], VOICE, "ListCalls").map_err(|_| BAD)?;
            let calls: Vec<Path<'static>> = one(&self.call(target, m)?)?;
            need(calls.len() <= 256, BAD)?;
            for path in calls {
                need(
                    path.starts_with(CALL_PATH)
                        && seen.insert(path.to_string())
                        && pair.children.get(&*path) == Some(&i),
                    CHANGED,
                )?;
                need(
                    self.property::<i32>(target, &path, CALL, "State")? == 7,
                    BUSY,
                )?;
            }
        }
        need(
            pair.children
                .keys()
                .filter(|p| p.starts_with(CALL_PATH))
                .all(|p| seen.contains(p)),
            CHANGED,
        )
    }
}
