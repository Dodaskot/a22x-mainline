//! Public labels for one MM binding. No data policy or registration decision
//! may depend on the displayed name.
use a22x_ims_live_ports::DialPlan;
use a22x_telephony::subscription::{Binding, LineState};

#[derive(Default, PartialEq, Eq)]
pub(super) struct Label {
    pub(super) code: String,
    pub(super) name: String,
}

impl Label {
    fn resolve(plan: &DialPlan, code: Option<&str>, preferred: Option<&str>) -> Self {
        let Some(code) = code else {
            return Self::default();
        };
        let name = plan.operator(code);
        if name.is_empty() {
            return Self::default();
        }
        let name = preferred
            .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
            .unwrap_or(name);
        Self {
            code: code.into(),
            name: name.into(),
        }
    }

    /// Missing fields are unchanged. Some("") actively clears a stale value.
    pub(super) fn changes(&self, old: &Self) -> (Option<&str>, Option<&str>) {
        (
            (old.code != self.code).then_some(self.code.as_str()),
            (old.name != self.name).then_some(self.name.as_str()),
        )
    }
}

/// The service can resume with the same physical binding but a different
/// authority epoch. Keep only the public registration fields needed for
/// display, never the underlying card witness or the source record.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Observation {
    pub(super) owner: Binding,
    pub(super) epoch: u64,
    pub(super) state: LineState,
    pub(super) registration: u32,
    pub(super) access: u32,
    pub(super) packet: u32,
    pub(super) packet_code: Option<i32>,
    pub(super) circuit: bool,
}

impl Observation {
    fn active(self) -> bool {
        self.owner.generation != 0 && self.epoch != 0 && self.state.unlocked()
    }

    pub(super) fn registered(self) -> bool {
        matches!(
            (self.state, self.registration),
            (LineState::Home, 1) | (LineState::Roaming, 5)
        )
    }
}

#[derive(Default)]
pub(super) struct Labels {
    observed: Option<Observation>,
    pub(super) sim: Label,
    pub(super) network: Label,
    /// The country code of the network in which the line is registered.
    pub(super) country: Option<u16>,
}

#[derive(Clone, Copy)]
pub(super) struct ServingCode<'a> {
    pub(super) observation: Observation,
    pub(super) code: &'a str,
    pub(super) preferred: Option<&'a str>,
}

impl Labels {
    pub(super) fn new(
        plan: &DialPlan,
        observed: Observation,
        home: Option<&str>,
        serving: Option<ServingCode<'_>>,
    ) -> Self {
        if !observed.active() {
            return Self::default();
        }
        let current = serving.filter(|s| s.observation == observed && observed.registered());
        let at_home = (observed.state, observed.registration) == (LineState::Home, 1);
        let country = current
            .map(|s| s.code)
            .or(home.filter(|_| at_home))
            .and_then(|code| code.get(..3)?.parse().ok());
        let network = match current {
            Some(s) => Label::resolve(plan, Some(s.code), s.preferred),
            // Registered at home: the network is the home network of this
            // very binding. SIM2 has no other source of the serving code.
            None if at_home => Label::resolve(plan, home, None),
            None => Label::default(),
        };
        Self {
            observed: Some(observed),
            sim: Label::resolve(plan, home, None),
            network,
            country,
        }
    }

    pub(super) fn belongs_to(&self, owner: Binding) -> bool {
        self.observed.is_some_and(|s| s.owner == owner)
    }

    pub(super) fn sim(&self, current: Observation) -> Option<&Label> {
        let last = self.observed?;
        (current.active() && last.owner == current.owner && last.epoch == current.epoch)
            .then_some(&self.sim)
    }

    pub(super) fn network(&self, current: Observation) -> Option<&Label> {
        (self.observed == Some(current)).then_some(&self.network)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a22x_telephony::subscription::Slot;
    use LineState::*;

    const ONE: Binding = Binding {
        slot: Slot::One,
        generation: 1,
    };
    const TWO: Binding = Binding {
        slot: Slot::Two,
        generation: 1,
    };
    const NEXT: Binding = Binding {
        slot: Slot::Two,
        generation: 2,
    };

    fn plan() -> DialPlan {
        DialPlan::from_xml(
            Some(
                br#"<serviceproviders>
            <provider><name>Alpha</name><network-id mcc="001" mnc="01"/></provider>
            <provider><name>Beta</name><network-id mcc="001" mnc="002"/></provider>
            <provider><name>Guest</name><network-id mcc="001" mnc="03"/></provider>
        </serviceproviders>"#,
            ),
            None,
        )
    }

    fn event(owner: Binding, state: LineState, registration: u32) -> Observation {
        Observation {
            owner,
            epoch: owner.generation,
            state,
            registration,
            access: 1 << 14,
            packet: 2,
            packet_code: Some(if state == Roaming { 6 } else { 2 }),
            circuit: false,
        }
    }

    fn sample(observation: Observation) -> ServingCode<'static> {
        ServingCode {
            observation,
            code: "00103",
            preferred: None,
        }
    }

    #[test]
    fn separate_home_and_serving_for_each_generation_and_lane() {
        let p = plan();
        let one = event(ONE, Home, 1);
        let two = event(TWO, Roaming, 5);
        let next = event(NEXT, Roaming, 5);
        let a = Labels::new(&p, one, Some("00101"), None);
        let b = Labels::new(&p, two, Some("001002"), Some(sample(two)));
        assert_eq!(a.sim(one).unwrap().name, "Alpha");
        // Registered at home without a serving code: the home network.
        assert_eq!(a.network(one).unwrap().code, "00101");
        assert_eq!(a.network(one).unwrap().name, "Alpha");
        assert_eq!(b.sim(two).unwrap().name, "Beta");
        assert_eq!(b.network(two).unwrap().name, "Guest");
        assert_eq!(b.network(two).unwrap().code, "00103");
        assert!(b.sim(one).is_none());
        assert!(b.sim(next).is_none());
        assert!(b.network(event(TWO, Home, 1)).is_none());
        assert!(b.network(next).is_none());
        assert!(b.belongs_to(TWO) && !b.belongs_to(NEXT));
        for owner in [ONE, NEXT] {
            let mismatch = Labels::new(
                &p,
                two,
                Some("001002"),
                Some(sample(event(owner, Roaming, 5))),
            );
            assert_eq!(mismatch.network.changes(&b.network), (Some(""), Some("")));
            assert_eq!(mismatch.sim.changes(&b.sim), (None, None));
        }
    }

    #[test]
    fn profile_change_clear_and_roaming_do_not_leak_a_previous_network() {
        let p = plan();
        let old = Labels::new(
            &p,
            event(TWO, Home, 1),
            Some("00101"),
            Some(ServingCode {
                code: "00101",
                ..sample(event(TWO, Home, 1))
            }),
        );
        let new = Labels::new(&p, event(TWO, Roaming, 5), Some("001002"), None);
        // The country is that of the network, never that of the card.
        assert_eq!((old.country, new.country), (Some(1), None));
        let abroad = event(ONE, Roaming, 5);
        let serving = ServingCode {
            code: "25501",
            ..sample(abroad)
        };
        let abroad = Labels::new(&p, abroad, Some("00101"), Some(serving));
        assert_eq!(abroad.country, Some(255));
        assert_eq!(new.sim.changes(&old.sim), (Some("001002"), Some("Beta")));
        assert_eq!(new.network.changes(&old.network), (Some(""), Some("")));
        let gone = Labels::new(
            &p,
            event(TWO, Searching, 2),
            None,
            Some(sample(event(TWO, Searching, 2))),
        );
        assert_eq!(gone.sim.changes(&new.sim), (Some(""), Some("")));
        assert_eq!(gone.network.changes(&new.network), (None, None));
        let searching = Labels::new(
            &p,
            event(ONE, Searching, 2),
            Some("00101"),
            Some(sample(event(ONE, Searching, 2))),
        );
        assert_eq!(searching.sim.name, "Alpha");
        assert!(searching.network.name.is_empty());
        for state in [Absent, Offline, Pin, Puk] {
            let current = event(ONE, state, 1);
            let invalid = Labels::new(&p, current, Some("00101"), Some(sample(current)));
            assert!(invalid.sim(current).is_none() && invalid.network(current).is_none());
        }
    }

    #[test]
    fn preferred_label_is_network_only_and_needs_an_exact_code() {
        let p = plan();
        let observed = ServingCode {
            preferred: Some("Public"),
            ..sample(event(ONE, Roaming, 5))
        };
        let before = Labels::new(&p, observed.observation, Some("00101"), Some(observed));
        assert_eq!(before.network.name, "Public");
        assert_eq!(before.sim.name, "Alpha");
        let later = Labels::new(
            &p,
            observed.observation,
            Some("00101"),
            Some(sample(observed.observation)),
        );
        assert_eq!(
            later.network.changes(&before.network),
            (None, Some("Guest"))
        );
        let bad = Labels::new(
            &p,
            observed.observation,
            None,
            Some(ServingCode {
                code: "invalid",
                ..observed
            }),
        );
        assert!(bad.network.name.is_empty());
        let unknown = Labels::new(
            &p,
            event(ONE, Home, 1),
            Some("00199"),
            Some(ServingCode {
                preferred: Some("x\n"),
                ..sample(event(ONE, Home, 1))
            }),
        );
        assert_eq!(unknown.sim.name, "00199");
        assert_eq!(unknown.network.name, "Guest");
        let mismatch = event(ONE, Home, 5);
        let unlocked = Labels::new(&p, mismatch, Some("00101"), Some(sample(mismatch)));
        assert!(unlocked.network.name.is_empty());
        // Neither roaming nor searching borrows the home network.
        for (state, registration) in [(Roaming, 5), (Searching, 2), (Home, 2)] {
            let now = event(TWO, state, registration);
            let none = Labels::new(&p, now, Some("001002"), None);
            assert!(none.network.code.is_empty() && none.network.name.is_empty());
        }
    }

    #[test]
    fn a_resumed_radio_needs_its_own_confirmation_even_for_the_same_sim() {
        let plan = plan();
        let original = event(TWO, Roaming, 5);
        let observed = sample(original);
        let live = Labels::new(&plan, original, Some("001002"), Some(observed));
        let resumed = Observation {
            epoch: 3,
            ..original
        };
        assert!(live.sim(resumed).is_none());
        assert!(live.network(resumed).is_none());
        for current in [
            resumed,
            Observation {
                access: 8,
                ..original
            },
            Observation {
                packet: 1,
                ..original
            },
            Observation {
                packet_code: None,
                ..original
            },
            Observation {
                circuit: true,
                ..original
            },
        ] {
            assert!(live.network(current).is_none());
            let stale = Labels::new(&plan, current, Some("001002"), Some(observed));
            assert_eq!(stale.sim(current).unwrap().name, "Beta");
            assert_eq!(stale.network.changes(&live.network), (Some(""), Some("")));
            let fresh = Labels::new(&plan, current, Some("001002"), Some(sample(current)));
            assert_eq!(fresh.network(current).unwrap().name, "Guest");
        }
        let withdrawn = Observation {
            epoch: 0,
            ..original
        };
        let hidden = Labels::new(&plan, withdrawn, Some("001002"), Some(sample(withdrawn)));
        assert!(hidden.sim(withdrawn).is_none());
        assert!(hidden.network(withdrawn).is_none());
    }

    #[test]
    fn only_a_complete_public_code_can_supply_a_serving_name() {
        let plan = plan();
        for owner in [ONE, TWO] {
            let now = event(owner, Home, 1);
            let lookup = |code| {
                Labels::new(
                    &plan,
                    now,
                    Some("00101"),
                    Some(ServingCode {
                        code,
                        preferred: Some("Public"),
                        ..sample(now)
                    }),
                )
            };
            for bad in [
                "",
                "0010",
                "0010100",
                "00101x",
                " 00101",
                "00101\n",
                "00101\0",
                "٠٠١٠١",
            ] {
                let denied = lookup(bad);
                assert!(denied.network.code.is_empty() && denied.network.name.is_empty());
                assert_eq!(denied.sim.name, "Alpha");
            }
            for valid in ["00101", "001001"] {
                let accepted = lookup(valid);
                assert_eq!(accepted.network.name, "Public");
                assert_eq!(accepted.network.code, valid);
            }
            // Without a serving code a home registration shows the home
            // network under its indexed name, not the preferred label.
            let unavailable = Labels::new(&plan, now, Some("00101"), None);
            assert_eq!(
                unavailable.network.changes(&lookup("00101").network),
                (None, Some("Alpha"))
            );
            assert_eq!(unavailable.sim.name, "Alpha");
        }
    }
}
