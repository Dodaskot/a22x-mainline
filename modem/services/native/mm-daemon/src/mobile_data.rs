// SPDX-License-Identifier: GPL-2.0-or-later
//! `org.a22x.MobileData1`: what mobile data may do beyond the SIM which the
//! user chose for it. All of it is off until the user turns it on.
//!
//! The choice itself is only read here: it stays in NetworkManager, where
//! the Settings write it, and in the file of the modem. While the rules let
//! the other SIM stand in, the data takes the way which it already has for a
//! phone with one card. That is known to this process alone, so whatever
//! ends the process ends the loan as well.
use super::{
    controls_live::{private_text, save_text},
    failure, refused, signal, Interfaces, Manager, Message, MethodErr, Props, Result, Slot,
    MOBILE_DATA, MOBILE_DATA_PATH,
};
use crate::{bus::value, source::Witness};
use a22x_data_share::{Line, Loan, Rules, Share, View, Why};
use a22x_telephony::{
    backend::{CallState, State},
    subscription::LineState,
};
use dbus::arg::PropMap;

const RULES: &str = "var/lib/a22x-modem/data-share";

type Checked<T> = std::result::Result<T, MethodErr>;

#[derive(Default)]
pub(super) struct MobileData {
    share: Share,
    rules: Option<Rules>,
    loan: Option<Loan>,
    offered: Option<Slot>,
    told: Option<Told>,
    /// A bench has no data service.
    #[cfg(test)]
    pub(super) lab: Option<Lab>,
}

/// The data service of a bench: whatever SIM is asked for works.
#[cfg(test)]
pub(super) struct Lab {
    pub(super) chosen: Slot,
    pub(super) enabled: [bool; 2],
    pub(super) broken: [bool; 2],
}

#[cfg(test)]
impl Default for Lab {
    fn default() -> Self {
        Self {
            chosen: Slot::One,
            enabled: [true; 2],
            broken: [false; 2],
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Told {
    rules: Rules,
    chosen: Option<Slot>,
    loan: Option<Loan>,
    offered: Option<Slot>,
    pair: bool,
}

impl MobileData {
    pub(super) fn deadline_ns(&self) -> Option<u64> {
        self.share.deadline_ns()
    }

    /// The SIM which stands in for the chosen one, and whether its own call
    /// is the reason and must not delay the move.
    pub(super) fn stand_in(&self) -> Option<(Slot, bool)> {
        self.loan.map(|l| (l.slot(), l.why == Why::Call))
    }

    fn object(&self) -> Props {
        let told = self.told.as_ref();
        let rules = self.rules.unwrap_or_default();
        let number = |slot: Option<Slot>| slot.map_or(0u32, |s| u32::from(s.number()));
        let loan = told.and_then(|t| t.loan);
        let mut out = Props::new();
        for (key, on) in [
            ("DuringCall", rules.during_call),
            ("Automatic", rules.automatic),
            ("Offer", rules.offer),
            ("Roaming", rules.roaming),
            ("Pair", told.is_some_and(|t| t.pair)),
        ] {
            out.insert(key.into(), value(on));
        }
        out.insert("Chosen".into(), value(number(told.and_then(|t| t.chosen))));
        // The SIM which the data returns to. Zero: it is not borrowed.
        out.insert("Home".into(), value(number(loan.map(|l| l.home))));
        out.insert(
            "Why".into(),
            value(loan.map_or("", |l| l.why.name()).to_owned()),
        );
        out.insert(
            "Offered".into(),
            value(number(told.and_then(|t| t.offered))),
        );
        out
    }
}

/// A mark of the card in this holder, for this run of the phone.
fn card(owner: Witness) -> u64 {
    match owner {
        Witness::Primary(event) => u64::from(event),
        Witness::Secondary(generation) => generation.card.card_event,
    }
}

impl Manager<'_> {
    pub(super) fn mobile_data_object(&self) -> Interfaces {
        Interfaces::from([(MOBILE_DATA.into(), self.mobile_data.object())])
    }

    pub(super) fn mobile_data_request(&mut self, m: &Message) -> Checked<Message> {
        let member = m.member().ok_or_else(crate::bus::invalid)?;
        crate::bus::validate_with(m, MOBILE_DATA, &member, crate::bus::methods)?;
        if !self.allowed(m, false) || !self.owns_mm() {
            return Err(failure("Unauthorized"));
        }
        match &*member {
            "SetSharing" => {
                let wish = m.read1::<PropMap>().map_err(|_| crate::bus::invalid())?;
                let mut rules = self.mobile_rules();
                for (key, on) in &wish {
                    let on =
                        on.0.as_u64()
                            .filter(|_| &*on.0.signature() == "b")
                            .ok_or_else(crate::bus::invalid)?
                            != 0;
                    match key.as_str() {
                        "DuringCall" => rules.during_call = on,
                        "Automatic" => rules.automatic = on,
                        "Offer" => rules.offer = on,
                        "Roaming" => rules.roaming = on,
                        _ => return Err(crate::bus::invalid()),
                    }
                }
                self.set_mobile_rules(rules)?;
            }
            "UseForCall" => {
                let (slot, yes) = m.read2::<u32, bool>().map_err(|_| crate::bus::invalid())?;
                let slot = Slot::ALL
                    .into_iter()
                    .find(|s| u32::from(s.number()) == slot)
                    .ok_or_else(crate::bus::invalid)?;
                if !yes {
                    self.mobile_data.share.decline();
                } else if self.mobile_data.offered != Some(slot)
                    || !self.mobile_data.share.grant(slot)
                {
                    return Err(refused("WrongState", "call-over"));
                }
            }
            _ => return Err(failure("Unsupported")),
        }
        Ok(m.method_return())
    }

    fn mobile_rules(&mut self) -> Rules {
        if let Some(rules) = self.mobile_data.rules {
            return rules;
        }
        let text = self
            .policy
            .and_then(|p| private_text(&p.profile.root.join(RULES), self.uid));
        *self
            .mobile_data
            .rules
            .insert(text.map_or_else(Rules::default, |t| Rules::parse(&t)))
    }

    fn set_mobile_rules(&mut self, rules: Rules) -> Checked<()> {
        let root = &self
            .policy
            .ok_or_else(|| failure("Unauthorized"))?
            .profile
            .root;
        // Only a consent which is on disk counts.
        save_text(&root.join(RULES), &rules.text()).map_err(|_| failure("Failed"))?;
        self.mobile_data.rules = Some(rules);
        eprintln!(
            "a22x-modemd: data of the other SIM: call={} automatic={} offer={} roaming={}",
            u8::from(rules.during_call),
            u8::from(rules.automatic),
            u8::from(rules.offer),
            u8::from(rules.roaming)
        );
        Ok(())
    }

    fn mobile_emergency(&self) -> bool {
        self.backend.objects().any(|o| {
            matches!(o.state, State::Call(phase, _) if phase != CallState::Ended)
                && self.emergency(o.id)
        })
    }

    /// Any call, also one which is still ringing, dialed or changing its way.
    fn mobile_call(&self) -> bool {
        self.backend
            .objects()
            .any(|o| matches!(o.state, State::Call(phase, _) if phase != CallState::Ended))
            || self.work.ims_voice_pending(&self.backend)
    }

    fn mobile_view(&self) -> View {
        let talking = |slot: Slot| {
            let owner = self.backend.line(slot).owner;
            self.backend.objects().any(|o| {
                o.owner == owner
                    && matches!(o.state, State::Call(CallState::Active | CallState::Held, _))
                    // Over Wi-Fi the internet of the phone goes there as well.
                    && !self.over_wifi(o)
            })
        };
        let enabled = self.mobile_enabled();
        let lines = Slot::ALL.map(|slot| {
            let Some(radio) = self
                .published_radio(slot)
                .filter(|_| self.authority_binding(slot).is_some())
            else {
                return Line::default();
            };
            Line {
                card: Some(card(radio.owner)),
                registered: radio.status.registered(),
                roaming: radio.status == LineState::Roaming,
                packet: radio.access != 0,
                allowed: enabled[slot as usize],
                call: talking(slot),
            }
        });
        let chosen = self.mobile_chosen();
        View {
            lines,
            chosen,
            connected: Slot::ALL.into_iter().find(|&s| self.mobile_connected(s)),
            data_on: self.mobile_on(),
            any_call: self.mobile_call(),
            hold: self.mobile_emergency() || self.controls_busy() || self.mode_changing(),
        }
    }

    /// Whether the stored choice may be read and changed for another reason
    /// than a wish of the user.
    pub(super) fn cards_data_free(&self) -> bool {
        let view = self.mobile_view();
        !view.any_call && !view.hold && self.mobile_data.loan.is_none() && {
            #[cfg(test)]
            let lab = self.mobile_data.lab.is_some();
            #[cfg(not(test))]
            let lab = false;
            lab || self.data.as_ref().is_some_and(|d| d.choice_settled())
        }
    }

    /// The preference goes to this slot, see `nm_choice`.
    pub(super) fn begin_move(&mut self, to: Slot) -> Option<crate::nm_choice::Move> {
        #[cfg(test)]
        if let Some(lab) = &mut self.mobile_data.lab {
            lab.chosen = to;
            return None;
        }
        crate::nm_choice::Move::begin(to).ok()
    }

    pub(super) fn mobile_chosen(&self) -> Option<Slot> {
        #[cfg(test)]
        if let Some(lab) = &self.mobile_data.lab {
            return Some(lab.chosen);
        }
        // Not the card which stands in for it.
        self.data.as_ref()?.stored_sim()
    }

    fn mobile_enabled(&self) -> [Option<bool>; 2] {
        #[cfg(test)]
        if let Some(lab) = &self.mobile_data.lab {
            return lab.enabled.map(Some);
        }
        self.data
            .as_ref()
            .map_or([None; 2], crate::data::Controller::profiles_enabled)
    }

    fn mobile_connected(&self, slot: Slot) -> bool {
        #[cfg(test)]
        if let Some(lab) = &self.mobile_data.lab {
            let uses = self.mobile_data.stand_in().map_or(lab.chosen, |l| l.0);
            return uses == slot
                && !lab.broken[slot as usize]
                && self.radios[slot as usize].is_some_and(|r| r.status.registered());
        }
        self.data.as_ref().is_some_and(|d| d.mode_connected(slot))
    }

    fn mobile_on(&self) -> bool {
        #[cfg(test)]
        if self.mobile_data.lab.is_some() {
            return true;
        }
        self.data.as_ref().is_some_and(|d| d.mobile_data_on())
    }

    /// Once per service turn, after the events of both lines. The data
    /// follows in `Controller::follow_cards`, as soon as it is free.
    pub(super) fn mobile_data_turn(&mut self) -> Result<()> {
        let now = a22x_n084_io::clock().map_err(|_| "data clock")?.boot_ns;
        let rules = self.mobile_rules();
        let view = self.mobile_view();
        let loan = self.mobile_data.share.turn(now, &view, rules);
        if self.mobile_data.loan != loan {
            match loan {
                Some(l) => eprintln!(
                    "a22x-modemd: SIM{} may stand in for the data of SIM{} ({})",
                    l.slot().number(),
                    l.home.number(),
                    l.why.name()
                ),
                None => crate::note("no SIM stands in for the data of the chosen one"),
            }
            self.mobile_data.loan = loan;
        }
        self.mobile_data.offered = self.mobile_data.share.offer(now, &view, rules);
        // The line whose own running call must not keep its data away.
        self.work.call_data = loan
            .filter(|l| l.why == Why::Call && !view.hold)
            .and_then(|l| self.authority_binding(l.slot()));
        self.mobile_data_tell(rules, &view)
    }

    fn mobile_data_tell(&mut self, rules: Rules, view: &View) -> Result<()> {
        let next = Told {
            rules,
            chosen: view.chosen,
            loan: self.mobile_data.loan,
            offered: self.mobile_data.offered,
            pair: view.lines.iter().all(|l| l.card.is_some()),
        };
        if self.mobile_data.told.as_ref() == Some(&next) {
            return Ok(());
        }
        self.mobile_data.told = Some(next);
        self.send(signal(MOBILE_DATA_PATH, MOBILE_DATA, "Changed"))
    }
}

#[cfg(test)]
#[path = "mobile_data_tests.rs"]
pub(super) mod tests;
