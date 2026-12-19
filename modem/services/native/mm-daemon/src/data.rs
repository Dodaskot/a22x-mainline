//! Single data lane. The data service owns policy, the MM process owns the
//! journal, live generation and every file descriptor. Nothing here opens
//! another connection or takes a D-Bus service name.
// Only an observed and subsequently lost primary bearer can arm recovery.
// Bind, invalidate and receive signals on the same connection in all builds.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "data_enable.rs"]
mod data_enable;
#[cfg(test)]
#[path = "data_internet_tests.rs"]
mod internet_tests;
#[cfg(not(feature = "service"))]
#[path = "recovery_lab.rs"]
pub(crate) mod lab;
#[cfg(test)]
#[path = "data_lane_tests.rs"]
mod lane_tests;
#[path = "data_link.rs"]
mod link;
#[cfg(test)]
#[allow(dead_code)]
#[path = "../../../network-core/tests/support/mod.rs"]
mod network_fixture;
#[cfg(not(feature = "guest"))]
#[path = "primary_switch.rs"]
mod primary_switch;
#[allow(dead_code)]
#[path = "recovery.rs"]
mod recovery;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "wwan.rs"]
mod wwan;
use crate::{
    admission::Admission,
    bearers::{self, View},
    engine::Work,
    source::Lines,
    transport::Attempt,
};
use a22x_data_files as files;
use a22x_data_service::{
    self as service, bearer, Binding, Effect, Error, Operation, Outcome, Slot, Update,
};
use a22x_link_io as links;
use a22x_n084_io::clock;
use dbus::{blocking::Connection, Message};
use std::time::Duration;

type Result<T> = std::result::Result<T, Error>;
const SAMPLE: u64 = 150_000_000;

#[cfg(not(feature = "guest"))]
enum Selection {
    Reject,
    Existing,
    Primary(primary_switch::PrimarySwitch),
}

// D18 retains the first SIM2 Simple.Connect while it waits for the lane.
// The two observations must belong to the same wait, or both be idle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LaneCheck {
    owner: Binding,
    held: Option<service::net::Retained>,
}

impl LaneCheck {
    fn new(
        owner: Binding,
        pending: Option<Operation>,
        held: Option<service::net::Retained>,
        now: u64,
    ) -> Option<Self> {
        if owner.generation == 0 {
            return None;
        }
        match (pending, held) {
            (None, None) => {}
            (Some(op), Some(wait))
                if owner.slot == Slot::Two
                    && op.binding == owner
                    && op.serial != 0
                    && wait.op == op
                    && wait.stage == service::net::PreparationStage::Waiting
                    && now < wait.expires_ns => {}
            _ => return None,
        }
        Some(Self { owner, held })
    }

    fn read(owner: Binding, data: &service::Service, now: u64) -> Option<Self> {
        if data.uncertain().is_some() || data.wwan_pending() || data.reply_serial().is_some() {
            return None;
        }
        Self::new(owner, data.pending(), data.retained(), now)
    }

    fn current(self, data: &service::Service, now: u64) -> bool {
        data.selected() == Some(self.owner.slot) && Self::read(self.owner, data, now) == Some(self)
    }
}

pub struct Controller {
    service: service::Service,
    recovery: recovery::Controller,
    #[cfg(not(feature = "service"))]
    watched: Option<Binding>,
    #[cfg(not(feature = "guest"))]
    profiles: crate::profiles::Profiles,
    files: files::Files,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    second_home: std::cell::Cell<Option<(Binding, a22x_profile_service::Home)>>,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    moving_since: std::cell::Cell<Option<u64>>,
    link: link::LinkSlot<links::Link>,
    bindings: [Option<Binding>; 2],
    staged: Option<Effect>,
    /// Since when the staged effect waits for a free modem.
    unissued: Option<u64>,
    /// An effect that has ended, while its closing sample was not coherent.
    settling: Option<(Operation, Attempt, Outcome)>,
    #[allow(dead_code)] // only the installed service has a journal
    switch_note: u64,
    live: Option<(Operation, Attempt, files::Snapshot)>,
    directed: Option<(Operation, Attempt)>,
    sample: Option<files::Snapshot>,
    next: u64,
    resample: bool,
    request_confirm: Option<LaneCheck>,
}

/// One line per refused data request, so a silent refusal has a name.
fn note_refusal(_owner: Binding, _reason: &str) {
    #[cfg(not(test))]
    eprintln!(
        "a22x-modemd: data request SIM{} refused: {_reason}",
        _owner.slot.number()
    );
}

fn stale<T>(_: T) -> Error {
    Error::Stale
}

// A staged NM intent is still local. Once the MM writer has reserved a
// handoff, only the directed completion path may resolve that journal entry.
fn keep_nm_offer(offered: Operation, pending: Option<Operation>, issued: bool) -> Result<bool> {
    if issued {
        return Err(Error::Aborted);
    }
    Ok(pending == Some(offered))
}

// D18 connect has to retain the selected physical context until the link
// handoff. The same addresses can be reused after a new PDN establishment.
// SIM2 registration belongs to its own line, never to the primary status.
fn current_setup(setup: &service::Setup, before: files::Snapshot, after: files::Snapshot) -> bool {
    after.session == Some(setup.session) && same_link(setup.op.binding.slot, before, after)
}

fn same_link(slot: Slot, before: files::Snapshot, after: files::Snapshot) -> bool {
    service_files(before).same_link(slot, service_files(after))
}

fn service_files(f: files::Snapshot) -> service::Files {
    service::Files {
        lane: f.lane,
        selected: f.selected,
        explicit: f.explicit,
        owner: f.owner,
        radio_on: f.radio_on,
        mobile_enabled: f.mobile_enabled,
        session: f.session,
        dns64: f.dns64,
        status: f.status,
        monotonic_ms: f.monotonic_ms,
        now_ns: f.now_ns,
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
fn primary_connectivity(
    owner: Binding,
    now_ns: u64,
    sample: files::Snapshot,
    view: service::mm::View,
) -> Option<(bool, bool)> {
    (owner.slot == Slot::One
        && owner.generation != 0
        && view.binding == owner
        && view.visible
        && sample.now_ns != 0
        && now_ns.checked_sub(sample.now_ns)? < SAMPLE)
        .then(|| (view.config.connected(), !sample.mobile_enabled))
}

#[cfg(all(test, feature = "service", not(feature = "guest")))]
#[test]
fn ussi_uses_published_primary_bearer_and_data_off_not_physical_owner() {
    let b = Binding {
        slot: Slot::One,
        generation: 1,
    };
    let mut view = service::mm::View {
        binding: b,
        visible: true,
        state: 8,
        max_bearers: 1,
        max_active_bearers: 1,
        supported_ip_families: bearer::SUPPORTED_IP_FAMILIES,
        sim_identifier: "",
        config: Default::default(),
    };
    let mut sample = files::Snapshot {
        now_ns: SAMPLE,
        ..Default::default()
    };
    for physical in [None, Some(Slot::One), Some(Slot::Two)] {
        sample.owner = physical;
        for enabled in [false, true] {
            sample.mobile_enabled = enabled;
            for connected in [false, true] {
                view.config.family = connected.then_some(bearer::Family::Dual);
                assert_eq!(
                    primary_connectivity(b, 2 * SAMPLE - 1, sample, view),
                    Some((connected, !enabled))
                );
            }
        }
    }
    for time in [SAMPLE - 1, 2 * SAMPLE, u64::MAX] {
        assert_eq!(primary_connectivity(b, time, sample, view), None);
    }
    let old = Binding { generation: 2, ..b };
    assert_eq!(primary_connectivity(old, SAMPLE, sample, view), None);
    view.visible = false;
    assert_eq!(primary_connectivity(b, SAMPLE, sample, view), None);
    view.visible = true;
    view.binding.slot = Slot::Two;
    assert_eq!(
        primary_connectivity(view.binding, SAMPLE, sample, view),
        None
    );
}

#[cfg(not(feature = "guest"))]
fn same_primary(mut prior: files::Snapshot, fresh: files::Snapshot) -> bool {
    if fresh.now_ns < prior.now_ns || fresh.monotonic_ms < prior.monotonic_ms {
        return false;
    }
    prior.now_ns = fresh.now_ns;
    prior.monotonic_ms = fresh.monotonic_ms;
    prior == fresh
        && fresh.selected == Some(Slot::One)
        && fresh.explicit != Some(Slot::Two)
        && fresh.radio_on
        && fresh.mobile_enabled
}

#[cfg(all(test, not(feature = "guest")))]
#[test]
fn primary_template_rechecks_the_whole_data_snapshot_and_both_clocks() {
    let first = files::Snapshot {
        selected: Some(Slot::One),
        radio_on: true,
        mobile_enabled: true,
        monotonic_ms: 20,
        now_ns: 22_000_000,
        ..Default::default()
    };
    let later = files::Snapshot {
        monotonic_ms: 21,
        now_ns: 23_000_000,
        ..first
    };
    // Implicit SIM1 can be observed. It does not authorize an update.
    assert!(same_primary(first, later));
    for variant in 0..10 {
        let mut next = later;
        match variant {
            0 => next.now_ns = first.now_ns - 1,
            1 => next.monotonic_ms = first.monotonic_ms - 1,
            2 => next.explicit = Some(Slot::One),
            3 => next.explicit = Some(Slot::Two),
            4 => next.selected = Some(Slot::Two),
            5 => next.selected = None,
            6 => next.radio_on = false,
            7 => next.mobile_enabled = false,
            8 => next.owner = Some(Slot::One),
            _ => next.status.pdn = Some(5),
        }
        assert!(!same_primary(first, next));
        if (3..=7).contains(&variant) {
            assert!(!same_primary(next, next));
        }
    }
}

impl Controller {
    /// Lack of an observation cannot certify a powered radio. A data-only
    /// disable leaves this independent value unchanged.
    #[cfg(not(feature = "guest"))]
    pub(crate) fn radio_on(&self) -> Option<bool> {
        self.sample.as_ref().map(|sample| sample.radio_on)
    }

    /// Home network, automatic access point and LTE profile of SIM1.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn primary_access(&mut self, owner: Binding) -> Option<crate::profiles::Access> {
        self.profiles.primary_access(owner)
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn primary_session(&self) -> bool {
        self.sample
            .is_some_and(|s| s.owner == Some(Slot::One) && s.session.is_some())
    }

    /// The SIM which the user chose for mobile data.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn data_sim(&self) -> Option<Slot> {
        self.service.selected()
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn facility(
        &mut self,
        owner: Binding,
        epoch: u32,
        current: a22x_profile_service::Observation,
    ) -> Option<(u32, Option<a22x_sim_settings::start::DisplayDomains>)> {
        if self.radio_on() != Some(true)
            || owner.slot != Slot::Two
            || self.bindings[1] != Some(owner)
        {
            return None;
        }
        let superseded = self.service.secondary_state() >= 8
            || self.service.bearer().connected(Slot::Two)
            || current.sample().cs().is_some()
            || current.sample().ps().is_some();
        self.profiles.facility(owner, epoch, current, superseded)
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn radio_boundary(&mut self, work: &mut Work) -> Result<()> {
        self.radio_event(work, None)
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn radio_event(&mut self, work: &mut Work, flight: Option<u64>) -> Result<()> {
        self.resample = true;
        self.recovery.foreground();
        self.reconcile_recovery(work)?;
        self.profiles.radio_boundary(work, flight)
    }

    #[cfg(not(feature = "guest"))]
    pub fn new(
        files: files::Files,
        link: Option<links::Link>,
        profiles: crate::profiles::Profiles,
    ) -> Self {
        Self {
            recovery: recovery::Controller::default(),
            #[cfg(not(feature = "service"))]
            watched: None,
            service: if cfg!(all(feature = "service", not(feature = "guest"))) {
                service::Service::monitored()
            } else {
                Default::default()
            }
            .with_staged_links(),
            profiles,
            files,
            #[cfg(all(feature = "service", not(feature = "guest")))]
            second_home: std::cell::Cell::new(None),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            moving_since: std::cell::Cell::new(None),
            link: link::LinkSlot(Ok(link)),
            bindings: [None; 2],
            staged: None,
            unissued: None,
            settling: None,
            switch_note: 0,
            live: None,
            directed: None,
            sample: None,
            next: 0,
            resample: true,
            request_confirm: None,
        }
    }
    fn receive(&mut self, work: &mut Work, update: Update) -> Result<()> {
        // A Disconnect or policy change can race the gap between the
        // directed NM read and this owner's next link turn. Drop the
        // cancelled offer before considering a replacement in this update.
        let pending = self.service.pending();
        if self.live.is_some_and(|(op, _, _)| pending != Some(op))
            || self.service.uncertain().is_some()
        {
            work.io()?.unknown();
            work.completed.extend(
                update
                    .replies
                    .into_iter()
                    .filter(|reply| reply.result.is_err())
                    .map(bearers::completion),
            );
            return Err(Error::Aborted);
        }
        if let Some(Effect::Nm(intent)) = &self.staged {
            // An owner/selection change between dispatch and poll can
            // retire the offer before issue() has reserved a marker.
            let issued = self.directed.is_some() || self.live.is_some();
            match keep_nm_offer(intent.operation(), pending, issued) {
                Ok(true) => {}
                Ok(false) => {
                    self.staged = None;
                    self.unissued = None;
                }
                Err(e) => {
                    work.io()?.unknown();
                    return Err(e);
                }
            }
        }
        if let Some(Effect::Setup(setup)) = &self.staged {
            if pending != Some(setup.op) {
                if !update.replies.iter().any(|r| {
                    r.binding == setup.op.binding
                        && r.serial == setup.op.serial
                        && r.result.is_err()
                }) {
                    return Err(Error::Protocol);
                }
                self.staged = None;
                self.unissued = None;
            }
        }
        #[cfg(not(feature = "guest"))]
        if update.settings_changed || update.owner_changed.is_some() {
            self.profiles.policy_changed(work)?;
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        self.recovery_data_event(work, &update)?;
        #[cfg(not(feature = "service"))]
        if update.forget_primary {
            self.recovery.foreground();
            self.reconcile_recovery(work)?;
        } else if update.primary_down {
            self.recovery.primary_down();
        }
        // D18 disconnect resets MMS only for an unheld primary line.
        // The bearer policy decided that from its last validated sample.
        // Deliver it before making the successful disconnect reply visible.
        if update.reset_mms {
            work.reset_mms(self.bindings[0].ok_or(Error::Stale)?)?;
        }
        self.resample |= update.resample;
        work.completed
            .extend(update.replies.into_iter().map(bearers::completion));
        for effect in update.effects {
            if self.staged.replace(effect).is_some() {
                return Err(Error::Protocol);
            }
        }
        if let Some((op, attempt)) = self.directed {
            if self.service.pending() != Some(op) {
                work.io()?.settle(attempt)?;
                self.directed = None;
            }
        }
        Ok(())
    }
    pub fn bind(&mut self, work: &mut Work, b: Binding) -> Result<()> {
        if self.bindings[b.slot as usize].is_some() {
            return Err(Error::Stale);
        }
        #[cfg(not(feature = "guest"))]
        self.profiles.bind(work, b)?;
        self.recovery.bind(b)?;
        self.files.bind(b).map_err(stale)?;
        if let Some(link) = self.link.current()? {
            link.bind(b)?;
        }
        self.bindings[b.slot as usize] = Some(b);
        let update = self.service.bind(b)?;
        self.receive(work, update)
    }
    /// SIM2 lost its profile owner without a physical change. Never during
    /// an operation or a connection on that line.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub fn renewal_due(&mut self) -> bool {
        let Ok(now) = clock() else { return false };
        self.profiles.renewal_due(now.boot_ns)
            && self.staged.is_none()
            && self.live.is_none()
            && self.service.pending().is_none()
            && !self
                .sample
                .is_some_and(|s| s.owner == Some(Slot::Two) && s.session.is_some())
    }

    pub fn interrupt(&mut self, work: &mut Work, b: Binding) -> Result<()> {
        if self.bindings[b.slot as usize] != Some(b) {
            return Err(Error::Stale);
        }
        let removed_ms = clock()?.monotonic_ns / 1_000_000;
        self.staged = None;
        self.unissued = None;
        self.sample = None;
        self.request_confirm = None;
        #[cfg(not(feature = "guest"))]
        self.profiles.interrupt(work, b)?;
        self.recovery.interrupt(b);
        self.reconcile_recovery(work)?;
        if let Some(link) = self.link.current()? {
            link.interrupt(b)?;
        }
        self.files.interrupt(b).map_err(stale)?;
        self.bindings[b.slot as usize] = None;
        let update = self.service.interrupt_at(b, removed_ms)?;
        self.receive(work, update)
    }
    fn reconcile_recovery(&mut self, work: &mut Work) -> Result<()> {
        if self.recovery.uncertain().is_some() {
            work.io()?.unknown();
            return Err(Error::Aborted);
        }
        if let Some(update) = self.recovery.take_update() {
            let Some((op, attempt)) = self.recovery.attempt.take() else {
                return Err(Error::Protocol);
            };
            if update.op != op
                || op.binding != attempt.owner
                || self.bindings[0] != Some(op.binding)
                || update.outcome == Outcome::Unknown
            {
                work.io()?.unknown();
                return Err(Error::Aborted);
            }
            #[cfg(all(feature = "service", not(feature = "guest")))]
            self.recovery.settle_primary(work, attempt)?;
            #[cfg(any(not(feature = "service"), feature = "guest"))]
            work.io()?.settle(attempt)?;
        }
        Ok(())
    }
    /// D18 USSI uses the public primary Bearer.Connected property and the
    /// independent /run/a22x-data-off marker. Neither is a lane transition.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn ims_connectivity(&self, owner: Binding, now_ns: u64) -> Option<(bool, bool)> {
        if self.bindings[0] != Some(owner)
            || self.resample
            || self.service.uncertain().is_some()
            || self.files.uncertain().is_some()
            || self.link.uncertain().is_some()
            || self.recovery.uncertain().is_some()
        {
            return None;
        }
        primary_connectivity(
            owner,
            now_ns,
            self.sample?,
            self.service.projection(owner).ok()?,
        )
    }

    pub fn view(&self, owner: Binding, base: i32) -> Option<View> {
        if self.bindings[owner.slot as usize] != Some(owner) {
            return None;
        }
        let state = match owner.slot {
            Slot::One => self.service.primary_state(),
            Slot::Two => self.service.secondary_state(),
        };
        let config = self.service.bearer().config(owner.slot);
        Some(View {
            owner,
            state: if state == 0 { base } else { state },
            config,
        })
    }

    /// Read the projection immediately after a successful MM poll. A HOME
    /// result is never a grant to set an APN or request a connection.
    #[cfg(not(feature = "guest"))]
    #[allow(dead_code)] // consumed by the service-loop integration
    pub(crate) fn primary_home(&self, owner: Binding) -> Option<a22x_profile_service::Home> {
        if owner.slot != Slot::One
            || self.bindings[0] != Some(owner)
            || self.bindings[1].is_none()
            || self.radio_on() != Some(true)
            || self.service.uncertain().is_some()
        {
            return None;
        }
        self.profiles.primary_home(owner)
    }

    #[cfg(not(feature = "guest"))]
    pub(crate) fn primary_label_home(&self, owner: Binding) -> Option<a22x_profile_service::Home> {
        if self.bindings[1].is_some() {
            return self.primary_home(owner);
        }
        if owner.slot != Slot::One
            || self.bindings[0] != Some(owner)
            || self.radio_on() != Some(true)
            || self.resample
            || self.service.pending().is_some()
            || self.service.uncertain().is_some()
            || self.link.uncertain().is_some()
            || self.files.uncertain().is_some()
            || self.recovery.uncertain().is_some()
            || self.recovery.pending().is_some()
            || self.live.is_some()
            || self.staged.is_some()
            || self.directed.is_some()
        {
            return None;
        }
        self.profiles.display_home(owner)
    }
    /// The data is on its way to the other SIM. A VoLTE start uses the same
    /// command port and holds the radio busy, so it lets the data go first.
    /// Not for ever: a card whose data never comes still gets its calls.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn lane_moving(&self, now_ns: u64) -> bool {
        const LIMIT_NS: u64 = 45_000_000_000;
        // What the user has chosen, and where the modem's data lane is now.
        let chosen = self.service.selected();
        let lane = self.sample.and_then(|s| s.lane).map(|l| l.slot);
        if chosen.is_none() || lane.is_none() || chosen == lane {
            self.moving_since.set(None);
            return false;
        }
        let since = self.moving_since.get().unwrap_or(now_ns);
        self.moving_since.set(Some(since));
        now_ns.saturating_sub(since) < LIMIT_NS
    }

    /// The home network of SIM2 for its VoLTE line. It belongs to the card:
    /// a moving registration or a profile step hides it for a moment, which
    /// must not end a running client. A changed card has a new binding.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn secondary_home_kept(&self, owner: Binding) -> Option<a22x_profile_service::Home> {
        if let Some(home) = self.secondary_home(owner) {
            self.second_home.set(Some((owner, home)));
            return Some(home);
        }
        let usable = self.bindings == [self.bindings[0], Some(owner)]
            && self.bindings[0].is_some()
            && self.radio_on() == Some(true)
            && self.service.uncertain().is_none();
        self.second_home
            .get()
            .filter(|(kept, _)| usable && *kept == owner)
            .map(|(_, home)| home)
    }

    /// Read immediately following a successful poll, like primary_home.
    #[cfg(not(feature = "guest"))]
    #[allow(dead_code)] // consumed by the service-loop integration
    pub(crate) fn secondary_home(&self, owner: Binding) -> Option<a22x_profile_service::Home> {
        if owner.slot != Slot::Two
            || self.bindings[1] != Some(owner)
            || self.bindings[0].is_none()
            || self.radio_on() != Some(true)
            || self.service.uncertain().is_some()
        {
            return None;
        }
        self.profiles.secondary_home(owner)
    }

    /// Only reuse a public index tied to the current catalogues.
    #[cfg(not(feature = "guest"))]
    pub(crate) fn operator_plan(
        &mut self,
        previous: Option<&std::sync::Arc<a22x_ims_live_ports::DialPlan>>,
    ) -> Option<std::sync::Arc<a22x_ims_live_ports::DialPlan>> {
        self.profiles.operator_plan(previous)
    }

    /// Read-only automatic selection. Consumers still need their own
    /// operation-specific permit and a second check immediately before use.
    #[cfg(not(feature = "guest"))]
    pub(crate) fn profile_apn(
        &mut self,
        owner: Binding,
        source: &crate::source::Source,
        work: &mut Work,
    ) -> Option<a22x_network_core::Apn<'_>> {
        if self.bindings[owner.slot as usize] != Some(owner)
            || !self.sample.is_some_and(|s| s.radio_on && s.mobile_enabled)
            || self.service.uncertain().is_some()
            || self.link.uncertain().is_some()
            || self.files.uncertain().is_some()
        {
            return None;
        }
        if cfg!(feature = "service") {
            match owner.slot {
                Slot::One => self.primary_home(owner)?,
                Slot::Two => self.secondary_home(owner)?,
            };
        }
        self.profiles.checked_apn(owner, source, work)
    }

    /// Read on demand during a primary configuration check. This does not
    /// schedule a poll or authorize the change of a running PDN.
    #[cfg(not(feature = "guest"))]
    #[allow(dead_code)] // also available without a pending switch
    pub(crate) fn primary_template(
        &mut self,
        owner: Binding,
        source: &crate::source::Source,
        work: &mut Work,
    ) -> Option<crate::transport::Template> {
        self.read_primary_template(owner, source, work, None, |template, _| Some(template))
    }

    #[cfg(not(feature = "guest"))]
    fn read_primary_template<T>(
        &mut self,
        owner: Binding,
        source: &crate::source::Source,
        work: &mut Work,
        operation: Option<Operation>,
        observe: impl FnOnce(crate::transport::Template, &files::Apn<'_>) -> Option<T>,
    ) -> Option<T> {
        if owner.slot != Slot::One
            || operation.is_some_and(|op| op.binding != owner)
            || !self.idle_except(operation)
            || self.service.selected() != Some(Slot::One)
        {
            return None;
        }
        let home = self.primary_home(owner)?;
        let sample = self.sample?;
        if sample.selected != Some(Slot::One) || !sample.radio_on || !sample.mobile_enabled {
            return None;
        }
        self.profile_apn(owner, source, work)?;
        let now = clock().ok()?;
        let before = self.files.snapshot(now.boot_ns, now.monotonic_ns).ok()?;
        if !same_primary(sample, before) {
            return None;
        }
        let template = work.io().ok()?.apn_control(owner).ok()?;
        let now = clock().ok()?;
        let after = self.files.snapshot(now.boot_ns, now.monotonic_ns).ok()?;
        if !same_primary(before, after)
            || template.owner != owner
            || template.run_ns != source.epoch()?
            || self.primary_home(owner)? != home
        {
            return None;
        }
        // The views match apart from their two timestamps. Keep the final
        // one for the independent read inside Files::apply.
        self.sample = Some(after);
        let selected = self.profile_apn(owner, source, work)?;
        observe(template, &selected)
    }

    /// A fresh, explicit DDS authority. Observe only while the data
    /// controller has no unissued or unresolved external action.
    #[cfg(not(feature = "guest"))]
    pub(crate) fn mode_evidence(&mut self, idle: bool) -> Option<files::Snapshot> {
        #[cfg(feature = "service")]
        if self.recovery.pending().is_some() {
            return None;
        }
        if self.profiles.awaiting_primary()
            || self.live.is_some()
            || self.staged.is_some()
            || self.directed.is_some()
            || self.request_confirm.is_some()
            || self.service.uncertain().is_some()
            || (idle && self.service.pending().is_some())
        {
            return None;
        }
        let t = clock().ok()?;
        let f = self.files.snapshot(t.boot_ns, t.monotonic_ns).ok()?;
        let selected = f.explicit?;
        let peer = if selected == Slot::One {
            Slot::Two
        } else {
            Slot::One
        };
        let attached = f.session?;
        (self.bindings.iter().all(Option::is_some)
            && f.owner == Some(selected)
            && f.lane
                .is_some_and(|lane| lane.fail == 0 && lane.slot == selected)
            && self.service.owner() == Some(selected)
            && self.service.selected() == f.selected
            && f.selected == Some(selected)
            && f.radio_on
            && f.mobile_enabled
            && (attached.ipv4.is_some() || attached.ipv6.is_some())
            && !self.service.bearer().connected(peer)
            && f.status.pdn == Some(5)
            && f.status.registered.is_some_and(|mask| mask & 8 != 0)
            && matches!(f.status.state, Some(2 | 6))
            && f.status.faults == [Some(0); 4])
            .then_some(f)
    }

    #[cfg(not(feature = "guest"))]
    pub(crate) fn retiring_idle(&self) -> bool {
        self.idle_except(None)
    }

    #[cfg(not(feature = "guest"))]
    fn idle_except(&self, pending: Option<Operation>) -> bool {
        self.live.is_none()
            && self.staged.is_none()
            && self.directed.is_none()
            && self.request_confirm.is_none()
            && self.service.uncertain().is_none()
            && self.service.pending() == pending
            && self.recovery.pending().is_none()
            && self.recovery.uncertain().is_none()
            && self.profiles.idle()
    }

    /// Which part keeps `retiring_idle` from holding, as a bit mask.
    #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
    pub(crate) fn busy_parts(&self) -> u32 {
        [
            self.live.is_some(),
            self.staged.is_some(),
            self.directed.is_some(),
            self.request_confirm.is_some(),
            self.service.uncertain().is_some(),
            self.service.pending().is_some(),
            self.recovery.pending().is_some(),
            self.recovery.uncertain().is_some(),
            !self.profiles.idle(),
        ]
        .into_iter()
        .enumerate()
        .fold(0, |mask, (bit, busy)| mask | u32::from(busy) << bit)
    }

    /// How long nothing here is due, apart from the regular samples. None
    /// while any request, profile step or confirmation is under way.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn rest(&self, now: u64) -> Option<u64> {
        // A card without any network must not keep the pace of a start.
        const START_NS: u64 = 300_000_000_000;
        if self.profiles.attaching() && now < START_NS {
            return None;
        }
        if self.staged.is_some()
            || self.resample
            || self.settling.is_some()
            || self.request_confirm.is_some()
            || self.live.is_some()
            || self.directed.is_some()
            || self.recovery.pending().is_some()
            || self.service.pending().is_some()
            || self.service.in_flight()
            || self.service.reply_serial().is_some()
            || self.service.wwan_pending()
            || !self.profiles.resting()
        {
            return None;
        }
        Some(
            [
                self.link.deadline_ns(),
                self.service.deadline_ns(),
                self.recovery.deadline_ns(),
                self.profiles.step_deadline_ns(),
            ]
            .into_iter()
            .flatten()
            .fold(u64::MAX, |left, at| left.min(at.saturating_sub(now))),
        )
    }

    pub fn wait(&self, upper: Duration) -> Duration {
        #[cfg(not(feature = "guest"))]
        if self.profiles.awaiting_primary() {
            let now = clock().map(|t| t.boot_ns).unwrap_or_default();
            return upper.min(Duration::from_nanos(
                self.profiles.primary_deadline().saturating_sub(now),
            ));
        }
        #[cfg(not(feature = "guest"))]
        if let Some(deadline) = self
            .recovery
            .deadline_ns()
            .filter(|_| self.recovery.pending().is_some())
        {
            let now = clock().map(|t| t.boot_ns).unwrap_or_default();
            return upper.min(Duration::from_nanos(deadline.saturating_sub(now)));
        }
        if self.settling.is_some() || self.staged.is_some() && self.unissued.is_some() {
            return upper.min(Duration::from_millis(5));
        }
        if self.staged.is_some() || self.resample || self.request_confirm.is_some() {
            return Duration::ZERO;
        }
        let now = clock().map(|t| t.boot_ns).unwrap_or_default();
        [
            Some(self.next),
            #[cfg(not(feature = "guest"))]
            self.profiles.deadline_ns(),
            self.link.deadline_ns(),
            self.service.deadline_ns(),
            self.recovery.deadline_ns(),
        ]
        .into_iter()
        .flatten()
        .fold(upper, |acc, v| {
            acc.min(Duration::from_nanos(v.saturating_sub(now)))
        })
    }
    fn snapshot(&mut self, work: &Work, lines: Lines) -> Result<service::Snapshot> {
        let t = clock()?;
        let f = self
            .files
            .snapshot(t.boot_ns, t.monotonic_ns)
            .map_err(|error| {
                #[cfg(not(feature = "service"))]
                if std::env::var_os("A22X_MM_TEST_STAGES").is_some() {
                    eprintln!("data files {error:?}")
                }
                stale(error)
            })?;
        let mut current = service::Snapshot {
            files: service_files(f),
            ..Default::default()
        };
        for b in self.bindings.into_iter().flatten() {
            let i = b.slot as usize;
            let radio = lines[i]
                .filter(|r| r.status.unlocked())
                .ok_or(Error::Stale)?;
            let mut l = service::Line::new(b);
            l.mms_present = work.mms_present(b);
            // This path has no independent D18 _data_managed witness.
            // Leave managed at its default. Removal time is folded into
            // held by the service only after validating the current PDN.
            l.held = b.slot == Slot::One
                && matches!(
                    radio.card,
                    a22x_mm_sim_state::Status::Absent | a22x_mm_sim_state::Status::Error
                );
            l.visible = true;
            l.present = true;
            l.ready = radio.unlock == 1;
            l.state = radio.state();
            l.unlock_required = radio.unlock;
            l.modem.device_id = service::DEVICE_IDS[i].into();
            l.registration = radio.packet_code.map(|packet| bearer::Registration {
                binding: b,
                packet,
                advertised: radio.registration,
            });
            l.lte = radio.access & a22x_radio_core::access::LTE != 0;
            #[cfg(not(feature = "guest"))]
            {
                l.profile = self.profiles.lane_status(b);
            }
            #[cfg(feature = "guest")]
            {
                l.profile = match b.slot {
                    Slot::One => service::net::ProfileWork::Disabled,
                    Slot::Two => service::net::ProfileWork::Pending,
                };
            }
            current.lines[i] = Some(l);
        }
        self.sample = Some(f);
        self.next = t.boot_ns.saturating_add(SAMPLE);
        self.resample = false;
        Ok(current)
    }

    /// The very first sample is inspected before the name is acquired.
    /// No actions leave this process until the post-claim poll.
    pub fn refresh(&mut self, work: &mut Work, lines: Lines) -> Result<()> {
        #[cfg(not(feature = "guest"))]
        if self.profiles.awaiting_primary() {
            self.resample = true;
            return Ok(());
        }
        if self.staged.is_some() {
            return Ok(());
        }
        let fresh = self.snapshot(work, lines)?;
        let Some(b) = self.bindings.into_iter().flatten().next() else {
            return Ok(());
        };
        let now = fresh.files.now_ns;
        // A lane switch requires a second coherent view. The service's
        // resample flag only requests new evidence after a transition.
        let candidate = fresh
            .files
            .explicit
            .zip(fresh.files.lane)
            .filter(|&(slot, lane)| {
                slot != lane.slot
                    && lane.want == 0
                    && fresh.files.mobile_enabled
                    && fresh.files.radio_on
            })
            .and_then(|(slot, _)| self.bindings[slot as usize])
            .and_then(|owner| LaneCheck::read(owner, &self.service, now));
        let update = self.service.observe(b, now, fresh).inspect_err(|_e| {
            #[cfg(not(feature = "service"))]
            if std::env::var_os("A22X_MM_TEST_STAGES").is_some() {
                eprintln!("service.observe {_e:?}")
            }
        })?;
        // observe can itself retire a retained invocation. Never turn its
        // first cut into an unrelated idle switch in the same pass.
        self.request_confirm = candidate.filter(|check| check.current(&self.service, now));
        self.receive(work, update)
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn hold_second_radio(&mut self, hold: bool) {
        self.profiles.hold_radio = hold;
    }

    /// The profile SIM2 got from this service since the modem's start.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn given_profile(&self) -> Option<&[u8; 320]> {
        self.profiles.given.as_deref()
    }

    /// What was open when a data turn ended the service, without any
    /// identity. The journal of a phone is all there is to learn from.
    #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
    pub(crate) fn note_open_work(&self) {
        eprintln!(
            "a22x-modemd: data work link={:?} live={} directed={} staged={} pending={} \
             recovery={} uncertain={}{}{}{}",
            self.link.running(),
            self.live.is_some(),
            self.directed.is_some(),
            self.staged.is_some(),
            self.service.pending().is_some(),
            self.recovery.pending().is_some(),
            u8::from(self.recovery.uncertain().is_some()),
            u8::from(self.service.uncertain().is_some()),
            u8::from(self.files.uncertain().is_some()),
            u8::from(self.link.uncertain().is_some()),
        );
    }

    /// SIM2 has no settled LTE profile yet.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn connect_waits(&self, owner: Binding) -> bool {
        // Before the first whole sample nobody knows the chosen SIM. The
        // request for the other one is answered at once, so that it does not
        // take the place of the one that will get the data.
        let chosen = self.service.selected();
        match owner.slot {
            Slot::One => chosen != Some(Slot::Two) && !self.primary_session(),
            Slot::Two => {
                chosen != Some(Slot::One)
                    && (self.profiles.status(owner) == service::net::ProfileWork::Pending
                        || clock().is_ok_and(|c| self.profiles.settling(owner, c.boot_ns))
                        // The module creates the interface with its first session.
                        || !self.link.ready())
            }
        }
    }

    pub fn prepare(
        &mut self,
        work: &mut Work,
        owner: Binding,
        req: bearer::Request,
        sender: &str,
    ) -> Result<u64> {
        work.io()?.ready()?;
        #[cfg(not(feature = "guest"))]
        if self.profiles.awaiting_primary() {
            note_refusal(owner, "primary profile lookup");
            return Err(Error::InProgress);
        }
        if self.bindings[owner.slot as usize] != Some(owner) {
            note_refusal(owner, "line binding");
            return Err(Error::WrongState);
        }
        // Like D18, answer at once while SIM2 still has no settled profile.
        // NetworkManager retries a refused activation immediately. Staging
        // each attempt kept the line busy, and its profile waited for a quiet
        // line. The reconnect after the lane switch asks NM again.
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if matches!(
            req,
            bearer::Request::SimpleConnect(_) | bearer::Request::BearerConnect
        ) && self.connect_waits(owner)
        {
            note_refusal(
                owner,
                if self.profiles.status(owner) == service::net::ProfileWork::Pending {
                    self.profiles.pending_reason(owner)
                } else {
                    "SIM2 LTE turn"
                },
            );
            return Err(Error::WrongState);
        }
        self.link
            .admit(req)
            .inspect_err(|_| note_refusal(owner, "data link"))?;
        #[cfg(all(feature = "service", not(feature = "guest")))]
        let own_close = self.own_release_callback(owner, req, sender, clock()?.boot_ns);
        #[cfg(any(not(feature = "service"), feature = "guest"))]
        let own_close = false;
        if !own_close {
            self.recovery.foreground();
        }
        self.reconcile_recovery(work)?;
        let serial = work.next_serial()?;
        let update = match self
            .service
            .prepare(owner, serial, clock()?.boot_ns, req, sender)
        {
            Ok(update) => update,
            Err(error) => {
                if own_close {
                    self.recovery.foreground();
                    self.reconcile_recovery(work)?;
                }
                return Err(error);
            }
        };
        self.receive(work, update)?;
        Ok(serial)
    }

    pub fn awaiting(&self, msg: &Message) -> bool {
        #[cfg(not(feature = "guest"))]
        if self.profiles.awaiting() {
            return true;
        }
        self.recovery.awaiting(msg)
            || self
                .service
                .reply_serial()
                .is_some_and(|s| msg.get_reply_serial() == Some(s))
    }
    pub fn dispatch(&mut self, work: &mut Work, bus: &Connection, msg: &Message) -> Result<()> {
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if self.recovery.park_apply_reply(msg)? {
            return Ok(());
        }
        #[cfg(not(feature = "guest"))]
        self.profiles.dispatch(bus, msg)?;
        let now = clock()?.boot_ns;
        self.recovery.dispatch(bus, now, msg)?;
        self.reconcile_recovery(work)?;
        let update = self.service.dispatch(bus, now, msg)?;
        self.receive(work, update)
    }

    fn finish(
        &mut self,
        work: &mut Work,
        lines: Lines,
        op: Operation,
        attempt: Attempt,
        outcome: Outcome,
    ) -> Result<()> {
        if outcome == Outcome::Unknown
            || self.bindings[op.binding.slot as usize] != Some(op.binding)
            || self.service.pending() != Some(op)
        {
            work.io()?.unknown();
            return Err(Error::Aborted);
        }
        #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
        if outcome == Outcome::Rejected {
            let step = self.link.active().ok().and_then(links::Link::failed);
            eprintln!(
                "a22x-modemd: data {:?} SIM{} rejected{}",
                attempt.op,
                op.binding.slot.number(),
                step.map_or_else(String::new, |(args, code)| format!(
                    " ({} = {code})",
                    args.join(" ")
                ))
            );
        }
        // The registration may move in the very moment a switch ends. The
        // result is known and must not be lost: without it the service waited
        // 30 s for an answer, called it unknown and restarted.
        let fresh = match self.snapshot(work, lines) {
            Ok(fresh) => fresh,
            Err(Error::InProgress | Error::Stale | Error::WrongState) => {
                self.settling = Some((op, attempt, outcome));
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        if let Some((issued, reserved, start)) = self.live.take() {
            // A successful child exit belongs to the original PDN. If the
            // interface was reused we cannot know which context it changed.
            if issued != op
                || reserved != attempt
                || outcome == Outcome::Confirmed
                    && self
                        .sample
                        .is_none_or(|last| !same_link(op.binding.slot, start, last))
            {
                work.io()?.unknown();
                return Err(Error::Aborted);
            }
        }
        let update = self
            .service
            .complete(op, fresh.files.now_ns, outcome, fresh)?;
        if self.service.uncertain().is_some() {
            work.io()?.unknown();
            return Err(Error::Aborted);
        }
        work.io()?.settle(attempt)?;
        self.receive(work, update)
    }

    fn complete_link(
        &mut self,
        work: &mut Work,
        lines: Lines,
        reply: links::Completion,
    ) -> Result<()> {
        let (op, attempt, _) = self
            .live
            .filter(|(op, a, _)| *op == reply.op && a.tag == reply.io_serial)
            .ok_or(Error::Stale)?;
        self.finish(work, lines, op, attempt, reply.outcome)
    }
    fn verify(
        &self,
        work: &mut Work,
        bus: &Connection,
        policy: &Admission,
        op: Operation,
    ) -> Result<()> {
        policy.current(bus).map_err(stale)?;
        if self.bindings[op.binding.slot as usize] != Some(op.binding)
            || self.service.pending() != Some(op)
            || self.service.uncertain().is_some()
            || self.link.uncertain().is_some()
            || self.files.uncertain().is_some()
        {
            return Err(Error::Stale);
        }
        work.io()?.ready()?;
        for b in self.bindings.into_iter().flatten() {
            work.io()?.confirm_line(b)?
        }
        Ok(())
    }
    #[cfg(not(feature = "guest"))]
    fn admit_selection(
        &mut self,
        work: &mut Work,
        ctx: &crate::profiles::Context<'_>,
        effect: &Effect,
    ) -> Result<Selection> {
        if !matches!(effect, Effect::Switch { .. } | Effect::Store(_)) {
            return Ok(Selection::Existing);
        }
        let owner = effect.operation().binding;
        if !self.profiles.idle() || !ctx.switch_ready(work, owner) {
            return Ok(Selection::Reject);
        }
        match work.io()?.journal_idle() {
            Ok(()) => {}
            Err(Error::InProgress) => return Ok(Selection::Reject),
            Err(e) => return Err(e),
        }
        let Effect::Switch { op, from } = effect else {
            return Ok(Selection::Existing);
        };
        Ok(match owner.slot {
            Slot::One if cfg!(feature = "service") || ctx.policy.operational() => {
                let found = self.check_primary_switch(*op, *from, ctx.source, work);
                #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
                if found.is_none() {
                    let template = work.io().ok().map(|io| io.apn_control(owner).is_ok());
                    eprintln!(
                        "a22x-modemd: data to SIM1 refused (idle={} selected={:?} home={} apn={} template={template:?})",
                        self.idle_except(Some(*op)),
                        self.service.selected(),
                        self.primary_home(owner).is_some(),
                        self.profile_apn(owner, ctx.source, work).is_some(),
                    );
                }
                found.map_or(Selection::Reject, Selection::Primary)
            }
            Slot::Two if self.profile_apn(owner, ctx.source, work).is_none() => Selection::Reject,
            _ => Selection::Existing,
        })
    }

    /// An effect that met a busy modem was not handed to anybody. Dropping it
    /// left the service waiting 30 s for an answer, and then uncertain. Offer
    /// it again for a moment, then end it as rejected.
    fn keep_unissued(
        &mut self,
        work: &mut Work,
        lines: Lines,
        effect: Effect,
        error: Error,
    ) -> Result<()> {
        const WAIT_NS: u64 = 1_000_000_000;
        let op = effect.operation();
        if self.service.pending() != Some(op) {
            self.unissued = None;
            return Err(error);
        }
        let now = clock()?.boot_ns;
        let since = *self.unissued.get_or_insert(now);
        if now.saturating_sub(since) < WAIT_NS {
            self.staged = Some(effect);
            return Ok(());
        }
        let update = if matches!(effect, Effect::Nm(_)) {
            self.service.decline(op, now)?
        } else {
            let fresh = match self.snapshot(work, lines) {
                Ok(fresh) => fresh,
                Err(Error::InProgress | Error::Stale | Error::WrongState) => {
                    self.staged = Some(effect);
                    return Ok(());
                }
                Err(error) => return Err(error),
            };
            self.service
                .complete(op, fresh.files.now_ns, Outcome::Rejected, fresh)?
        };
        self.unissued = None;
        self.receive(work, update)
    }

    fn issue(
        &mut self,
        work: &mut Work,
        lines: Lines,
        bus: &Connection,
        policy: &Admission,
        held: &mut Option<Effect>,
        #[cfg(not(feature = "guest"))] ctx: &crate::profiles::Context<'_>,
    ) -> Result<()> {
        let effect = held.as_ref().ok_or(Error::Stale)?;
        let op = effect.operation();
        self.verify(work, bus, policy, op)?;
        if self.live.is_some() || self.directed.is_some() {
            return Err(Error::InProgress);
        }
        // Never queue a data action for a future interface. NM offers
        // use their own explicit local rejection, before journal reserve.
        // Moving the lane is different: the interface belongs to the module
        // and appears with the first session of whichever card has the lane.
        // SIM2 must not wait for a session that SIM1 may never get.
        if !self.link.ready() && !matches!(effect, Effect::Switch { .. }) {
            let update = if matches!(effect, Effect::Nm(_)) {
                self.service.decline(op, clock()?.boot_ns)?
            } else {
                let fresh = self.snapshot(work, lines)?;
                self.service
                    .complete(op, fresh.files.now_ns, Outcome::Rejected, fresh)?
            };
            return self.receive(work, update);
        }
        #[cfg(not(feature = "guest"))]
        let selection = self.admit_selection(work, ctx, effect)?;
        #[cfg(not(feature = "guest"))]
        if matches!(selection, Selection::Reject) {
            // The operation has been staged in the controller. No journal reservation
            // or handoff was made. Close only this exact operation.
            let fresh = self.snapshot(work, lines)?;
            let update = self
                .service
                .complete(op, fresh.files.now_ns, Outcome::Rejected, fresh)?;
            return self.receive(work, update);
        }
        let expected = self.sample.ok_or(Error::Stale)?;
        let op_kind = match effect {
            Effect::Setup(_) => crate::transport::OpKind::DataSetup,
            Effect::Switch { .. } => crate::transport::OpKind::DataSwitch,
            Effect::Store(_) => crate::transport::OpKind::DataStore,
            Effect::Nm(_) => crate::transport::OpKind::DataNm,
        };
        let attempt = work.io()?.reserve_op(op.binding, op.serial, 0, op_kind)?;
        if let Err(e) = self.verify(work, bus, policy, op) {
            work.io()?.settle(attempt)?;
            return Err(e);
        }
        let t = clock()?;
        // From here on the effect may reach its receiver, so it is spent.
        let effect = held.take().ok_or(Error::Stale)?;
        match effect {
            Effect::Setup(s) => {
                // A change in the selected subscription between the NM read
                // and the first child invalidates the grant before execution.
                let observed = self.files.snapshot(t.boot_ns, t.monotonic_ns);
                if observed.is_err() {
                    work.io()?.settle(attempt)?;
                    return Err(Error::Stale);
                }
                let observed = observed.map_err(stale)?;
                let dispatch_ns = clock()?.boot_ns;
                if !current_setup(&s, expected, observed)
                    || dispatch_ns
                        .checked_sub(observed.now_ns)
                        .is_none_or(|age| age > SAMPLE)
                    || self.service.dispatch_setup(op, dispatch_ns).is_err()
                {
                    return self.finish(work, lines, op, attempt, Outcome::Rejected);
                }
                let start = self.link.active()?.apply(
                    op.binding,
                    attempt.tag,
                    dispatch_ns,
                    links::Setup {
                        op,
                        session: s.session,
                        family: s.family,
                    },
                );
                match start {
                    Err(_) => return self.finish(work, lines, op, attempt, Outcome::Rejected),
                    Ok(done) => {
                        self.live = Some((op, attempt, observed));
                        if let Some(reply) = done {
                            self.complete_link(work, lines, reply)?
                        }
                    }
                }
            }
            Effect::Nm(intent) => {
                let next = self
                    .files
                    .snapshot(t.boot_ns, t.monotonic_ns)
                    .map_err(stale)?;
                let mut check = expected;
                check.now_ns = next.now_ns;
                check.monotonic_ms = next.monotonic_ms;
                if check != next {
                    let update = self.service.decline(op, t.boot_ns)?;
                    work.io()?.settle(attempt)?;
                    return self.receive(work, update);
                }
                let update = self
                    .service
                    .apply(bus, &bus.unique_name(), t.boot_ns, intent);
                match update {
                    Ok(update) => {
                        self.directed = Some((op, attempt));
                        self.receive(work, update)?
                    }
                    Err(_) if self.service.uncertain().is_none() => work.io()?.settle(attempt)?,
                    Err(_) => {
                        work.io()?.unknown();
                        return Err(Error::Aborted);
                    }
                }
            }
            Effect::Switch { .. } | Effect::Store(_) => {
                #[cfg(not(feature = "guest"))]
                if !ctx.switch_ready(work, op.binding) {
                    return self.finish(work, lines, op, attempt, Outcome::Rejected);
                }
                let effect = match effect {
                    Effect::Switch { op, from } => {
                        #[cfg(not(feature = "guest"))]
                        if let Selection::Primary(original) = selection {
                            if self
                                .recheck_primary_switch(original, op, from, ctx.source, work)
                                .is_none()
                            {
                                return self.finish(work, lines, op, attempt, Outcome::Rejected);
                            }
                        }
                        #[cfg(not(feature = "guest"))]
                        let apn = if op.binding.slot == Slot::Two {
                            let Some(apn) = self.profiles.checked_apn(op.binding, ctx.source, work)
                            else {
                                return self.finish(work, lines, op, attempt, Outcome::Rejected);
                            };
                            Some(apn)
                        } else {
                            None
                        };
                        #[cfg(feature = "guest")]
                        let apn = None;
                        files::Effect::Switch { op, from, apn }
                    }
                    Effect::Store(store) => files::Effect::Store(store),
                    _ => unreachable!(),
                };
                let t = clock()?;
                let result = self
                    .files
                    .apply(
                        op.binding,
                        attempt.tag,
                        t.boot_ns,
                        t.monotonic_ns,
                        effect,
                        &expected,
                    )
                    .unwrap_or(Outcome::Rejected);
                self.finish(work, lines, op, attempt, result)?;
            }
        }
        Ok(())
    }

    pub fn poll(
        &mut self,
        work: &mut Work,
        lines: Lines,
        bus: &Connection,
        policy: &Admission,
        #[cfg(not(feature = "guest"))] context: (
            &crate::source::Source,
            &a22x_telephony::backend::Backend,
            Option<u32>,
            bool,
        ),
    ) -> Result<()> {
        #[cfg(not(feature = "guest"))]
        let profile_turn = work.profile_turn(context.1);
        #[cfg(not(feature = "guest"))]
        self.profiles.clear_display();
        // The idle-only recovery client cannot coexist with an ordinary
        // data or profile request on this connection.
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if self.recovery.pending().is_some() {
            return self.recover_primary(
                work,
                &crate::profiles::Context {
                    source: context.0,
                    core: context.1,
                    profile_turn,
                    lines,
                    bus,
                    policy,
                    available: false,
                    radio_on: self.radio_on() == Some(true),
                    primary_session: self
                        .sample
                        .is_some_and(|s| s.owner == Some(Slot::One) && s.session.is_some()),
                    primary_modes: context.2.or_else(|| policy.profile.saved_modes()),
                    primary_exposed: context.3,
                },
            );
        }
        #[cfg(not(feature = "service"))]
        if self.recovery.pending().is_some() {
            return Ok(());
        }
        if let Some((op, attempt, outcome)) = self.settling.take() {
            self.finish(work, lines, op, attempt, outcome)?;
            if self.settling.is_some() {
                return Ok(());
            }
        }
        if let Some((op, _, _)) = self.live {
            let now = clock()?.boot_ns;
            if self.link.deadline_ns().is_some_and(|t| t <= now) {
                self.verify(work, bus, policy, op)?;
                if let Some(reply) = self.link.active()?.poll(clock()?.boot_ns)? {
                    self.complete_link(work, lines, reply)?;
                }
            }
        }
        if self.staged.is_none() && (self.resample || clock()?.boot_ns >= self.next) {
            #[cfg(all(feature = "service", not(feature = "guest")))]
            self.attach_first_link(work, policy, bus)?;
            self.refresh(work, lines)?;
        }
        #[cfg(not(feature = "guest"))]
        let ctx = {
            let (source, core, primary_modes, primary_exposed) = context;
            let primary_modes = primary_modes.or_else(|| policy.profile.saved_modes());
            let waiting_for_lane = !self.service.in_flight()
                && self.service.reply_serial().is_none()
                && self.service.retained().is_some_and(|r| {
                    r.stage == service::net::PreparationStage::Waiting
                        && self.service.pending() == Some(r.op)
                });
            let available = self.staged.is_none()
                && (self.service.pending().is_none() || waiting_for_lane)
                && self.live.is_none()
                && self.directed.is_none()
                && self.link.uncertain().is_none()
                && self.files.uncertain().is_none()
                && self.recovery.pending().is_none()
                && self.recovery.uncertain().is_none()
                && self.service.uncertain().is_none();
            let radio_on = self.radio_on() == Some(true);
            #[cfg(not(feature = "service"))]
            if work.adapter_fixture() {
                work.observe_adapters(core, radio_on)?;
            }
            let ctx = crate::profiles::Context {
                source,
                core,
                profile_turn,
                lines,
                bus,
                policy,
                available,
                radio_on,
                primary_session: self
                    .sample
                    .is_some_and(|s| s.owner == Some(Slot::One) && s.session.is_some()),
                primary_modes,
                primary_exposed,
            };
            if self.profiles.poll(work, &ctx, &mut self.files)? {
                self.refresh(work, lines)?;
            }
            if self.profiles.awaiting_primary() {
                return Ok(());
            }
            ctx
        };
        if let Some(check) = self.request_confirm.filter(|_| self.staged.is_none()) {
            self.request_confirm = None;
            let now = clock()?.boot_ns;
            let selected = self.bindings[check.owner.slot as usize]
                .filter(|&b| b == check.owner && check.current(&self.service, now));
            #[cfg(not(feature = "guest"))]
            let selected = selected.filter(|&b| {
                (b.slot != Slot::Two
                    || !matches!(
                        self.profiles.status(b),
                        service::net::ProfileWork::Pending | service::net::ProfileWork::Disabled
                    ))
                    && self.profiles.idle()
                    && ctx.switch_ready(work, b)
            });
            #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
            if selected.is_none() && now >= self.switch_note {
                self.switch_note = now + 10_000_000_000;
                eprintln!(
                    "a22x-modemd: data switch to SIM{} waits (current={} idle={} ready={} profile={:?} {})",
                    check.owner.slot.number(),
                    check.current(&self.service, now),
                    self.profiles.idle(),
                    ctx.switch_ready(work, check.owner),
                    self.profiles.status(check.owner),
                    self.profiles.pending_reason(check.owner),
                );
            }
            if let Some(b) = selected {
                let second = self.snapshot(work, lines)?;
                #[cfg(not(feature = "guest"))]
                let apn = if b.slot == Slot::Two {
                    self.profiles.checked_apn(b, ctx.source, work)
                } else {
                    None
                };
                #[cfg(feature = "guest")]
                let apn = None;
                // HOME and policy checks can consume the rest of the wait.
                // The data service independently compares both lane views,
                // the profile, PS dwell and foreground operation before issue.
                if check.current(&self.service, clock()?.boot_ns) {
                    let update = self.service.confirm(b, second.files.now_ns, second, apn)?;
                    self.receive(work, update)?;
                }
            }
        }
        let mut held = self.staged.take();
        if held.is_some() {
            let issued = self.issue(
                work,
                lines,
                bus,
                policy,
                &mut held,
                #[cfg(not(feature = "guest"))]
                &ctx,
            );
            match (issued, held) {
                (Err(error @ (Error::InProgress | Error::Stale | Error::WrongState)), Some(e)) => {
                    return self.keep_unissued(work, lines, e, error);
                }
                (issued, _) => {
                    self.unissued = None;
                    issued?;
                }
            }
        }
        let update = self
            .service
            .step(bus, &bus.unique_name(), clock()?.boot_ns)?;
        self.receive(work, update)?;
        #[cfg(all(feature = "service", not(feature = "guest")))]
        self.recover_primary(work, &ctx)?;
        Ok(())
    }
}
