// SPDX-License-Identifier: GPL-2.0-or-later
//! Wi-Fi calling on the private Authority1 interface. Every line has a
//! dictionary, so that a later version can say more. A client shows only
//! what it finds there:
//!
//! - Sim (o), Number (u), Epoch (t): the card in this line, for a choice.
//! - Allowed (b): the user has allowed it for this card.
//! - EarlyIdentity (b): the number of the card may go to the operator before
//!   the certificate of its ePDG is known.
//! - State (s): how far it has come. New words can appear.
//! - Proof (s): how the ePDG of the last attempt has proven itself: by its
//!   "certificate", or by "eap" alone, which is weaker. Empty before that.
//! - VoiceAvailable (b): calls really go over Wi-Fi. While it is false, an
//!   allowed line only makes one attempt and withdraws it.
//! - Registered (b): the registration of this line goes over Wi-Fi now and
//!   stays. An attempt, which is withdrawn, does not count.
//! - CallOverWifi (b): a call of this line goes over Wi-Fi now.
//! - CallQuality (s): only during such a call: "good", "weak-wifi", "losing"
//!   or "silent". See wifi_quality.rs. New words can appear.
//! - NextTryMs (t): when the line tries again by itself, CLOCK_BOOTTIME. It
//!   is missing when it does not, above all after a refusal.
//! - Roaming (b): the mobile network of this line is a foreign one. Missing
//!   while the line has no network, as nobody knows it then.
//! - AllowedRoaming (b): the user has allowed it for this card also while it
//!   is roaming. Without a network nobody knows whether it is.
//! - PreferWifi (b): the order for a new call. False: VoLTE, Wi-Fi, circuit.
//!   True: Wi-Fi, VoLTE, circuit.
//! - CanChange (b): false during a call.
//!
//! WifiCallingChanged follows a change of any of them.
//!
//! SetWifiCalling takes Allowed, EarlyIdentity, AllowedRoaming and PreferWifi.
//! What is left out stays, and Allowed false takes back the others. PreferWifi
//! alone can also change during a call, and works after it. The choice is
//! kept with the card, never with the slot, and it changes no setting of the
//! operator.
use super::wifi_wish::{wish, ALLOWED, EARLY, FIRST, GET, ROAMING, SET};
use super::*;
use crate::wifi_sound::Health;
use a22x_wifi_line::cards::Choice;
use dbus::arg::{PropMap, RefArg, Variant};

/// What goes over Wi-Fi.
#[derive(Clone, Copy, Default)]
pub(super) struct Over {
    pub(super) voice: bool,
    pub(super) registered: bool,
    pub(super) call: bool,
    pub(super) next_ns: Option<u64>,
    pub(super) health: Option<Health>,
    pub(super) strength: Option<u8>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Row {
    epoch: u64,
    choice: Choice,
    state: String,
    proof: &'static str,
    voice: bool,
    registered: bool,
    call: bool,
    quality: Option<&'static str>,
    next_ms: Option<u64>,
    allowed_roaming: bool,
    first: bool,
    roaming: Option<bool>,
    can_change: bool,
}

/// The rows of the last signal.
pub(super) type Told = [Option<Row>; 2];

impl Row {
    fn fields(self, slot: Slot) -> PropMap {
        let mut row = PropMap::new();
        let mut put = |word: &str, value: Box<dyn RefArg>| {
            row.insert(word.into(), Variant(value));
        };
        put("Sim", Box::new(sim(slot)));
        put("Number", Box::new(u32::from(slot.number())));
        put("Epoch", Box::new(self.epoch));
        put(ALLOWED, Box::new(self.choice != Choice::Off));
        put(EARLY, Box::new(self.choice == Choice::Early));
        put("State", Box::new(self.state));
        put("Proof", Box::new(self.proof.to_owned()));
        put("VoiceAvailable", Box::new(self.voice));
        put("Registered", Box::new(self.registered));
        put("CallOverWifi", Box::new(self.call));
        if let Some(word) = self.quality {
            put("CallQuality", Box::new(word.to_owned()));
        }
        if let Some(at) = self.next_ms {
            put("NextTryMs", Box::new(at));
        }
        put(ROAMING, Box::new(self.allowed_roaming));
        put(FIRST, Box::new(self.first));
        if let Some(roaming) = self.roaming {
            put("Roaming", Box::new(roaming));
        }
        put("CanChange", Box::new(self.can_change));
        row
    }
}

pub(super) fn handles(m: &Message) -> bool {
    m.interface().as_deref() == Some(EXT) && matches!(m.member().as_deref(), Some(GET | SET))
}

impl Manager<'_> {
    pub(super) fn wifi_request(&mut self, request: &Message) -> Reply {
        let member = request.member().ok_or_else(invalid)?;
        let set = &*member == SET;
        if request.path().as_deref() != Some(ROOT)
            || request.destination().as_deref() != Some(self.connection.unique_name().as_ref())
            || request.get_auto_start()
            || !self.owns_mm()
        {
            return Err(failure("WrongState"));
        }
        validate_with(request, EXT, &member, self.methods())?;
        self.mobile_lines_request(request)?;
        if let Some(policy) = self.policy {
            if policy.current(self.connection).is_err()
                || (set && !policy.permit_write(self.connection, None))
            {
                return Err(failure("Unauthorized"));
            }
        }
        let calling = self.work.ims_voice_pending(&self.backend);
        if set {
            let (path, epoch, wishes) = request
                .read3::<ObjectPath, u64, PropMap>()
                .map_err(|_| invalid())?;
            // An old epoch is another card, perhaps in the same line.
            let owner = Slot::ALL
                .into_iter()
                .find(|slot| *modem(*slot) == *path)
                .and_then(|slot| self.authority_binding(slot))
                .filter(|binding| self.authority_matches(*binding, epoch))
                .ok_or_else(|| failure("WrongState"))?;
            let (old, ..) = self
                .wifi_choice(owner)
                .ok_or_else(|| failure("WrongState"))?;
            let old = (old, self.wifi_roaming(owner), self.wifi_first(owner));
            let (choice, roaming, first) = wish(old, &wishes).ok_or_else(invalid)?;
            if calling && (wishes.is_empty() || wishes.keys().any(|word| word != FIRST)) {
                return Err(failure("CallActive"));
            }
            // The same choice again is a new attempt, but not with a word about
            // roaming or the order alone.
            let again = wishes.keys().any(|word| word != ROAMING && word != FIRST);
            if again && !self.choose_wifi(owner, choice)
                || roaming != old.1 && !self.choose_wifi_roaming(owner, roaming)
                || first != old.2 && !self.choose_wifi_first(owner, first)
            {
                return Err(failure("WrongState"));
            }
            return Ok(request.method_return());
        }
        let rows: HashMap<ObjectPath, PropMap> = Slot::ALL
            .into_iter()
            .filter_map(|slot| Some((modem(slot), self.wifi_row(slot)?.fields(slot))))
            .collect();
        Ok(request.method_return().append2(1u32, rows))
    }

    fn wifi_row(&self, slot: Slot) -> Option<Row> {
        let owner = self.authority_binding(slot)?;
        let epoch = self.authority.epoch(slot as usize, owner.generation)?;
        let known = self.wifi_choice(owner);
        let calling = self.work.ims_voice_pending(&self.backend);
        let can_change = known.is_some() && !calling;
        // The card has not been read yet: neither on nor off.
        let (choice, state, proof) = known.unwrap_or((Choice::Off, "unknown".into(), ""));
        let Over {
            voice,
            registered,
            call,
            next_ns,
            ..
        } = self.wifi_over(slot);
        let roaming = match self.published_radio(slot)?.status {
            LineState::Home => Some(false),
            LineState::Roaming => Some(true),
            _ => None,
        };
        Some(Row {
            epoch,
            choice,
            state,
            proof,
            voice,
            registered,
            call,
            quality: self.wifi_meters[slot as usize].word().map(|q| q.word()),
            next_ms: next_ns.map(|at| at / 1_000_000),
            allowed_roaming: self.wifi_roaming(owner),
            first: self.wifi_first(owner),
            roaming,
            can_change,
        })
    }

    /// The user wants this line over Wi-Fi, whatever the mobile radio does.
    pub(super) fn wifi_allowed(&self, slot: Slot) -> bool {
        self.projected_binding(slot)
            .and_then(|owner| self.wifi_choice(owner))
            .is_some_and(|(choice, ..)| choice != Choice::Off)
    }

    fn wifi_choice(&self, owner: Binding) -> Option<(Choice, String, &'static str)> {
        #[cfg(test)]
        return self.line_status.lab.as_ref()?.wifi.choice(owner);
        #[cfg(not(test))]
        self.live.wifi_choice(owner)
    }

    fn choose_wifi(&mut self, owner: Binding, choice: Choice) -> bool {
        #[cfg(test)]
        let provider = &mut self.line_status.lab.as_mut().unwrap().wifi;
        #[cfg(not(test))]
        let provider = &mut self.live;
        provider.choose_wifi(owner, choice)
    }

    fn wifi_roaming(&self, owner: Binding) -> bool {
        #[cfg(test)]
        if let Some(lab) = &self.line_status.lab {
            return lab.wifi.wifi_roaming(owner);
        }
        self.live_wifi_roaming(owner)
    }

    fn choose_wifi_roaming(&mut self, owner: Binding, on: bool) -> bool {
        #[cfg(test)]
        let provider = &mut self.line_status.lab.as_mut().unwrap().wifi;
        #[cfg(not(test))]
        let provider = &mut self.live;
        provider.choose_wifi_roaming(owner, on)
    }

    fn wifi_first(&self, owner: Binding) -> bool {
        #[cfg(test)]
        return (self.line_status.lab.as_ref()).is_some_and(|lab| lab.wifi.wifi_first(owner));
        #[cfg(not(test))]
        self.live.wifi_first(owner)
    }

    fn choose_wifi_first(&mut self, owner: Binding, on: bool) -> bool {
        #[cfg(test)]
        let provider = &mut self.line_status.lab.as_mut().unwrap().wifi;
        #[cfg(not(test))]
        let provider = &mut self.live;
        provider.choose_wifi_first(owner, on)
    }

    #[cfg(test)]
    fn live_wifi_roaming(&self, _: Binding) -> bool {
        false
    }
    #[cfg(not(test))]
    fn live_wifi_roaming(&self, owner: Binding) -> bool {
        self.live.wifi_roaming(owner)
    }

    pub(super) fn wifi_over(&self, slot: Slot) -> Over {
        #[cfg(test)]
        if let Some(lab) = &self.line_status.lab {
            return lab.wifi.over(slot);
        }
        self.live_wifi_over(slot)
    }

    #[cfg(test)]
    fn live_wifi_over(&self, _: Slot) -> Over {
        Over::default()
    }
    #[cfg(not(test))]
    fn live_wifi_over(&self, slot: Slot) -> Over {
        let (voice, registered, call) = self.live.wifi_over(slot);
        let (next_ns, health, strength) = self.live.wifi_more(slot);
        Over {
            voice,
            registered,
            call,
            next_ns,
            health,
            strength,
        }
    }

    fn wifi_clock(&self) -> Result<u64> {
        #[cfg(test)]
        if let Some(lab) = &self.line_status.lab {
            return Ok(lab.wifi.now());
        }
        Ok(a22x_n084_io::clock().map_err(|_| "wifi clock")?.boot_ns)
    }

    /// Tell the readers once when anything changed, also the end of a call.
    pub(super) fn publish_wifi_calling(&mut self) -> Result<()> {
        let now = self.wifi_clock()?;
        for slot in Slot::ALL {
            let over = self.wifi_over(slot);
            let meter = &mut self.wifi_meters[slot as usize];
            meter.feed(now, over.call, over.health, over.strength);
        }
        let next = Slot::ALL.map(|slot| self.wifi_row(slot));
        if self.wifi_told == next {
            return Ok(());
        }
        self.wifi_told = next;
        self.send(signal(ROOT, EXT, "WifiCallingChanged"))
    }
}
