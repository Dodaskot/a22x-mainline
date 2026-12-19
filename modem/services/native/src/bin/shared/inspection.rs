//! A bounded read-only view of pending activity and observed capabilities.
use super::{
    authority::*,
    contract::{ObjectPath, PROPS, SIM},
    ownership::Peer,
    Fail, Result,
};
use dbus::arg::Variant;
use dbus::blocking::Connection;
use std::collections::BTreeSet;

const VOICE: &str = "org.freedesktop.ModemManager1.Modem.Voice";
const CALL: &str = "org.freedesktop.ModemManager1.Call";
const MAX_CALLS: usize = 256;

#[derive(Default)]
pub(super) struct Evidence {
    pub(super) slots: u8,
    pub(super) voice: u8,
    pub(super) sms: u8,
    pub(super) ussd: u8,
    pub(super) release: u8,
    pub(super) voice_work: u8,
    pub(super) ussd_work: u8,
    pub(super) sms_work: u8,
    pub(super) uncertain: u8,
    pub(super) unbound_calls: usize,
    pub(super) pending: usize,
}

fn bit(slot: u32) -> u8 {
    // All keys were checked by the common typed authority reader.
    1 << (slot - 1)
}

pub(super) fn inspect(
    bus: &Connection,
    peer: &Peer<'_>,
    lines: &Lines,
    children: &Children,
) -> Result<Evidence> {
    let mut observation = Evidence::default();
    let mut seen = BTreeSet::new();
    for (modem, (sim, slot, generation, flags)) in lines {
        let mask = bit(*slot);
        observation.slots |= mask;
        let card = crate::pinned::proxy(bus, peer.owner, sim);
        let (Variant(active),): (Variant<bool>,) = card
            .method_call(PROPS, "Get", (SIM, "Active"))
            .map_err(|_| Fail::Read)?;
        if !active {
            return Err(Fail::Stale);
        }
        if flags & VOICE_AVAILABLE != 0 {
            emergency(bus, peer, sim)?;
            observation.voice |= mask;
            let radio = crate::pinned::proxy(bus, peer.owner, modem);
            let (calls,): (Vec<ObjectPath>,) = radio
                .method_call(VOICE, "ListCalls", ())
                .map_err(|_| Fail::Read)?;
            if calls.len() > MAX_CALLS {
                return Err(Fail::Shape);
            }
            for path in calls {
                if !path.starts_with("/org/freedesktop/ModemManager1/Call/")
                    || !seen.insert(path.clone())
                {
                    return Err(Fail::Shape);
                }
                let call = crate::pinned::proxy(bus, peer.owner, &path);
                // Only State is needed. A call may remain live after its
                // command is no longer marked pending. Unknown is non-idle.
                let (Variant(state),): (Variant<i32>,) = call
                    .method_call(PROPS, "Get", (CALL, "State"))
                    .map_err(|_| Fail::Read)?;
                match state {
                    7 => continue,
                    0..=6 => observation.voice_work |= mask,
                    _ => return Err(Fail::Shape),
                }
                if let Some((s, g, _)) = children.get(&path) {
                    if slot != s || generation != g {
                        return Err(Fail::Stale);
                    }
                } else {
                    observation.unbound_calls += 1;
                }
            }
        }
        if flags & RELEASE_AFTER_ANSWER != 0 {
            observation.release |= mask;
        }
        if flags & SMS_AVAILABLE != 0 {
            observation.sms |= mask;
        }
        if flags & SMS_BUSY != 0 {
            observation.sms_work |= mask;
        }
        if flags & SMS_UNCERTAIN != 0 {
            observation.uncertain |= mask;
        }
        if flags & USSD_AVAILABLE != 0 {
            match ussd_state(bus, peer, modem)? {
                1 if flags & USSD_BOUND == 0 => (),
                2 | 3 if flags & USSD_BOUND != 0 => observation.ussd_work |= mask,
                _ => return Err(Fail::Stale),
            }
            observation.ussd |= mask;
        }
    }
    for (path, (slot, _, pending)) in children {
        if path.starts_with("/org/freedesktop/ModemManager1/Call/") && !seen.contains(path) {
            return Err(Fail::Stale);
        }
        if *pending {
            observation.pending += 1;
            if path.starts_with("/org/freedesktop/ModemManager1/Call/") {
                observation.voice_work |= bit(*slot);
            } else {
                observation.sms_work |= bit(*slot);
            }
        }
    }
    Ok(observation)
}
