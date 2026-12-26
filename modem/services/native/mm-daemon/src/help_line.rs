// SPDX-License-Identifier: GPL-2.0-or-later
//! A call for help without a card that could make it: none is in the phone,
//! or each of them waits for its PIN.
//!
//! ModemManager has a place for it: Modem.Voice of a modem that cannot do
//! more, with `EmergencyOnly`. The call itself is an ordinary one. Only when
//! somebody asks for it, its slot is opened for calls, and from there on it
//! has the way, the sound and the end of every other call. Nothing else
//! works on such a slot, and no other number leaves it.
//!
//! All of it is checked on a model only.
use super::{modem, signal, value, Manager, Message, Result};
use super::{Interfaces, Managed, Props, OM, ROOT, VOICE};
use crate::source::{presence::Tray, Lines};
use a22x_telephony::{
    backend::{CallState, State},
    subscription::{Line, LineState, Slot},
};
use a22x_voice_service::cs::wire;

/// A slot counts as empty after this time without a card. When the phone
/// starts, its cards are read one after the other.
const EMPTY_NS: u64 = 10_000_000_000;

/// The lines stay as they are for this long after a call for help. One line
/// gives it up and the dialer asks the other one, or somebody dials again.
#[cfg(all(feature = "service", not(feature = "guest")))]
const AFTER_NS: u64 = 30_000_000_000;
/// A row of such calls, none of which the modem gets, holds them no longer.
#[cfg(all(feature = "service", not(feature = "guest")))]
const LIMIT_NS: u64 = 180_000_000_000;

/// The first and the last moment of such a row of calls. On 25.12. SIM2 was
/// published anew, late after flight mode, in the very moment in which SIM1
/// had given a call for help up: SIM2 lost its draft, and nobody was called.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[derive(Default)]
struct Rest(Option<(u64, u64)>);

#[cfg(all(feature = "service", not(feature = "guest")))]
impl Rest {
    /// `call`: there is one now, and whether the modem has got it.
    fn step(&mut self, call: Option<bool>, now_ns: u64) -> bool {
        if let Some(dialed) = call {
            let since = self.0.filter(|_| !dialed).map_or(now_ns, |(at, _)| at);
            self.0 = Some((since, now_ns));
        }
        self.0 = (self.0).filter(|(_, last)| now_ns.saturating_sub(*last) < AFTER_NS);
        (self.0).is_some_and(|(since, _)| now_ns.saturating_sub(since) < LIMIT_NS)
    }
}

#[derive(Default)]
pub(super) struct HelpLine {
    #[cfg(all(feature = "service", not(feature = "guest")))]
    rest: Rest,
    /// The slots whose modem offers its Voice for this, as published.
    offered: [bool; 2],
    /// Since when there is no card, and none which waits for its PIN.
    empty_ns: [Option<u64>; 2],
}

impl Manager<'_> {
    /// Nothing of this service may take a line away, its radio or its network
    /// while somebody calls for help. What waits is done afterwards.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn help_rests(&mut self, now_ns: u64) -> bool {
        let calls = self.backend.objects().filter_map(|o| match o.state {
            State::Call(state, _) if state != CallState::Ended && self.emergency(o.id) => {
                Some(state != CallState::Draft)
            }
            _ => None,
        });
        let call = calls.reduce(|a, b| a || b);
        self.work.help_rest = self.help.rest.step(call, now_ns);
        self.work.help_rest
    }

    /// When that is over: a phone at rest takes a turn then.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn help_deadline(&self) -> Option<u64> {
        let (_, last) = self.help.rest.0.filter(|_| self.work.help_rest)?;
        Some(last.saturating_add(AFTER_NS))
    }

    /// The lines which are published anew now. A line without its profile
    /// owner or its IMS session asks for it until it is done.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn renewals_due(&mut self, now_ns: u64) -> [bool; 2] {
        if self.help_rests(now_ns) {
            return [false; 2];
        }
        let flight = self.work.flight;
        let mut due = self.live.renewals(&self.work, &self.backend, now_ns);
        // Its own messages and dialogues go first, and any call. A
        // registration of either line is at rest: SIM2 does not wait for
        // the end of VoLTE on SIM1, which never comes.
        if self.work.client_clear(&self.backend, Slot::Two)
            && self.data.as_mut().is_some_and(|d| {
                let serves = self.work.ims_process_for(Slot::Two);
                d.renewal_due(flight, !matches!(serves, Ok(None)))
            })
        {
            crate::note("SIM2 line renewed");
            due[Slot::Two as usize] = true;
        }
        due
    }

    /// A call on this slot which the modem has got and which has not ended,
    /// and no usable card for it. A draft holds nothing back: the line of the
    /// card is the better way for it.
    fn help_talks(&self, slot: Slot) -> bool {
        let owner = self.backend.line(slot).owner;
        self.backend.helps(owner)
            && self.backend.objects().any(|o| {
                o.owner == owner
                    && matches!(o.state, State::Call(s, _)
                        if !matches!(s, CallState::Draft | CallState::Ended))
            })
    }

    /// A card which becomes ready in the middle of such a call waits until it
    /// is over. So the call keeps its sound and its hangup.
    pub(super) fn help_keeps(&self, mut lines: Lines, tray: Option<Tray>) -> (Lines, Option<Tray>) {
        for slot in Slot::ALL {
            if self.help_talks(slot) {
                lines[slot as usize] = self.radios[slot as usize];
            }
        }
        #[cfg(not(feature = "guest"))]
        if self.help_talks(Slot::One) {
            return (lines, self.sims.tray());
        }
        (lines, tray)
    }

    /// Which modems offer it. An unlocked card of either slot has an ordinary
    /// line, with a network or without one, and that line is the way then.
    fn help_slots(&mut self, now_ns: u64) -> [bool; 2] {
        if Slot::ALL.iter().any(|&s| self.help_talks(s)) {
            return self.help.offered;
        }
        let mut known = true;
        for slot in Slot::ALL {
            let waits = matches!(
                self.backend.line(slot).state,
                LineState::Pin | LineState::Puk
            );
            let since = &mut self.help.empty_ns[slot as usize];
            if waits || self.backend.line(slot).state.unlocked() {
                *since = None;
            } else {
                let at = *since.get_or_insert(now_ns);
                known &= now_ns.saturating_sub(at) >= EMPTY_NS;
            }
        }
        if !known || (Slot::ALL.iter()).any(|&s| self.backend.line(s).state.unlocked()) {
            return [false; 2];
        }
        #[cfg(not(feature = "guest"))]
        let tray = self.sims.modem_only();
        #[cfg(feature = "guest")]
        let tray = false;
        // A slot with a card comes first, also with one which is locked.
        let cards = Slot::ALL.map(|s| self.published_radio(s).is_some());
        match cards.contains(&true) {
            true => cards,
            false => [tray, false],
        }
    }

    fn help_voice(&self, slot: Slot) -> Option<Props> {
        let mut out = self.help.offered[slot as usize].then(|| self.voice_props(slot, None))??;
        out.insert("EmergencyOnly".into(), value(true));
        Some(out)
    }

    pub(super) fn help_managed(&self, out: &mut Managed) {
        for slot in Slot::ALL {
            if let (Some(voice), Some(fields)) = (self.help_voice(slot), out.get_mut(&modem(slot)))
            {
                fields.insert(VOICE.into(), voice);
            }
        }
    }

    pub(super) fn help_discover(&self, at: &str, fields: &mut Interfaces) {
        for slot in Slot::ALL {
            if at == &*modem(slot) {
                if let Some(voice) = self.help_voice(slot) {
                    fields.insert(VOICE.into(), voice);
                }
            }
        }
    }

    /// The slot is opened with the first CreateCall for help. Everything else
    /// about this request is decided on the way of every request.
    pub(super) fn help_open(&mut self, m: &Message) -> Result<()> {
        let is = |name: Option<&str>, wanted| name == Some(wanted);
        if !is(m.interface().as_deref(), VOICE) || !is(m.member().as_deref(), "CreateCall") {
            return Ok(());
        }
        let Some(slot) = (Slot::ALL.into_iter())
            .find(|&s| self.help.offered[s as usize] && m.path().is_some_and(|p| p == modem(s)))
        else {
            return Ok(());
        };
        let number = m.read1::<dbus::arg::PropMap>().ok();
        let number = number.as_ref().and_then(|f| f.get("number")?.0.as_str());
        let card = self.backend.line(slot).state != LineState::Absent;
        let wanted = number
            .and_then(|n| wire::normalize(n).ok())
            .is_some_and(|n| wire::emergency(&n, card));
        let permit = (self.policy).is_none_or(|p| p.permit_write(self.connection, None));
        if !wanted || !permit || !self.allowed(m, false) || !self.owns_mm() {
            return Ok(());
        }
        let mut line = self.backend.line(slot);
        if line.owner.generation == 0 {
            // No card was here since the start.
            #[cfg(not(feature = "guest"))]
            let owner = (self.sims.open_empty(slot)).map_err(|_| "help line")?;
            #[cfg(feature = "guest")]
            let owner = a22x_telephony::subscription::Binding {
                slot,
                generation: 1,
            };
            line = Line { owner, ..line };
            self.backend.update_line(line).map_err(|_| "help line")?;
        }
        if let Err(error) = self.work.open_help(&mut self.backend, line.owner) {
            let slot = slot.number();
            eprintln!("a22x-modemd: SIM{slot} cannot be opened for a call for help ({error:?})");
        }
        Ok(())
    }

    /// Empty for long enough.
    #[cfg(test)]
    pub(super) fn help_aged(&mut self) {
        self.help.empty_ns = self.help.empty_ns.map(|at| at.map(|_| 1));
    }

    #[cfg(all(test, feature = "service", not(feature = "guest")))]
    pub(super) fn help_forgotten(&mut self) {
        self.help.rest = Rest::default();
        self.work.help_rest = false;
    }

    /// Once per turn, after the lines were sampled.
    pub(super) fn help_turn(&mut self) -> Result<()> {
        let now = crate::engine::boottime().map_err(|_| "help clock")?;
        let offered = self.help_slots(now);
        for slot in Slot::ALL {
            let (old, new) = (self.help.offered[slot as usize], offered[slot as usize]);
            if old == new {
                continue;
            }
            self.help.offered[slot as usize] = new;
            if new {
                let voice = self.help_voice(slot).unwrap_or_default();
                let added = Interfaces::from([(String::from(VOICE), voice)]);
                self.send(signal(ROOT, OM, "InterfacesAdded").append2(modem(slot), added))?;
            } else {
                self.help_gone(slot)?;
            }
        }
        Ok(())
    }

    fn help_gone(&self, slot: Slot) -> Result<()> {
        let gone = vec![String::from(VOICE)];
        self.send(signal(ROOT, OM, "InterfacesRemoved").append2(modem(slot), gone))
    }

    /// Before the modems change. A client would keep this Voice otherwise,
    /// and take it for the one of the next card.
    pub(super) fn help_withdraw(&mut self, lines: &Lines, tray: bool) -> Result<()> {
        let ready = lines.iter().flatten().any(|r| r.status.unlocked());
        #[cfg(not(feature = "guest"))]
        let tray = tray != self.sims.modem_only();
        for slot in Slot::ALL {
            let i = slot as usize;
            let other = lines[i].map(|r| r.owner) != self.radios[i].map(|r| r.owner);
            // A conversation keeps its modem, whatever comes to the other slot.
            if (ready || other || slot == Slot::One && tray)
                && !self.help_talks(slot)
                && std::mem::take(&mut self.help.offered[i])
            {
                self.help_gone(slot)?;
            }
        }
        Ok(())
    }
}

// Its tests share the bench of the outgoing calls, see `outgoing_tests`.

#[cfg(all(test, feature = "service", not(feature = "guest")))]
#[test]
fn the_lines_rest_around_a_call_for_help_and_not_for_ever() {
    const S: u64 = 1_000_000_000;
    let mut rest = Rest::default();
    assert!(!rest.step(None, S));
    // A draft, its end, and the same call again on the other line.
    assert!(rest.step(Some(false), 2 * S) && rest.step(Some(false), 60 * S));
    assert!(rest.step(None, 89 * S) && rest.step(Some(false), 89 * S));
    assert!(rest.step(None, 118 * S) && !rest.step(None, 119 * S));
    // A conversation of any length, and the time after it.
    assert!(rest.step(Some(false), 200 * S));
    assert!(rest.step(Some(true), 201 * S) && rest.step(Some(true), 5000 * S));
    assert!(rest.step(None, 5029 * S) && !rest.step(None, 5030 * S));
    // Drafts one after the other, none of which comes to anything.
    let held = (0..40).filter(|i| rest.step(Some(false), (6000 + 10 * i) * S));
    assert_eq!(held.count(), 18);
    // The next one, later, is a new beginning.
    assert!(!rest.step(None, 6420 * S) && rest.step(Some(false), 6421 * S));
}
