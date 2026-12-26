//! Only bit zero of MM's facility mask is supplied by the SIM2 reader.
//! A PIN prompt is direct evidence. A subsequent READY observation needs
//! its own receipt. Losing the receipt must never restore the old bit.
use super::{failure, publish::Network, Binding, Manager, MethodErr, Radio, Result, Slot};
use crate::source::{Source, Witness};
use a22x_profile_native::Status;
use a22x_sim_settings::start::DisplayDomains;
use a22x_telephony::subscription::LineState;

#[derive(Default)]
pub(super) struct Published {
    measured: Option<(Witness, bool)>,
    pair: Option<Pair>,
    supplement: Option<DisplayDomains>,
}

// A primary replacement can precede the next facility publication. The
// displayed SIM2 bit cannot establish that the same pair is still present.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Pair {
    primary: Binding,
    event: u32,
    secondary: Binding,
}

impl Pair {
    fn observed(secondary: Binding, peer: (Binding, Radio)) -> Option<Self> {
        let (primary, radio) = peer;
        let Witness::Primary(event) = radio.owner else {
            return None;
        };
        (radio.card == Status::Ready && radio.status.unlocked() && radio.unlock == 1).then_some(
            Self {
                primary,
                event,
                secondary,
            },
        )
    }
}

fn ready_for_receipt(radio: Radio) -> bool {
    matches!(radio.owner, Witness::Secondary(_))
        && radio.card == Status::Ready
        && radio.status.unlocked()
        && radio.unlock == 1
}

fn pin_required(radio: Radio) -> bool {
    matches!(radio.owner, Witness::Secondary(_))
        && (radio.card, radio.status, radio.unlock) == (Status::Pin, LineState::Pin, 2)
}

impl Published {
    // Both an unavailable setting and a confirmed disabled setting project
    // to zero. Only the original op=1 receipt can distinguish those states.
    pub(super) fn measured(&self, radio: Radio) -> Option<bool> {
        let (witness, enabled) = self.measured?;
        (ready_for_receipt(radio) && witness == radio.owner).then_some(enabled)
    }

    pub(super) fn mask(&self, radio: Radio) -> u32 {
        u32::from(pin_required(radio) || self.measured(radio) == Some(true))
    }

    fn observe(&mut self, radio: Radio, mask: Option<u32>) -> Option<u32> {
        let prior = self.mask(radio);
        self.pair = None;
        self.measured = match mask {
            Some(bit @ (0 | 1)) if ready_for_receipt(radio) => Some((radio.owner, bit == 1)),
            _ => None,
        };
        let current = self.mask(radio);
        (prior != current).then_some(current)
    }

    pub(super) fn network(&self, radio: Radio, state: i32) -> Network {
        let raw = Network {
            state,
            registration: radio.registration,
            access: radio.access,
        };
        let Some(info) = self.supplement else {
            return raw;
        };
        // A published READY SIM already has Active=true. Do not write to
        // the card object or reinterpret a PIN or a bearer as registration.
        if !info.active
            || self.measured(radio).is_none()
            || radio.status != LineState::Searching
            || radio.registration != 4
            || radio.circuit
            || radio.packet != 0
            || radio.packet_code.is_some()
            || radio.access != 0
            || !matches!(state, 6 | 7)
        {
            return raw;
        }
        Network {
            state: info.modem_state,
            registration: info.registration,
            access: info.access_technologies,
        }
    }

    pub(super) fn invalidate_domains(&mut self) {
        self.supplement = None;
    }

    fn request_radio(
        &self,
        method: &str,
        secondary: Option<(Binding, Radio)>,
        peer: impl FnOnce() -> Option<(Binding, Radio)>,
    ) -> Option<Radio> {
        let (owner, radio) = secondary?;
        if method == "EnablePin" && self.pair? != Pair::observed(owner, peer()?)? {
            return None;
        }
        Some(radio)
    }

    // D18 LocalSlot2.reject and SettingsSlot2.reject state checks. Even
    // matching evidence cannot reach LocalSlot2.submit or a setting write.
    // This profile has only diagnostic reads. No arguments enter this path.
    fn refusal(&self, method: &str, radio: Option<Radio>, radio_on: Option<bool>) -> MethodErr {
        match method {
            "SendPin" if radio_on != Some(true) || !radio.is_some_and(pin_required) => {
                failure("WrongState")
            }
            "EnablePin" if radio_on.is_none() || radio.and_then(|r| self.measured(r)).is_none() => {
                failure("WrongState")
            }
            // A same-card refresh may see radio off before publish_facility
            // withdraws the previous result. D18 passes the mode check, then
            // fails alive(). After withdrawal the preceding guard wins.
            "EnablePin" if radio_on == Some(false) => failure("Failed"),
            _ => failure("Unsupported"),
        }
    }
}

impl Manager<'_> {
    /// Called only after sim_call has checked the existing client, writer
    /// and MM ownership policy. No new read, invocation or reserved serial.
    pub(super) fn secondary_refusal(&self, method: &str) -> MethodErr {
        if !self
            .policy
            .is_some_and(crate::admission::Admission::operational)
        {
            return failure("Unsupported");
        }
        let current = self
            .facility
            .request_radio(method, self.sim_evidence(Slot::Two), || {
                self.sim_evidence(Slot::One)
            });
        let radio_on = self
            .data
            .as_ref()
            .and_then(crate::data::Controller::radio_on);
        self.facility.refusal(method, current, radio_on)
    }

    fn facility_observation(
        &mut self,
        source: &Source,
        radio: Radio,
    ) -> Option<(u32, Option<DisplayDomains>)> {
        let Witness::Secondary(live) = radio.owner else {
            return None;
        };
        let current = source.profile_sample?;
        let owner = self.backend.line(Slot::Two).owner;
        if !self.policy?.operational()
            || source.epoch() != Some(live.card.run_ns)
            || current.key() != live.card
            || !self.sims.published(owner)
            || !self.sims.published(self.backend.line(Slot::One).owner)
        {
            return None;
        }
        let epoch = Self::bus_epoch(self.connection).ok()?.get();
        self.data.as_mut()?.facility(owner, epoch, current)
    }

    pub(super) fn publish_facility(&mut self, source: &Source) -> Result<()> {
        let Some((owner, radio)) = self.sim_evidence(Slot::Two) else {
            self.facility = Published::default();
            return Ok(());
        };
        let observed = self.facility_observation(source, radio);
        self.facility.supplement = observed.and_then(|(_, display)| display);
        // The next publish_batch commits the mask and domain together.
        let mask = self.second_mask(radio, observed.map(|(mask, _)| mask));
        let _ = self.facility.observe(radio, mask);
        self.facility.pair = self
            .facility
            .measured(radio)
            .and_then(|_| Pair::observed(owner, self.sim_evidence(Slot::One)?));
        Ok(())
    }
}

#[cfg(test)]
#[path = "sim_domain_tests.rs"]
mod domain_tests;
#[cfg(test)]
mod tests {
    use super::*;
    use a22x_profile_native::{CardKey, Generation};
    pub(super) fn ready(serial: u64) -> Radio {
        Radio {
            owner: Witness::Secondary(Generation {
                card: CardKey {
                    run_ns: 7,
                    epoch: 2,
                    card_event: 2,
                },
                serial,
            }),
            card: Status::Ready,
            status: LineState::Home,
            unlock: 1,
            registration: 1,
            access: 0,
            packet: 0,
            packet_code: None,
            packet_act: None,
            circuit: false,
            quality: (0, false),
            modem_state: None,
        }
    }

    fn refused(error: MethodErr, name: &str) {
        assert_eq!(
            &**error.errorname(),
            format!("{}.Error.Core.{name}", crate::bus::MM)
        );
        assert_eq!(error.description(), "operation refused");
    }

    #[test]
    fn a_replaced_peer_cannot_supply_a_new_setting_decision_for_an_old_receipt() {
        let primary = Binding {
            slot: Slot::One,
            generation: 7,
        };
        let secondary = Binding {
            slot: Slot::Two,
            generation: 8,
        };
        let peer = Radio {
            owner: Witness::Primary(3),
            ..ready(1)
        };
        let current = ready(4);
        for bit in [0, 1] {
            let mut view = Published::default();
            let _ = view.observe(current, Some(bit));
            view.pair = Pair::observed(secondary, (primary, peer));
            let check = |first, second, on| {
                let radio = view.request_radio("EnablePin", second, || first);
                view.refusal("EnablePin", radio, on)
            };
            let first = Some((primary, peer));
            let second = Some((secondary, current));
            refused(check(first, second, Some(true)), "Unsupported");
            refused(check(first, second, Some(false)), "Failed");
            refused(check(first, second, None), "WrongState");
            for on in [true, false] {
                refused(check(None, second, Some(on)), "WrongState");
                refused(check(first, None, Some(on)), "WrongState");
            }
            for change in 0..8 {
                let (mut a, mut b, mut old, mut next) = (primary, secondary, peer, current);
                match change {
                    0 => a.generation += 1,
                    1 => b.generation += 1,
                    2 => old.owner = Witness::Primary(4),
                    3 => old.owner = current.owner,
                    4 => old.card = Status::Locked,
                    5 => old.unlock = 0,
                    6 => old.status = LineState::Pin,
                    _ => next = ready(5),
                }
                for on in [true, false] {
                    refused(
                        check(Some((a, old)), Some((b, next)), Some(on)),
                        "WrongState",
                    );
                }
                assert_eq!(view.mask(current), bit);
            }
            let _ = view.observe(current, None);
            assert!(view
                .request_radio("EnablePin", second, || panic!())
                .is_none());
            assert_eq!(view.measured(current), None);
        }
    }

    #[test]
    fn disabled_and_unobserved_share_a_mask_but_do_not_share_a_setting_receipt() {
        let current = ready(1);
        for enabled in [false, true] {
            let mut view = Published::default();
            assert_eq!(view.mask(current), 0);
            refused(
                view.refusal("EnablePin", Some(current), Some(true)),
                "WrongState",
            );
            let change = view.observe(current, Some(u32::from(enabled)));
            assert_eq!(change, enabled.then_some(1));
            assert_eq!(view.measured(current), Some(enabled));
            // A known mode cannot grant the missing transport capability.
            refused(
                view.refusal("EnablePin", Some(current), Some(true)),
                "Unsupported",
            );
            refused(
                view.refusal("SendPin", Some(current), Some(true)),
                "WrongState",
            );
            refused(view.refusal("EnablePin", None, Some(true)), "WrongState");
            refused(
                view.refusal("EnablePin", Some(ready(2)), Some(true)),
                "WrongState",
            );
            assert_eq!(view.measured(current), Some(enabled));
            assert_eq!(view.observe(current, None), enabled.then_some(0));
            assert_eq!(view.measured(current), None);
            refused(
                view.refusal("EnablePin", Some(current), Some(true)),
                "WrongState",
            );
            assert_eq!(view.observe(current, Some(2)), None);
            refused(
                view.refusal("EnablePin", Some(current), Some(true)),
                "WrongState",
            );
        }
    }

    #[test]
    fn radio_off_fails_alive_only_between_a_valid_measurement_and_its_withdrawal() {
        let current = ready(1);
        for enabled in [false, true] {
            let mut view = Published::default();
            let _ = view.observe(current, Some(u32::from(enabled)));
            let changed = Radio {
                access: 1 << 14,
                ..current
            };
            refused(view.refusal("EnablePin", Some(changed), None), "WrongState");
            refused(
                view.refusal("EnablePin", Some(ready(2)), Some(false)),
                "WrongState",
            );
            refused(
                view.refusal("EnablePin", Some(changed), Some(false)),
                "Failed",
            );
            assert_eq!(view.measured(changed), Some(enabled));
            assert_eq!(view.observe(changed, None), enabled.then_some(0));
            refused(
                view.refusal("EnablePin", Some(changed), Some(false)),
                "WrongState",
            );
            refused(
                view.refusal("EnablePin", Some(changed), Some(true)),
                "WrongState",
            );
        }
    }

    #[test]
    fn only_a_secondary_pin_prompt_reaches_the_explicitly_unsupported_submit_boundary() {
        let mut view = Published::default();
        let pin = Radio {
            card: Status::Pin,
            status: LineState::Pin,
            unlock: 2,
            ..ready(1)
        };
        let owner = Binding {
            slot: Slot::Two,
            generation: 5,
        };
        assert_eq!(
            view.request_radio("SendPin", Some((owner, pin)), || panic!()),
            Some(pin)
        );
        assert_eq!(view.observe(pin, Some(1)), None);
        assert!(view.measured(pin).is_none());
        refused(
            view.refusal("SendPin", Some(pin), Some(true)),
            "Unsupported",
        );
        refused(
            view.refusal("SendPin", Some(pin), Some(false)),
            "WrongState",
        );
        refused(view.refusal("SendPin", Some(pin), None), "WrongState");
        refused(
            view.refusal("EnablePin", Some(pin), Some(true)),
            "WrongState",
        );
        for other in [
            None,
            Some(Radio {
                owner: Witness::Primary(1),
                ..pin
            }),
            Some(Radio {
                card: Status::Locked,
                ..pin
            }),
            Some(Radio {
                status: LineState::Puk,
                ..pin
            }),
            Some(Radio { unlock: 0, ..pin }),
            Some(ready(2)),
        ] {
            refused(view.refusal("SendPin", other, Some(true)), "WrongState");
            refused(view.refusal("EnablePin", other, Some(true)), "WrongState");
            refused(view.refusal("SendPuk", other, Some(true)), "Unsupported");
        }
        assert_eq!(view.mask(pin), 1);
        assert_eq!(view.mask(ready(2)), 0);
    }

    #[test]
    fn only_a_current_positive_receipt_emits_once_and_a_zero_wins() {
        let mut locks = Published::default();
        let radio = ready(1);
        assert_eq!(locks.observe(radio, None), None);
        assert_eq!(locks.observe(radio, Some(1)), Some(1));
        assert_eq!(locks.observe(radio, Some(1)), None);
        assert_eq!(locks.mask(ready(2)), 0);
        assert_eq!(locks.observe(radio, Some(0)), Some(0));
        assert_eq!(locks.observe(radio, None), None);
        assert_eq!(locks.observe(radio, Some(1)), Some(1));
        assert_eq!(locks.observe(radio, None), Some(0));
        assert_eq!(locks.observe(radio, Some(2)), None);
    }

    #[test]
    fn unrelated_lock_errors_and_a_different_slot_never_imply_a_facility() {
        let mut locks = Published::default();
        let pin = Radio {
            card: Status::Pin,
            status: LineState::Pin,
            unlock: 2,
            ..ready(1)
        };
        assert_eq!(locks.mask(pin), 1);
        assert_eq!(locks.observe(pin, None), None);
        assert_eq!(locks.mask(ready(1)), 0);
        assert_eq!(
            locks.mask(Radio {
                card: Status::Locked,
                ..pin
            }),
            0
        );
        assert_eq!(
            locks.mask(Radio {
                owner: Witness::Primary(1),
                ..pin
            }),
            0
        );
        assert_eq!(locks.mask(Radio { unlock: 0, ..pin }), 0);
    }
}
