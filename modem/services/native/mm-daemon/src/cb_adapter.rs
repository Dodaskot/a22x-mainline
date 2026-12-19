//! Passive SIM1 CellBroadcast owner in the selected MM instance.
//! The watcher owns parsing, deduplication, journal and notification keys.
//! The catalogue only owns the transient ModemManager projection.
use super::*;
use crate::source::Witness;
use a22x_cb_watcher::{Config, Error, Key, Watcher};

#[cfg(all(test, feature = "service"))]
#[path = "cb_mode_tests.rs"]
mod mode_tests;
#[cfg(all(test, feature = "service"))]
#[path = "cb_publication_tests.rs"]
mod publication_tests;
#[cfg(all(test, feature = "service"))]
#[path = "cb_reliability_tests.rs"]
mod reliability_tests;
#[cfg(all(test, feature = "service"))]
#[path = "cb_service_tests.rs"]
mod tests;

pub(crate) use crate::bus::CELL;
const CBM: &str = "org.freedesktop.ModemManager1.Cbm";

const LIMIT: usize = 256;
type Id = (u16, u16); // Complete wire serial (including area scope), channel.
type Checked<T> = std::result::Result<T, Error>;

// D18 cb_setup only considers the exact local-v1 mode. An absent, empty
// or unknown mode leaves passive reception intact. R1 has no channel
// writer and cannot fulfill an explicit request for a local profile.
#[cfg(feature = "service")]
fn passive_profile(unit: &str) -> bool {
    !unit
        .lines()
        .any(|line| line == "Environment=A22X_CB_PROFILE=local-v1")
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum AdmissionState {
    Waiting,
    Live,
    Lost,
}

pub(super) fn sensitive(message: &Message) -> bool {
    if message.msg_type() != MessageType::MethodCall {
        return false;
    }
    match message.interface().as_deref() {
        Some(CELL | CBM) => true,
        Some(PROPS) => matches!(message.read1::<&str>(), Ok(CELL | CBM)),
        _ => false,
    }
}

fn now() -> Checked<u64> {
    Ok(a22x_n084_io::clock()?.boot_ns)
}

struct Entry {
    id: Id,
    path: ObjectPath,
    // None is RECEIVING. Empty complete messages are still RECEIVED.
    text: Option<String>,
}

impl Entry {
    fn fields(&self) -> Props {
        let (serial, channel) = self.id;
        properties! {
            "State" => if self.text.is_some() {2u32} else {1u32},
            "Text" => self.text.clone().unwrap_or_default(),
            "Channel" => u32::from(channel),
            "MessageCode" => u32::from((serial >> 4) & 0x03ff),
            "Update" => u32::from(serial & 15)
        }
    }
}

struct Catalogue {
    next: u64,
    entries: Vec<Entry>,
    // Deleting an incomplete object must not cause another Added for the
    // same assembly. The independent single notification remains eligible.
    deleted: Vec<Id>,
}

impl Catalogue {
    fn new(epoch: u32) -> Self {
        Self {
            next: u64::from(epoch) << 32,
            entries: Vec::new(),
            deleted: Vec::new(),
        }
    }

    fn paths(&self) -> Vec<ObjectPath> {
        self.entries.iter().map(|e| e.path.clone()).collect()
    }

    fn change(&self, path: ObjectPath, add: bool, out: &mut Vec<Message>) {
        let node = modem(Slot::One);
        out.push(signal(&node, PROPS, "PropertiesChanged").append3(
            CELL,
            properties! {"CellBroadcasts"=>self.paths()},
            Vec::<String>::new(),
        ));
        out.push(signal(&node, CELL, if add { "Added" } else { "Deleted" }).append1(path));
    }

    fn remove(&mut self, index: usize, out: &mut Vec<Message>) {
        let old = self.entries.remove(index);
        self.change(old.path, false, out);
    }

    fn delete(&mut self, path: &str, out: &mut Vec<Message>) -> Checked<()> {
        let index = self
            .entries
            .iter()
            .position(|e| &*e.path == path)
            .ok_or(Error::NotFound)?;
        if self.entries[index].text.is_none() {
            self.deleted.push(self.entries[index].id);
        }
        self.remove(index, out);
        Ok(())
    }

    fn publish(&mut self, id: Id, text: Option<String>, out: &mut Vec<Message>) -> Checked<()> {
        if self.deleted.contains(&id) {
            return Ok(());
        }
        let previous = self.entries.iter().position(|e| e.id == id);
        if let Some(entry) = previous
            .map(|i| &mut self.entries[i])
            .filter(|e| e.text.is_none())
        {
            if text.is_some() {
                entry.text = text;
                out.push(signal(&entry.path, PROPS, "PropertiesChanged").append3(
                    CBM,
                    properties! {"State"=>2u32, "Text"=>entry.text.clone().unwrap_or_default()},
                    Vec::<String>::new(),
                ));
            }
            return Ok(());
        }
        if self.next as u32 == u32::MAX {
            return Err(Error::TooMany);
        }
        // Check the path namespace before withdrawing a previous receipt
        // with the same id. Partial objects already have their own path.
        if let Some(i) = previous {
            self.remove(i, out);
        } else if self.entries.len() >= LIMIT {
            let oldest = self
                .entries
                .iter()
                .position(|e| e.text.is_some())
                .ok_or(Error::TooMany)?;
            self.remove(oldest, out);
        }
        self.next += 1;
        let path: ObjectPath = format!("{ROOT}/CBM/{}", self.next).into();
        self.entries.push(Entry {
            id,
            path: path.clone(),
            text,
        });
        self.change(path, true, out);
        Ok(())
    }

    // Lack of a new object path is local to this projection. Keep admitting
    // completions on existing paths and independently reserved desktop keys.
    fn project(&mut self, id: Id, text: Option<String>, out: &mut Vec<Message>) -> Checked<()> {
        match self.publish(id, text, out) {
            Err(Error::TooMany) => Ok(()),
            result => result,
        }
    }

    fn reconcile(
        &mut self,
        partial: &[Id],
        queued: impl Fn(Id) -> bool,
        out: &mut Vec<Message>,
    ) -> Checked<()> {
        let keep = |id: &Id| partial.contains(id) || queued(*id);
        self.deleted.retain(keep);
        let mut i = 0;
        while i < self.entries.len() {
            let entry = &self.entries[i];
            if entry.text.is_none() && !keep(&entry.id) {
                self.remove(i, out);
            } else {
                i += 1;
            }
        }
        for &id in partial {
            self.project(id, None, out)?;
        }
        Ok(())
    }

    fn discover(&self, path: &str) -> Option<(Interfaces, Vec<String>)> {
        if path.strip_prefix(ROOT) == Some("/CBM") {
            return Some((
                Interfaces::new(),
                self.entries
                    .iter()
                    .filter_map(|e| e.path.rsplit('/').next().map(str::to_owned))
                    .collect(),
            ));
        }
        let entry = self.entries.iter().find(|e| &*e.path == path)?;
        Some((Interfaces::from([(CBM.into(), entry.fields())]), Vec::new()))
    }
}

pub(crate) struct Controller {
    watcher: Watcher,
    run_ns: u64,
    owner: Option<Binding>,
    exhausted: bool,
    messages: Catalogue,
    partial: Vec<Id>,
    recheck: bool,
    outgoing: Vec<Message>,
    waiting: Option<Binding>,
}

impl Controller {
    #[cfg(feature = "service")]
    pub(super) fn selected(
        profile: &crate::admission::service::Profile,
        run_ns: u64,
        epoch: u32,
    ) -> Result<Option<Self>> {
        // Admission pins the installed service to these exact bytes.
        if !passive_profile(include_str!("../profile/a22x-modemd-r1.service.in")) {
            return Ok(None);
        }
        profile
            .selected_cb()?
            .map(|config| Self::new(config, run_ns, epoch))
            .transpose()
            .map_err(|_| "CB unavailable".into())
    }

    pub(super) fn busy(&self) -> bool {
        self.watcher.busy() || !self.outgoing.is_empty()
    }

    pub(super) fn deadline_ns(&self) -> Option<u64> {
        self.watcher.deadline_ns()
    }

    fn new(config: Config, run_ns: u64, epoch: u32) -> Checked<Self> {
        Ok(Self {
            watcher: Watcher::open(config)?,
            run_ns,
            owner: None,
            exhausted: false,
            messages: Catalogue::new(epoch),
            partial: Vec::new(),
            recheck: false,
            outgoing: Vec::new(),
            waiting: None,
        })
    }

    fn active(&self, state: AdmissionState, current: Option<Binding>) -> bool {
        state == AdmissionState::Live
            && current.is_some_and(|owner| {
                owner.slot == Slot::One && owner.generation != 0 && self.owner == Some(owner)
            })
    }

    fn fields(&self) -> Props {
        properties! {"CellBroadcasts"=>self.messages.paths(),"Channels"=>Vec::<(u32,u32)>::new()}
    }

    fn take_events(&mut self, state: AdmissionState, current: Option<Binding>) -> Vec<Message> {
        let mut events = std::mem::take(&mut self.outgoing);
        let waiting = self.waiting.take();
        if state != AdmissionState::Live {
            if state == AdmissionState::Waiting {
                self.waiting = self.owner.filter(|&o| Some(o) == current);
            }
            return Vec::new();
        }
        if self.owner.is_none() {
            // interrupt replaced all body-bearing signals with a single
            // empty list and path deletions for the departing modem.
            return events;
        }
        if !self.active(state, current) {
            return Vec::new();
        }
        // A modem already exported during pairing needs one addition for
        // CELL alone. A new modem carries CELL in its normal full snapshot.
        if waiting == self.owner {
            let fields = Interfaces::from([(CELL.into(), self.fields())]);
            events.insert(
                0,
                signal(ROOT, OM, "InterfacesAdded").append2(modem(Slot::One), fields),
            );
        }
        events
    }

    pub(crate) fn bind(&mut self, owner: Binding, witness: Witness) -> Checked<()> {
        if self.exhausted || owner.slot != Slot::One {
            return Ok(());
        }
        let Witness::Primary(event) = witness else {
            return Err(Error::Stale);
        };
        let stamp = now()?;
        self.watcher
            .bind(owner, self.run_ns, u64::from(event), stamp)?;
        // Seed once, while still inside the binding cut. Old retained rows
        // must never appear on a new card or a restarted MM instance.
        let first = self.watcher.step(owner, stamp, None)?;
        // A disappearing optional node cannot block the rest of the
        // service. With no cursor the next valid head is still seed only.
        // The private fixture requires a complete initial observation.
        if (!cfg!(feature = "service") && first.read_fault)
            || self.watcher.has_received()
            || !first.ready.is_empty()
        {
            return Err(Error::Protocol);
        }
        self.owner = Some(owner);
        Ok(())
    }

    pub(crate) fn interrupt(&mut self, owner: Binding) -> Checked<()> {
        if self.exhausted || owner.slot != Slot::One {
            return Ok(());
        }
        if self.owner != Some(owner) {
            return Err(Error::Stale);
        }
        self.watcher.poll(now()?)?;
        self.watcher.interrupt(owner)?;
        self.withdraw();
        Ok(())
    }

    fn withdraw(&mut self) {
        self.owner = None;
        self.waiting = None;
        self.partial.clear();
        self.recheck = false;
        self.outgoing.clear();
        self.messages.deleted.clear();
        // Flush the old paths before the owning modem is removed. Never
        // place old-generation bodies in this queue.
        let old = std::mem::take(&mut self.messages.entries);
        if !old.is_empty() {
            let node = modem(Slot::One);
            self.outgoing
                .push(signal(&node, PROPS, "PropertiesChanged").append3(
                    CELL,
                    properties! {"CellBroadcasts"=>Vec::<ObjectPath>::new()},
                    Vec::<String>::new(),
                ));
            for entry in old {
                self.outgoing
                    .push(signal(&node, CELL, "Deleted").append1(entry.path));
            }
        }
    }

    fn collect(&mut self, owner: Binding, run: u64) -> Checked<Option<Vec<Key>>> {
        if self.owner != Some(owner) || run != self.run_ns {
            return Err(Error::Stale);
        }
        let update = match self.watcher.step(owner, now()?, None) {
            Err(Error::TooMany) => {
                // The watcher's journal can no longer allocate a receipt.
                // Withdraw only CELL. The rest of MM and both SIMs stay live.
                self.exhausted = true;
                self.withdraw();
                self.outgoing.push(
                    signal(ROOT, OM, "InterfacesRemoved")
                        .append2(modem(Slot::One), vec![CELL.to_owned()]),
                );
                return Ok(None);
            }
            result => result?,
        };
        let partial = self.watcher.receiving(owner)?.collect::<Vec<_>>();
        // The watcher settles helper exits itself. A completion alone
        // changes neither the catalogue nor the physical SIM selection.
        if !self.recheck
            && !self.watcher.has_received()
            && update.ready.is_empty()
            && self.partial == partial
        {
            return Ok(None);
        }
        self.partial = partial;
        Ok(Some(update.ready))
    }

    fn reconcile(&mut self, owner: Binding) -> Checked<()> {
        let watcher = &self.watcher;
        self.messages.reconcile(
            &self.partial,
            |(serial, channel)| watcher.has_received() && watcher.queued(owner, serial, channel),
            &mut self.outgoing,
        )?;
        self.recheck = false;
        Ok(())
    }

    fn publish_observation(&mut self, owner: Binding) -> Checked<()> {
        if self.owner != Some(owner) {
            return Err(Error::Stale);
        }
        self.watcher.publish_received(owner, |m| {
            self.messages.project(
                (m.serial, m.channel),
                Some(m.text.to_owned()),
                &mut self.outgoing,
            )
        })?;
        self.reconcile(owner)
    }

    fn confirm(&mut self, owner: Binding, line: Checked<()>) -> Checked<bool> {
        if self.owner != Some(owner) {
            return Ok(false);
        }
        match line {
            Ok(()) => Ok(true),
            Err(Error::Stale | Error::WrongState) => {
                // A late card change does not revoke the MM writer. Do
                // not issue even the keys queued behind busy children.
                self.watcher.decline_pending(owner)?;
                self.recheck = true;
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    fn apply(&mut self, key: Key) -> Checked<()> {
        if self.owner != Some(key.owner) {
            return Err(Error::Stale);
        }
        self.watcher.apply(key, now()?).map(|_| ())
    }
}

impl Manager<'_> {
    #[cfg(not(feature = "service"))]
    pub(super) fn enable_cb(&mut self) -> Result<()> {
        let policy = self.policy.ok_or("selected fixture only")?;
        let Some((config, run)) = policy.profile.fixture_cb()? else {
            return Ok(());
        };
        let mut cb = Controller::new(config, run, Self::bus_epoch(self.connection)?.get())
            .map_err(|_| "CB unavailable")?;
        let line = self.backend.line(Slot::One);
        if line.state.unlocked() {
            let witness = self.radios[Slot::One as usize].ok_or("CB witness")?.owner;
            self.work
                .io()
                .and_then(|io| io.confirm_line(line.owner))
                .map_err(|_| "CB generation")?;
            cb.bind(line.owner, witness).map_err(|_| "CB binding")?;
        }
        self.work.cb = Some(cb);
        Ok(())
    }

    fn cb_admission(&self) -> AdmissionState {
        match self.policy {
            Some(policy) if !cfg!(feature = "service") || policy.operational() => {
                AdmissionState::Live
            }
            Some(policy) if policy.waiting_for_pair() => AdmissionState::Waiting,
            _ => AdmissionState::Lost,
        }
    }

    fn active_cb(&self) -> Option<&Controller> {
        self.work
            .cb
            .as_ref()
            .filter(|cb| cb.active(self.cb_admission(), self.projected_binding(Slot::One)))
    }

    pub(super) fn cb_project(&self, slot: Slot, info: Radio, out: &mut Interfaces) {
        if slot == Slot::One && self.published_radio(slot) == Some(info) {
            if let Some(cb) = self.active_cb() {
                out.insert(CELL.into(), cb.fields());
            }
        }
    }

    pub(super) fn cb_children(&self, children: &mut Vec<String>) {
        if self.active_cb().is_some() {
            children.push("CBM".into())
        }
    }

    pub(super) fn cb_discover(&self, path: &str) -> Option<(Interfaces, Vec<String>)> {
        self.active_cb()?.messages.discover(path)
    }

    pub(super) fn cb_list(&self) -> std::result::Result<Vec<ObjectPath>, MethodErr> {
        self.active_cb()
            .map(|c| c.messages.paths())
            .ok_or_else(|| failure("WrongState"))
    }

    pub(super) fn cb_delete(&mut self, request: &Message) -> std::result::Result<(), MethodErr> {
        let path = request.read1::<ObjectPath>().map_err(|_| invalid())?;
        let owner = self
            .active_cb()
            .and_then(|cb| cb.owner)
            .ok_or_else(|| failure("WrongState"))?;
        self.work
            .io()
            .and_then(|io| io.confirm_line(owner))
            .map_err(|e| failure(e.mm()))?;
        let cb = self.work.cb.as_mut().ok_or_else(|| failure("WrongState"))?;
        cb.messages
            .delete(&path, &mut cb.outgoing)
            .map_err(|e| failure(e.mm()))
    }

    pub(super) fn cb_publish(&mut self) -> Result<()> {
        let state = self.cb_admission();
        let current = self.projected_binding(Slot::One);
        if let Some(cb) = self.work.cb.as_mut() {
            for event in cb.take_events(state, current) {
                self.send(event)?;
            }
        }
        Ok(())
    }

    fn confirm_cb(&mut self, owner: Binding) -> Result<bool> {
        self.policy
            .ok_or("CB admission")?
            .verify_writer(self.connection)?;
        let io = self.work.io().map_err(|_| "CB transport")?;
        io.ready().map_err(|_| "CB transport")?;
        let line = io.confirm_line(owner);
        self.work
            .cb
            .as_mut()
            .ok_or("CB owner")?
            .confirm(owner, line)
            .map_err(|_| "CB generation".into())
    }

    pub(super) fn poll_cb(&mut self, source: &mut crate::source::Source) -> Result<()> {
        if self.cb_admission() != AdmissionState::Live {
            return Ok(());
        }
        let active = self.active_cb().and_then(|cb| cb.owner);
        let Some(cb) = self.work.cb.as_mut() else {
            return Ok(());
        };
        let Some(owner) = active else {
            if cb.watcher.busy() {
                cb.watcher
                    .poll(now().map_err(|_| "CB clock")?)
                    .map_err(|_| "CB reap")?;
            }
            return Ok(());
        };
        let Some(ready) = cb
            .collect(owner, source.epoch().ok_or("CB epoch")?)
            .map_err(|_| "CB observation")?
        else {
            if cb.exhausted {
                self.policy
                    .ok_or("CB admission")?
                    .verify_writer(self.connection)?;
                return self.cb_publish();
            }
            return Ok(());
        };
        // No new object or helper handoff may escape a rebind during fsync.
        self.update(source.publication().map_err(|_| "CB epoch")?, true)?;
        if self.active_cb().and_then(|cb| cb.owner) != Some(owner) {
            if let Some(cb) = self.work.cb.as_mut() {
                cb.confirm(owner, Err(Error::Stale))
                    .map_err(|_| "CB withdrawal")?;
            }
            return Ok(());
        }
        // The entire admitted observation belongs to MM, even when every
        // desktop helper slot is occupied. No launch or UI reply is needed
        // to expose completed CBMs or withdraw abandoned partial objects.
        if !self.confirm_cb(owner)? {
            return Ok(());
        }
        self.work
            .cb
            .as_mut()
            .ok_or("CB owner")?
            .publish_observation(owner)
            .map_err(|_| "CB catalogue")?;
        self.cb_publish()?;
        for key in ready {
            if !self.confirm_cb(owner)? {
                break;
            }
            self.work
                .cb
                .as_mut()
                .ok_or("CB owner")?
                .apply(key)
                .map_err(|_| "CB handoff")?;
        }
        Ok(())
    }
}
