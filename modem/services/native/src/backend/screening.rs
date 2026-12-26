//! Shared, application-facing decisions for incoming calls and messages.
//! A long-lived backend keeps rules across client restarts. These decisions
//! do not issue commands, change history, or suppress object publication.
use super::screening_match::{Matcher, Matchers};
use super::{Backend, Binding, CallState, Direction, Error, Id, Object, SmsState, State};
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;

/// Bound each list independently. A full list still permits edits and removals.
pub const MAX_RULES: usize = 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    Global,
    Card(Card),
}

/// A UI selection cannot be applied to a different owner process even
/// if that process allocated the same slot and generation locally.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Card {
    owner: Binding,
    incarnation: NonZeroU32,
}

/// A caller ID that is merely late, missing or malformed proves none of these.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Presentation {
    Withheld,
    Unknown,
    Unavailable,
}

#[derive(Clone, Copy)]
pub enum Peer<'a> {
    Address(&'a str),
    Presentation(Presentation),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Call {
    Ring,
    Silence,
    Reject,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sms {
    Notify,
    Filter,
}

/// Each field inherits independently. Explicit Ring or Notify can override
/// a global block. Setting both fields to None removes this scope's entry.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Rule {
    pub call: Option<Call>,
    pub sms: Option<Sms>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Decision {
    Call(Call),
    Sms(Sms),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Alert {
    First(Decision),
    /// Change the existing alert when caller ID or policy arrives late.
    UpdateCall(Call),
}

// No Debug or serialization of addresses. Preserve the leading plus and
// every digit. No country-code guesses or suffix matching. Alphanumeric
// senders are opaque and case-sensitive.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Address(String),
    Presentation(Presentation),
}

impl Key {
    fn parse(peer: Peer<'_>) -> Result<Self, Error> {
        let raw = match peer {
            Peer::Presentation(kind) => return Ok(Self::Presentation(kind)),
            Peer::Address(raw) => raw,
        };
        if raw.len() > 256 || raw.chars().any(char::is_control) || raw.trim().is_empty() {
            return Err(Error::InvalidArgs);
        }
        let numeric = raw.trim_matches(' ');
        let digits = numeric.strip_prefix('+').unwrap_or(numeric);
        if digits
            .bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b' ' | b'-' | b'(' | b')'))
        {
            if !digits.bytes().any(|c| c.is_ascii_digit()) {
                return Err(Error::InvalidArgs);
            }
            return Ok(Self::Address(
                raw.chars()
                    .filter(|c| *c == '+' || c.is_ascii_digit())
                    .collect(),
            ));
        }
        Ok(Self::Address(raw.to_owned()))
    }
}

type List = BTreeMap<Key, Rule>;

#[derive(Default)]
pub(super) struct Screening {
    /// No caller is silenced or refused while a callback may come.
    paused: bool,
    global: List,
    // These belong to the exact current Binding. update_line clears only
    // the replaced slot, after the generation transition has succeeded.
    cards: [List; 2],
    consumed: BTreeMap<Id, Decision>,
    presentations: BTreeMap<Id, Presentation>,
    filtered: BTreeSet<Id>,
    // Pattern and phrase rules live in `screening_match`.
    patterns_global: Matchers,
    patterns_cards: [Matchers; 2],
}

impl Screening {
    pub(super) fn retire(&mut self, owner: Binding) {
        self.cards[owner.slot as usize].clear();
        self.patterns_cards[owner.slot as usize].clear();
    }

    pub(super) fn forget(&mut self, id: Id) {
        self.consumed.remove(&id);
        self.filtered.remove(&id);
        self.clear_presentation(id);
    }

    pub(super) fn clear_presentation(&mut self, id: Id) {
        self.presentations.remove(&id);
    }

    /// Keep a receipt-time block even if the UI reopens after unblocking.
    pub(super) fn received_sms(
        &mut self,
        id: Id,
        owner: Binding,
        sender: &str,
        body: Option<&str>,
    ) {
        if self.sms_with_body(owner, sender, body) == Sms::Filter {
            self.filtered.insert(id);
        }
    }

    fn sms(&self, owner: Binding, sender: &str) -> Sms {
        self.lookup(owner, Peer::Address(sender))
            .sms
            .unwrap_or(Sms::Notify)
    }

    /// An unusable or absent number matches no rule and is not refused.
    pub(super) fn refuses(&self, owner: Binding, number: &str) -> bool {
        self.lookup(owner, Peer::Address(number)).call == Some(Call::Reject)
    }

    /// A sender rule, exact or by pattern, decides first. Only without one
    /// does a phrase rule apply, so a card exception can always allow.
    fn sms_with_body(&self, owner: Binding, sender: &str, body: Option<&str>) -> Sms {
        if let Some(sms) = self.lookup(owner, Peer::Address(sender)).sms {
            return sms;
        }
        body.and_then(|b| {
            self.patterns_cards[owner.slot as usize]
                .phrase(b)
                .or_else(|| self.patterns_global.phrase(b))
        })
        .unwrap_or(Sms::Notify)
    }

    fn set_match(&mut self, scope: Scope, key: Matcher, rule: Rule) -> Result<(), Error> {
        match scope {
            Scope::Global => self.patterns_global.set(key, rule),
            Scope::Card(card) => self.patterns_cards[card.owner.slot as usize].set(key, rule),
        }
    }

    fn set(&mut self, scope: Scope, key: Key, rule: Rule) -> Result<(), Error> {
        if matches!(key, Key::Presentation(_)) && rule.sms.is_some() {
            return Err(Error::InvalidArgs);
        }
        let list = match scope {
            Scope::Global => &mut self.global,
            Scope::Card(card) => &mut self.cards[card.owner.slot as usize],
        };
        if rule == Rule::default() {
            list.remove(&key);
        } else {
            if list.len() >= MAX_RULES && !list.contains_key(&key) {
                return Err(Error::TooMany);
            }
            list.insert(key, rule);
        }
        Ok(())
    }

    fn lookup(&self, owner: Binding, peer: Peer<'_>) -> Rule {
        let Ok(key) = Key::parse(peer) else {
            return Rule::default();
        };
        let local = self.cards[owner.slot as usize]
            .get(&key)
            .copied()
            .unwrap_or_default();
        let global = self.global.get(&key).copied().unwrap_or_default();
        // Patterns refine only a real address; a presentation never matches.
        let (lp, gp) = match peer {
            Peer::Address(a) => (
                self.patterns_cards[owner.slot as usize].address(a),
                self.patterns_global.address(a),
            ),
            Peer::Presentation(_) => (Rule::default(), Rule::default()),
        };
        Rule {
            call: local.call.or(lp.call).or(global.call).or(gp.call),
            sms: local.sms.or(lp.sms).or(global.sms).or(gp.sms),
        }
    }
}

impl Backend {
    /// Bind an edit to the current card and the owner that displayed it.
    pub fn incoming_card(&self, owner: Binding) -> Result<Card, Error> {
        self.require_unlocked_owner(owner)?;
        Ok(Card {
            owner,
            incarnation: self.incarnation,
        })
    }

    fn validate_scope(&self, scope: Scope) -> Result<(), Error> {
        if let Scope::Card(card) = scope {
            if self.incoming_card(card.owner)? != card {
                return Err(Error::Stale);
            }
        }
        Ok(())
    }

    /// Borrow the exact entries for an authorized local settings view.
    /// Only global rules can be reapplied after a service replacement.
    pub fn incoming_rules(
        &self,
        scope: Scope,
    ) -> Result<impl Iterator<Item = (Peer<'_>, Rule)>, Error> {
        self.validate_scope(scope)?;
        let list = match scope {
            Scope::Global => &self.screening.global,
            Scope::Card(card) => &self.screening.cards[card.owner.slot as usize],
        };
        Ok(list.iter().map(|(key, rule)| {
            let peer = match key {
                Key::Address(raw) => Peer::Address(raw),
                Key::Presentation(kind) => Peer::Presentation(*kind),
            };
            (peer, *rule)
        }))
    }

    /// Replace or remove a rule in the specified scope. The caller owns
    /// user authorization and any durable storage of global settings.
    pub fn set_incoming_rule(
        &mut self,
        scope: Scope,
        peer: Peer<'_>,
        rule: Rule,
    ) -> Result<(), Error> {
        self.validate_scope(scope)?;
        self.screening.set(scope, Key::parse(peer)?, rule)
    }

    /// Replace or remove one pattern or phrase rule. Same ownership and
    /// scope checks as exact rules; the list is bounded separately.
    pub fn set_incoming_match(
        &mut self,
        scope: Scope,
        key: Matcher,
        rule: Rule,
    ) -> Result<(), Error> {
        self.validate_scope(scope)?;
        self.screening.set_match(scope, key, rule)
    }

    /// Entries of one scope for an authorized settings view.
    pub fn incoming_matches(
        &self,
        scope: Scope,
    ) -> Result<impl Iterator<Item = (&Matcher, Rule)>, Error> {
        self.validate_scope(scope)?;
        Ok(match scope {
            Scope::Global => &self.screening.patterns_global,
            Scope::Card(card) => &self.screening.patterns_cards[card.owner.slot as usize],
        }
        .entries())
    }

    fn incoming_item(&self, owner: Binding, id: Id) -> Result<&Object, Error> {
        self.require_unlocked_owner(owner)?;
        let item = self.object(id)?;
        if item.owner != owner {
            return Err(Error::Stale);
        }
        if item.direction != Direction::Incoming {
            return Err(Error::WrongState);
        }
        Ok(item)
    }

    /// The history row may belong to a completed call. Reject a stale
    /// selection if its peer, object, line, or card has changed since display.
    pub fn set_incoming_rule_from_item(
        &mut self,
        owner: Binding,
        id: Id,
        displayed: &str,
        scope: Scope,
        rule: Rule,
    ) -> Result<(), Error> {
        let item = self.incoming_item(owner, id)?;
        if matches!(scope, Scope::Card(card) if card.owner != owner) || item.number != displayed {
            return Err(Error::Stale);
        }
        self.set_incoming_rule(scope, Peer::Address(displayed), rule)
    }

    /// Called only on positive evidence from the owner. The CS wire may
    /// also expose an empty identity while the first caller ID is pending.
    pub fn confirm_presentation(
        &mut self,
        owner: Binding,
        id: Id,
        kind: Presentation,
    ) -> Result<(), Error> {
        let item = self.incoming_item(owner, id)?;
        if !matches!(
            item.state,
            State::Call(CallState::Incoming | CallState::Waiting, _)
        ) || !item.number.is_empty()
        {
            return Err(Error::WrongState);
        }
        self.screening.presentations.insert(id, kind);
        Ok(())
    }

    /// The user refuses this caller by an explicit rule for the number. An
    /// unknown, withheld or unusable number matches none of them.
    pub fn refuses_caller(&self, owner: Binding, number: &str) -> bool {
        !self.screening.paused
            && self.require_unlocked_owner(owner).is_ok()
            && self.screening.refuses(owner, number)
    }

    pub(super) fn call_rules_paused(&self) -> bool {
        self.screening.paused
    }

    /// Rules for calls stay stored but answer nothing while paused. The
    /// owner pauses them after an emergency call.
    pub fn pause_call_rules(&mut self, pause: bool) {
        self.screening.paused = pause;
    }

    /// Read the current disposition. Only live, unanswered incoming calls
    /// and received messages can request alert handling.
    pub fn incoming_decision(&self, owner: Binding, id: Id) -> Result<Decision, Error> {
        let item = self.incoming_item(owner, id)?;
        match item.state {
            State::Call(CallState::Incoming | CallState::Waiting, _) => {
                if self
                    .unresolved()
                    .is_some_and(|ticket| ticket.object() == id)
                {
                    return Err(Error::InProgress);
                }
                let peer = self.screening.presentations.get(&id).map_or_else(
                    || Peer::Address(&item.number),
                    |kind| Peer::Presentation(*kind),
                );
                let rule = self.screening.lookup(owner, peer);
                let call = rule.call.filter(|_| !self.screening.paused);
                Ok(Decision::Call(call.unwrap_or(Call::Ring)))
            }
            State::Sms(SmsState::Received) => {
                Ok(Decision::Sms(if self.screening.filtered.contains(&id) {
                    Sms::Filter
                } else {
                    self.screening.sms(owner, &item.number)
                }))
            }
            _ => Err(Error::WrongState),
        }
    }

    /// Consume immediately in the single application owner. Re-observing
    /// an SMS after an unblock never posts an old notification. A rejection
    /// intent is emitted at most once and confers no authority to hang up.
    pub fn take_incoming_alert(&mut self, owner: Binding, id: Id) -> Result<Option<Alert>, Error> {
        let next = self.incoming_decision(owner, id)?;
        let update = match (self.screening.consumed.get(&id), next) {
            (None, _) => Alert::First(next),
            (Some(Decision::Call(old)), Decision::Call(new))
                if *old != Call::Reject && *old != new =>
            {
                Alert::UpdateCall(new)
            }
            _ => return Ok(None),
        };
        self.screening.consumed.insert(id, next);
        Ok(Some(update))
    }
}
