//! One MM scheduler owns a cellular IMS worker per line. Data polling updates
//! HOME first. Network observations and USSI use that same MM turn. No
//! preference, CP response or session is inferred from a UI property.
use crate::{
    admission::{service::Preferences, Admission},
    data,
    engine::{
        ims_scheduler::{
            self as scheduler,
            interface::{self, Interface},
            Scheduler,
        },
        ims_ussd,
        ims_work::Process,
        Work,
    },
    source::{Lines, Source},
};
use a22x_ims_line_native::{Line, Network};
use a22x_ims_live_ports as live;
use a22x_ims_runtime::{self as rt, Binding, Decision, Demand, Error, Slot};
use a22x_profile_service::Home;
use a22x_radio_core::access::{LTE, NR};
use a22x_telephony::backend::Backend;
use dbus::blocking::Connection;

#[path = "ims_access_cut.rs"]
mod access_cut;
#[path = "ims_stall.rs"]
mod stall;
// Without the feature no line ever has this way.
#[cfg_attr(not(any(test, feature = "swu")), allow(dead_code))]
#[path = "ims_air.rs"]
mod air;
#[path = "ims_history.rs"]
pub(super) mod history;
#[path = "ims_observation.rs"]
mod observation;
// Wi-Fi calling is not part of a release yet. The tests always have it.
#[cfg(all(feature = "swu", not(test)))]
#[path = "ims_wifi_host.rs"]
mod host;
#[cfg(any(test, feature = "swu"))]
#[path = "ims_wifi_probe.rs"]
mod probe;
#[cfg(any(test, feature = "swu"))]
#[path = "ims_swu.rs"]
mod swu;
#[cfg(any(test, feature = "swu"))]
#[path = "ims_wifi.rs"]
mod wifi;
use observation::{Check, Sample};
#[cfg(all(test, feature = "swu"))]
pub(super) use wifi::tests::Phone as WifiPhone;
#[path = "ims_routes.rs"]
mod routes;
use routes::{Ports, Routes};

type Result<T> = std::result::Result<T, Error>;
// Poll slow external preferences and radio snapshots independently of the
// D-Bus traffic rate. Timers, cancellations and private FDs stay immediate.
const IDLE_NS: u64 = 1_000_000_000;
const ACTIVE_NS: u64 = 150_000_000;

/// What the profile of a card says about its registration. The default is
/// what every registration had before there were profiles.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Wish {
    pub(super) security: a22x_ims_access::Security,
    pub(super) transport: a22x_ims_access::Transport,
    pub(super) registrar: Option<Box<str>>,
    pub(super) naming: a22x_ims_access::Naming,
    /// The operator takes and gives messages over IMS.
    pub(super) smsip: bool,
}

pub(super) struct Turn<'a> {
    pub(super) slot: Slot,
    pub(super) policy: &'a Admission,
    pub(super) bus: &'a Connection,
    pub(super) source: &'a Source,
    pub(super) lines: Lines,
    pub(super) bindings: [Option<Binding>; 2],
    pub(super) wishes: [Wish; 2],
    /// The same, also while the mobile radio is off.
    #[cfg(all(feature = "swu", not(test)))]
    pub(super) cards: [Option<Binding>; 2],
    /// The settings of the operator of each card.
    #[cfg(all(feature = "swu", not(test)))]
    pub(super) profiles: [Option<(Binding, a22x_carrier_profile::Profile)>; 2],
    pub(super) data: &'a mut data::Controller,
    pub(super) operators: &'a mut super::operator_display::Operators,
    pub(super) b: &'a mut Backend,
    pub(super) work: &'a mut Work,
    pub(super) scheduler: &'a mut Scheduler,
}

impl Turn<'_> {
    fn home(&self, owner: Binding) -> Option<Home> {
        self.data.line_home(owner)
    }

    fn circuit(&self) -> [Option<Binding>; 2] {
        Slot::ALL.map(|s| {
            let i = s as usize;
            self.bindings[i].filter(|b| {
                self.b.line(s).owner == *b
                    && self.b.line(s).state.unlocked()
                    && self.lines[i].is_some_and(|r| r.circuit)
            })
        })
    }

    fn selection(&self) -> Option<Selection> {
        if !self.policy.operational() {
            return None;
        }
        let prefs = self.policy.profile.ims_line_preferences(self.slot).ok()?;
        let owner = self.bindings[prefs.selected as usize]?;
        if owner.slot != prefs.selected
            || owner.generation == 0
            || self.b.line(owner.slot).owner != owner
            || !self.b.line(owner.slot).state.unlocked()
            || !prefs.switch_on
            || prefs.radio_blocked
        {
            return None;
        }
        let home = self.home(owner)?;
        Some(Selection { owner, home, prefs })
    }

    /// The same for a line whose IMS runs over Wi-Fi. The switch of VoLTE and
    /// flight mode are about the cell; the choice for Wi-Fi is the provider's.
    fn wifi_selection(&self, way: &Serving) -> Option<Selection> {
        let air = way.air.borrow();
        let owner = air.owner();
        if !air.serves()
            || !self.policy.operational()
            || owner.generation == 0
            || self.b.line(owner.slot).owner != owner
            || !self.b.line(owner.slot).state.unlocked()
        {
            return None;
        }
        let home = way.home;
        let prefs = self.policy.profile.ims_line_preferences(owner.slot).ok()?;
        Some(Selection {
            owner,
            home,
            prefs: prefs.over_wifi(),
        })
    }

    /// The selection a conversation keeps after VoLTE of its line was switched.
    /// The change takes effect at the first look after the call.
    fn during_call(&self, old: &Selection) -> Option<Selection> {
        let owner = old.owner;
        if !self.policy.operational()
            || !self.work.ims_voice_pending(self.b)
            || self.bindings[owner.slot as usize] != Some(owner)
            || self.b.line(owner.slot).owner != owner
            || !self.b.line(owner.slot).state.unlocked()
            || self.home(owner) != Some(old.home)
        {
            return None;
        }
        let now = self.policy.profile.ims_line_preferences(owner.slot).ok()?;
        let prefs = now.during_call(old.prefs)?;
        Some(Selection { prefs, ..*old })
    }

    /// The conditions of `can_start` which do not hold, as a bit mask.
    #[cfg(all(feature = "service", not(test)))]
    fn busy_parts(&mut self) -> u32 {
        let parts = [
            !self.scheduler.quiet(),
            self.work.ims_voice_pending(self.b),
            !self.work.client_clear(self.b, self.slot),
            !self.work.io().is_ok_and(|io| io.journal_idle().is_ok()),
            !self.policy.operational(),
        ];
        let own = (0..)
            .zip(parts)
            .fold(0, |m, (bit, busy)| m | u32::from(busy) << bit);
        own | self.data.busy_parts() << 8
    }

    /// The trial of a start beside a conversation of the other line.
    fn beside_call(&self) -> bool {
        self.policy.profile.ims_beside_call() && self.work.client_beside_call(self.b, self.slot)
    }

    /// No modem write is open. The lease of the sound of the other line's
    /// conversation is not one.
    fn port_free(&mut self, beside: bool) -> bool {
        let peer = self.b.line(peer_slot(self.slot)).owner;
        self.work.io().is_ok_and(|io| io.journal_idle().is_ok())
            || beside && self.work.circuit_journal(peer).is_ok()
    }

    /// For the client alone. A session is never opened beside a call.
    fn can_start_client(&mut self) -> bool {
        self.can_start()
            || self.beside_call()
                && self.scheduler.quiet()
                && self.data.retiring_idle()
                && !now().is_ok_and(|at| self.data.lane_moving(at))
                && self.port_free(true)
                && self.policy.operational()
    }

    fn can_start(&mut self) -> bool {
        self.scheduler.quiet()
            && !self.work.ims_voice_pending(self.b)
            && self.work.client_clear(self.b, self.slot)
            && self.data.retiring_idle()
            && !now().is_ok_and(|at| self.data.lane_moving(at))
            && self.work.io().is_ok_and(|io| io.journal_idle().is_ok())
            && self.policy.operational()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Selection {
    owner: Binding,
    home: Home,
    prefs: Preferences,
}

struct Running {
    selection: Selection,
    cid6_losses: Option<u32>,
    released: bool,
    confirmed_loss: bool,
    worker: u64,
    plan: std::sync::Arc<live::DialPlan>,
}

impl Serving {
    fn access(
        &mut self,
        line: &a22x_ims_line_native::Line,
        home: Home,
        now: u64,
    ) -> Option<routes::provider::Access> {
        #[cfg(any(test, feature = "swu"))]
        {
            let net = self.net.take()?;
            routes::provider::Access::over_wifi(line, home.as_str(), net, self.node, now).ok()
        }
        #[cfg(not(any(test, feature = "swu")))]
        {
            let _ = (line, home, now, &mut self.net);
            None
        }
    }
}

impl Running {
    fn current(&self, process: Process, selected: Option<Selection>) -> bool {
        process.owner == self.selection.owner
            && process.worker == self.worker
            && selected == Some(self.selection)
            && !process.closing()
    }

    fn notice_release(&mut self, sample: Option<&Sample>) -> bool {
        self.released |= sample.is_some_and(|s| s.ended(self.cid6_losses));
        self.confirmed_loss |=
            sample.is_some_and(|s| s.released_since(self.selection.owner, self.cid6_losses));
        self.released
    }
}

#[derive(Default)]
pub(super) struct Driver {
    lines: [Client; 2],
    ports: Option<Ports>,
    next: usize,
    shutdown_started: bool,
    #[cfg(all(feature = "swu", not(test)))]
    wifi: Option<wifi::Provider>,
    #[cfg(all(feature = "swu", not(test)))]
    voice: Option<std::rc::Rc<std::cell::RefCell<crate::wifi_sound::Voice>>>,
    #[cfg(all(feature = "swu", not(test)))]
    voice_tried: bool,
    /// What a sleeping phone does for a line over Wi-Fi.
    #[cfg(all(feature = "swu", not(test)))]
    awake: (crate::wifi_awake::Awake, crate::wifi_awake::Linux),
    /// The last home of each card, which flight mode takes away.
    #[cfg(all(feature = "swu", not(test)))]
    homes: [Option<(Binding, Home)>; 2],
    #[cfg(all(feature = "service", not(test)))]
    announced: [bool; 2],
}

/// What the provider hands over with a tunnel.
struct Serving {
    /// Of the card. With the mobile radio off nobody else knows it.
    home: Home,
    air: air::Shared,
    /// Taken by the one registration owner of this way.
    net: Option<Box<dyn a22x_ims_access::Net>>,
    #[cfg_attr(not(any(test, feature = "swu")), allow(dead_code))]
    node: [u8; 6],
}

struct Pair<'a> {
    ports: &'a mut Option<Ports>,
    peer: &'a mut Routes,
    peer_running: Option<&'a Running>,
    /// The other line is polled after this one in the same pass.
    later: bool,
}

fn registered_peer(p: Process, owner: Binding, worker: u64) -> bool {
    p.accepts(owner, worker) && p.registered && p.registration.is_some_and(|epoch| epoch != 0)
}

fn peer_slot(slot: Slot) -> Slot {
    match slot {
        Slot::One => Slot::Two,
        Slot::Two => Slot::One,
    }
}

// An explicit negative is meaningful only on a running, matching
// worker. A stale worker, release, shutdown or ambiguous receipt is
// unknown. Do not query the network or wake a worker on a desktop read.
fn registration_for(process: Process, owner: Binding, worker: u64, released: bool) -> Option<bool> {
    if released || worker == 0 || !process.accepts(owner, worker) {
        return None;
    }
    match (process.registered, process.registration) {
        (true, Some(epoch)) if epoch != 0 => Some(true),
        (false, None) => Some(false),
        _ => None,
    }
}

impl Driver {
    /// Over the cell. The way over Wi-Fi has its own words.
    pub(super) fn registration(&self, work: &Work, owner: Binding) -> Option<bool> {
        let client = &self.lines[owner.slot as usize];
        if self.shutdown_started || client.air.is_some() {
            return None;
        }
        let line = client.running.as_ref()?;
        if line.selection.owner != owner || line.confirmed_loss {
            return None;
        }
        registration_for(
            work.ims_process_for(owner.slot).ok()??,
            owner,
            line.worker,
            line.released,
        )
    }

    /// Why this very card has no registration, and when it is tried again.
    pub(super) fn history(&self, owner: Binding) -> Option<history::History> {
        Some(self.lines[owner.slot as usize].history).filter(|h| h.owned(owner))
    }
}

#[cfg(test)]
#[test]
fn desktop_ims_is_a_current_grant_for_one_specific_line() {
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 3,
        };
        let other = Binding {
            slot: Slot::ALL[1 - slot as usize],
            ..owner
        };
        let next = Binding {
            generation: 4,
            ..owner
        };
        let grant = Process {
            owner,
            worker: 7,
            phase: rt::Phase::Running,
            ready: true,
            registered: true,
            registration: Some(11),
        };
        for registered in [true, false] {
            for epoch in [None, Some(0), Some(11)] {
                let current = Process {
                    registered,
                    registration: epoch,
                    ..grant
                };
                let expected = match (registered, epoch) {
                    (true, Some(11)) => Some(true),
                    (false, None) => Some(false),
                    _ => None,
                };
                assert_eq!(registration_for(current, owner, 7, false), expected);
                for mismatch in [other, next] {
                    assert_eq!(registration_for(current, mismatch, 7, false), None);
                }
                for worker in [0, 8] {
                    assert_eq!(registration_for(current, owner, worker, false), None);
                }
                assert_eq!(registration_for(current, owner, 7, true), None);
                assert_eq!(
                    registration_for(
                        Process {
                            ready: false,
                            ..current
                        },
                        owner,
                        7,
                        false
                    ),
                    None
                );
                for phase in [rt::Phase::Starting, rt::Phase::Exited] {
                    assert_eq!(
                        registration_for(Process { phase, ..current }, owner, 7, false),
                        None
                    );
                }
            }
        }
        assert_eq!(
            Driver::default().registration(&Work::new(None), owner),
            None
        );
    }
}

impl Driver {
    pub(super) fn sec_scan(&mut self, scan: crate::wire::ims_cp_receipt::Scan) {
        for line in &mut self.lines {
            line.routes.sec_scan(scan);
        }
    }

    pub(super) fn sec(&mut self, event: &crate::transport::Event) {
        for line in &mut self.lines {
            line.sec(event);
        }
    }

    pub(super) fn fds(&self) -> impl Iterator<Item = std::os::fd::RawFd> + '_ {
        let lines = self.lines.iter().flat_map(Client::fds);
        #[cfg(all(feature = "swu", not(test)))]
        let lines = lines.chain(self.wifi.iter().flat_map(wifi::Provider::fds));
        #[cfg(all(feature = "swu", not(test)))]
        let lines = lines.chain(self.voice.iter().flat_map(|v| {
            let fds: Vec<_> = v.borrow().fds().collect();
            fds
        }));
        #[cfg(all(feature = "swu", not(test)))]
        let lines = lines.chain(self.awake.1.fd());
        lines
    }

    pub(super) fn idle(&self) -> bool {
        self.lines.iter().all(Client::idle)
    }

    pub(super) fn deadline(&self) -> Option<u64> {
        let lines = self.lines.iter().filter_map(Client::deadline);
        lines.chain(self.wifi_deadline()).min()
    }

    pub(super) fn rest_deadline(&self) -> Option<u64> {
        let lines = self.lines.iter().filter_map(Client::rest_deadline);
        lines.chain(self.wifi_deadline()).min()
    }

    #[cfg(all(feature = "swu", not(test)))]
    fn wifi_deadline(&self) -> Option<u64> {
        self.wifi.as_ref().and_then(wifi::Provider::deadline)
    }

    #[cfg(not(all(feature = "swu", not(test))))]
    fn wifi_deadline(&self) -> Option<u64> {
        None
    }

    /// Candidate only for the extra turn just before a poll. A running
    /// peer must already be steady, have a live matching worker and keep
    /// its exact preferences. No grant is made or extended by these checks.
    pub(super) fn idle_sample(
        &self,
        work: &Work,
        confirm: impl Fn(Binding, Home, Preferences) -> bool,
    ) -> Option<u64> {
        let peers = self.steady(work, confirm)?;
        self.lines
            .iter()
            .zip(peers)
            .filter(|(client, peer)| peer.is_none() && client.next_sample != 0)
            .map(|(client, _)| client.next_sample)
            .min()
    }

    /// The two workers and their published registration epochs. A client
    /// that is starting, missing, changing interface, or leaving is busy.
    pub(super) fn steady(
        &self,
        work: &Work,
        confirm: impl Fn(Binding, Home, Preferences) -> bool,
    ) -> Option<crate::modes::Workers> {
        if self.shutdown_started {
            return None;
        }
        let mut peers = [None; 2];
        for slot in Slot::ALL {
            let client = &self.lines[slot as usize];
            if client.elsewhere {
                return None;
            }
            if client.unseen.is_some() || !client.iface.idle() || client.leaving.is_some() {
                return None;
            }
            match (&client.running, work.ims_process_for(slot).ok()?) {
                (None, None) if client.idle() => {}
                (Some(r), Some(p))
                    if !r.released
                        && r.selection.owner.slot == slot
                        && registered_peer(p, r.selection.owner, r.worker)
                        && confirm(r.selection.owner, r.selection.home, r.selection.prefs) =>
                {
                    peers[slot as usize] = Some((p.worker, p.registration?));
                }
                _ => return None,
            }
        }
        Some(peers)
    }

    /// The shared modem counters need not move when an IMS link goes
    /// away. Observe the registered peer without publishing or renewing it.
    pub(super) fn same_network(
        &self,
        policy: &Admission,
        bus: &Connection,
        source: &Source,
        lines: Lines,
    ) -> bool {
        self.lines.iter().all(|client| {
            let Some(r) = &client.running else {
                return true;
            };
            let check = Check {
                policy,
                bus,
                source,
                lines,
                prefs: r.selection.prefs,
                air: client.air.as_ref().map(|s| &s.air),
            };
            check.read(r.selection.owner).is_ok_and(|sample| {
                !r.released
                    && !sample.ended(r.cid6_losses)
                    && client.routes.same_network(r.worker, &sample)
            })
        })
    }

    /// The cards which have to be read again, once each. That ends all work
    /// of the line, so it waits for a call of either line, also for one which
    /// is still a draft, and for a message or dialogue of its own. The
    /// registration of the other line does not hold it. Something which stays
    /// open for ever must not keep the line without IMS either: after a while
    /// only a call counts.
    pub(super) fn renewals(&mut self, work: &Work, b: &Backend, at: u64) -> [bool; 2] {
        Slot::ALL.map(|slot| {
            let asked = &mut self.lines[slot as usize].renew;
            let Some(since) = *asked else {
                return false;
            };
            let late = at.saturating_sub(since) >= RENEW_WAIT_NS;
            let free = work.client_clear(b, slot) || (late && !work.ims_voice_pending(b));
            if free {
                *asked = None;
            }
            free
        })
    }

    #[cfg(test)]
    pub(super) fn ask_renewal(&mut self, at: u64) {
        for line in &mut self.lines {
            line.renew = Some(at);
        }
    }

    /// The non-sample deadlines still get the normal advance turn.
    pub(super) fn timers(&self) -> Option<u64> {
        self.lines.iter().filter_map(|line| line.timers(None)).min()
    }

    pub(super) fn interrupt(&mut self, work: &mut Work, b: &Backend, owner: Binding) -> Result<()> {
        self.lines[owner.slot as usize].interrupt(work, b, owner)
    }

    fn line(&mut self, slot: Slot) -> (&mut Client, Pair<'_>) {
        let [first, second] = &mut self.lines;
        let (here, other) = match slot {
            Slot::One => (first, second),
            Slot::Two => (second, first),
        };
        (
            here,
            Pair {
                ports: &mut self.ports,
                peer: &mut other.routes,
                peer_running: other.running.as_ref(),
                later: false,
            },
        )
    }

    pub(super) fn poll(&mut self, mut t: Turn<'_>) -> Result<()> {
        if self.shutdown_started {
            return Err(Error::Stale);
        }
        // Never carry a dial observation over a skipped or failed turn.
        t.work.volte_clear();
        let first = Slot::ALL[self.next];
        self.next ^= 1;
        for slot in [first, peer_slot(first)] {
            t.slot = slot;
            let access = t.lines[slot as usize].map_or(0, |l| l.access);
            let gone = t.lines[slot as usize]
                .is_some_and(|l| l.card == a22x_profile_native::Status::Absent);
            let idle = gone || on_older(access, false);
            t.work.watch_sound(slot, idle, now()?);
            let owner = t.b.line(slot).owner;
            let asks = !gone && owner.generation != 0 && t.work.asks(now()?);
            if asks && routes::provider::Port::new(&mut t, owner).ask() {
                t.work.asked(now()?);
            }
            let (line, mut pair) = self.line(slot);
            pair.later = slot == first;
            let turn = line.poll(&mut t, &mut pair);
            line.remember(&t);
            turn?;
        }
        // Record overlap only after both clients have been polled. A
        // worker PID or a radio link is not a registration grant.
        #[cfg(all(feature = "service", not(test)))]
        {
            let mut active = [false; 2];
            for slot in Slot::ALL {
                let i = slot as usize;
                // The cellular observation cannot authorize IWLAN. A separate
                // provider must supply a current per-SIM policy and link.
                let cell = self.lines[i].air.is_none();
                let line = access_cut::project(
                    slot,
                    t.bindings[i],
                    t.work.ims_process_for(slot)?.filter(|_| cell),
                    self.lines[i]
                        .running
                        .as_ref()
                        .filter(|r| cell && !r.released)
                        .map(|r| (r.selection.owner, r.worker)),
                    None,
                );
                active[i] = line.is_some_and(|l| l.cellular == access_cut::Cellular::Registered);
            }
            #[cfg(feature = "swu")]
            self.wifi_turn(&mut t);
            if self.announced != active {
                self.announced = active;
                eprintln!(
                    "a22x-modemd: IMS registered SIM1={} SIM2={}",
                    active[0], active[1]
                );
            }
        }
        Ok(())
    }

    pub(super) fn shutdown(&mut self, mut t: Turn<'_>, begin: bool) -> Result<bool> {
        if begin {
            t.work.volte_clear();
            self.lines.iter_mut().for_each(Client::part);
        }
        // Only SIM2 has a nonblocking interface configurator. Complete that
        // exact receipt before asking the shared runtime to stop both lanes.
        if !self.shutdown_started {
            for slot in Slot::ALL {
                t.slot = slot;
                if !self.lines[slot as usize].close_interface(&mut t)? {
                    return Ok(false);
                }
                if let Some(p) = t.work.ims_process_for(slot)? {
                    t.work.ims_ussd_reset(p.owner, p.worker)?;
                }
            }
            t.work.ims_shutdown()?;
            self.shutdown_started = true;
        }
        for slot in Slot::ALL {
            t.slot = slot;
            let (line, mut pair) = self.line(slot);
            if line.pump(&mut t, &mut pair)? {
                return Ok(false);
            }
        }
        let done = self.idle() && t.scheduler.idle(t.work);
        // The withdrawal of a line over Wi-Fi still needs its tunnel.
        #[cfg(all(feature = "swu", not(test)))]
        if let Some(wifi) = &mut self.wifi {
            wifi.carry(now()?);
            if done {
                wifi.stop(now()?);
                self.wifi = None;
            }
        }
        #[cfg(all(feature = "swu", not(test)))]
        if done {
            self.asleep();
        }
        Ok(done)
    }
}

#[derive(Default)]
struct Client {
    iface: Interface,
    primary: interface::primary::Monitor,
    running: Option<Running>,
    routes: Routes,
    /// Since when the session of SIM1 has an address without its routes.
    unrouted: Option<u64>,
    /// The last worker has ended, its binding is still being withdrawn. The
    /// Contact of a next registration is the same, so it has to wait.
    leaving: Option<routes::provider::Access>,
    /// Since when, and whether somebody waits for its end.
    leaving_since: u64,
    hurry: bool,
    next_sample: u64,
    /// This line still has a path over Wi-Fi.
    elsewhere: bool,
    /// The user wants Wi-Fi first, and it is ready for this line.
    yields: bool,
    /// Since when this line has only an older network than LTE.
    older: Option<u64>,
    /// The way over Wi-Fi which this client serves.
    air: Option<Serving>,
    /// Since when the running client has had no usable sample.
    unseen: Option<u64>,
    /// Since when no sample of it stood still long enough to be published.
    moving: Option<u64>,
    /// A circuit call of this line was up while it had no registration.
    circuit: bool,
    doubt: Doubt,
    first: First,
    silence: Silence,
    stall: stall::Stall,
    /// Its card has to be read again, see `stall`.
    renew: Option<u64>,
    /// A call existed at the last sample.
    voice: bool,
    /// This line had a number waiting to be dialed at the last sample.
    draft: bool,
    last_turn: u64,
    /// For the user only. No decision of this service reads it.
    history: history::History,
    /// The last described state, so that only a change is written down.
    #[cfg(all(feature = "service", not(test)))]
    iface_told: String,
    #[cfg(all(feature = "service", not(test)))]
    iface_pause: Option<u64>,
    #[cfg(all(feature = "service", not(test)))]
    iface_refused: bool,
    #[cfg(all(feature = "service", not(test)))]
    start_told: String,
    #[cfg(all(feature = "service", not(test)))]
    told: Option<(bool, bool, bool, bool, bool, u32)>,
}

fn demand(sample: &Sample, interface_busy: bool, voice_busy: bool) -> Demand {
    Demand {
        selected: true,
        switch_on: true,
        radio_blocked: false,
        sim_ready: sample.ready(),
        standalone_call: voice_busy,
        interface_helper: interface_busy,
        interface_retry: false,
        sim2_ready: sample.connected(),
    }
}

/// A refused head uses up its turn and leaves a refusal record. That is the
/// normal end of an action whose epoch, worker or deadline is over, such as
/// the cleanup after a failed registration. It must not end the service.
/// How long a running client goes on without a usable radio sample.
const UNSEEN_NS: u64 = 8_000_000_000;
/// A withdrawal without an answer keeps the line from the way over Wi-Fi no
/// longer than for its first repetition. The registrar replaces the binding
/// with the new one of the same device, or it runs out.
const GOODBYE_NS: u64 = 7_000_000_000;
/// Without an LTE cell the withdrawal has no way to the network at all.
const UNHEARD_NS: u64 = 2_000_000_000;
fn goodbye(way: bool) -> u64 {
    if way {
        GOODBYE_NS
    } else {
        UNHEARD_NS
    }
}

/// The line is only on 2G or 3G. Both lines are the same here, whatever the
/// modem still shows of their sessions.
fn on_older(access: u32, circuit_call: bool) -> bool {
    access != 0 && access & (LTE | NR) == 0 && !circuit_call
}

/// A call which nobody has answered by then, after LTE has gone, starts anew
/// over the circuit.
const HOPELESS_NS: u64 = 2_000_000_000;

/// The INVITE left just before LTE did. As long as the network has not said
/// one word to it the call can still go over the circuit of the older
/// network, as Android does it. The client gets the end of its request here,
/// because a transport which has failed is one (RFC 3261 §8.1.3.1).
fn leave_unanswered(
    routes: &Routes,
    work: &mut Work,
    b: &Backend,
    owner: Binding,
    (older, circuit): (Option<u64>, Option<Binding>),
    at: u64,
) {
    let sent = older.and(routes.unanswered());
    let call = sent.and_then(|_| work.volte_unanswered(b, owner));
    let call = call.filter(|_| circuit == Some(owner));
    work.volte_expect_retry(owner, call);
    let (Some(older), Some(sent), Some(_)) = (older, sent, call) else {
        return;
    };
    if at >= older.max(sent).saturating_add(HOPELESS_NS) && routes.give_up() {
        #[cfg(not(test))]
        eprintln!(
            "a22x-modemd: outgoing SIM{} LTE is gone and nobody has answered, over the circuit",
            owner.slot.number()
        );
    }
}

/// The next look while a dial waits for the serving cell.
const PLACE_NS: u64 = 30_000_000;

/// The routes are seen on a best effort. A link which never shows them is
/// used as before once the service which sets them had its regular look.
const UNROUTED_NS: u64 = 6_000_000_000;

fn hold_unrouted(since: &mut Option<u64>, bare: bool, at: u64) -> bool {
    if !bare {
        *since = None;
        return false;
    }
    at.saturating_sub(*since.get_or_insert(at)) < UNROUTED_NS
}

/// Name the step of a VoLTE turn that ended. Fixed labels only.
fn step<T>(label: &str, result: Result<T>) -> Result<T> {
    #[cfg(all(feature = "service", not(test)))]
    if let Err(e) = &result {
        if !matches!(e, Error::InProgress) {
            eprintln!("a22x-modemd: IMS step {label} {e:?}");
        }
    }
    #[cfg(any(not(feature = "service"), test))]
    let _ = label;
    result
}

fn settled(turn: Result<scheduler::Progress>) -> Result<()> {
    match turn {
        Ok(_) | Err(Error::Stale | Error::WrongState | Error::Timeout) => Ok(()),
        Err(error) => Err(error),
    }
}

/// See `Work::ims_drain_failed`. A client which is cut off can not end its
/// calls. The other side hears of it here, in either case: from a line in
/// doubt, and from both lines of a service which is about to end.
fn drained(t: &mut Turn<'_>, here: &Routes, other: &Routes) -> Result<bool> {
    let drains = t.work.ims_drain_failed(t.b, t.scheduler);
    for (slot, routes) in [(t.slot, here), (peer_slot(t.slot), other)] {
        let words = t.work.ims_farewell(slot);
        if words.is_empty() {
            continue;
        }
        #[cfg(all(feature = "service", not(test)))]
        eprintln!("a22x-modemd: IMS SIM{} ends its calls", slot.number());
        let owner = t.b.line(slot).owner;
        let _ = routes.farewell(&words, &mut routes::provider::Port::new(t, owner));
    }
    drains
}

/// A message in all its parts and a dialogue are over long before.
const RENEW_WAIT_NS: u64 = 600_000_000_000;

fn now() -> Result<u64> {
    Ok(rt::clock()?.boot_ns)
}

/// The second look at the radio, right before the worker is told, differed
/// from the first one. Nothing was written and the reservation is settled
/// (anything else comes back as Aborted): the next sample decides, 150 ms
/// later. The registration and its bearer are not in question.
fn unmoved<T>(sent: Result<T>, moved: bool) -> Result<Option<T>> {
    match sent {
        Err(Error::Stale | Error::Rejected) if moved => Ok(None),
        other => other.map(Some),
    }
}

/// A radio which never stands still is given up like one without a sample.
fn observed(
    since: Option<u64>,
    at: u64,
    moved: bool,
    result: Result<()>,
) -> (Option<u64>, Result<()>) {
    if !moved || result.is_err() {
        return (None, result);
    }
    let first = since.unwrap_or(at);
    if at.saturating_sub(first) >= UNSEEN_NS {
        (None, Err(Error::Stale))
    } else {
        (Some(first), Ok(()))
    }
}

/// During a circuit call the client of the same line cannot register, and
/// each attempt lengthens its pause, up to 15 min. When the call has ended,
/// one new client starts without that history. Not in the middle of an
/// attempt, and never for a line which is registered.
fn after_circuit(seen: &mut bool, call: bool, p: Process, quiet: bool) -> bool {
    if p.registered {
        *seen = false;
    } else if call {
        *seen = true;
    } else if quiet && p.ready && !p.closing() && p.registration.is_none() {
        return std::mem::take(seen);
    }
    false
}

fn chance() -> Option<u64> {
    use a22x_ims_access::Entropy;
    a22x_ims_access::Urandom::open().ok()?.word().ok()
}

/// Every client registers from other ports than the one before it. By chance
/// and not by the clock, which says the same after each boot.
fn fresh_line(at: u64, admitted: impl FnOnce() -> Option<Line>) -> Option<Line> {
    let mut line = admitted()?;
    line.move_ports(chance().unwrap_or(at));
    Some(line)
}

/// The operator opened no connection for a call, so it may have forgotten the
/// registration under it. After the call one new client asks for another one,
/// with other ports. The old one first waits for what the network may still
/// say about that INVITE: only it can cancel a phone that rings too late. If
/// the new registration does not help either, the next try waits.
#[derive(Default)]
struct Doubt {
    quiet: Option<u64>,
    last: Option<u64>,
}

impl Doubt {
    const LATE_NS: u64 = 30 * 1_000_000_000;
    const PAUSE_NS: u64 = 600 * 1_000_000_000;

    fn renews(&mut self, doubted: bool, p: Process, quiet: bool, at: u64) -> bool {
        if !doubted || !quiet || !p.registered || p.closing() {
            self.quiet = None;
            return false;
        }
        let since = *self.quiet.get_or_insert(at);
        let due = at.saturating_sub(since) >= Self::LATE_NS
            && self
                .last
                .is_none_or(|t| at.saturating_sub(t) >= Self::PAUSE_NS);
        if due {
            *self = Self {
                quiet: None,
                last: Some(at),
            };
        }
        due
    }
}

/// The trial terms hold for a whole call: a repeated INVITE has to stay the
/// same. They are read while no call exists and once when one begins.
fn terms_due(seen: &mut bool, voice: bool) -> bool {
    !std::mem::replace(seen, voice) || !voice
}

/// No proxy of the session has answered a first registration. The stock
/// firmware closes the session after the last proxy and opens another one
/// (RegistrationGovernorEur.handleTimeoutError, DZC3). So does each line, at
/// once the first time and then with growing pauses. In between the worker tries
/// again on the same session after its own pauses.
#[derive(Default)]
struct Silence {
    due: bool,
    closes: usize,
    last: u64,
    /// Since when the session has no address.
    blank: Option<u64>,
}

impl Silence {
    const BLANK_NS: u64 = 20_000_000_000;
    /// Our own choice: the stock pauses are 30 s to 60 s after 128 s.
    const PAUSES: [u64; 4] = [0, 120, 300, 900];

    fn note(&mut self, unheard: bool, registered: bool) {
        if registered {
            *self = Self::default();
        }
        self.due |= unheard;
    }

    /// The session of SIM1 is open and brings no address. SIM2 has the same
    /// rule in `Completion`. The first seconds belong to the helper, which
    /// asks the router every two seconds.
    fn blank(&mut self, blank: bool, at: u64) {
        if !blank {
            self.blank = None;
        } else if at.saturating_sub(*self.blank.get_or_insert(at)) >= Self::BLANK_NS {
            self.blank = Some(at);
            self.due = true;
        }
    }

    fn renews(&self, at: u64) -> bool {
        let pause = Self::PAUSES[self.closes.min(Self::PAUSES.len() - 1)];
        self.due && at.saturating_sub(self.last) >= pause * 1_000_000_000
    }

    /// The close command is out. True for the first one.
    fn closed(&mut self, at: u64) -> bool {
        (self.due, self.last) = (false, at);
        self.closes += 1;
        self.closes == 1
    }
}

/// The module opens the IMS session of SIM1 3.3 s after the internet session
/// of either SIM. On three of four starts where the session of SIM2 opened in
/// the same second, that of SIM1 came 4 s to 6 s late, right with the first
/// REGISTER of SIM2, which then had no answer for up to 24 s. Why is not
/// known. So one session opens after the other. This looks at the opening
/// alone, never at a registration, and holds SIM2 back only once.
#[derive(Default)]
struct First {
    /// Since when there is an internet session.
    internet: Option<u64>,
    /// Since when SIM2 waits.
    held: Option<u64>,
}

impl First {
    const WINDOW_NS: u64 = 5_000_000_000;
    const LIMIT_NS: u64 = 2_500_000_000;

    /// `pending`: SIM1 is on LTE and the module has not opened its session.
    fn due(&mut self, internet: bool, pending: bool, at: u64) -> bool {
        if !internet {
            self.internet = None;
            return false;
        }
        let since = *self.internet.get_or_insert(at);
        pending && at.saturating_sub(since) < Self::WINDOW_NS
    }

    /// SIM2 could send its command now, and the session of SIM1 is due.
    fn holds(&mut self, at: u64) -> bool {
        at.saturating_sub(*self.held.get_or_insert(at)) < Self::LIMIT_NS
    }
}

/// The next regular sample, unless a steady client leaves it to a turn.
fn pace(next_sample: u64, steady: bool) -> Option<u64> {
    (next_sample != 0 && !steady).then_some(next_sample)
}

impl Client {
    /// Write down what this turn has shown about the registration.
    fn remember(&mut self, t: &Turn<'_>) {
        let owner = t.bindings[t.slot as usize];
        self.history.follow(owner);
        let (Some(owner), Ok(at)) = (owner, now()) else {
            return;
        };
        let running = self.running.as_ref().filter(|r| r.selection.owner == owner);
        let process = t.work.ims_process_for(owner.slot).ok().flatten();
        if let Some(r) = running {
            self.history.worker(r.worker);
        }
        if self.air.is_some() {
            // This is the history of the line on the cell.
            self.routes.entries();
            return;
        }
        for (entry, at) in self.routes.entries() {
            self.history.entry(entry, at);
        }
        let registered = running
            .zip(process)
            .filter(|(r, _)| !r.confirmed_loss)
            .and_then(|(r, p)| registration_for(p, owner, r.worker, r.released));
        self.history.state(registered, at);
    }

    fn sec(&mut self, event: &crate::transport::Event) {
        self.routes.sec(event);
    }

    pub(super) fn fds(&self) -> impl Iterator<Item = std::os::fd::RawFd> + '_ {
        let access = self.routes.access_fds();
        let leaving = self.leaving.iter().flat_map(|a| a.fds());
        self.routes
            .fds()
            .iter()
            .copied()
            .chain(access)
            .chain(leaving)
    }

    /// The first part which is not idle yet.
    #[cfg(all(feature = "swu", not(test)))]
    pub(super) fn waits(&self) -> Option<&'static str> {
        [
            (self.running.is_some(), "client"),
            (self.leaving.is_some(), "withdrawal"),
            (!self.iface.idle(), "interface"),
            (!self.routes.idle(), "routes"),
        ]
        .into_iter()
        .find_map(|(busy, part)| busy.then_some(part))
    }

    pub(super) fn idle(&self) -> bool {
        self.running.is_none() && self.iface.idle() && self.routes.idle() && self.leaving.is_none()
    }

    pub(super) fn deadline(&self) -> Option<u64> {
        self.timers(pace(self.next_sample, false))
    }

    /// The deadline a left-out turn must still keep. Every turn samples a
    /// running client again, so its 150 ms sample is a pace, not a timer.
    /// While the client is steady it waits for the next regular turn; the
    /// worker's descriptors, the radio counters and its own timers still
    /// get a turn at once. A sample that has gone missing keeps the pace.
    pub(super) fn rest_deadline(&self) -> Option<u64> {
        let steady = self.running.is_some()
            && self.unseen.is_none()
            && self.iface.idle()
            && self.leaving.is_none();
        self.timers(pace(self.next_sample, steady))
    }

    fn timers(&self, sample: Option<u64>) -> Option<u64> {
        self.iface
            .deadline_ns()
            .into_iter()
            .chain(sample)
            .chain(self.routes.deadline())
            .chain(self.leaving.as_ref().and_then(|a| a.deadline()))
            .min()
    }

    pub(super) fn interrupt(&mut self, work: &mut Work, b: &Backend, owner: Binding) -> Result<()> {
        work.volte_clear_line(owner.slot);
        self.next_sample = 0;
        if owner.slot == Slot::Two {
            self.iface.end_renewal();
        }
        if self.iface.holds(owner) {
            let mut gate = interface::Guard::new(work, b, |_, _, _, _| Err(Error::Stale));
            self.iface.interrupt(&mut gate)?;
        }
        if self
            .running
            .as_ref()
            .is_some_and(|r| r.selection.owner == owner)
        {
            self.routes.interrupt(owner)?;
        }
        if let Some(access) = self.leaving.take_if(|a| a.owner().0 == owner) {
            access.revoke();
        }
        Ok(())
    }

    /// Keep the owner of this line until all its receipts have drained.
    /// The service stops. The user waits for the phone to go off or to start
    /// again, so no withdrawal takes long, also one that has begun already.
    fn part(&mut self) {
        self.next_sample = 0;
        self.iface.end_renewal();
        self.routes.suspend();
        self.routes.hurry();
        if let Some(access) = &self.leaving {
            access.hurry();
        }
    }

    /// Why this client has to make room for a new one, if it has to.
    fn renewal(
        &mut self,
        call: bool,
        p: Process,
        quiet: bool,
        draft: bool,
        at: u64,
    ) -> Option<&'static str> {
        let circuit = after_circuit(&mut self.circuit, call, p, quiet);
        let doubted = self.routes.doubted();
        if self.doubt.renews(doubted, p, quiet && !draft, at) {
            // Perhaps nobody answers there any more.
            self.routes.hurry();
            return Some("a call without a connection");
        }
        circuit.then_some("a circuit call")
    }

    fn stop(t: &mut Turn<'_>, process: Process) -> Result<()> {
        t.work.ims_ussd_reset(process.owner, process.worker)?;
        if process.closing() {
            return Ok(());
        }
        let current = t.b.line(process.owner.slot).owner;
        match t.work.ims_decision(t.b, current, Demand::default())? {
            Decision::Stop(old) | Decision::Revoke(old) if old == process.owner => {
                t.work.ims_update(t.b, current, Demand::default())?;
                Ok(())
            }
            Decision::Wait(rt::Wait::Draining) => Ok(()),
            _ => Err(Error::Stale),
        }
    }

    /// A step of the IMS session of SIM2 has failed or has no known end.
    fn recover(&mut self, t: &mut Turn<'_>, at: u64, seen: &interface::Observation) {
        use interface::Recovery;
        let recovery = self.iface.recover(at, seen);
        #[cfg(all(feature = "service", not(test)))]
        match recovery {
            // The step and its end, without any address.
            Recovery::Paused { pause } => eprintln!(
                "a22x-modemd: SIM2 IMS step {:?} failed (exit {:?}), it begins again in {} s",
                self.iface.last_action(),
                self.iface.last_exit(),
                pause / 1_000_000_000
            ),
            Recovery::Close => eprintln!("a22x-modemd: SIM2 IMS session is closed after its step"),
            Recovery::Anew { close } => {
                eprintln!("a22x-modemd: SIM2 IMS session begins again (close={close})")
            }
            Recovery::Waiting => (),
        }
        if matches!(recovery, Recovery::Close | Recovery::Anew { close: true }) {
            // The modem has at most this one open, and nobody uses it.
            let _closed = t.work.io().and_then(|io| {
                io.control(crate::transport::Control::ImsClose(a22x_n084_io::Slot::Two))
            });
            #[cfg(all(feature = "service", not(test)))]
            if let Err(error) = _closed {
                eprintln!("a22x-modemd: SIM2 IMS session not closed ({error:?})");
            }
        }
    }

    fn interface(
        &mut self,
        t: &mut Turn<'_>,
        check: Option<&Check<'_>>,
        sample: Option<&Sample>,
    ) -> Result<bool> {
        let active = !self.iface.idle();
        let current = sample.and_then(Sample::interface);
        let at = now()?;
        let pending = !interface::opened(Slot::One)
            && t.lines[Slot::One as usize]
                .is_some_and(|r| r.packet == 2 && r.access & a22x_radio_core::access::LTE != 0);
        let due = self.first.due(t.data.session_open(), pending, at);
        let mut waited = false;
        let mut first = || {
            waited = due && self.first.holds(at);
            waited
        };
        let again = self.iface.again();
        let card = current
            .as_ref()
            .map(|o| (o.generation.run_ns, o.generation.epoch, o.closed));
        let mut gate = interface::Guard::new(t.work, t.b, |io, before, finishing, action| {
            check
                .ok_or(Error::Stale)?
                .confirm_interface(io, before, finishing, action)
        })
        .again(again);
        if t.policy.operational() && check.is_some() && current.is_some() {
            gate = gate.with_pdn(&t.policy.profile).after(&mut first);
        }
        #[cfg(all(feature = "service", not(test)))]
        let visited = current.as_ref().is_some_and(|o| o.ps == 6);
        let seen = current.clone();
        let result = self
            .iface
            .turn(now()?, current, &t.policy.profile, &mut gate);
        if waited {
            self.next_sample = at.saturating_add(ACTIVE_NS);
        }
        #[cfg(all(feature = "service", not(test)))]
        {
            let refused = self.iface.refused();
            if std::mem::replace(&mut self.iface_refused, refused) != refused && refused {
                let place = if visited { " in roaming" } else { "" };
                eprintln!(
                    "a22x-modemd: SIM2 stays without IMS, the network gives no IMS connection{place}; its calls use the circuit network, next try in an hour or on a new connection"
                );
            }
        }
        if self.iface.fault() {
            if matches!(result, Err(Error::Aborted)) {
                return Err(Error::Aborted);
            }
            // Calls, messages and data over the ordinary services go on.
            if let Some(seen) = seen {
                self.recover(t, at, &seen);
            }
            return Ok(false);
        }
        // Nothing was sent, and nothing would ever be: as after flight mode,
        // which ends the session without a word of the modem. On 24.12. the
        // line had no VoLTE for 90 s until `stall` came to it.
        if matches!(result, Err(Error::Rejected)) && self.iface.idle() {
            let next = card.and_then(|(run_ns, epoch, closed)| {
                let profile = &t.policy.profile;
                profile.pdn_spent(run_ns, epoch, closed, again)
            });
            if let Some(next) = next {
                // The modem has at most this one open, and nobody uses it.
                let closed = t.work.io().and_then(|io| {
                    io.control(crate::transport::Control::ImsClose(a22x_n084_io::Slot::Two))
                });
                let anew = self.iface.start_as(next);
                #[cfg(not(test))]
                eprintln!(
                    "a22x-modemd: SIM2 IMS session was not told to have ended, it begins again (closed={closed:?} anew={anew})"
                );
                let _ = (closed, anew);
                return Ok(false);
            }
        }
        // A refused step is tried again. Write each new reason down once.
        #[cfg(all(feature = "service", not(test)))]
        {
            // The exit belongs to the last configuration alone.
            let outcome = match self.iface.last_exit() {
                Some(exit) if matches!(result, Ok(interface::Step::Finished(_))) => {
                    format!(
                        "{result:?} after {:?} exit {exit:?}",
                        self.iface.last_action()
                    )
                }
                _ => format!("{result:?} after {:?}", self.iface.last_action()),
            };
            let pause = self.iface.pause();
            if self.iface_pause != pause {
                self.iface_pause = pause;
                if let Some(until) = pause {
                    let left = until.saturating_sub(at) / 1_000_000_000;
                    eprintln!("a22x-modemd: SIM2 IMS connection again in {left} s");
                }
            }
            if self.iface_told != outcome {
                eprintln!("a22x-modemd: SIM2 IMS interface {outcome}");
                self.iface_told = outcome;
            }
        }
        // The next step of a session follows at once, not with the next
        // regular second: four of them passed idle between LTE and IMS.
        if matches!(
            result,
            Ok(interface::Step::Finished(rt::Outcome::Confirmed))
        ) {
            self.next_sample = now()?;
        }
        match result {
            Ok(interface::Step::Ready) => Ok(!active),
            Ok(_) => Ok(false),
            Err(Error::InProgress | Error::Stale | Error::Rejected) if !active => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// A start which has to wait names its reason once.
    fn refused(&mut self, slot: Slot, part: &'static str, why: &dyn std::fmt::Debug) {
        #[cfg(all(feature = "service", not(test)))]
        {
            let text = format!("{part} {why:?}");
            // A cooldown carries its own time, which differs each time.
            if self.start_told != text {
                eprintln!("a22x-modemd: IMS client {} waits: {text}", slot.number());
                self.start_told = text;
            }
        }
        #[cfg(any(not(feature = "service"), test))]
        let _ = (slot, part, why);
    }

    fn start(
        &mut self,
        t: &mut Turn<'_>,
        selection: Selection,
        pair: &mut Pair<'_>,
        check: &Check<'_>,
        sample: &Sample,
    ) -> Result<()> {
        let owner = selection.owner;
        let wifi = self.air.is_some();
        if self.elsewhere && !wifi
            || !t.can_start_client()
            || !self.idle()
            || sample.owner() != owner
        {
            return Ok(());
        }
        // The address of SIM1 is there before the routes to its operator. The
        // first REGISTER then went nowhere, and the next one follows 4 s later.
        // A tunnel brings its own.
        let bare = owner.slot == Slot::One
            && !wifi
            && sample
                .primary_link()
                .is_some_and(|l| l.session().is_some() && !l.routed());
        let at = now()?;
        if hold_unrouted(&mut self.unrouted, bare, at) {
            self.next_sample = at.saturating_add(ACTIVE_NS);
            return Ok(());
        }
        let beside = t.beside_call();
        let voice = t.work.ims_voice_pending(t.b) && !beside;
        if beside {
            crate::note("trial: an IMS client starts beside a call of the other SIM");
        }
        t.work.io()?.go_beside(beside);
        let request = demand(sample, !self.iface.idle(), voice);
        let decision = t.work.ims_decision(t.b, owner, request)?;
        if decision != Decision::Start {
            self.refused(owner.slot, "decision", &decision);
            return Ok(());
        }
        let profile = &t.policy.profile;
        // A missing IMS-only dependency must not take down CS, data or SMS.
        let line = fresh_line(at, || {
            if wifi {
                // The rows of the cellular profile are about its modem ports.
                Line::new(owner, selection.home.as_str(), None).ok()
            } else {
                let current = || t.selection().map(|s| (s.owner, s.home, s.prefs));
                profile
                    .ims_line_checked(owner, selection.home.as_str(), selection.prefs, current)
                    .ok()
            }
        });
        let Some(line) = line else {
            self.refused(owner.slot, "line", &());
            return Ok(());
        };
        // Failure here can mean a revoked file seal. Never create an
        // unowned table to replace this owner's admitted snapshot.
        let Some(plan) = t.operators.refresh(t.data).cloned() else {
            self.refused(owner.slot, "operators", &());
            return Ok(());
        };
        let (config, _helper) = if wifi {
            let Ok(config) = profile.ims_worker_for(owner.slot, true) else {
                self.refused(owner.slot, "program", &());
                return Ok(());
            };
            (config, None)
        } else if owner.slot == Slot::One {
            let Some((config, helper)) =
                self.primary
                    .prepare(owner, now()?, sample.primary_link(), profile)?
            else {
                return Ok(());
            };
            (config, Some(helper))
        } else {
            let Ok(config) = profile.ims_worker_for(owner.slot, true) else {
                self.refused(owner.slot, "program", &());
                return Ok(());
            };
            let Ok(helper) = profile.ims_net_for(owner.slot) else {
                return Ok(());
            };
            (config, Some(helper))
        };
        // Only now: without an address this is asked again every second, and
        // that is no client which starts over and over.
        let access = match &mut self.air {
            None => routes::provider::Access::linux(&line, selection.home.as_str(), now()?).ok(),
            Some(way) => way.access(&line, selection.home, now()?),
        };
        let Some(access) = access else {
            self.refused(owner.slot, "access", &());
            return Ok(());
        };
        access.invite_terms(&profile.ims_invite());
        access.follow(&t.wishes[owner.slot as usize]);
        if pair.ports.is_none() {
            let Ok(ports) = self.routes.ports(pair.peer, t.slot) else {
                self.refused(owner.slot, "ports", &());
                return Ok(());
            };
            *pair.ports = Some(ports);
        }
        let circuit = t.circuit();
        let ports = pair.ports.as_mut().ok_or(Error::Protocol)?;
        live::install_plan(ports, std::sync::Arc::clone(&plan));
        ports.advance(now()?)?;
        let witness = sample.witness();
        let worker = t.work.ims_attach_reserved(
            t.b,
            t.scheduler,
            owner,
            request,
            config,
            ports,
            circuit,
            |io, b| witness.confirm(check, io, b),
        )?;
        if self.air.is_some() {
            t.work.ims_apart(owner)?;
        }
        self.routes.provide(access, worker)?;
        self.routes.attach(line, worker)?;
        self.routes
            .through(self.air.as_ref().map(|s| s.air.clone()));
        self.unseen = None;
        self.moving = None;
        self.circuit = false;
        self.running = Some(Running {
            selection,
            cid6_losses: sample.losses(),
            released: false,
            confirmed_loss: false,
            worker,
            plan,
        });
        self.next_sample = 0;
        Ok(())
    }

    fn observe(
        &mut self,
        t: &mut Turn<'_>,
        current: Process,
        check: &Check<'_>,
        sample: Sample,
        sampled_ns: u64,
    ) -> Result<()> {
        let Some(r) = &self.running else {
            return Err(Error::Stale);
        };
        let owner = sample.owner();
        if !current.accepts(owner, r.worker) || !self.routes.prepared() {
            return Ok(());
        }
        let beside = t.beside_call();
        t.work.io()?.go_beside(beside);
        let free = t.port_free(beside);
        let witness = sample.witness();
        let moved = std::cell::Cell::new(false);
        let result = self.routes.observe(
            sample,
            current.worker,
            r.selection.home.as_str(),
            sampled_ns,
            |network| {
                if !t.scheduler.journal().idle() || t.scheduler.holds(owner) || !free {
                    return Ok(None);
                }
                let sent = t.work.ims_observe_reserved(
                    t.b,
                    t.scheduler,
                    owner,
                    rt::Observation::Network(network),
                    |io, b| {
                        witness.confirm(check, io, b).inspect_err(|e| {
                            moved.set(matches!(e, Error::Stale | Error::Rejected));
                        })
                    },
                );
                unmoved(sent, moved.get())
            },
        );
        let (moving, verdict) = observed(self.moving, sampled_ns, moved.get(), result);
        self.moving = moving;
        match verdict {
            Err(e @ (Error::Stale | Error::Rejected | Error::InvalidArgs)) => {
                #[cfg(all(feature = "service", not(test)))]
                eprintln!(
                    "a22x-modemd: IMS client {} stopped (observation {e:?} moved={})",
                    owner.slot.number(),
                    moved.get()
                );
                let _ = e;
                Self::stop(t, current)
            }
            // This client is fenced with the next turn.
            Err(Error::Aborted) if self.routes.failed() => Ok(()),
            other => other,
        }
    }

    fn drive(&mut self, t: &mut Turn<'_>) -> Result<()> {
        if let Some(access) = &self.leaving {
            let (owner, _) = access.owner();
            // Without its tunnel there is nobody to say goodbye to.
            let way = self
                .air
                .as_ref()
                .is_none_or(|s| s.air.borrow().session().is_some());
            if way && t.b.line(owner.slot).owner == owner && access.leaving() {
                let at = now()?;
                // Some networks answer no request without the serving cell.
                let cell = t.source.ims_sample(t.lines, owner.slot);
                let lte = cell.and_then(|s| s.act).map(|act| act == 33);
                let lte = if self.air.is_some() { Some(false) } else { lte };
                let packet =
                    t.lines[owner.slot as usize].is_some_and(|r| r.access & (LTE | NR) != 0);
                let patience = goodbye(self.air.is_some() || packet);
                if self.hurry && at.saturating_sub(self.leaving_since) >= patience {
                    // Only the modem still hears of it.
                    access.bearer_released(at);
                }
                access.poll(lte, &mut routes::provider::Port::new(t, owner))?;
            } else {
                access.revoke();
                self.leaving = None;
            }
        }
        let Some(running) = self.running.as_ref() else {
            return Ok(());
        };
        let owner = running.selection.owner;
        let process = t.work.ims_process_for(t.slot)?;
        let line = t.b.line(owner.slot).owner;
        if running.confirmed_loss
            && line == owner
            && !t.work.ims_voice_pending(t.b)
            && process.is_none_or(|p| p.owner == owner && p.worker == running.worker && p.closing())
        {
            self.routes.bearer_released(owner, running.worker, now()?);
        }
        self.routes
            .drive(process, line, &mut routes::provider::Port::new(t, owner))
    }

    // A turn that has entered drain may only wait for the original worker.
    // Even apparently healthy USSI updates would consult an invalid owner.
    fn pump(&mut self, t: &mut Turn<'_>, pair: &mut Pair<'_>) -> Result<bool> {
        if self.routes.failed() {
            t.work.ims_fence(t.slot)?;
        }
        if drained(t, &self.routes, pair.peer)? {
            return Ok(true);
        }
        let driven = self.drive(t);
        step("drive", driven)?;
        let Some(ports) = pair.ports.as_mut() else {
            if !t.scheduler.idle(t.work) {
                return Err(Error::Protocol);
            }
            return Ok(false);
        };
        let at = now()?;
        ports.advance(at)?;
        self.routes.advance(at, t.work.ims_process_for(t.slot)?)?;
        self.messages(t)?;
        let circuit = t.circuit();
        pair.peer
            .advance(at, t.work.ims_process_for(peer_slot(t.slot))?)?;
        let mut routes = routes::Both {
            here: &mut self.routes,
            other: pair.peer,
            slot: t.slot,
        };
        let result = routes.turn(pair.later, t.scheduler, t.work, t.b, ports, circuit, at);
        // Also of a turn which failed: what was said before that is final.
        routes.here.tell(t.work, t.slot)?;
        routes.other.tell(t.work, peer_slot(t.slot))?;
        if drained(t, routes.here, routes.other)? {
            return Ok(true);
        }
        step("turn", settled(result))?;
        let destination = routes.control_owner()?;
        let process = step("process", t.work.ims_process_for(t.slot))?;
        step("advance", self.routes.advance(now()?, process))?;
        pair.peer
            .advance(now()?, t.work.ims_process_for(peer_slot(t.slot))?)?;
        // A new sample suspends any reservation which was not consumed.
        // Settle the one addressed command now, before either line polls.
        // submit_control rechecks that line's exact sample and binding.
        let current_slot = t.slot;
        let sent = match destination {
            Some(slot) if slot != current_slot => {
                t.slot = slot;
                let result = pair.peer.submit_control(t, ports, pair.peer_running);
                t.slot = current_slot;
                result
            }
            _ => self.routes.submit_control(t, ports, self.running.as_ref()),
        };
        step("control", sent)?;
        step("read", self.routes.read(t, ports))?;
        let done = self.routes.finish_selected(ports, t, self.running.as_ref());
        step("finish", done)?;
        // Requests of this turn leave now, not with the next event.
        self.drive(t)?;
        if t.work.ims_process_for(t.slot)?.is_none()
            && t.scheduler.quiet()
            && !t.work.ims_writer_doubt()
        {
            if let (Some(old), Some(ports)) = (&self.running, pair.ports.as_mut()) {
                #[cfg(all(feature = "service", not(test)))]
                eprintln!(
                    "a22x-modemd: IMS client {} ended {:?}",
                    t.slot.number(),
                    t.work.ims_exit(old.selection.owner, old.worker)
                );
                let owner = old.selection.owner;
                if t.work.ims_left_in_doubt(t.slot) || self.routes.failed() {
                    self.routes
                        .abandon(owner, old.worker, t.work.io()?, ports)?;
                } else {
                    self.routes.release(owner, old.worker, ports)?;
                }
                for (entry, at) in self.routes.entries() {
                    self.history.entry(entry, at);
                }
                self.history.ended(t.work.ims_pause(owner.slot));
                self.leaving = self.routes.take_access().filter(|a| a.leaving());
                self.leaving_since = now()?;
                self.running = None;
                self.next_sample = 0;
            }
        }
        Ok(false)
    }

    /// Tell both owners of messages about this registration, and take the
    /// next order for it. Before the first packet of the turn is read.
    fn messages(&mut self, t: &mut Turn<'_>) -> Result<()> {
        // A line over Wi-Fi has no binding for the mobile radio in flight mode.
        let air = self.air.as_ref().map(|way| way.air.borrow().owner());
        let Some(owner) = air.or(t.bindings[t.slot as usize]) else {
            return Ok(());
        };
        let process = t
            .work
            .ims_process_for(t.slot)?
            .filter(|p| p.owner == owner && p.ready && !p.closing());
        let enabled = t.wishes[t.slot as usize].smsip;
        let sms = self.routes.sms();
        let worker = process.map(|p| p.worker);
        t.work
            .ims_sms_line(owner, worker, enabled, sms.declared, sms.echoed);
        t.work.ims_sms_stored();
        if let Some(p) = process.filter(|_| self.routes.messages_free()) {
            if let Some(command) = t.work.ims_sms_command(owner, p.worker) {
                self.routes.message(command);
            }
        }
        Ok(())
    }

    fn update_ussi(
        &self,
        t: &mut Turn<'_>,
        at: u64,
        selected: Option<Selection>,
        act: Option<u32>,
    ) -> Result<()> {
        let current = t.work.ims_process_for(t.slot)?;
        let stamp = now()?;
        let sample = selected.map(|s| {
            let owner = s.owner;
            let states = t.data.ims_connectivity(owner, stamp);
            let process = current.filter(|p| p.owner == owner);
            ims_ussd::Observation {
                owner,
                observed_ns: at,
                valid_until_ns: at.saturating_add(ACTIVE_NS),
                enabled: Some(s.prefs.switch_on && !s.prefs.radio_blocked),
                stopping: process.map(Process::closing),
                pending_end: Some(t.work.ims_voice_pending(t.b)),
                connected: states.map(|(c, _)| c),
                switching: states.map(|(_, off)| off),
                act,
            }
        });
        t.work.ims_ussd_poll(t.b, sample)?;
        Ok(())
    }

    /// Once per turn: what the provider has to know, and the end of a way.
    #[cfg_attr(any(test, not(feature = "swu")), allow(dead_code))]
    fn report(&mut self, process: Option<Process>) {
        let idle = self.idle();
        let Some(way) = &self.air else { return };
        let registered = process
            .zip(self.running.as_ref())
            .is_some_and(|(p, r)| registered_peer(p, r.selection.owner, r.worker) && !p.closing());
        let mut air = way.air.borrow_mut();
        air.registered = registered;
        if !air.serves() && idle {
            air.gone = true;
            drop(air);
            self.air = None;
        }
    }

    fn close_interface(&mut self, t: &mut Turn<'_>) -> Result<bool> {
        let configuring = !self.iface.idle();
        if configuring {
            if self.running.is_some() || t.work.ims_process_for(t.slot)?.is_some() {
                return Err(Error::InProgress);
            }
            let selected = t.selection().ok_or(Error::Stale)?;
            let check = Check {
                policy: t.policy,
                bus: t.bus,
                source: t.source,
                lines: t.lines,
                prefs: selected.prefs,
                air: None,
            };
            let current = check.read(selected.owner).ok().and_then(|s| s.interface());
            let mut gate = interface::Guard::new(t.work, t.b, |io, before, finishing, action| {
                check.confirm_interface(io, before, finishing, action)
            });
            if !self
                .iface
                .drain_configure(now()?, current.as_ref(), &mut gate)?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// LTE is there, VoLTE is on, and the line has no client. Is there a
    /// reason for it which lies outside, or which ends by itself?
    fn stuck(&self, t: &Turn<'_>, at: u64, selected: bool, ready: bool) -> bool {
        if self.air.is_some()
            || self.elsewhere
            || self.running.is_some()
            || self.leaving.is_some()
            || t.work.ims_voice_pending(t.b)
        {
            return false;
        }
        if selected {
            // The module opens the session of SIM1 by itself.
            return t.slot == Slot::Two && ready && !self.iface.excused(at);
        }
        // Everything is there for a line but its home network.
        let wanted = t
            .policy
            .profile
            .ims_line_preferences(t.slot)
            .is_ok_and(|p| p.selected == t.slot && p.switch_on && !p.radio_blocked);
        wanted
            && t.policy.operational()
            && t.bindings[t.slot as usize].is_some_and(|owner| t.home(owner).is_none())
            && t.lines[t.slot as usize]
                .is_some_and(|r| r.packet == 2 && r.access & a22x_radio_core::access::LTE != 0)
    }

    fn unstick(
        &mut self,
        t: &mut Turn<'_>,
        at: u64,
        current: Option<Process>,
        selected: bool,
        ready: bool,
    ) {
        if current.is_some_and(|p| p.registered) {
            self.stall.over();
            self.renew = None;
        }
        let stuck = current.is_none() && self.stuck(t, at, selected, ready);
        let Some(step) = self.stall.look(stuck, at) else {
            return;
        };
        let sim = t.slot.number();
        match step {
            stall::Step::Session if t.slot == Slot::Two && selected => {
                // The modem has at most this one open, and nobody uses it.
                let closed = t.work.io().and_then(|io| {
                    io.control(crate::transport::Control::ImsClose(a22x_n084_io::Slot::Two))
                });
                let anew = self.iface.start_over();
                #[cfg(not(test))]
                eprintln!(
                    "a22x-modemd: SIM{sim} has LTE and no IMS, nothing explains it: its session begins again (closed={closed:?} anew={anew})"
                );
                let _ = (sim, closed, anew);
            }
            stall::Step::Session => (),
            stall::Step::Line => {
                self.renew = Some(at);
                #[cfg(not(test))]
                eprintln!(
                    "a22x-modemd: SIM{sim} still has no IMS (home={selected}): its card is read again"
                );
            }
        }
    }

    fn poll(&mut self, t: &mut Turn<'_>, pair: &mut Pair<'_>) -> Result<()> {
        let at = now()?;
        if at == 0 || at < self.last_turn {
            return Err(Error::Stale);
        }
        self.last_turn = at;
        if let Some(line) = t.lines[t.slot as usize] {
            t.work.srvcc_access(t.slot, line.access, at);
        }
        if drained(t, &self.routes, pair.peer)? {
            return Ok(());
        }
        let current = t.work.ims_process_for(t.slot)?;
        if current.is_none() && self.idle() && !t.policy.operational() {
            self.next_sample = 0;
            return Ok(());
        }
        let due = self.next_sample <= at || self.iface.deadline_ns().is_some_and(|when| when <= at);
        if !due && current.is_none() && self.idle() && t.scheduler.quiet() {
            return Ok(());
        }
        if !due {
            if let Some(p) = current.filter(|p| p.closing() || !p.ready) {
                if p.closing() {
                    t.work.ims_ussd_reset(p.owner, p.worker)?;
                }
                return self.pump(t, pair).map(|_| ());
            }
        }
        self.next_sample = at.saturating_add(if current.is_some() {
            ACTIVE_NS
        } else {
            IDLE_NS
        });
        let mut selected = match &self.air {
            Some(way) => t.wifi_selection(way),
            None => t.selection().filter(|_| !self.yields),
        };
        if let Some(r) = self.running.as_mut().filter(|r| {
            selected != Some(r.selection)
                && current.is_some_and(|p| p.worker == r.worker && !p.closing())
        }) {
            // Without its tunnel a call over Wi-Fi is over.
            let cell = self.air.is_none();
            if let Some(kept) = t.during_call(&r.selection).filter(|_| cell) {
                if kept != r.selection {
                    crate::note("a change of VoLTE waits for the end of the call");
                }
                r.selection = kept;
                selected = Some(kept);
            }
        }
        if t.slot == Slot::Two {
            // The age of the internet session counts also while SIM2 is busy.
            self.first.due(t.data.session_open(), false, at);
        }
        let way = self.air.as_ref().map(|w| w.air.clone());
        let check = selected.map(|s| Check {
            policy: t.policy,
            bus: t.bus,
            source: t.source,
            lines: t.lines,
            prefs: s.prefs,
            air: way.as_ref(),
        });
        let sample = check
            .as_ref()
            .zip(selected)
            .and_then(|(c, s)| c.read(s.owner).ok());
        // A dial asks for a packet access which carries voice. The tunnel is
        // one, whatever the radio does meanwhile.
        const PACKET_VOICE: u32 = 33;
        let radio = sample.as_ref().and_then(|s| {
            let act = s.act().or(self.air.as_ref().map(|_| PACKET_VOICE));
            Some((s.owner(), act?))
        });
        let observed = sample.as_ref().and_then(Sample::interface);
        let addressed = sample
            .as_ref()
            .and_then(Sample::primary_link)
            .is_some_and(|l| l.session().is_some());
        let blank = self.air.is_none()
            && sample
                .as_ref()
                .filter(|s| s.ready())
                .and_then(Sample::primary_link)
                .is_some_and(|l| l.has_alias() && l.session().is_none());
        let packet_ready = sample.as_ref().is_some_and(Sample::ready);
        let closed = sample.as_ref().is_some_and(Sample::closed);
        let ended = self
            .running
            .as_mut()
            .is_some_and(|r| r.notice_release(sample.as_ref()));
        // The session of SIM1 outlives LTE in an older network, but nobody
        // answers there. A circuit call leaves LTE only for its own time.
        let access = t.lines[t.slot as usize].map_or(0, |l| l.access);
        let circuit_call = t.work.ims_voice_pending(t.b) && !t.work.ims_owns_voice();
        let older = self.air.is_none() && on_older(access, circuit_call);
        self.older = older.then(|| self.older.unwrap_or(at));
        let ready = packet_ready && !closed && !ended && !older;
        if self.air.is_none() {
            let connected = sample.as_ref().is_some_and(Sample::connected);
            self.history.connected = Some(connected && ready);
        }
        #[cfg(all(feature = "service", not(test)))]
        {
            let state = (
                selected.is_some(),
                sample.is_some(),
                ready,
                current.is_some(),
                self.iface.idle(),
                t.busy_parts(),
            );
            if self.told != Some(state) {
                self.told = Some(state);
                let bound = t.bindings.map(|b| b.is_some());
                let home =
                    Slot::ALL.map(|s| t.bindings[s as usize].is_some_and(|b| t.home(b).is_some()));
                eprintln!(
                    "a22x-modemd: IMS line {} selected={} sample={} ready={} client={} idle={} busy={:#x} bound={bound:?} home={home:?}",
                    t.slot.number(),state.0, state.1, state.2, state.3, state.4, state.5
                );
            }
        }
        match current {
            Some(p) => {
                if !self.iface.idle() {
                    return Err(Error::Aborted);
                }
                let same = self
                    .running
                    .as_ref()
                    .is_some_and(|r| r.current(p, selected));
                // One torn sample, or a moment between two cells, is no end
                // of the registration. Nothing is observed or published in
                // the meantime, and the worker's own lease goes on running.
                self.unseen = match (ready, self.unseen) {
                    (true, _) => None,
                    (false, since) => since.or(Some(at)),
                };
                let lost = self
                    .unseen
                    .is_some_and(|since| at.saturating_sub(since) >= UNSEEN_NS);
                // A proven CID 6 release is different from one torn radio
                // sample. Retire only the affected worker, never during a
                // call. Until it drains, withhold new IMS observations.
                let voice = t.work.ims_voice_pending(t.b);
                // The card can tell its operator after the first offer.
                self.routes.follow(&t.wishes[t.slot as usize]);
                if terms_due(&mut self.voice, voice) {
                    self.routes.invite_terms(&t.policy.profile.ims_invite());
                }
                let draft = t.work.volte_draft(t.b, p.owner).is_some();
                if draft && !self.draft && p.registered {
                    self.routes.expect_call();
                }
                self.draft = draft;
                let quiet = same && !voice && t.scheduler.quiet();
                let call = t.work.line_call(t.b, p.owner);
                if let Some(cause) = self.renewal(call, p, quiet && ready, draft, at) {
                    #[cfg(all(feature = "service", not(test)))]
                    eprintln!(
                        "a22x-modemd: IMS client {} starts anew after {cause}",
                        t.slot.number()
                    );
                    #[cfg(any(not(feature = "service"), test))]
                    let _ = cause;
                    self.routes.suspend();
                    step("stop", Self::stop(t, p))?;
                } else if retire_worker(same, ended, lost, voice) {
                    #[cfg(all(feature = "service", not(test)))]
                    if !p.closing() {
                        eprintln!(
                            "a22x-modemd: IMS client {} stopped (sample={} ready={ready} selected={} same={}{})", t.slot.number(),
                            sample.is_some(),
                            selected.is_some(),
                            self.running.as_ref().is_some_and(|r| selected == Some(r.selection)),
                            // Over Wi-Fi nothing of the cell stops it.
                            match self.air.as_ref().map(|w| w.air.borrow().session().is_some()) {
                                None => "",
                                Some(true) => " asked to leave Wi-Fi",
                                Some(false) => " its tunnel has ended",
                            },
                        );
                    }
                    self.routes.suspend();
                    step("stop", Self::stop(t, p))?;
                } else if let (Some(check), Some(sample)) = (&check, sample.filter(|_| ready)) {
                    let seen = self.observe(t, p, check, sample, at);
                    step("observe", seen)?;
                }
            }
            None => {
                let wifi = self.air.is_some();
                let allowed = !self.iface.idle()
                    || (packet_ready && (!closed || self.idle()) && t.can_start());
                let iface = if allowed && t.slot == Slot::Two && !wifi {
                    let iface = self.interface(t, check.as_ref(), sample.as_ref());
                    step("interface", iface)?
                } else {
                    false
                };
                if let (Some(selection), Some(check), Some(sample)) = (selected, &check, &sample) {
                    if ready && (selection.owner.slot == Slot::One || iface || wifi) {
                        let started = self.start(t, selection, pair, check, sample);
                        step("start", started)?;
                    }
                }
            }
        }
        // The routes of SIM2's interface have a bounded lifetime. Renew
        // them, with or without a running client. A configuration which
        // ended without an address is completed here too.
        #[cfg(all(feature = "service", not(test)))]
        let open = self.iface.completion();
        let _renewed = self
            .iface
            .renew(now()?, observed.as_ref(), &t.policy.profile);
        // On 23.12. such a session stayed open and silent for 168 s, and the
        // line had no IMS until the next start.
        if _renewed == interface::Renew::Dead
            && t.can_start()
            && t.work.io().and_then(|io| {
                io.control(crate::transport::Control::ImsClose(a22x_n084_io::Slot::Two))
            }) == Ok(true)
        {
            self.iface.close_sent();
            crate::note("SIM2 IMS session could not be set up, closed for a new one");
        }
        let registered = current.is_some_and(|p| p.registered);
        if let Some(p) = current.filter(|p| p.registered && !p.closing() && self.air.is_none()) {
            self.iface.registered(p.owner, at);
        }
        let unheard = self.routes.take_unheard();
        // Over Wi-Fi it says nothing about the session of the cell.
        if self.air.is_none() {
            self.silence.note(unheard, registered);
            self.silence.blank(blank && current.is_none(), at);
        }
        let (session, line) = match t.slot {
            Slot::One => (addressed || blank, a22x_n084_io::Slot::One),
            Slot::Two => (
                observed.as_ref().is_some_and(|o| o.link.is_some()),
                a22x_n084_io::Slot::Two,
            ),
        };
        if session
            && self.silence.renews(at)
            && t.can_start()
            && t.work
                .io()
                .and_then(|io| io.control(crate::transport::Control::ImsClose(line)))
                == Ok(true)
        {
            let first = self.silence.closed(at);
            if t.slot == Slot::Two {
                self.iface.close_for_new(first);
                crate::note("no answer on the SIM2 IMS session, closed for a new one");
            } else {
                // The module opens the next one by itself.
                crate::note("no answer on the SIM1 IMS session, closed for a new one");
            }
        }
        #[cfg(all(feature = "service", not(test)))]
        if !matches!(
            _renewed,
            interface::Renew::Idle | interface::Renew::Waiting | interface::Renew::Dead
        ) {
            match self.iface.completion().or(open) {
                Some((blind, addressed)) => eprintln!(
                    "a22x-modemd: SIM2 IMS address {_renewed:?} runs={blind}+{addressed} exit {:?}",
                    self.iface.last_exit()
                ),
                None => eprintln!("a22x-modemd: SIM2 IMS routes {_renewed:?}"),
            }
        }
        self.unstick(t, at, current, selected.is_some(), packet_ready && !older);
        let pumped = self.pump(t, pair);
        if step("pump", pumped)? {
            return Ok(());
        }
        // A call names the serving cell in its INVITE. Ask before the modem
        // works on it: until then the line gives no sample, and the Start is
        // asked again. A call for help never waits.
        let asking = self.draft
            && t.work.emergency_line(t.b, t.b.line(t.slot).owner).is_none()
            && self.routes.place_pending(now()?);
        if asking {
            self.next_sample = self.next_sample.min(at.saturating_add(PLACE_NS));
        }
        if t.slot == Slot::One {
            // Service codes stay with the modem.
            let cell = self.air.is_none();
            let act = radio.filter(|_| cell).map(|(_, act)| act);
            self.update_ussi(t, at, selected.filter(|_| cell), act)?;
        }
        if let (Some(p), Some(r), Some(ports)) = (
            t.work.ims_process_for(t.slot)?,
            self.running.as_ref(),
            pair.ports.as_ref(),
        ) {
            leave_unanswered(
                &self.routes,
                t.work,
                t.b,
                p.owner,
                (self.older, t.circuit()[p.owner.slot as usize]),
                at,
            );
            if r.current(p, selected) && !asking {
                let same = selected
                    == match &self.air {
                        Some(way) => t.wifi_selection(way),
                        None => t.selection(),
                    };
                let slot = p.owner.slot as usize;
                let line = Offered {
                    at,
                    ready,
                    cell: self.air.is_none(),
                    radio,
                    circuit: t.circuit()[slot],
                    access: t.lines[slot].map_or(0, |l| l.access),
                    numbering: (r.selection.home, &r.plan),
                };
                let (policy, bus) = (t.policy, t.bus);
                let allowed = || policy.current(bus).is_ok();
                line.call(
                    (p, ports),
                    &self.routes,
                    (&mut *t.work, &*t.b, &*t.scheduler),
                    (same, &allowed),
                )?;
            }
        }
        Ok(())
    }
}

/// What a line has for a call which is about to start.
struct Offered<'a> {
    at: u64,
    ready: bool,
    /// Not over Wi-Fi.
    cell: bool,
    radio: Option<(Binding, u32)>,
    /// The circuit domain of this line, and its technology.
    circuit: Option<Binding>,
    access: u32,
    numbering: (Home, &'a std::sync::Arc<live::DialPlan>),
}

impl Offered<'_> {
    /// For one draft and only for a moment. same: the user still wants this
    /// very line. allowed: this service may still write.
    fn call(
        self,
        (p, ports): (Process, &Ports),
        routes: &Routes,
        (work, b, scheduler): (&mut Work, &Backend, &Scheduler),
        (same, allowed): (bool, &dyn Fn() -> bool),
    ) -> Result<()> {
        let clear = |work: &Work| {
            routes.initial_cs_clear()
                && !scheduler.holds(p.owner)
                && scheduler.reader_available(work, p.owner)
                && allowed()
        };
        // The draft itself counts as a call, so the client may still look ready
        // on SIM1, whose session outlives LTE. The network decides here.
        let older = self.cell && on_older(self.access, false);
        if self.ready && !older {
            let Some(dial) = routes.dial_until(ports, p, self.at, now()?) else {
                return Ok(());
            };
            let (end, installed) = match dial {
                routes::Dial::Installed(end) => (end, true),
                routes::Dial::NoLocalMedia(end) => (end, false),
            };
            let circuit = (self.circuit)
                .filter(|&owner| owner == p.owner)
                .or_else(|| work.emergency_line(b, p.owner))
                .and_then(|owner| work.volte_draft(b, owner))
                .filter(|_| same && clear(work));
            let sampled = self.at..end;
            work.volte_sample(p, self.radio, sampled, installed, self.numbering, circuit);
        } else if self.cell {
            // LTE is gone and an older network is there. The client only ends
            // some seconds later, and a call does not wait for that.
            let draft = work
                .volte_older_draft(b, p.owner, self.circuit, self.access)
                .filter(|_| clear(work));
            if let Some(draft) = draft {
                let until = self.at.saturating_add(2 * ACTIVE_NS);
                work.volte_older(p, self.at..until, self.numbering, draft);
            }
        }
        Ok(())
    }
}

/// Voice ownership spans both SIMs and includes the end of the last leg.
/// A lost card or a revoked selection still follows the normal revoke path.
fn retire_worker(same: bool, released: bool, lost: bool, voice: bool) -> bool {
    !same || if released { !voice } else { lost }
}

#[cfg(test)]
mod rest_tests {
    use super::*;

    #[test]
    fn a_silent_session_is_renewed_at_once_and_then_seldom() {
        const S: u64 = 1_000_000_000;
        let mut s = Silence::default();
        assert!(!s.renews(51 * S));
        s.note(true, false);
        assert!(s.renews(51 * S));
        assert!(s.closed(51 * S));
        assert!(!s.renews(90 * S));
        s.note(true, false);
        assert!(!s.renews(170 * S) && s.renews(171 * S));
        assert!(!s.closed(171 * S));
        s.note(true, false);
        assert!(!s.renews(470 * S) && s.renews(471 * S));
        for at in [471, 1371, 2271] {
            assert!(s.renews(at * S));
            assert!(!s.closed(at * S));
            s.note(true, false);
            assert!(!s.renews((at + 899) * S));
        }
        // Registered: a later silence starts from the beginning.
        s.note(false, true);
        assert!(!s.renews(9000 * S));
        s.note(true, false);
        assert!(s.renews(9000 * S) && s.closed(9000 * S));
    }

    /// An open session of SIM1 without an address had nobody who closed it.
    #[test]
    fn a_session_without_an_address_is_renewed_as_seldom() {
        const S: u64 = 1_000_000_000;
        let mut s = Silence::default();
        let mut closed = vec![];
        for at in 10..700 {
            // It has an address for a moment, and none before and behind it.
            s.blank(at != 25, at * S);
            if s.renews(at * S) {
                s.closed(at * S);
                closed.push(at);
            }
        }
        assert_eq!(closed, [46, 166, 466]);
        let mut s = Silence::default();
        for at in 10..700 {
            s.blank(at % 20 != 0, at * S);
            assert!(!s.renews(at * S), "{at}");
        }
    }

    /// 24.12.: SIM1 kept its registration for 53 s on 2G, because its session
    /// was still there, and Wi-Fi waited for its client.
    #[test]
    fn an_older_network_ends_a_registration_but_a_circuit_call_does_not() {
        const EDGE: u32 = 1 << 4;
        const HSPA: u32 = 1 << 8;
        for access in [EDGE, HSPA, EDGE | HSPA] {
            assert!(on_older(access, false) && !on_older(access, true));
        }
        // Between two cells, on LTE, and with an old report beside the new.
        for access in [0, LTE, NR, LTE | NR, LTE | EDGE] {
            assert!(!on_older(access, false));
        }
        // From then on it is a line without a usable sample.
        assert!(retire_worker(true, false, true, false));
        assert!(!retire_worker(true, false, false, false));
    }

    /// 23.12.: the internet session at 19.2 s, SIM2 ready to open at 21.2 s,
    /// the session of SIM1 due at 22.5 s. It came at 27.3 s, next to the
    /// REGISTER of SIM2 at 27.2 s, which had no answer until 51 s.
    #[test]
    fn the_session_of_sim2_lets_that_of_sim1_open_first_but_not_for_long() {
        const S: u64 = 1_000_000_000;
        let waits =
            |f: &mut First, internet, pending, at| f.due(internet, pending, at) && f.holds(at);
        // SIM1 opens in time.
        let mut first = First::default();
        assert!(!waits(&mut first, true, false, 19 * S));
        assert!(waits(&mut first, true, true, 21 * S));
        assert!(waits(&mut first, true, true, 22 * S));
        assert!(!waits(&mut first, true, false, 22 * S + S / 2));
        // It never opens, for example because the network gives no IMS. Only
        // the time in which SIM2 could go on counts.
        let mut first = First::default();
        assert!(first.due(true, true, 19 * S));
        assert!(waits(&mut first, true, true, 21 * S));
        assert!(!waits(&mut first, true, true, 21 * S + First::LIMIT_NS));
        assert!(!waits(&mut first, true, true, 23 * S + S / 2));
        assert!(!waits(&mut first, true, true, 90 * S));
        // The internet session is older than that: nothing is due any more.
        let mut first = First::default();
        assert!(!waits(&mut first, true, false, 19 * S));
        assert!(!waits(&mut first, true, true, 24 * S));
        // No data, no SIM1 or a SIM1 without LTE: nothing to wait for.
        let mut first = First::default();
        assert!(!waits(&mut first, false, true, 21 * S));
        assert!(!waits(&mut first, true, false, 22 * S));
        assert!(first.held.is_none());
    }

    #[test]
    fn quiet_queues_do_not_admit_a_mode_choice_during_bearer_loss() {
        let work = Work::new(None);
        let mut live = Driver::default();
        let steady = |driver: &Driver| driver.steady(&work, |_, _, _| false);
        assert_eq!(steady(&live), Some([None; 2]));
        for i in [0, 1] {
            live.lines[i].unseen = Some(1);
            assert!(steady(&live).is_none());
            live.lines[i].unseen = None;
            assert_eq!(steady(&live), Some([None; 2]));
        }
        live.shutdown_started = true;
        assert!(steady(&live).is_none());
    }

    #[test]
    fn only_a_proven_release_shortens_the_sample_grace_and_it_waits_for_voice() {
        for voice in [false, true] {
            for lost in [false, true] {
                assert_eq!(retire_worker(true, false, lost, voice), lost);
                assert_eq!(retire_worker(true, true, lost, voice), !voice);
                for released in [false, true] {
                    assert!(retire_worker(false, released, lost, voice));
                }
            }
        }
    }

    #[test]
    fn a_client_waits_for_the_routes_but_not_for_ever() {
        let mut since = None;
        assert!(!hold_unrouted(&mut since, false, 5));
        assert!(hold_unrouted(&mut since, true, 5));
        assert!(hold_unrouted(&mut since, true, 4 + UNROUTED_NS));
        assert!(!hold_unrouted(&mut since, false, 5 + UNROUTED_NS));
        assert!(hold_unrouted(&mut since, true, 6 + UNROUTED_NS));
        assert!(!hold_unrouted(&mut since, true, 6 + 2 * UNROUTED_NS));
    }

    #[test]
    fn trial_terms_do_not_change_during_a_call() {
        let mut seen = false;
        let read =
            [false, false, true, true, true, false, true].map(|voice| terms_due(&mut seen, voice));
        assert_eq!(read, [true, true, true, false, false, true, true]);
    }

    #[test]
    fn a_line_registers_soon_after_its_circuit_call() {
        use rt::Phase;
        let idle = Process {
            owner: Binding {
                slot: Slot::One,
                generation: 1,
            },
            worker: 3,
            phase: Phase::Running,
            ready: true,
            registered: false,
            registration: None,
        };
        let mut seen = false;
        // No call, no new client: a pause after a refusal stays.
        assert!(!after_circuit(&mut seen, false, idle, true));
        assert!(!after_circuit(&mut seen, true, idle, true) && seen);
        // The end of the call is not clear yet, or an attempt is under way.
        assert!(!after_circuit(&mut seen, false, idle, false) && seen);
        let trying = Process {
            registration: Some(9),
            ..idle
        };
        assert!(!after_circuit(&mut seen, false, trying, true) && seen);
        // Once for each call.
        assert!(after_circuit(&mut seen, false, idle, true));
        assert!(!after_circuit(&mut seen, false, idle, true));
        // A registered line keeps its client, whatever calls it had.
        let registered = Process {
            registered: true,
            ..trying
        };
        for call in [true, false] {
            seen = true;
            assert!(!after_circuit(&mut seen, call, registered, true) && !seen);
        }
    }

    #[test]
    fn a_doubted_registration_is_replaced_once_after_the_call() {
        use rt::Phase;
        let p = Process {
            owner: Binding {
                slot: Slot::Two,
                generation: 1,
            },
            worker: 3,
            phase: Phase::Running,
            ready: true,
            registered: true,
            registration: Some(4),
        };
        const S: u64 = 1_000_000_000;
        let mut d = Doubt::default();
        // A sound one stays, and a doubted one while a call goes on.
        for at in [5, 50] {
            assert!(!d.renews(false, p, true, at * S));
            assert!(!d.renews(true, p, false, at * S));
        }
        let lost = Process {
            registered: false,
            ..p
        };
        assert!(!d.renews(true, lost, true, 90 * S));
        // Late answers to the INVITE still find the client that sent it.
        assert!(!d.renews(true, p, true, 100 * S));
        assert!(!d.renews(true, p, true, 129 * S));
        // Another call in between starts the wait again.
        assert!(!d.renews(true, p, false, 130 * S));
        assert!(!d.renews(true, p, true, 140 * S));
        assert!(d.renews(true, p, true, 170 * S));
        // An operator that never opens one is not asked after every call.
        assert!(!d.renews(true, p, true, 300 * S));
        assert!(!d.renews(true, p, true, 769 * S));
        assert!(d.renews(true, p, true, 770 * S));
    }

    fn lab_line(slot: Slot) -> Line {
        let owner = Binding {
            slot,
            generation: 1,
        };
        Line::new(owner, "00101", None).unwrap()
    }

    #[test]
    fn each_client_registers_from_other_ports() {
        for slot in Slot::ALL {
            let usual = lab_line(slot).policy().client;
            let ports: std::collections::BTreeSet<_> = (0..64)
                .map(|_| fresh_line(7, || Some(lab_line(slot))).unwrap())
                .map(|line| line.policy().client)
                .collect();
            // One pair of 400 at a time: 64 equal ones are no chance.
            assert!(ports.len() > 16, "{ports:?}");
            assert!(ports.iter().all(|p| *p >= usual));
        }
        assert!(fresh_line(7, || None).is_none());
    }

    #[test]
    fn a_stop_of_the_service_hurries_the_running_and_the_leaving_client() {
        for slot in Slot::ALL {
            let (line, mut client) = (lab_line(slot), Client::default());
            let running = routes::provider::Access::lab(&line, 0);
            client.routes.provide(running, 3).unwrap();
            client.leaving = Some(routes::provider::Access::lab(&line, 2));
            assert!(!client.leaving.as_ref().unwrap().hurried());
            client.part();
            assert!(client.leaving.as_ref().unwrap().hurried());
            assert!(client.routes.take_access().unwrap().hurried());
        }
    }

    #[test]
    fn a_client_whose_call_found_no_connection_makes_room_in_a_hurry() {
        const S: u64 = 1_000_000_000;
        for slot in Slot::ALL {
            for doubted in [false, true] {
                let (line, mut client) = (lab_line(slot), Client::default());
                let access = routes::provider::Access::lab(&line, 0);
                if doubted {
                    access.doubt();
                }
                client.routes.provide(access, 3).unwrap();
                let p = Process {
                    owner: line.binding(),
                    worker: 3,
                    phase: rt::Phase::Running,
                    ready: true,
                    registered: true,
                    registration: Some(4),
                };
                assert_eq!(client.renewal(false, p, true, false, S), None);
                // A number which waits to be dialed comes first.
                assert_eq!(client.renewal(false, p, true, true, 40 * S), None);
                assert_eq!(client.renewal(false, p, true, false, 50 * S), None);
                let cause = client.renewal(false, p, true, false, 80 * S);
                assert_eq!(cause, doubted.then_some("a call without a connection"));
                assert_eq!(client.routes.take_access().unwrap().hurried(), doubted);
            }
        }
    }

    #[test]
    fn a_radio_that_moves_between_two_looks_does_not_end_the_registration() {
        // The write did not happen: no verdict of this turn.
        for e in [Error::Stale, Error::Rejected] {
            assert_eq!(unmoved::<()>(Err(e), true), Ok(None));
            // The same words from anywhere else keep their meaning.
            assert_eq!(unmoved::<()>(Err(e), false), Err(e));
        }
        for e in [Error::Aborted, Error::InProgress, Error::InvalidArgs] {
            assert_eq!(unmoved::<()>(Err(e), true), Err(e));
        }
        assert_eq!(unmoved(Ok(7), false), Ok(Some(7)));
        // Two turns during a change of the data SIM, then a steady one.
        let at = 101_860_000_000;
        let (since, verdict) = observed(None, at, true, Ok(()));
        assert_eq!((since, verdict), (Some(at), Ok(())));
        let (since, verdict) = observed(since, at + ACTIVE_NS, true, Ok(()));
        assert_eq!((since, verdict), (Some(at), Ok(())));
        assert_eq!(
            observed(since, at + 2 * ACTIVE_NS, false, Ok(())),
            (None, Ok(()))
        );
        // Bounded by the same time as a client without any sample.
        assert_eq!(
            observed(Some(at), at + UNSEEN_NS - 1, true, Ok(())),
            (Some(at), Ok(()))
        );
        assert_eq!(
            observed(Some(at), at + UNSEEN_NS, true, Ok(())),
            (None, Err(Error::Stale))
        );
        for e in [Error::Stale, Error::Aborted] {
            assert_eq!(observed(Some(at), at, false, Err(e)), (None, Err(e)));
        }
    }

    #[test]
    fn only_a_steady_client_leaves_its_sample_to_the_next_turn() {
        let at = 7_000_000_000;
        assert_eq!(pace(0, false), None);
        assert_eq!(pace(0, true), None);
        assert_eq!(pace(at + ACTIVE_NS, false), Some(at + ACTIVE_NS));
        assert_eq!(pace(at + ACTIVE_NS, true), None);
        // Without a client the regular second stays a timer.
        let idle = Client {
            next_sample: at + IDLE_NS,
            ..Default::default()
        };
        assert_eq!(idle.rest_deadline(), Some(at + IDLE_NS));
        assert_eq!(idle.rest_deadline(), idle.deadline());
        // A missing sample keeps the 150 ms pace even with a client.
        let unseen = Client {
            next_sample: at + ACTIVE_NS,
            unseen: Some(at),
            ..Default::default()
        };
        assert_eq!(unseen.rest_deadline(), Some(at + ACTIVE_NS));
        assert_eq!(Driver::default().rest_deadline(), None);
    }

    #[test]
    fn idle_poll_keeps_the_first_deadline_and_rejects_missing_samples_or_shutdown() {
        let work = Work::new(None);
        let poll = |d: &Driver| d.idle_sample(&work, |_, _, _| panic!());
        let mut d = Driver::default();
        assert_eq!(poll(&d), None);
        d.lines[0].next_sample = IDLE_NS + 1;
        d.lines[1].next_sample = IDLE_NS;
        assert_eq!(poll(&d), Some(IDLE_NS));
        assert_eq!(d.timers(), None);
        assert_eq!(d.deadline(), Some(IDLE_NS));
        d.lines[0].unseen = Some(1);
        assert_eq!(poll(&d), None);
        d.lines[0].unseen = None;
        d.shutdown_started = true;
        assert_eq!(poll(&d), None);
    }

    fn both_home() -> Backend {
        let mut b = Backend::new(std::num::NonZeroU32::new(1).unwrap());
        for slot in Slot::ALL {
            b.update_line(a22x_telephony::subscription::Line {
                owner: Binding {
                    slot,
                    generation: 1,
                },
                state: a22x_telephony::subscription::LineState::Home,
            })
            .unwrap();
        }
        b
    }

    /// The new binding would end them: a message may have been sent already,
    /// a draft would have to be dialled again.
    #[test]
    fn a_card_is_read_again_only_after_the_call_and_the_message_of_its_line() {
        const S: u64 = 1_000_000_000;
        for slot in Slot::ALL {
            let i = slot as usize;
            let other = Slot::ALL[1 - i];
            let mut b = both_home();
            let mut w = Work::new(None);
            let mut d = Driver::default();
            let mut only = [false; 2];
            only[i] = true;
            assert_eq!(d.renewals(&w, &b, S), [false; 2]);
            // A draft of either line, however long it stays.
            for dialled in [slot, other] {
                d.lines[i].renew = Some(S);
                let call = b
                    .create_call(
                        a22x_telephony::subscription::Selection::Explicit(dialled),
                        "555".into(),
                    )
                    .unwrap();
                assert_eq!(d.renewals(&w, &b, 2 * S), [false; 2]);
                assert_eq!(d.renewals(&w, &b, S + RENEW_WAIT_NS), [false; 2]);
                b.delete(b.line(dialled).owner, call).unwrap();
                assert_eq!(d.renewals(&w, &b, 3 * S), only);
                assert_eq!(d.renewals(&w, &b, 4 * S), [false; 2]);
            }
            // A message of this line, up to the limit. One of the other line
            // has its own binding and does not count.
            for (sender, held) in [(slot, true), (other, false)] {
                let owner = b.line(sender).owner;
                let id = b
                    .draft_sms(owner, "00".into(), "y".into(), Default::default())
                    .unwrap();
                let serial = w.next_serial().unwrap();
                w.sms.prepare(&mut b, owner, serial, 5 * S, id).unwrap();
                d.lines[i].renew = Some(5 * S);
                let first = d.renewals(&w, &b, 6 * S);
                assert_eq!(first, if held { [false; 2] } else { only });
                if held {
                    assert_eq!(d.renewals(&w, &b, 4 * S + RENEW_WAIT_NS), [false; 2]);
                    assert_eq!(d.renewals(&w, &b, 5 * S + RENEW_WAIT_NS), only);
                }
                assert_eq!(d.renewals(&w, &b, 6 * S + RENEW_WAIT_NS), [false; 2]);
                (w, b) = (Work::new(None), both_home());
            }
        }
    }

    #[test]
    fn an_active_peer_requires_the_bound_running_registered_worker() {
        use rt::Phase;
        for slot in Slot::ALL {
            let owner = Binding {
                slot,
                generation: 1,
            };
            let current = Process {
                owner,
                worker: 3,
                phase: Phase::Running,
                ready: true,
                registered: true,
                registration: Some(5),
            };
            assert!(registered_peer(current, owner, 3));
            for case in 0..10 {
                let mut p = current;
                match case {
                    0 => p.ready = false,
                    1 => p.registered = false,
                    2 => p.registration = None,
                    3 => p.registration = Some(0),
                    4 => p.owner.generation += 1,
                    5 => p.owner.slot = peer_slot(slot),
                    6 => p.worker += 1,
                    7 => p.phase = Phase::Starting,
                    8 => p.phase = Phase::Stopping,
                    _ => p.phase = Phase::Exited,
                }
                assert!(!registered_peer(p, owner, 3));
            }
        }
    }
}
