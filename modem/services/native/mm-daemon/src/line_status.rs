// SPDX-License-Identifier: GPL-2.0-or-later
//! `GetLineStatus`: what the user chose for each line, what holds now and
//! why the two differ. A read answers from memory. It asks neither the modem
//! nor the network, and nobody derives a permission from it. The words and
//! times never carry a number, an address or the code of an operator.
use super::{
    ims_live::history::{History, Why},
    line_services::availability,
    modem, signal, sim, Binding, HashMap, LineState, Manager, ObjectPath, Props, Radio, Result,
    Slot, EXT, ROOT,
};
use crate::bus::value;
use std::collections::VecDeque;

/// Bits of MMModemMode.
const MODE_4G: u32 = 1 << 3;
/// Bits of MMModemAccessTechnology.
const ACCESS_LTE: u32 = 1 << 14;
/// The newest events of one card. Older ones are forgotten.
const EVENTS: usize = 8;

pub(super) type Rows = HashMap<ObjectPath, (ObjectPath, u32, u64, Props)>;

/// The generations in use, as MMModemMode, from MMModemAccessTechnology.
fn generations(access: u32) -> u32 {
    [
        (0x001e, 1 << 1),
        (0x03e0, 1 << 2),
        (ACCESS_LTE, MODE_4G),
        (1 << 15, 1 << 4),
    ]
    .into_iter()
    .filter(|(mask, _)| access & mask != 0)
    .fold(0, |modes, (_, mode)| modes | mode)
}

fn service_word(radio: Radio, flight: bool) -> &'static str {
    match radio.status {
        _ if flight => "off",
        LineState::Home => "home",
        LineState::Roaming => "roaming",
        // MMModem3gppRegistrationState.
        _ if radio.registration == 3 => "denied",
        _ if radio.registration == 2 => "searching",
        _ => "none",
    }
}

/// The facts behind the reason, all of the same moment.
#[derive(Clone, Copy)]
struct Facts {
    flight: bool,
    switched_on: bool,
    allowed: Option<u32>,
    registered: bool,
    roaming: bool,
    lte: bool,
    /// A 2G or 3G call of this line keeps its IMS client from registering.
    call: bool,
}

/// Why the line has no IMS now: first what the user or the radio decides,
/// then what the network has said, then what is still going on.
fn reason(facts: Facts, history: Option<&History>) -> &'static str {
    let why = history.and_then(|h| h.why);
    match why {
        _ if facts.flight => "flight",
        _ if !facts.switched_on => "switched-off",
        _ if facts.allowed.is_some_and(|m| m & MODE_4G == 0) => "network-mode",
        _ if !facts.registered => "no-service",
        _ if facts.call => "call",
        // Also a standalone 5G cell: this client has no voice over NR.
        _ if !facts.lte => "no-lte",
        Some(Why::Refused) if facts.roaming => "refused-roaming",
        Some(Why::Refused) => "refused",
        Some(Why::NoAnswer) => "no-answer",
        Some(Why::Sim) => "sim-refused",
        None => match history {
            Some(h) if h.trying() => "starting",
            Some(h) if h.connected == Some(false) => "no-connection",
            Some(h) if h.connected == Some(true) => "starting",
            _ => "unknown",
        },
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
struct Status {
    epoch: u64,
    selected: Option<u32>,
    allowed: Option<(u32, bool)>,
    actual: u32,
    pending: Option<(u32, &'static str)>,
    result: Option<(&'static str, u64)>,
    service: &'static str,
    ims_allowed: Option<bool>,
    ims: Option<bool>,
    reason: Option<&'static str>,
    history: Option<History>,
    ims_voice: &'static str,
    ims_messages: &'static str,
    voice: Option<&'static str>,
    /// The way of the present call, whatever the next one would use.
    call: Option<&'static str>,
    messages: Option<bool>,
    internet: Option<&'static str>,
    only_line: bool,
    /// Whether the card asks for its PIN at every start.
    pin: Option<bool>,
    /// See `card_choices::public_name`.
    card: Option<String>,
    events: Vec<(&'static str, u64)>,
}

fn milliseconds(at: u64) -> u64 {
    at / 1_000_000
}

impl Status {
    /// A missing key means that nobody knows, never "no".
    fn fields(&self, now: u64) -> Props {
        let mut out = Props::new();
        let mut put = |key: &str, field| {
            out.insert(key.to_owned(), field);
        };
        if let Some(modes) = self.selected {
            put("mode_selected", value(modes));
        }
        if let Some((modes, confirmed)) = self.allowed {
            put("mode_allowed", value(modes));
            put("mode_confirmed", value(confirmed));
        }
        put("mode_actual", value(self.actual));
        if let Some((modes, waits)) = self.pending {
            put("mode_pending", value(modes));
            put("mode_waits_for", value(waits.to_owned()));
        }
        if let Some((result, at)) = self.result {
            put("mode_result", value(result.to_owned()));
            put("mode_result_ms", value(milliseconds(at)));
        }
        put("service", value(self.service.to_owned()));
        if matches!(self.service, "home" | "roaming") {
            put("roaming", value(self.service == "roaming"));
        }
        if let Some(on) = self.ims_allowed {
            put("ims_allowed", value(on));
        }
        let state = self.ims.map_or(0u32, |on| 1 + u32::from(on));
        put("ims_state", value(state));
        if let Some(reason) = self.reason {
            put("ims_reason", value(reason.to_owned()));
        }
        if let Some(h) = &self.history {
            for (key, at) in [
                ("ims_changed_ms", h.changed),
                ("ims_attempt_ms", h.attempt),
                ("ims_next_try_ms", h.next(now)),
            ] {
                if let Some(at) = at {
                    put(key, value(milliseconds(at)));
                }
            }
        }
        // Three separate services of one registration. This client offers
        // speech only: messages go through the modem, and there is no video.
        put("ims_voice", value(self.ims_voice.to_owned()));
        put("ims_messages", value(self.ims_messages.to_owned()));
        put("ims_video", value("not-offered".to_owned()));
        if let Some(path) = self.voice {
            put("voice_ready", value(path != "none"));
            put("voice_over", value(path.to_owned()));
        }
        if let Some(path) = self.call {
            put("call_over", value(path.to_owned()));
        }
        if let Some(ready) = self.messages {
            put("sms_ready", value(ready));
        }
        put("only_line", value(self.only_line));
        if let Some(on) = self.pin {
            put("pin_enabled", value(on));
        }
        if let Some(card) = &self.card {
            put("card", value(card.clone()));
        }
        // "stand-in": the only card has the data while the chosen one is
        // not in the phone. The choice itself has not changed.
        if let Some(role) = self.internet {
            put("internet", value(role.to_owned()));
        }
        let events: Vec<(String, u64)> = self
            .events
            .iter()
            .map(|(name, at)| ((*name).to_owned(), milliseconds(*at)))
            .collect();
        put("events", value(events));
        out
    }
}

/// What the network has told or refused on one card, the newest first.
#[derive(Default)]
struct Events {
    owner: Option<Binding>,
    list: VecDeque<(&'static str, u64)>,
    /// The last seen states, so that only a change is an event.
    denied: bool,
    ims: Option<bool>,
    why: Option<Why>,
}

impl Events {
    fn follow(&mut self, owner: Binding) {
        if self.owner != Some(owner) {
            *self = Self {
                owner: Some(owner),
                ..Self::default()
            };
        }
    }

    fn push(&mut self, name: &'static str, at: u64) {
        // The same words again only move to the present: a network which
        // refuses every few minutes must not push out everything else.
        self.list.retain(|(old, _)| *old != name);
        self.list.push_front((name, at));
        self.list.truncate(EVENTS);
    }

    fn denied(&mut self, denied: bool, at: u64) {
        if std::mem::replace(&mut self.denied, denied) != denied && denied {
            self.push("registration-denied", at);
        }
    }

    fn ims(&mut self, state: Option<bool>, why: Option<Why>, at: u64) {
        // Unknown for a moment is neither a loss nor a return.
        if let Some(now) = state {
            let old = self.ims.replace(now);
            match (old, now) {
                (Some(true), false) => self.push("ims-lost", at),
                (Some(false), true) => self.push("ims-registered", at),
                _ => {}
            }
        }
        if std::mem::replace(&mut self.why, why) != why {
            match why {
                Some(Why::Refused) => self.push("ims-refused", at),
                Some(Why::NoAnswer) => self.push("ims-no-answer", at),
                Some(Why::Sim) => self.push("ims-sim-refused", at),
                None => {}
            }
        }
    }
}

#[derive(Default)]
pub(super) struct LineStatus {
    told: [Option<Status>; 2],
    events: [Events; 2],
    #[cfg(test)]
    pub(super) lab: Option<lab::Lab>,
}

fn encode(rows: [Option<Status>; 2], now: u64) -> Rows {
    Slot::ALL
        .into_iter()
        .zip(rows)
        .filter_map(|(slot, status)| {
            let status = status?;
            let row = (
                sim(slot),
                u32::from(slot.number()),
                status.epoch,
                status.fields(now),
            );
            Some((modem(slot), row))
        })
        .collect()
}

impl Manager<'_> {
    /// An event of the network on one line, for the user to read later.
    pub(super) fn line_event(&mut self, owner: Binding, name: &'static str) {
        if self.backend.line(owner.slot).owner != owner {
            return;
        }
        let Ok(now) = a22x_n084_io::clock() else {
            return;
        };
        let events = &mut self.line_status.events[owner.slot as usize];
        events.follow(owner);
        events.push(name, now.boot_ns);
    }

    pub(super) fn ims_history(&self, owner: Binding) -> Option<History> {
        #[cfg(test)]
        if let Some(lab) = &self.line_status.lab {
            return lab.history[owner.slot as usize];
        }
        self.live.history(owner)
    }

    fn status_of(&self, slot: Slot) -> Option<Status> {
        let owner = self.authority_binding(slot)?;
        let epoch = self.authority.epoch(slot as usize, owner.generation)?;
        let radio = self.published_radio(slot)?;
        let i = slot as usize;
        let profile = self.policy.map(|p| &p.profile);
        let prefs = profile.and_then(|p| p.ims_line_preferences(slot).ok());
        let flight = prefs.is_some_and(|p| p.radio_blocked);
        let registered = radio.status.registered();
        let ims = self.current_registration(owner);
        let history = self.ims_history(owner);
        let allowed = self
            .shown_modes()
            .zip(self.modes.as_ref())
            .map(|(shown, m)| (shown[i].0, m.values()[i].0 == shown[i].0))
            .filter(|(modes, _)| *modes != 0);
        let reason = (ims != Some(true)).then(|| {
            let facts = Facts {
                flight,
                switched_on: prefs.is_none_or(|p| p.switch_on),
                allowed: allowed.map(|(modes, _)| modes),
                registered,
                roaming: radio.status == LineState::Roaming,
                lte: radio.access & ACCESS_LTE != 0,
                call: self.work.line_call(&self.backend, owner),
            };
            reason(facts, history.as_ref())
        });
        // The same rights as in GetMobileLines, and only with a network.
        let rights = self.line_rights(owner);
        let speech = self.ims_speech(owner);
        let over_ims = self.work.ims_sms_path(owner);
        let (over_wifi, wifi_call) = self.wifi_way(slot);
        let voice = match speech {
            // This way needs no mobile network at all.
            _ if over_wifi => "wifi",
            _ if !registered || rights & 1 == 0 => "none",
            Some(true) => "ims",
            _ if radio.circuit => "circuit",
            _ => "none",
        };
        Some(Status {
            epoch,
            selected: profile
                .and_then(|p| p.saved_networks())
                .map(|saved| saved[i]),
            allowed,
            actual: if registered {
                generations(radio.access)
            } else {
                0
            },
            pending: self.mode_pending(owner),
            result: self.mode_result(owner),
            service: service_word(radio, flight),
            ims_allowed: prefs.map(|p| p.switch_on),
            ims,
            reason,
            history,
            ims_voice: availability(speech),
            ims_messages: over_ims.map_or("not-offered", availability),
            only_line: self.only_line == Some(slot),
            pin: self.sim_lock_shown(slot, radio).and_then(|s| s.enabled),
            card: self.card_token(owner),
            internet: self.data.as_ref().and_then(|d| d.internet_role(slot)),
            voice: Some(voice),
            call: self.work.line_call(&self.backend, owner).then(|| {
                if wifi_call {
                    "wifi"
                } else if self.call_over_ims(owner) {
                    "ims"
                } else {
                    "circuit"
                }
            }),
            // Either way is enough for a message.
            messages: Some(
                registered && rights & 2 != 0 && (radio.circuit || over_ims == Some(Some(true))),
            ),
            events: self.line_status.events[i].list.iter().copied().collect(),
        })
    }

    fn line_rights(&self, owner: Binding) -> u32 {
        #[cfg(test)]
        if self.line_status.lab.is_some() {
            return 3;
        }
        super::authority::mobile_rights(self.work.flags(owner))
    }

    /// Whether the next call of this line goes over Wi-Fi, and a present one.
    fn wifi_way(&self, _slot: Slot) -> (bool, bool) {
        #[cfg(all(feature = "swu", not(feature = "guest")))]
        {
            let over = self.wifi_over(_slot);
            (over.voice && over.registered, over.call)
        }
        #[cfg(not(all(feature = "swu", not(feature = "guest"))))]
        (false, false)
    }

    fn call_over_ims(&self, _owner: Binding) -> bool {
        #[cfg(test)]
        if let Some(lab) = &self.line_status.lab {
            return lab.speech[_owner.slot as usize] == Some(true);
        }
        self.work.ims_owns_voice()
    }

    fn ims_speech(&self, owner: Binding) -> Option<bool> {
        #[cfg(test)]
        if let Some(lab) = &self.line_status.lab {
            return lab.speech[owner.slot as usize];
        }
        self.work.ims_voice_usable(owner)
    }

    pub(super) fn line_status(&self) -> Rows {
        let now = a22x_n084_io::clock().map_or(u64::MAX, |c| c.boot_ns);
        encode(Slot::ALL.map(|slot| self.status_of(slot)), now)
    }

    /// Follow both lines, and tell the readers once when anything changed.
    pub(super) fn publish_line_status(&mut self) -> Result<()> {
        let now = a22x_n084_io::clock().map_err(|_| "status clock")?.boot_ns;
        for slot in Slot::ALL {
            let i = slot as usize;
            let (Some(owner), Some(radio)) =
                (self.authority_binding(slot), self.published_radio(slot))
            else {
                continue;
            };
            let state = self.current_registration(owner);
            let history = self.ims_history(owner);
            let events = &mut self.line_status.events[i];
            events.follow(owner);
            events.denied(radio.registration == 3, now);
            events.ims(state, history.and_then(|h| h.why), now);
        }
        let next = Slot::ALL.map(|slot| self.status_of(slot));
        if self.line_status.told == next {
            return Ok(());
        }
        self.line_status.told = next;
        self.send(signal(ROOT, EXT, "LineStatusChanged"))
    }
}

#[cfg(test)]
#[path = "line_status_lab.rs"]
pub(super) mod lab;
#[cfg(test)]
#[path = "line_status_tests.rs"]
mod tests;
