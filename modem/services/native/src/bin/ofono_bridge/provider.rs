//! One versioned, explicitly selected MM authority. A line is usable only
//! while both its physical slot and card generation match that authority.
use super::*;
use model::{Field, Fields, Line};

pub struct Radio {
    epoch: u32,
    pub key: Binding,
    pub view: Line,
    pub release_after_answer: bool,
}
pub type Radios = BTreeMap<Slot, Radio>;

// A single snapshot can withdraw or replace both cards. Validate *all* its
// bindings before changing high-water marks or withdrawing even one child.
// In particular, a valid first slot must never mask a stale second slot.
fn transition(
    old: &Radios,
    fresh: &Radios,
    mut high: [u64; 2],
    mut withdraw: impl FnMut(&Radio, Option<&Radio>) -> Result<()>,
    mut publish: impl FnMut(&Radio, Option<&Radio>) -> Result<()>,
) -> Result<[u64; 2]> {
    for (slot, new) in fresh {
        if *slot != new.key.slot {
            return Err(Fail::Shape);
        }
        if let Some(prior) = old.get(slot) {
            if prior.epoch != new.epoch {
                return Err(Fail::Owner);
            }
            if prior.key == new.key {
                if prior.view.modem != new.view.modem
                    || (prior.view.sim != new.view.sim && !prior.passive_sim_change(new))
                {
                    return Err(Fail::Stale);
                }
                continue;
            }
        }
        // A visible but unconfirmed radio is read-only. Neither it nor a
        // completely absent radio resets a previously granted generation.
        if new.key.generation != 0 {
            let last = &mut high[slot.number() as usize - 1];
            if new.key.generation <= *last {
                return Err(Fail::Stale);
            }
            *last = new.key.generation;
        }
    }
    // Drop both old paths before exposing either replacement. A continuing
    // radio retains its own children unless their interface was withdrawn.
    for (slot, prior) in old {
        withdraw(prior, fresh.get(slot).filter(|r| r.key == prior.key))?;
    }
    for (slot, current) in fresh {
        publish(current, old.get(slot).filter(|r| r.key == current.key))?;
    }
    Ok(high)
}

impl Radio {
    // MM may retain a modem without a SIM object and then link a detected
    // card before Authority1 grants any services. Both views use _g0.
    // Only a change of presence can keep this read-only path. Never accept
    // two different SIM objects as the same binding.
    fn passive_sim_change(&self, next: &Self) -> bool {
        let absent = |radio: &Self| radio.view.sim == "/";
        absent(self) != absent(next)
            && [self, next].into_iter().all(|radio| {
                let fields = &radio.view.properties;
                radio.key.generation == 0
                    && !radio.release_after_answer
                    && !radio.view.registered
                    && fields.len() == 2
                    && fields.contains_key(OF_MODEM)
                    && fields.get(OF_SIM).and_then(|sim| sim.get("Present"))
                        == Some(&Field::Flag(!absent(radio)))
            })
    }

    fn publish(
        &self,
        previous: Option<&Self>,
        mut emit: impl FnMut(Message) -> Result<()>,
    ) -> Result<()> {
        let Some(previous) = previous else {
            return emit(signal("/", MANAGER, "ModemAdded").append2(self.path(), self.props()));
        };
        for (&iface, props) in &self.view.properties {
            if let Some(prior) = previous.view.properties.get(iface) {
                for (&name, field) in props {
                    if prior.get(name) != Some(field) {
                        emit(
                            signal(&self.path(), iface, "PropertyChanged")
                                .append2(name, field.variant()),
                        )?;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn path(&self) -> ObjectPath {
        // A newly connected MM can start its generation counter at one
        // again. A client retaining an old path must rediscover the line.
        format!(
            "{}_m{}_g{}",
            model::path(self.key.slot),
            self.epoch,
            self.key.generation
        )
        .into()
    }
    pub fn props(&self) -> Props {
        self.view
            .map(OF_MODEM)
            .expect("model includes modem properties")
    }
    // MM may still own the same live child while the serving domain
    // changes. This grants no new command or discovery of another call.
    fn show_voice(&self, granted: bool, continuing: bool) -> bool {
        if !granted || self.view.registered {
            return granted;
        }
        let status = self
            .view
            .properties
            .get(OF_NETWORK)
            .and_then(|p| p.get("Status"));
        !gate::Policy::TEST
            && continuing
            && matches!(status, Some(Field::Text(s)) if s == "unknown")
    }
    pub(super) fn end_voice_projection(&mut self) -> Result<Message> {
        let path = self.path();
        let properties = &mut self.view.properties;
        properties.remove(OF_VOICE).ok_or(Fail::Shape)?;
        let interfaces = properties
            .get_mut(OF_MODEM)
            .and_then(|p| p.get_mut("Interfaces"))
            .ok_or(Fail::Shape)?;
        let Field::List(names) = interfaces else {
            return Err(Fail::Shape);
        };
        names.retain(|name| name != OF_VOICE);
        Ok(signal(&path, OF_MODEM, "PropertyChanged").append2("Interfaces", interfaces.variant()))
    }
    fn add(
        &mut self,
        name: &'static str,
        features: Option<&str>,
        properties: Fields,
    ) -> Result<()> {
        let fields = self.view.properties.get_mut(OF_MODEM).ok_or(Fail::Shape)?;
        for (key, value) in [("Interfaces", Some(name)), ("Features", features)] {
            if let Some(item) = value {
                let Some(Field::List(list)) = fields.get_mut(key) else {
                    return Err(Fail::Shape);
                };
                list.push(item.to_owned());
            }
        }
        self.view.properties.insert(name, properties);
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct Grant {
    pub(super) key: Binding,
    pub(super) sim: String,
    pub(super) messaging: bool,
    pub(super) voice: bool,
    pub(super) release_after_answer: bool,
    pub(super) ussd: Option<&'static str>,
    pub(super) emergency: Vec<String>,
    pub(super) sms_in_flight: bool,
    pub(super) sms_uncertain: bool,
}
impl Bridge<'_> {
    pub fn snapshot(&self) -> Result<Radios> {
        let epoch = self
            .peer
            .owner
            .strip_prefix(":1.")
            .and_then(|n| n.parse().ok())
            .ok_or(Fail::Owner)?;
        let mut grants = self.grants()?;
        let lines = model::read(self.bus, &self.peer, gate::Policy::TEST)?;
        if grants != self.grants()? || grants.len() > lines.len() {
            return Err(Fail::Stale);
        }
        let mut result = Radios::new();
        for (slot, view) in lines {
            let Some(grant) = grants.remove(&view.modem) else {
                if gate::Policy::TEST {
                    return Err(Fail::Shape);
                }
                // A present, PIN-locked or unconfirmed card may have
                // standard MM state but no capability to dispatch.
                result.insert(
                    slot,
                    Radio {
                        epoch,
                        key: Binding {
                            slot,
                            generation: 0,
                        },
                        release_after_answer: false,
                        view,
                    },
                );
                continue;
            };
            if grant.key.slot != slot || grant.sim != *view.sim {
                return Err(Fail::Shape);
            }
            let mut radio = Radio {
                epoch,
                key: grant.key,
                release_after_answer: grant.release_after_answer,
                view,
            };
            if radio.show_voice(grant.voice, self.calls.on_line(radio.key)) {
                radio.add(
                    OF_VOICE,
                    None,
                    Fields::from([("EmergencyNumbers", Field::List(grant.emergency))]),
                )?;
            }
            if let Some(state) = grant.ussd.filter(|_| radio.view.registered) {
                radio.add(
                    OF_USSD,
                    Some("ussd"),
                    Fields::from([("State", Field::Text(state.to_owned()))]),
                )?;
            }
            if grant.messaging && radio.view.registered {
                let reports = self.messages.reports(grant.key);
                radio.add(
                    OF_MSG,
                    Some("sms"),
                    Fields::from([("UseDeliveryReports", Field::Flag(reports))]),
                )?;
            }
            result.insert(slot, radio);
        }
        if !grants.is_empty() {
            return Err(Fail::Shape);
        }
        Ok(result)
    }

    /// Validate the observed binding. The owner separately enforces a fresh
    /// generation check at the time of each mutating operation.
    pub fn check(
        &self,
        key: Binding,
        operation: &str,
        child: Option<&ObjectPath>,
    ) -> std::result::Result<ObjectPath, MethodErr> {
        let radio = self.radios.get(&key.slot).ok_or_else(unavailable)?;
        let iface = match operation {
            "voice" | "control" | "release" => OF_VOICE,
            "sms" | "submit" | "sms-confirm" => OF_MSG,
            "ussd" | "ussd-start" | "ussd-respond" | "ussd-cancel" => OF_USSD,
            _ => return Err(unavailable()),
        };
        if key.generation == 0 || radio.key != key || !radio.view.properties.contains_key(iface) {
            return Err(unavailable());
        }
        self.check_authority(radio, operation, child)?;
        Ok(radio.view.modem.clone())
    }
    pub fn refresh(&mut self) -> Result<()> {
        const SETTLE: [u64; 7] = [0, 50, 100, 200, 400, 800, 1200];
        // A SIM can disappear after GetManagedObjects and before Get(Active),
        // or between the two read-only authority snapshots. Discard that
        // entire view and read again while the transition settles. This is
        // limited to discovery on an admitted connection that already owns
        // the name, never Invoke, a client operation, the
        // generation high-water check or a policy failure.
        let mut settle = SETTLE.iter();
        loop {
            // The SIM can also leave after the view was taken and before its
            // calls are listed. That ended the adapter while a SIM moved.
            let result = match self.snapshot() {
                Ok(fresh) => {
                    self.apply(fresh)?;
                    self.reconcile_calls()
                }
                Err(error) => Err(error),
            };
            match result {
                Err(Fail::Read | Fail::Stale) if !gate::Policy::TEST => {
                    self.bus.policy.revalidate()?;
                    self.peer.verify(self.bus).map_err(|_| Fail::Owner)?;
                    let Some(&pause) = settle.next() else {
                        // MM is alive but has no coherent view of its SIMs.
                        // It checks the generation of every request, so the
                        // last view can stay until its next signal.
                        return Ok(());
                    };
                    std::thread::sleep(std::time::Duration::from_millis(pause));
                }
                result => return result,
            }
        }
    }

    /// An object named by a signal can be gone before it is read. Read the
    /// whole view again instead of taking oFono away from the desktop.
    pub fn recover(&mut self, result: Result<()>) -> Result<()> {
        match result {
            Err(Fail::Read | Fail::Stale) if !gate::Policy::TEST => self.refresh(),
            result => result,
        }
    }

    pub fn apply(&mut self, fresh: Radios) -> Result<()> {
        self.high = transition(
            &self.radios,
            &fresh,
            self.high,
            |prior, continuing| {
                let retains =
                    |iface| continuing.is_some_and(|r| r.view.properties.contains_key(iface));
                if !retains(OF_USSD) {
                    self.deferred.withdraw_cancel(self.bus, prior.key)?;
                    self.ussd.withdraw(self.bus, prior.key)?;
                }
                if !retains(OF_VOICE) || continuing.is_some_and(|r| !r.view.registered) {
                    if let Some(reply) = self.voice_work.withdraw(prior.key) {
                        send(self.bus, reply)?;
                    }
                }
                if !retains(OF_VOICE) {
                    self.calls.withdraw(self.bus, prior)?;
                }
                if continuing.is_none()
                    || (prior.view.properties.contains_key(OF_MSG) && !retains(OF_MSG))
                {
                    self.deferred.withdraw_create(self.bus, prior.key)?;
                    for event in self.messages.withdraw(prior, fresh.get(&prior.key.slot)) {
                        send(self.bus, event)?;
                    }
                }
                if continuing.is_none() {
                    send(
                        self.bus,
                        signal("/", MANAGER, "ModemRemoved").append1(prior.path()),
                    )?;
                }
                Ok(())
            },
            |current, previous| current.publish(previous, |event| send(self.bus, event)),
        )?;
        self.radios = fresh;
        Ok(())
    }
}

#[cfg(test)]
#[path = "provider_presence_tests.rs"]
mod presence_tests;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn roster(generations: [Option<u64>; 2]) -> Radios {
        [(Slot::One, 42, 7), (Slot::Two, 17, 9)]
            .into_iter()
            .zip(generations)
            .filter_map(|((slot, modem, sim), generation)| {
                Some((
                    slot,
                    Radio {
                        epoch: 5,
                        key: Binding {
                            slot,
                            generation: generation?,
                        },
                        release_after_answer: true,
                        view: Line {
                            modem: format!("/org/freedesktop/ModemManager1/Modem/{modem}").into(),
                            sim: format!("/org/freedesktop/ModemManager1/SIM/{sim}").into(),
                            registered: true,
                            roaming: false,
                            lte: true,
                            properties: BTreeMap::new(),
                        },
                    },
                ))
            })
            .collect()
    }

    #[test]
    fn stale_second_slot_cannot_partially_replace_or_remove_the_first() {
        let current = roster([Some(4), Some(8)]);
        for first in [Some(5), None] {
            for fault in 0..3 {
                let mut next = roster([first, Some(8)]);
                let second = next.get_mut(&Slot::Two).unwrap();
                let expected = match fault {
                    0 => {
                        second.key.generation = 7;
                        Fail::Stale
                    }
                    1 => {
                        second.view.sim = "/org/freedesktop/ModemManager1/SIM/3".into();
                        Fail::Stale
                    }
                    _ => {
                        second.epoch += 1;
                        Fail::Owner
                    }
                };
                assert_eq!(
                    transition(
                        &current,
                        &next,
                        [4, 8],
                        |_, _| panic!("early withdrawal"),
                        |_, _| panic!("early publication")
                    ),
                    Err(expected)
                );
            }
        }
    }

    #[test]
    fn simultaneous_changes_withdraw_both_old_radios_before_any_publication() {
        use std::cell::RefCell;
        let current = roster([Some(4), Some(8)]);
        for second in [None, Some(9)] {
            let fresh = roster([Some(5), second]);
            let events = RefCell::new(Vec::new());
            let high = transition(
                &current,
                &fresh,
                [4, 8],
                |r, next| {
                    assert!(next.is_none());
                    events
                        .borrow_mut()
                        .push((false, r.key.slot, r.key.generation));
                    Ok(())
                },
                |r, prior| {
                    assert!(prior.is_none());
                    events
                        .borrow_mut()
                        .push((true, r.key.slot, r.key.generation));
                    Ok(())
                },
            )
            .unwrap();
            let mut expected = vec![
                (false, Slot::One, 4),
                (false, Slot::Two, 8),
                (true, Slot::One, 5),
            ];
            if second.is_some() {
                expected.push((true, Slot::Two, 9));
            }
            assert_eq!(events.into_inner(), expected);
            assert_eq!(high, [5, second.unwrap_or(8)]);
        }
    }

    #[test]
    fn failed_withdrawal_of_pending_work_never_publishes_a_replacement() {
        let current = roster([Some(4), Some(8)]);
        for second in [None, Some(9)] {
            let fresh = roster([Some(5), second]);
            let mut withdrawals = 0;
            let result = transition(
                &current,
                &fresh,
                [4, 8],
                |prior, _| {
                    withdrawals += 1;
                    if prior.key.slot == Slot::Two {
                        // The caller must exit on a failed notification.
                        // A pending operation is never replayed on a new SIM.
                        return Err(Fail::Send);
                    }
                    Ok(())
                },
                |_, _| panic!("unresolved child withdrawal"),
            );
            assert_eq!((result, withdrawals), (Err(Fail::Send), 2));
        }
    }

    #[test]
    fn absent_and_unconfirmed_do_not_regrant_before_a_new_generation() {
        let reduce = |old: &Radios, fresh: &Radios, high| {
            transition(old, fresh, high, |_, _| Ok(()), |_, _| Ok(()))
        };
        let both = roster([Some(1), Some(1)]);
        for removed in 0..2 {
            let mut tokens = [Some(1); 2];
            tokens[removed] = None;
            let partial = roster(tokens);
            let high = reduce(&both, &partial, [1, 1]).unwrap();
            assert_eq!(high, [1, 1]);
            tokens[removed] = Some(0);
            let unconfirmed = roster(tokens);
            let high = reduce(&partial, &unconfirmed, high).unwrap();
            assert_eq!(high, [1, 1]);
            assert_eq!(reduce(&unconfirmed, &both, high), Err(Fail::Stale));
            tokens[removed] = Some(2);
            let fresh = roster(tokens);
            assert_eq!(
                reduce(&unconfirmed, &fresh, high).unwrap(),
                tokens.map(Option::unwrap)
            );
        }
    }

    #[test]
    fn preserve_only_existing_authorized_voice_while_registration_is_unknown() {
        let mut radio = Radio {
            epoch: 5,
            key: Binding {
                slot: Slot::Two,
                generation: 3,
            },
            release_after_answer: true,
            view: Line {
                modem: "/org/freedesktop/ModemManager1/Modem/1".into(),
                sim: "/org/freedesktop/ModemManager1/SIM/1".into(),
                registered: false,
                roaming: false,
                lte: false,
                properties: BTreeMap::from([(
                    OF_MODEM,
                    Fields::from([(
                        "Interfaces",
                        Field::List(vec![OF_SIM.into(), OF_NETWORK.into()]),
                    )]),
                )]),
            },
        };
        assert!(!radio.show_voice(true, true));
        for status in ["denied", "unregistered", "unknown"] {
            radio.view.properties.insert(
                OF_NETWORK,
                Fields::from([("Status", Field::Text(status.into()))]),
            );
            assert!(!radio.show_voice(false, true));
            assert!(!radio.show_voice(true, false));
            assert_eq!(
                radio.show_voice(true, true),
                !gate::Policy::TEST && status == "unknown"
            );
        }
        radio.view.registered = true;
        assert!(radio.show_voice(true, false));
        assert!(!radio.show_voice(false, true));
        radio.add(OF_VOICE, None, Fields::new()).unwrap();
        radio.view.registered = false;
        let signal = radio.end_voice_projection().unwrap();
        assert_eq!(signal.member().as_deref(), Some("PropertyChanged"));
        assert_eq!(signal.interface().as_deref(), Some(OF_MODEM));
        assert_eq!(&*signal.path().unwrap(), &*radio.path());
        assert!(!radio.view.properties.contains_key(OF_VOICE));
        let (key, interfaces) = signal.read2::<String, Value>().unwrap();
        assert_eq!(key, "Interfaces");
        assert_eq!(
            interfaces
                .0
                .as_iter()
                .unwrap()
                .map(|name| name.as_str().unwrap())
                .collect::<Vec<_>>(),
            [OF_SIM, OF_NETWORK]
        );
    }
}
