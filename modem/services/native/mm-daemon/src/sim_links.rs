//! The D-Bus service has one dynamic dispatcher. Registering a SIM here
//! installs the local path used by discover(). A bus or worker notification
//! is never used as evidence that the path is available.
use super::publish::Departure;
use crate::{
    bus::{
        device, modem, properties, signal, sim as sim_path, value, Interfaces, Managed, ObjectPath,
        Props, MODEM, OM, PROPS, REG, ROOT, SIM,
    },
    source::{presence::Tray, Radio, Witness},
};
use a22x_mm_sim_state::{self as sim, Binding, Clocks, Error, Line, Outcome, Publication};
use sim::{LineState, Slot, Status};
type Result<T> = std::result::Result<T, Error>;

pub(super) struct Links {
    state: sim::State,
    epoch: u32,
    run_ns: u64,
    paths: [Option<Binding>; 2],
    prior_tray: Option<Tray>,
    tray: Option<Tray>,
    keep_bearer: bool,
}

impl Links {
    pub(super) fn new(epoch: u32, run_ns: u64) -> Result<Self> {
        if epoch == 0 || run_ns == 0 || run_ns == u64::MAX {
            return Err(Error::InvalidArgs);
        }
        let mut state = sim::State::default();
        let _ = state.set_present(true, None)?;
        Ok(Self {
            state,
            epoch,
            run_ns,
            paths: [None; 2],
            prior_tray: None,
            tray: None,
            keep_bearer: false,
        })
    }

    pub(super) fn published(&self, owner: Binding) -> bool {
        self.paths[owner.slot as usize] == Some(owner)
            && self
                .state
                .line(owner.slot)
                .is_some_and(|s| s.owner == owner && s.sim_exposed)
    }

    /// A tray report is scoped to one complete sample. Losing a report is
    /// itself a display change even when both sets of live Lines are empty.
    pub(super) fn primary_display(
        &mut self,
        next: Option<Tray>,
        primary: Option<Radio>,
        had_bearer: bool,
    ) -> Result<bool> {
        self.prior_tray = self.tray.take();
        let keep = next.is_some() && (self.keep_bearer || had_bearer);
        self.keep_bearer = false;
        if next.is_some_and(|t| t.run() != self.run_ns || primary.is_some()) {
            return Err(Error::Stale);
        }
        self.tray = next;
        self.keep_bearer = keep;
        Ok(self.prior_tray.map(Tray::status) != next.map(Tray::status))
    }

    pub(super) fn tray(&self) -> Option<Tray> {
        self.tray
    }

    pub(super) fn modem_only(&self) -> bool {
        self.tray.is_some()
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn same_tray(&self, next: Option<Tray>) -> bool {
        self.tray == next
    }

    /// See `help_line`: a slot without a card is opened for a call.
    pub(super) fn open_empty(&mut self, slot: Slot) -> Result<Binding> {
        self.state.open_empty(slot)
    }

    pub(super) fn update(&mut self, line: Line, radio: Option<Radio>) -> Result<()> {
        let clock = a22x_n084_io::clock()?;
        self.commit(
            line,
            radio,
            Clocks {
                boottime_ns: clock.boot_ns,
                monotonic_ns: clock.monotonic_ns,
            },
        )
    }

    fn commit(&mut self, line: Line, radio: Option<Radio>, now: Clocks) -> Result<()> {
        let owner = line.owner;
        let slot = owner.slot;
        let before = self.state.line(slot);
        let entry = &mut self.paths[slot as usize];
        if *entry != before.filter(|v| v.sim_exposed).map(|v| v.owner) {
            return Err(Error::Stale);
        }
        let Some(r) = radio else {
            let previous = before.ok_or(Error::Stale)?;
            if line.state != LineState::Absent
                || previous.owner.generation.checked_add(1) != Some(owner.generation)
            {
                return Err(Error::Stale);
            }
            let withdrawal = self.state.interrupt(previous.owner)?;
            if withdrawal.line != Some(line) || withdrawal.unexport_sim != *entry {
                return Err(Error::Stale);
            }
            *entry = None;
            return Ok(());
        };
        let witness = match r.owner {
            Witness::Primary(event) => sim::Witness::Primary(event),
            Witness::Secondary(generation) => sim::Witness::Secondary(generation),
        };
        if witness.slot() != slot || r.status != line.state {
            return Err(Error::Stale);
        }
        let observation = sim::Input {
            run_ns: self.run_ns,
            witness,
            status: r.card,
            radio: sim::Radio {
                status: r.status,
                unlock: r.unlock,
                registration: r.registration,
                access: r.access,
                packet: r.packet,
                circuit: r.circuit,
                quality: r.quality,
                modem_state: r.modem_state,
            },
            // A visible SIM object by itself grants no service permissions.
            ready: sim::Readiness::default(),
        };
        let change = self
            .state
            .observe_line_at(self.epoch, now, observation, line)?;
        if change.line != Some(line) || change.unexport_sim.is_some() {
            return Err(Error::Stale);
        }
        if let Some(ticket) = change.export_ticket {
            if ticket.owner() != owner || change.export_sim != Some(owner) {
                return Err(Error::Stale);
            }
            let actual = entry.map_or(Publication::Vacant(slot), Publication::Published);
            let result = self.state.publish_sim(ticket, actual, || {
                *entry = Some(owner);
                Outcome::Confirmed
            })?;
            if !result
                .new
                .is_some_and(|v| v.sim_exposed && v.owner == owner)
            {
                return Err(Error::Aborted);
            }
        } else if let Some(retired) = change.need_withdraw {
            // When the path remains registered across a direct replacement,
            // move it only from the exact previous owner of that same slot.
            if *entry != Some(retired) || !change.new.is_some_and(|v| v.sim_exposed) {
                return Err(Error::Stale);
            }
            *entry = Some(owner);
        }
        if !self.published(owner) {
            return Err(Error::Aborted);
        }
        Ok(())
    }
}

// The path here is a read-only projection of an independently confirmed
// tray report. It never creates a backend line, authority or profile.
fn display(tray: Tray) -> Interfaces {
    let report = Radio {
        owner: Witness::Primary(tray.event()),
        card: tray.status(),
        status: LineState::Absent,
        unlock: 0,
        registration: 4,
        access: 0,
        packet: 0,
        packet_code: None,
        packet_act: None,
        circuit: false,
        quality: (0, false),
        modem_state: Some(-1), // MM_MODEM_STATE_FAILED
    };
    let mut out = device(Slot::One, report);
    if let Some(fields) = out.get_mut(MODEM) {
        // MM_MODEM_STATE_FAILED_REASON_SIM_MISSING / SIM_ERROR.
        let reason = if tray.status() == Status::Absent {
            2u32
        } else {
            3u32
        };
        fields.extend(properties! {
            "Sim"=>ObjectPath::from("/"), "SimSlots"=>crate::bus::sim_slots(Slot::One, false),
            "StateFailedReason"=>reason
        });
    }
    out
}

fn changed(path: &str, interface: &str, fields: Props) -> dbus::Message {
    signal(path, PROPS, "PropertiesChanged").append3(interface, fields, Vec::<String>::new())
}

fn clear_card(slot: Slot, linked: bool) -> dbus::Message {
    changed(
        &sim_path(slot),
        SIM,
        properties! {
            "Active"=>linked,"Imsi"=>String::new(),"OperatorIdentifier"=>String::new(),
            "OperatorName"=>String::new(),"Gid1"=>Vec::<u8>::new(),"Gid2"=>Vec::<u8>::new()
        },
    )
}

fn unlink(slot: Slot) -> dbus::Message {
    changed(
        &modem(slot),
        MODEM,
        properties! {"Sim"=>ObjectPath::from("/"),"SimSlots"=>crate::bus::sim_slots(slot, false)},
    )
}

fn state(fields: &Interfaces) -> Option<i32> {
    fields.get(MODEM)?.get("State")?.0.as_i64()?.try_into().ok()
}

// Keep a stationary modem path. Retire only child interfaces that really
// disappeared. Publish the entire new link and clear old radio values in
// one PropertiesChanged per shared interface. No old value is forwarded.
fn transition(before: Option<Departure>, after: Option<Interfaces>) -> Vec<dbus::Message> {
    let path = modem(Slot::One);
    let mut messages = Vec::new();
    let (old, mut new) = match (before, after) {
        (None, None) => return messages,
        (None, Some(fields)) => {
            messages.push(signal(ROOT, OM, "InterfacesAdded").append2(path, fields));
            return messages;
        }
        (Some(old), None) => {
            messages.push(signal(ROOT, OM, "InterfacesRemoved").append2(path, old.names));
            return messages;
        }
        (Some(old), Some(new)) => (old, new),
    };
    let old_state = old.state;
    let new_state = state(&new);
    let removed = old
        .names
        .iter()
        .filter(|name| !new.contains_key(*name))
        .cloned()
        .collect::<Vec<_>>();
    for interface in [MODEM, REG] {
        if let Some(fields) = new.remove(interface) {
            messages.push(changed(&path, interface, fields));
        }
    }
    if !removed.is_empty() {
        messages.push(signal(ROOT, OM, "InterfacesRemoved").append2(path.clone(), removed));
    }
    new.retain(|name, _| !old.names.contains(name));
    if !new.is_empty() {
        messages.push(signal(ROOT, OM, "InterfacesAdded").append2(path.clone(), new));
    }
    if let (Some(a), Some(b)) = (old_state, new_state) {
        if a != b {
            messages.push(signal(&path, MODEM, "StateChanged").append3(a, b, 0u32));
        }
    }
    messages
}

impl super::Manager<'_> {
    pub(super) fn add_tray_modem(&self, out: &mut Managed) {
        if let Some(tray) = self.sims.tray {
            out.insert(modem(Slot::One), display(tray));
        }
    }

    pub(super) fn detached_bearer(&self, slot: Slot) -> Option<crate::bearers::View> {
        if slot != Slot::One || !self.sims.keep_bearer || self.data.is_none() {
            return None;
        }
        let line = self.backend.line(slot);
        (line.state == LineState::Absent).then_some(crate::bearers::View {
            owner: line.owner,
            config: Default::default(),
            state: -1,
        })
    }

    pub(super) fn tray_object(&self, path: &str) -> Option<Interfaces> {
        let tray = self.sims.tray?;
        if path == &*modem(Slot::One) {
            return Some(display(tray));
        }
        self.detached_bearer(Slot::One)
            .filter(|v| path == &*v.path())
            .map(|v| v.discover())
    }

    pub(super) fn announce_sim_transition(
        &self,
        slot: Slot,
        old: Option<Radio>,
        new: Option<Radio>,
        replaced: bool,
        departing: &mut Option<Departure>,
    ) -> crate::Result<bool> {
        // The new object is already discoverable when the link is announced.
        // On removal, send the old SIM's final blank values before unlinking it.
        if replaced && old.is_some() {
            self.send(clear_card(slot, new.is_some()))?;
        }
        if slot == Slot::One && (self.sims.prior_tray.is_some() || self.sims.tray.is_some()) {
            if new.is_some() {
                self.send(changed(&sim_path(slot), SIM, properties! {"Active"=>true}))?;
            }
            let before = self
                .sims
                .prior_tray
                .map(|tray| Departure::capture(display(tray)))
                .or_else(|| departing.take());
            let after = self
                .sims
                .tray
                .map(display)
                .or_else(|| new.map(|r| self.project(slot, r)));
            for message in transition(before, after) {
                self.send(message)?;
            }
            return Ok(true);
        }
        if old.is_some() && new.is_none() {
            self.send(unlink(slot))?;
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const NOW: Clocks = Clocks {
        boottime_ns: 100,
        monotonic_ns: 90,
    };
    fn line(slot: Slot, generation: u64, state: LineState) -> Line {
        Line {
            owner: Binding { slot, generation },
            state,
        }
    }
    fn radio(slot: Slot, event: u32, card: Status) -> Radio {
        let (status, unlock) = match card {
            Status::Ready => (LineState::Home, 1),
            Status::Pin => (LineState::Pin, 2),
            Status::Puk => (LineState::Puk, 4),
            _ => panic!(),
        };
        let owner = match slot {
            Slot::One => Witness::Primary(event),
            Slot::Two => Witness::Secondary(sim::Generation {
                serial: u64::from(event),
                card: sim::CardKey {
                    run_ns: 50,
                    epoch: 1,
                    card_event: u64::from(event),
                },
            }),
        };
        Radio {
            owner,
            status,
            card,
            unlock,
            registration: 4,
            access: 0,
            packet: 0,
            packet_code: None,
            packet_act: None,
            circuit: false,
            quality: (0, false),
            modem_state: None,
        }
    }

    #[test]
    fn exhausted_primary_witness_cannot_take_a_path_from_the_current_owner() {
        let mut links = Links::new(1, 50).unwrap();
        let current = line(Slot::One, 1, LineState::Home);
        links
            .commit(current, Some(radio(Slot::One, 2, Status::Ready)), NOW)
            .unwrap();
        for card in [Status::Ready, Status::Pin] {
            let replacement = radio(Slot::One, u32::MAX, card);
            assert_eq!(
                links.commit(
                    line(Slot::One, 2, replacement.status),
                    Some(replacement),
                    NOW
                ),
                Err(Error::Stale)
            );
            assert!(links.published(current.owner));
        }
    }

    #[test]
    fn rejected_generation_does_not_consume_a_replacement_or_withdrawal() {
        for slot in Slot::ALL {
            let mut l = Links::new(1, 50).unwrap();
            let first = line(slot, 1, LineState::Home);
            l.commit(first, Some(radio(slot, 2, Status::Ready)), NOW)
                .unwrap();
            let next = Some(radio(slot, 3, Status::Pin));
            assert!(l.commit(line(slot, 3, LineState::Pin), next, NOW).is_err());
            assert!(l.published(first.owner));
            let second = line(slot, 2, LineState::Pin);
            l.commit(second, next, NOW).unwrap();
            assert!(l
                .commit(line(slot, 4, LineState::Absent), None, NOW)
                .is_err());
            assert!(l.published(second.owner));
            l.commit(line(slot, 3, LineState::Absent), None, NOW)
                .unwrap();
            assert!(!l.published(second.owner));
        }
    }

    fn tray(error: bool) -> Tray {
        let data="SIM1 CARD_NOT_PRESENT events=3 latest=CARD_NOT_PRESENT query=NOT_SENT\nSIM2 NO_REPORT events=0 latest=NO_REPORT query=NOT_SENT\n";
        let row = if error {
            data.replace("CARD_NOT_PRESENT", "CARD_ERROR")
        } else {
            data.to_owned()
        };
        crate::source::presence::report(50, [Some(row.as_bytes()); 2]).unwrap()
    }

    #[test]
    fn a_torn_following_sample_withdraws_both_kinds_of_modem_only_display() {
        for status in [tray(false), tray(true)] {
            let mut l = Links::new(1, 50).unwrap();
            assert!(l.primary_display(Some(status), None, true).unwrap());
            assert!(l.modem_only() && l.keep_bearer);
            assert!(!l.primary_display(Some(status), None, false).unwrap());
            assert!(l.keep_bearer);
            assert!(l.primary_display(None, None, false).unwrap());
            assert!(!l.modem_only() && !l.keep_bearer);
            assert!(!l.primary_display(None, None, false).unwrap());
            assert!(l.primary_display(Some(status), None, false).unwrap());
            assert!(!l.keep_bearer);
            assert!(l
                .primary_display(Some(status), Some(radio(Slot::One, 4, Status::Ready)), true)
                .is_err());
            assert!(!l.modem_only() && !l.keep_bearer);
            let mut other = Links::new(1, 52).unwrap();
            assert!(other.primary_display(Some(status), None, false).is_err());
        }
    }

    fn fields(msg: &dbus::Message, path: &str, interface: &str) -> Props {
        assert_eq!(msg.path().as_deref(), Some(path));
        assert_eq!(msg.member().as_deref(), Some("PropertiesChanged"));
        let (name, props, invalid) = msg.read3::<String, Props, Vec<String>>().unwrap();
        assert_eq!(name, interface);
        assert!(invalid.is_empty());
        props
    }

    #[test]
    fn tray_withdrawal_uses_last_advertised_data_state_and_exact_service_names() {
        use crate::bus::{ObjectPath, CELL, MESSAGING, USSD, VOICE};
        let slot = Slot::One;
        let path = modem(slot);
        let mut active = device(slot, radio(slot, 2, Status::Ready));
        // The data view was CONNECTED. The undecorated radio only says
        // REGISTERED, and the bearer is already gone after interrupt().
        active
            .get_mut(MODEM)
            .unwrap()
            .insert("State".into(), value(11i32));
        let mut extras = [VOICE, MESSAGING, USSD, CELL];
        extras.sort_unstable();
        for interface in extras {
            active.insert(interface.into(), Props::new());
        }
        let gone = transition(Some(Departure::capture(active)), Some(display(tray(false))));
        assert_eq!(gone.len(), 4);
        assert_eq!(fields(&gone[0], &path, MODEM)["State"].0.as_i64(), Some(-1));
        assert_eq!(
            fields(&gone[1], &path, REG)["OperatorCode"].0.as_str(),
            Some("")
        );
        assert_eq!(gone[2].member().as_deref(), Some("InterfacesRemoved"));
        let (retired, names) = gone[2].read2::<ObjectPath, Vec<String>>().unwrap();
        assert_eq!(retired, path);
        assert_eq!(names, extras);
        assert_eq!(gone[3].path().as_deref(), Some(&*path));
        assert_eq!(gone[3].member().as_deref(), Some("StateChanged"));
        assert_eq!(gone[3].read3::<i32, i32, u32>().unwrap(), (11, -1, 0));
    }

    #[test]
    fn primary_tray_keeps_only_the_modem_and_removes_all_old_identity_fields() {
        let slot = Slot::One;
        let present = || device(slot, radio(slot, 2, Status::Ready));
        for (error, reason) in [(false, 2), (true, 3)] {
            let none = || display(tray(error));
            let m = transition(Some(Departure::capture(present())), Some(none()));
            let modem_fields = fields(&m[0], &modem(slot), MODEM);
            assert_eq!(modem_fields["Sim"].0.as_str(), Some("/"));
            assert_eq!(modem_fields["StateFailedReason"].0.as_u64(), Some(reason));
            assert_eq!(modem_fields["State"].0.as_i64(), Some(-1));
            assert_eq!(modem_fields["AccessTechnologies"].0.as_u64(), Some(0));
            let reg = fields(&m[1], &modem(slot), REG);
            assert_eq!(reg["OperatorCode"].0.as_str(), Some(""));
            assert_eq!(reg["OperatorName"].0.as_str(), Some(""));
            assert_eq!(m[2].member().as_deref(), Some("StateChanged"));
            assert_eq!(m.len(), 3);
            let restore = transition(Some(Departure::capture(none())), Some(present()));
            assert_eq!(
                fields(&restore[0], &modem(slot), MODEM)["Sim"].0.as_str(),
                Some(&*sim_path(slot))
            );
            let lost = transition(Some(Departure::capture(none())), None);
            assert_eq!(lost.len(), 1);
            assert_eq!(lost[0].member().as_deref(), Some("InterfacesRemoved"));
        }
        for s in Slot::ALL {
            let blank = fields(&clear_card(s, false), &sim_path(s), SIM);
            assert_eq!(blank["Active"].0.as_i64(), Some(0));
            for name in ["Imsi", "OperatorIdentifier", "OperatorName"] {
                assert_eq!(blank[name].0.as_str(), Some(""));
            }
            let unlinked = fields(&unlink(s), &modem(s), MODEM);
            assert_eq!(unlinked["Sim"].0.as_str(), Some("/"));
            // Both holders stay listed, now empty, so the slot numbers keep
            // their meaning for a client which only counts the entries.
            let slots: Vec<_> = unlinked["SimSlots"]
                .0
                .as_iter()
                .unwrap()
                .map(|p| p.as_str().unwrap().to_owned())
                .collect();
            assert_eq!(slots, ["/", "/"]);
        }
    }

    #[test]
    fn exact_slot_and_generation_are_required_before_path_installation() {
        for slot in Slot::ALL {
            let wrong = match slot {
                Slot::One => Slot::Two,
                Slot::Two => Slot::One,
            };
            let mut l = Links::new(1, 50).unwrap();
            let b = line(slot, 1, LineState::Home);
            assert_eq!(
                l.commit(b, Some(radio(wrong, 2, Status::Ready)), NOW),
                Err(Error::Stale)
            );
            assert!(!l.published(b.owner));
            assert_eq!(
                l.commit(
                    line(slot, 2, LineState::Home),
                    Some(radio(slot, 2, Status::Ready)),
                    NOW
                ),
                Err(Error::Stale)
            );
            assert!(!l.published(b.owner));
        }
    }

    #[test]
    fn replace_withdraw_republish_preserves_the_other_slot() {
        for slot in Slot::ALL {
            let mut l = Links::new(7, 50).unwrap();
            for s in Slot::ALL {
                l.commit(
                    line(s, 1, LineState::Home),
                    Some(radio(s, 2, Status::Ready)),
                    NOW,
                )
                .unwrap();
            }
            let old = line(slot, 1, LineState::Home).owner;
            let peer = match slot {
                Slot::One => Slot::Two,
                Slot::Two => Slot::One,
            };
            for (generation, event, card) in [
                (2, 3, Status::Pin),
                (3, 4, Status::Puk),
                (4, 5, Status::Ready),
            ] {
                let r = radio(slot, event, card);
                let b = line(slot, generation, r.status);
                l.commit(b, Some(r), NOW).unwrap();
                assert!(l.published(b.owner));
                assert!(!l.published(old));
                assert!(l.published(line(peer, 1, LineState::Home).owner));
            }
            let removed = line(slot, 5, LineState::Absent);
            l.commit(removed, None, NOW).unwrap();
            assert!(l.paths[slot as usize].is_none());
            assert!(!l.published(old));
            let new = line(slot, 6, LineState::Home);
            l.commit(new, Some(radio(slot, 7, Status::Ready)), NOW)
                .unwrap();
            assert!(l.published(new.owner));
            assert!(l.published(line(peer, 1, LineState::Home).owner));
        }
    }
}
