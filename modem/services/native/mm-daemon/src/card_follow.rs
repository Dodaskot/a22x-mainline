// SPDX-License-Identifier: GPL-2.0-or-later
//! Bring the choices of a card into the slot in which it is now. Every change
//! takes the way on which the user would have made it.
use super::*;
use crate::{
    card_choices::{public_name, Choices, ALL},
    nm_choice::Move,
};

/// Asked again, but a modem or a network which refuses is not bothered for
/// ever with the choice of one card.
const ASKS: u8 = 3;
const ASK_NS: u64 = 60_000_000_000;
const LOOK_NS: u64 = 1_000_000_000;
/// From the change in the profiles to the stored choice.
const STORED_NS: u64 = 20_000_000_000;

#[derive(Default)]
pub(super) struct Follow {
    choices: Option<Choices>,
    /// The cards in the phone by their names in that file.
    names: [Option<(Binding, String)>; 2],
    /// How often this card's networks were asked for, and when they may be
    /// again.
    asked: [(u8, u64); 2],
    look_ns: u64,
    /// The choice for the data goes to the other slot.
    moving: Option<Move>,
    moved: (u8, u64),
    /// The slot and the card of the move, until the stored choice shows it.
    /// Until then the old one is no choice of the user.
    expected: Option<(Slot, String, u64)>,
}

impl Follow {
    /// A choice was made: remember it before somebody takes the card out.
    pub(super) fn look_now(&mut self) {
        self.look_ns = 0;
    }

    fn name(&self, owner: Binding) -> Option<&str> {
        let (known, name) = self.names[owner.slot as usize].as_ref()?;
        (*known == owner).then_some(name)
    }
}

impl Manager<'_> {
    /// A card has told its serial number, or cannot.
    pub(in super::super) fn card_seen(&mut self, owner: Binding, serial: Option<&[u8; 10]>) {
        let Some(policy) = self.policy else { return };
        let cards = &mut self.controls.cards;
        let choices = cards
            .choices
            .get_or_insert_with(|| Choices::load(&policy.profile.root, policy.profile.uid()));
        let name = serial.and_then(|serial| choices.key(serial));
        let old = cards.names[owner.slot as usize].take();
        // A later reading without an answer does not forget the card.
        cards.names[owner.slot as usize] = name
            .map(|name| (owner, name))
            .or(old.filter(|(known, _)| *known == owner));
        cards.asked[owner.slot as usize] = (0, 0);
        cards.moved = (0, 0);
        cards.look_ns = 0;
    }

    pub(in super::super) fn card_choice_made(&mut self) {
        self.controls.cards.look_now();
    }

    /// The name of the card of this line for the programs of the user.
    pub(in super::super) fn card_token(&self, owner: Binding) -> Option<String> {
        self.controls.cards.name(owner).map(public_name)
    }

    /// What the modem is to get for each slot at a start. None while a card
    /// whose slot has a narrower choice has not been read yet.
    pub(in super::super) fn networks_of_cards(&self, mut saved: [u32; 2]) -> Option<[u32; 2]> {
        for slot in Slot::ALL {
            let i = slot as usize;
            let owner = self.backend.line(slot).owner;
            let ready = self.radios[i].is_some_and(|r| r.status.unlocked());
            if !ready || owner.generation == 0 {
                continue;
            }
            let cards = &self.controls.cards;
            if let (Some(choices), Some(name)) = (&cards.choices, cards.name(owner)) {
                saved[i] = choices.networks(slot, name, saved[i]);
            } else if saved[i] != ALL && !self.books.mail.identified(owner) {
                return None;
            }
        }
        Some(saved)
    }

    /// Another card is in a slot, or the user has chosen something for one.
    pub(super) fn cards_turn(&mut self, now: u64) {
        let cards = &mut self.controls.cards;
        if now < cards.look_ns || cards.choices.is_none() {
            return;
        }
        cards.look_ns = now.saturating_add(LOOK_NS);
        for slot in Slot::ALL {
            let owner = self.backend.line(slot).owner;
            let names = &mut self.controls.cards.names[slot as usize];
            let Some((_, name)) = names
                .take_if(|(known, _)| *known != owner)
                .or(names.clone())
            else {
                continue;
            };
            if self.controls.cards.name(owner).is_some() {
                self.card_networks(owner, &name, now);
                self.card_volte(slot, &name);
            }
        }
        self.card_data(now);
    }

    /// The data goes to the slot in which the card of that choice is now. Not
    /// during a call, and not while something else changes: a loan ends first
    /// and never counts as a choice.
    fn card_data(&mut self, now: u64) {
        let owners = Slot::ALL.map(|slot| self.backend.line(slot).owner);
        let free = self.cards_data_free();
        let chosen = self.mobile_chosen();
        let cards = &mut self.controls.cards;
        if let Some(moving) = &cards.moving {
            let to = moving.to.number();
            let Some(end) = moving.poll() else { return };
            cards.moving = None;
            match end {
                Ok(_) => eprintln!("a22x-modemd: the card chosen for the data is in SIM{to}"),
                Err(why) => eprintln!("a22x-modemd: the data does not follow to SIM{to}: {why}"),
            }
            return;
        }
        let (Some(chosen), true) = (chosen, free) else {
            return;
        };
        if let Some((to, name, until)) = &cards.expected {
            if chosen == *to {
                if let Some(choices) = &mut cards.choices {
                    choices.keep_data(*to, name);
                }
            } else if now < *until {
                return;
            }
            cards.expected = None;
        }
        let names = owners.map(|owner| cards.name(owner).map(str::to_owned));
        let Some(choices) = &mut cards.choices else {
            return;
        };
        let to = choices.data(chosen, [names[0].as_deref(), names[1].as_deref()]);
        let (Some(to), true) = (to, cards.moved.0 < ASKS && now >= cards.moved.1) else {
            return;
        };
        cards.moved = (cards.moved.0 + 1, now.saturating_add(ASK_NS));
        let name = names[1 - chosen as usize].clone().unwrap_or_default();
        cards.expected = Some((to, name, now.saturating_add(STORED_NS)));
        cards.look_ns = 0;
        let moving = self.begin_move(to);
        self.controls.cards.moving = moving;
    }

    /// In the way of every choice which had to wait for the end of a call.
    fn card_networks(&mut self, owner: Binding, name: &str, now: u64) {
        let (slot, i) = (owner.slot, owner.slot as usize);
        // A choice which is on its way comes first.
        let open = self.controls.wishes.pending(owner).is_some()
            || self.controls.modes_waiting.iter().any(|r| r.slot == slot);
        let saved = self.policy.and_then(|p| p.profile.saved_networks());
        let (false, Some(saved)) = (open, saved) else {
            return;
        };
        let cards = &mut self.controls.cards;
        let Some(choices) = &mut cards.choices else {
            return;
        };
        let own = choices.networks(slot, name, saved[i]);
        if own == saved[i] {
            return choices.keep_networks(slot, name, own);
        }
        let asked = &mut cards.asked[i];
        if asked.0 >= ASKS || now < asked.1 {
            return;
        }
        *asked = (asked.0 + 1, now.saturating_add(ASK_NS));
        eprintln!(
            "a22x-modemd: SIM{} networks {own}, the choice for this card",
            slot.number()
        );
        let call = self.mode_call();
        self.controls.wishes.keep(owner, own, call, now);
    }

    fn card_volte(&mut self, slot: Slot, name: &str) {
        let profile = self.policy.map(|p| &p.profile);
        let Some((now, new)) = profile.and_then(|p| p.volte_now(slot)) else {
            return;
        };
        let Some(choices) = &mut self.controls.cards.choices else {
            return;
        };
        let own = choices.volte(slot, name, now, new);
        // A call keeps the client which carries it, see `set_volte`.
        if own == now || self.set_volte(slot, own).is_ok() {
            if let Some(choices) = &mut self.controls.cards.choices {
                choices.keep_volte(slot, name, own);
            }
        }
    }
}
