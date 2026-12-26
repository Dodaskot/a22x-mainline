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
#[cfg(all(test, feature = "service", not(feature = "guest")))]
#[path = "one_card_tests.rs"]
mod one_card_tests;
#[cfg(all(test, feature = "service", not(feature = "guest")))]
#[path = "only_card_move_tests.rs"]
mod only_card_move_tests;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "primary_first.rs"]
mod primary_first;
#[cfg(not(feature = "guest"))]
#[path = "primary_switch.rs"]
mod primary_switch;
#[allow(dead_code)]
#[path = "recovery.rs"]
mod recovery;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "data_renew.rs"]
mod renew;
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
#[cfg(all(feature = "service", not(feature = "guest")))]
pub(crate) use renew::Parts;
use std::time::Duration;

type Result<T> = std::result::Result<T, Error>;
const SAMPLE: u64 = 150_000_000;

/// Reasons which can be reported without rendering a session, a path,
/// a preference, a marker or a modem record.
#[cfg(not(feature = "guest"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ModeGap {
    Busy,
    Clock,
    Files(files::Error),
    Selection,
    Session,
    Lane,
    Owner,
    Peer,
    Offline,
    Registration,
    Fault,
}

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

/// A held MM Connect and a confirmed profile are not evidence of a lane
/// move. Name each barrier separately, without reading the modem again.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[derive(Clone, Copy, Debug)]
enum LaneStage {
    Sample,
    Confirm,
    Admit,
    Handoff,
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[derive(Default)]
struct LaneNotes {
    last: [Option<&'static str>; 4],
    count: u16,
}

#[cfg(all(feature = "service", not(feature = "guest")))]
impl LaneNotes {
    fn note(&mut self, stage: LaneStage, why: &'static str) {
        let old = &mut self.last[stage as usize];
        if *old != Some(why) && self.count < 160 {
            self.count += 1;
            *old = Some(why);
            #[cfg(not(test))]
            eprintln!("a22x-modemd: SIM2 data lane {stage:?} ({why})");
        }
    }
}

/// How long a doubtful report keeps the connection of SIM1. The next look at
/// the modem comes after a quarter of a second and mostly has the answer. A
/// connection which is really gone is not shown any longer than this.
const DOUBT_NS: u64 = 1_500_000_000;

/// Since when the module cannot vouch for the packet registration of SIM1.
/// Live 25.12.2026: 17 times in a day, mostly after a call or a message, the
/// data went down for a second over one such report between good ones.
#[derive(Default)]
pub(crate) struct Doubt {
    since: Option<u64>,
    /// It lasted too long and ended the connection.
    over: bool,
}

impl Doubt {
    /// The registration which the existing connection may go on with. A plain
    /// answer of the modem, good or bad, ends the doubt at once.
    pub(crate) fn proof(&mut self, input: &crate::source::Publication, now: u64) -> Option<u8> {
        let plain = input.packet_known();
        let doubtful = input
            .doubtful_ps
            .filter(|_| !plain && input.continuing_ps.is_none());
        let Some(code) = doubtful else {
            *self = Self::default();
            return input.continuing_ps;
        };
        let since = *self.since.get_or_insert(now);
        self.over |= now.saturating_sub(since) >= DOUBT_NS;
        (!self.over).then_some(code)
    }

    /// The next look at the modem must not wait. Once it is over it may: a
    /// module which never answers again keeps no phone awake.
    pub(crate) fn open(&self) -> bool {
        self.since.is_some() && !self.over
    }
}

/// A registered line is not started anew more often than this.
#[cfg(all(feature = "service", not(feature = "guest")))]
fn may_renew(last: Option<u64>, now: u64) -> bool {
    last.is_none_or(|at| now.saturating_sub(at) >= 60_000_000_000)
}

#[cfg(all(test, feature = "service", not(feature = "guest")))]
#[test]
fn a_registered_line_is_renewed_at_most_once_a_minute() {
    const S: u64 = 1_000_000_000;
    assert!(may_renew(None, 5 * S));
    assert!(!may_renew(Some(5 * S), 5 * S) && !may_renew(Some(5 * S), 64 * S));
    assert!(may_renew(Some(5 * S), 65 * S));
}

pub struct Controller {
    /// About the packet registration of SIM1 alone.
    doubt: Doubt,
    /// Only a failing passive view in this dispatch turn can defer an
    /// already-issued final mode change. Never retained across poll calls.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    mode_sample_error: Option<files::Error>,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    lane_notes: LaneNotes,
    /// When the line of SIM2 was last published anew for its owner.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    renewed_at: Option<u64>,
    service: service::Service,
    recovery: recovery::Controller,
    #[cfg(not(feature = "service"))]
    watched: Option<Binding>,
    #[cfg(not(feature = "guest"))]
    profiles: crate::profiles::Profiles,
    files: files::Files,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    homes: LineHomes,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    moving_since: std::cell::Cell<Option<u64>>,
    link: link::LinkSlot<links::Link>,
    /// The last named refusal of a switch to SIM1, and when.
    #[cfg_attr(any(not(feature = "service"), feature = "guest"), allow(dead_code))]
    refusal_note: Option<(String, u64)>,
    bindings: [Option<Binding>; 2],
    /// `files.only()` is a loan and not the only card.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    borrowed: bool,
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
    #[cfg(all(feature = "service", not(feature = "guest")))]
    rest: renew::Rest,
}

/// One line per refused data request, so a silent refusal has a name.
fn note_refusal(_owner: Binding, _reason: &str) {
    #[cfg(not(test))]
    eprintln!(
        "a22x-modemd: data request SIM{} refused: {_reason}",
        _owner.slot.number()
    );
}

/// A data request for `slot` waits for the data instead of an answer:
/// - the settings may have chosen this SIM, and the choice is not read or
///   stored yet (GNOME Settings changes the profiles, then activates one);
/// - the data is moving to this SIM (Store or Switch under way);
/// - this SIM is chosen, but the data is still on the other one.
///
/// Anything else is decided by the ordinary rules.
#[cfg_attr(any(feature = "guest", not(feature = "service")), allow(dead_code))]
fn move_waits(
    slot: Slot,
    chosen: Option<Slot>,
    moving: Option<Slot>,
    unsettled: bool,
    carrier: Option<Slot>,
) -> bool {
    if chosen != Some(slot) {
        moving == Some(slot) || unsettled
    } else {
        carrier.is_some_and(|c| c != slot)
    }
}

/// The same refusal is named again only after this long. The data service
/// asks for the switch every second while the modem is busy.
const NOTE_NS: u64 = 30_000_000_000;

/// Whether a repeated refusal has to be named again: a new reason, or the
/// old one after `NOTE_NS`.
#[cfg_attr(any(not(feature = "service"), feature = "guest"), allow(dead_code))]
fn renewed_note(last: &mut Option<(String, u64)>, reason: String, now: u64) -> bool {
    if last
        .as_ref()
        .is_some_and(|(old, at)| *old == reason && now.saturating_sub(*at) < NOTE_NS)
    {
        return false;
    }
    *last = Some((reason, now));
    true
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

// The interface alias can survive a PDN loss throughout the initial
// link probes. Their success is not a current grant to change the link.
fn can_begin_link_change(
    slot: Slot,
    before: files::Snapshot,
    fresh: files::Snapshot,
    now: u64,
    until: u64,
) -> bool {
    now < until
        && now
            .checked_sub(fresh.now_ns)
            .is_some_and(|age| age <= SAMPLE)
        && same_link(slot, before, fresh)
}

// Only after a veto or a failed receipt check. This describes the
// first difference by class, never the values or the setup grant.
#[cfg(any(test, feature = "service"))]
fn link_change_reason(
    slot: Slot,
    before: files::Snapshot,
    after: Option<files::Snapshot>,
) -> &'static str {
    let Some(after) = after else { return "no-cut" };
    match () {
        _ if before.status.pdn != after.status.pdn => "pdn",
        _ if before.status.stamps_ms != after.status.stamps_ms => "pdn-epoch",
        _ if before.status.faults != after.status.faults => "fault",
        _ if before.lane != after.lane => "lane",
        _ if before.selected != after.selected
            || before.explicit != after.explicit
            || before.owner != after.owner =>
        {
            "selection"
        }
        _ if before.radio_on != after.radio_on || before.mobile_enabled != after.mobile_enabled => {
            "policy"
        }
        _ if slot == Slot::One
            && (before.status.registered != after.status.registered
                || before.status.state != after.status.state) =>
        {
            "registration"
        }
        _ if before.session != after.session => "session",
        _ if before.dns64 != after.dns64 => "dns",
        _ => "clock-or-incomplete",
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
fn move_pending(
    chosen: Option<Slot>,
    lane: Option<Slot>,
    possible: bool,
    since: &std::cell::Cell<Option<u64>>,
    now_ns: u64,
) -> bool {
    // What a move takes at most from the registration on: 10 s of quiet for a
    // card on 2G, then two answers of the modem which the module awaits for
    // 5 s each. Whoever waits longer waits for a move that has failed.
    const LIMIT_NS: u64 = 20_000_000_000;
    if chosen.is_none() || lane.is_none() || chosen == lane {
        since.set(None);
        return false;
    }
    if !possible {
        // A short loss of the network does not grant a second full wait.
        return false;
    }
    let first = since.get().unwrap_or(now_ns);
    since.set(Some(first));
    now_ns.saturating_sub(first) < LIMIT_NS
}

#[cfg(all(test, feature = "service", not(feature = "guest")))]
#[test]
fn a_line_waits_for_the_data_only_while_it_can_really_move() {
    const S: u64 = 1_000_000_000;
    for (chosen, lane) in [(Slot::Two, Slot::One), (Slot::One, Slot::Two)] {
        let since = std::cell::Cell::new(None);
        let ask = |possible, at| move_pending(Some(chosen), Some(lane), possible, &since, at);
        // The chosen SIM has no network: the other line starts at once.
        for at in 1..100 {
            assert!(!ask(false, at * S));
        }
        assert!(ask(true, 100 * S));
        assert!(!ask(false, 110 * S));
        assert!(ask(true, 119 * S));
        assert!(!ask(true, 120 * S));
        // The data has arrived, the next move has its own time.
        assert!(!move_pending(
            Some(chosen),
            Some(chosen),
            true,
            &since,
            150 * S
        ));
        assert!(ask(true, 151 * S));
    }
}

#[cfg(all(test, feature = "service", not(feature = "guest")))]
#[test]
fn only_a_confirmed_empty_slot_makes_the_other_card_the_only_one() {
    use a22x_mm_sim_state::Status::*;
    let all = [
        Unknown, NoReport, Ready, Absent, Error, Pin, Puk, Blocked, Locked,
    ];
    for a in all {
        for b in all {
            let known = |s| !matches!(s, Unknown | NoReport);
            let expected = match (a, b) {
                _ if !known(a) || !known(b) => None,
                (Ready, Absent) => Some(Some(Slot::One)),
                (Absent, Ready) => Some(Some(Slot::Two)),
                _ => Some(None),
            };
            assert_eq!(only_card([Some(a), Some(b)]), expected);
            // For a call or a message a locked card is no line either.
            let line = match (a, b) {
                _ if !known(a) || !known(b) => None,
                (Ready, Ready) => None,
                (Ready, _) => Some(Slot::One),
                (_, Ready) => Some(Slot::Two),
                _ => None,
            };
            assert_eq!(only_line([Some(a), Some(b)]), line);
        }
        assert_eq!(only_card([None, Some(a)]), None);
        assert_eq!(only_card([Some(a), None]), None);
        assert_eq!(only_line([None, Some(a)]), None);
        assert_eq!(only_line([Some(a), None]), None);
    }
}

/// The one ready card while the other slot is known to have none: empty,
/// locked or faulty. None also while a card is still being read, so that
/// nobody decides for the user before the second line appears.
#[cfg(all(feature = "service", not(feature = "guest")))]
pub(crate) fn only_line(cards: [Option<a22x_mm_sim_state::Status>; 2]) -> Option<Slot> {
    use a22x_mm_sim_state::Status::{NoReport, Ready, Unknown};
    let without = |card| !matches!(card, None | Some(NoReport | Unknown | Ready));
    match cards {
        [Some(Ready), other] if without(other) => Some(Slot::One),
        [other, Some(Ready)] if without(other) => Some(Slot::Two),
        _ => None,
    }
}

/// The one card in the phone. The outer None: a slot is not known yet, which
/// changes nothing. A locked or faulty card is a card, its owner may still
/// enter the code.
#[cfg(all(feature = "service", not(feature = "guest")))]
pub(crate) fn only_card(cards: [Option<a22x_mm_sim_state::Status>; 2]) -> Option<Option<Slot>> {
    use a22x_mm_sim_state::Status::{Absent, NoReport, Ready, Unknown};
    match cards {
        [None | Some(NoReport | Unknown), _] | [_, None | Some(NoReport | Unknown)] => None,
        [Some(Ready), Some(Absent)] => Some(Some(Slot::One)),
        [Some(Absent), Some(Ready)] => Some(Some(Slot::Two)),
        _ => Some(None),
    }
}

/// What is known of the home network of each card, per binding.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[derive(Default)]
struct LineHomes {
    card: [Option<(Binding, a22x_profile_service::Home)>; 2],
    used: [std::cell::Cell<Option<(Binding, a22x_profile_service::Home)>>; 2],
}

#[cfg(all(feature = "service", not(feature = "guest")))]
impl LineHomes {
    fn read(&mut self, owner: Binding, home: a22x_profile_service::Home) {
        self.card[owner.slot as usize] = Some((owner, home));
    }

    fn card(&self, owner: Binding) -> Option<a22x_profile_service::Home> {
        self.card[owner.slot as usize]
            .filter(|(card, _)| *card == owner)
            .map(|(_, home)| home)
    }

    /// The first answer stays for this card: a client in use is not ended
    /// because a second source names the same network later.
    fn line(
        &self,
        owner: Binding,
        lookup: impl FnOnce() -> Option<a22x_profile_service::Home>,
    ) -> Option<a22x_profile_service::Home> {
        let used = &self.used[owner.slot as usize];
        if let Some((_, home)) = used.get().filter(|(card, _)| *card == owner) {
            return Some(home);
        }
        let home = self.card(owner).or_else(lookup)?;
        used.set(Some((owner, home)));
        Some(home)
    }
}

#[cfg(all(test, feature = "service", not(feature = "guest")))]
#[test]
fn a_line_needs_only_its_own_card_for_the_home_network() {
    let home = |code: &str| a22x_profile_service::Home::new(code).unwrap();
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 3,
        };
        // No pair, so no lookup. The card is enough, for each slot.
        let mut homes = LineHomes::default();
        assert!(homes.line(owner, || None).is_none());
        homes.read(owner, home("00101"));
        assert!(homes.line(owner, || panic!("no lookup needed")) == Some(home("00101")));
        // The other line gets nothing from it, nor does the next card here.
        let peer = Binding {
            slot: Slot::ALL[1 - slot as usize],
            ..owner
        };
        let next = Binding {
            generation: 4,
            ..owner
        };
        assert!(homes.line(peer, || None).is_none());
        assert!(homes.line(next, || None).is_none());
        // A lookup that answered first stays: the client is not restarted.
        let mut homes = LineHomes::default();
        assert!(homes.line(owner, || Some(home("00101"))) == Some(home("00101")));
        homes.read(owner, home("001001"));
        assert!(homes.line(owner, || None) == Some(home("00101")));
        assert!(homes.card(owner) == Some(home("001001")));
    }
}

fn service_files(f: files::Snapshot) -> service::Files {
    service::Files {
        lane: f.lane,
        selected: f.selected,
        explicit: f.explicit,
        stand_in: f.stand_in,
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

/// A timer that asks for a lane sample withholds the IMS observation of its
/// own turn. The confirmation right after it can then miss only that
/// observation. One more turn follows such a timer, never a loop of them, and
/// a call, message, dialogue or open write is no such gap.
#[cfg(all(feature = "service", not(feature = "guest")))]
fn follow_lane_timer(timed: bool, refused: bool, only_gap: impl FnOnce() -> bool) -> bool {
    timed && refused && only_gap()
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

/// The open session of the data SIM with no handover of any kind around it.
#[cfg(all(feature = "service", not(feature = "guest")))]
fn settled_session(f: &files::Snapshot) -> Option<crate::stall::Session> {
    let lane = f
        .lane
        .filter(|l| l.phase == 5 && (l.want, l.step, l.fail) == (0, 0, 0))?;
    (f.selected == Some(lane.slot)
        && f.owner == Some(lane.slot)
        && f.radio_on
        && f.mobile_enabled
        && f.session.is_some())
    .then_some(crate::stall::Session {
        slot: lane.slot,
        stamps_ms: f.status.stamps_ms,
        switches: lane.switches,
    })
}

#[cfg(all(test, feature = "service", not(feature = "guest")))]
#[test]
fn only_an_undisturbed_session_of_the_data_sim_can_be_judged() {
    let lane = a22x_network_core::Lane::parse("lane=0 phase=5 want=0 step=0 fail=0 switches=2");
    let good = files::Snapshot {
        lane,
        selected: Some(Slot::One),
        owner: Some(Slot::One),
        radio_on: true,
        mobile_enabled: true,
        session: Some(Default::default()),
        ..Default::default()
    };
    assert_eq!(settled_session(&good).map(|s| s.switches), Some(2));
    for raw in [
        "lane=1 phase=5 want=0 step=0 fail=0 switches=1",
        "lane=0 phase=3 want=0 step=0 fail=0 switches=2",
        "lane=0 phase=5 want=1 step=0 fail=0 switches=2",
        "lane=0 phase=5 want=0 step=4 fail=0 switches=2",
        "lane=0 phase=5 want=0 step=0 fail=2 switches=2",
    ] {
        let lane = a22x_network_core::Lane::parse(raw);
        assert!(lane.is_some());
        assert_eq!(settled_session(&files::Snapshot { lane, ..good }), None);
    }
    for i in 0..6 {
        let mut f = good;
        match i {
            0 => f.lane = None,
            1 => f.selected = Some(Slot::Two),
            2 => f.owner = Some(Slot::Two),
            3 => f.radio_on = false,
            4 => f.mobile_enabled = false,
            _ => f.session = None,
        }
        assert_eq!(settled_session(&f), None, "{i}");
    }
    let second = files::Snapshot {
        lane: a22x_network_core::Lane::parse(
            "lane=1 phase=5 want=0 step=0 fail=0 switches=1 renewed=0",
        ),
        selected: Some(Slot::Two),
        owner: Some(Slot::Two),
        ..good
    };
    assert_eq!(settled_session(&second).map(|s| s.slot), Some(Slot::Two));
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

/// The access point for a move of the data to SIM2, with the reason of a
/// refusal. The engine of the attach profile has none for a lone card.
#[cfg(not(feature = "guest"))]
fn move_selection<'a>(
    profiles: &'a mut crate::profiles::Profiles,
    only: Option<Option<a22x_profile_service::Home>>,
    owner: Binding,
    source: &crate::source::Source,
    work: &mut Work,
) -> std::result::Result<a22x_network_core::Apn<'a>, &'static str> {
    #[cfg(feature = "service")]
    if let Some(home) = only {
        return profiles
            .lone_apn(owner, home.ok_or("home of the only card")?, source, work)
            .ok_or("access point of the only card");
    }
    let _ = only;
    profiles.checked_selection(owner, source, work)
}

impl Controller {
    /// Lack of an observation cannot certify a powered radio. A data-only
    /// disable leaves this independent value unchanged.
    #[cfg(not(feature = "guest"))]
    pub(crate) fn radio_on(&self) -> Option<bool> {
        self.sample.as_ref().map(|sample| sample.radio_on)
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn mobile_broadband(&self) -> Option<bool> {
        self.service.mobile_broadband()
    }

    /// Home network, automatic access point and LTE profile of SIM1.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn primary_access(&mut self, owner: Binding) -> Option<crate::profiles::Access> {
        let home = self.primary_home(owner)?;
        self.profiles.home_access(home)
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn new_card_access(&mut self, digits: [u8; 6]) -> Option<crate::profiles::Access> {
        self.profiles.new_card_access(digits)
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn primary_session(&self) -> bool {
        self.sample
            .is_some_and(|s| s.owner == Some(Slot::One) && s.session.is_some())
    }

    /// An internet session of either SIM is open.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn session_open(&self) -> bool {
        self.sample.is_some_and(|s| s.session.is_some())
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn secondary_session(&self) -> bool {
        self.sample
            .is_some_and(|s| s.owner == Some(Slot::Two) && s.session.is_some())
    }

    /// The settled session of the data SIM, by the module's own record of it.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn settled_session(&self) -> Option<crate::stall::Session> {
        settled_session(&self.sample?).filter(|s| self.mode_connected(s.slot))
    }

    /// No change of the bearer, its interface or the choice is under way.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn bearer_rests(&self) -> bool {
        self.passive_bearer() && self.service.uncertain().is_none()
    }

    /// The SIM which the user chose for mobile data.
    #[cfg_attr(feature = "guest", allow(dead_code))]
    pub(crate) fn data_sim(&self) -> Option<Slot> {
        self.service.selected()
    }

    /// Nobody is changing the choice, and the file says what the profiles do.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn choice_settled(&self) -> bool {
        self.service.stored_choice().is_some() && !self.service.choice_unsettled()
    }

    /// What the user chose, also while the only card stands in for it.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn stored_sim(&self) -> Option<Slot> {
        self.service.stored_choice()
    }

    /// The mobile data switch of each SIM. None: not read, or not clear.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn profiles_enabled(&self) -> [Option<bool>; 2] {
        self.service.profiles_enabled()
    }

    /// Mobile data and the radio are on for the phone as a whole.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn mobile_data_on(&self) -> bool {
        self.service.mobile_data_on()
    }

    /// The SIM which carries mobile data now.
    #[cfg_attr(any(feature = "guest", not(feature = "service")), allow(dead_code))]
    pub(crate) fn carrier(&self) -> Option<Slot> {
        self.service.carrier()
    }

    /// The data choice in the settings may be on its way.
    #[cfg_attr(any(feature = "guest", not(feature = "service")), allow(dead_code))]
    pub(crate) fn choice_unsettled(&self) -> bool {
        self.service.choice_unsettled()
    }

    /// Connects held by the MM owner, per SIM: the activation after a data
    /// move leaves them their turn.
    #[cfg_attr(any(feature = "guest", not(feature = "service")), allow(dead_code))]
    pub(crate) fn set_held(&mut self, held: [bool; 2]) {
        self.service.set_held(held);
    }

    /// Test both possible home codes against one validated provider catalogue.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn catalogue_knows(&mut self, codes: [&str; 2]) -> [bool; 2] {
        self.profiles.catalogue_knows(codes)
    }

    /// The access point which the carrier table has for a card, or None
    /// when that card is gone.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn card_apn(
        &mut self,
        slot: Slot,
        card: Option<a22x_profile_service::CardApn>,
        work: &mut Work,
    ) -> Result<(a22x_profile_io::CardUse, Option<String>)> {
        self.profiles.card_apn(slot, card, work)
    }

    /// SIM1's home network code from its own EF_IMSI and EF_AD.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn sim1_card_home(&mut self, owner: Binding, home: a22x_profile_service::Home) {
        self.profiles.sim1_card_home(owner, home);
    }

    /// An exact card code can only narrow an independent SIM2 lookup.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn constrain_secondary_home(
        &mut self,
        owner: Binding,
        home: a22x_profile_service::Home,
    ) {
        if self.bindings[Slot::Two as usize] == Some(owner) && self.radio_on() == Some(true) {
            self.profiles.constrain_secondary_home(owner, home);
        }
    }

    /// The SIM which mobile data is moving to, as the user chose.
    #[cfg_attr(any(feature = "guest", not(feature = "service")), allow(dead_code))]
    pub(crate) fn moving_to(&self) -> Option<Slot> {
        self.service.moving_to()
    }

    /// NetworkManager got SimWrong for this SIM and stops asking for it.
    pub(crate) fn connect_refused(&mut self, slot: Slot) {
        self.service.connect_refused(slot);
    }

    /// Any other refusal, which NetworkManager counts as a failed attempt.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn connect_failed(&mut self, slot: Slot) {
        self.service.connect_failed(slot);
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
            doubt: Doubt::default(),
            recovery: recovery::Controller::default(),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            mode_sample_error: None,
            #[cfg(not(feature = "service"))]
            watched: None,
            service: Self::fresh_service(),
            profiles,
            files,
            #[cfg(all(feature = "service", not(feature = "guest")))]
            homes: LineHomes::default(),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            lane_notes: LaneNotes::default(),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            renewed_at: None,
            #[cfg(all(feature = "service", not(feature = "guest")))]
            moving_since: std::cell::Cell::new(None),
            link: link::LinkSlot(Ok(link)),
            refusal_note: None,
            bindings: [None; 2],
            #[cfg(all(feature = "service", not(feature = "guest")))]
            borrowed: false,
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
            #[cfg(all(feature = "service", not(feature = "guest")))]
            rest: Default::default(),
        }
    }

    #[cfg(not(feature = "guest"))]
    fn fresh_service() -> service::Service {
        if cfg!(all(feature = "service", not(feature = "guest"))) {
            service::Service::monitored()
        } else {
            Default::default()
        }
        .with_staged_links()
    }
    fn receive(&mut self, work: &mut Work, update: Update) -> Result<()> {
        // A Disconnect or policy change can race the gap between the
        // directed NM read and this owner's next link turn. Drop the
        // cancelled offer before considering a replacement in this update.
        let pending = self.service.pending();
        if self.live.is_some_and(|(op, _, _)| pending != Some(op))
            || self.service.uncertain().is_some()
        {
            work.io()?.data_unknown();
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
                    work.io()?.data_unknown();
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
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if let Some(timing) = self.service.take_reconnect_time() {
            use std::io::Write;
            let _ = writeln!(std::io::stderr(), "a22x-modemd: {timing}");
        }
        Ok(())
    }
    pub fn bind(&mut self, work: &mut Work, b: Binding) -> Result<()> {
        if self.bindings[b.slot as usize].is_some() {
            return Err(Error::Stale);
        }
        #[cfg(not(feature = "guest"))]
        self.profiles.bind(work, b)?;
        self.bind_data(work, b)
    }

    /// The lines which the data side knows now.
    pub(crate) fn owners(&self) -> [Option<Binding>; 2] {
        self.bindings
    }

    fn bind_data(&mut self, work: &mut Work, b: Binding) -> Result<()> {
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
    ///
    /// `serves`: the line has a client, which registers anew afterwards. So
    /// that is not done again and again if the owner does not stay.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub fn renewal_due(&mut self, flight: bool, serves: bool) -> bool {
        let Ok(now) = clock() else { return false };
        let due = self.profiles.renewal_due(now.boot_ns, flight)
            && self.staged.is_none()
            && self.live.is_none()
            && self.service.pending().is_none()
            && !self
                .sample
                .is_some_and(|s| s.owner == Some(Slot::Two) && s.session.is_some())
            && (!serves || may_renew(self.renewed_at, now.boot_ns));
        if due {
            self.renewed_at = Some(now.boot_ns);
        }
        due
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
            work.io()?.data_unknown();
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
                work.io()?.data_unknown();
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
            || self.radio_on() != Some(true)
            || self.service.uncertain().is_some()
        {
            return None;
        }
        // The lookup in the modem needs a pair. It waits for the other card,
        // and starts again when that one changes. The card itself has named
        // the same network before, and asks for nobody.
        let found = (!self.alone(owner))
            .then(|| self.profiles.primary_home(owner))
            .flatten();
        #[cfg(feature = "service")]
        let found = found.or_else(|| self.card_home(owner));
        found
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
    /// Not for ever: a card whose data never comes still gets its calls. And
    /// not for a card without a network or after a refused move: nothing can
    /// move then, and the other line has no reason to wait.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn lane_moving(&self, now_ns: u64) -> bool {
        // What the user has chosen, and where the modem's data lane is now.
        let chosen = self.service.selected();
        let lane = self.sample.and_then(|s| s.lane);
        // A refused move is tried again after a long pause only.
        let possible = chosen.is_some_and(|slot| self.service.attached(slot))
            && lane.is_some_and(|lane| lane.fail == 0);
        let lane = lane.map(|lane| lane.slot);
        move_pending(chosen, lane, possible, &self.moving_since, now_ns)
    }

    /// Let the only card carry the data while the chosen one is not in the
    /// phone, or the SIM of a loan while the user allows it. The stored
    /// choice stays and counts again afterwards. Never during a call: a move
    /// of the data can end one. Only the call which the loan is for may go on.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn follow_cards(
        &mut self,
        cards: [Option<a22x_mm_sim_state::Status>; 2],
        call: bool,
        loan: Option<(Slot, bool)>,
    ) {
        let Some(only) = only_card(cards) else {
            return;
        };
        let loan = loan.filter(|_| only.is_none());
        let next = only.or(loan.map(|l| l.0));
        if next == self.files.only() {
            self.borrowed = loan.is_some();
            return;
        }
        if call && !loan.is_some_and(|l| l.1)
            || self.live.is_some()
            || self.staged.is_some()
            || self.settling.is_some()
            || self.service.in_flight()
            || self.files.set_only(next).is_err()
        {
            return;
        }
        crate::note(match (next, loan.is_some()) {
            (Some(Slot::One), true) => "mobile data goes over SIM1 for now",
            (Some(Slot::Two), true) => "mobile data goes over SIM2 for now",
            (Some(Slot::One), false) => "only SIM1 is in the phone",
            (Some(Slot::Two), false) => "only SIM2 is in the phone",
            (None, _) => "the stored choice of the data SIM counts again",
        });
        self.borrowed = loan.is_some();
        self.resample = true;
    }

    /// A SIM stands in for the chosen one, which is in the phone as well.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn borrowed(&self) -> bool {
        self.borrowed
    }

    /// The SIM which the network modes of the pair follow. A loan is too
    /// short to register both lines anew for it.
    #[cfg(not(feature = "guest"))]
    pub(crate) fn mode_sim(&self) -> Option<Slot> {
        #[cfg(feature = "service")]
        if self.borrowed {
            return self.stored_sim();
        }
        self.data_sim()
    }

    /// The part of this SIM in mobile data, for the settings.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn internet_role(&self, slot: Slot) -> Option<&'static str> {
        let sample = self.sample?;
        let selected = sample.selected?;
        Some(match (selected == slot, sample.stand_in) {
            (true, true) => "stand-in",
            (true, false) => "chosen",
            _ => "no",
        })
    }

    #[cfg(not(feature = "guest"))]
    fn alone(&self, owner: Binding) -> bool {
        self.bindings[1 - owner.slot as usize].is_none()
    }

    /// A pair is needed to look the home network up in the modem. The only
    /// ready card has named it itself, and its data need not wait.
    #[cfg(not(feature = "guest"))]
    fn lane_profile(&self, owner: Binding) -> service::net::ProfileWork {
        let status = self.profiles.lane_status(owner);
        #[cfg(feature = "service")]
        if status == service::net::ProfileWork::Pending
            && self.alone(owner)
            && self.card_home(owner).is_some()
        {
            return service::net::ProfileWork::Resolved(owner);
        }
        status
    }

    /// The attach profile before a move of the data to SIM2.
    #[cfg(not(feature = "guest"))]
    fn move_profile(&self, owner: Binding) -> service::net::ProfileWork {
        if self.alone(owner) {
            self.lane_profile(owner)
        } else {
            self.profiles.status(owner)
        }
    }

    /// The home network for the operator of a card. Settings offers Wi-Fi
    /// calling by it. A card alone in its phone names it by itself: the lookup
    /// of SIM2 waits for a bound SIM1.
    #[cfg(not(feature = "guest"))]
    pub(crate) fn label_home(&self, owner: Binding) -> Option<a22x_profile_service::Home> {
        let found = match owner.slot {
            Slot::One => self.primary_label_home(owner),
            Slot::Two => self.secondary_home(owner),
        };
        #[cfg(feature = "service")]
        let found = found.or_else(|| self.card_home(owner));
        found
    }

    /// The home network which the card itself names in EF_IMSI and EF_AD.
    /// It needs no other card and no lookup in the modem.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn card_home(&self, owner: Binding) -> Option<a22x_profile_service::Home> {
        (self.bindings[owner.slot as usize] == Some(owner))
            .then(|| self.homes.card(owner))
            .flatten()
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn set_card_home(&mut self, owner: Binding, home: a22x_profile_service::Home) {
        self.homes.read(owner, home);
    }

    /// The home network of a line for its VoLTE client. It belongs to the
    /// card alone. The other slot may be empty, locked or without a network,
    /// and a profile step of either SIM may hide the lookup for a moment:
    /// none of that starts, delays or ends this line. A changed card has a
    /// new binding.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn line_home(&self, owner: Binding) -> Option<a22x_profile_service::Home> {
        if self.bindings[owner.slot as usize] != Some(owner) || self.radio_on() != Some(true) {
            return None;
        }
        self.homes.line(owner, || match owner.slot {
            Slot::One => self.primary_home(owner),
            Slot::Two => self.secondary_home(owner),
        })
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
        #[cfg(feature = "service")]
        if self.alone(owner) || self.unlooked(owner) {
            let home = self.card_home(owner)?;
            return self.profiles.lone_apn(owner, home, source, work);
        }
        if cfg!(feature = "service") {
            match owner.slot {
                Slot::One => self.primary_home(owner)?,
                Slot::Two => self.secondary_home(owner)?,
            };
        }
        self.profiles.checked_apn(owner, source, work)
    }

    /// SIM1 beside another card, and only the card itself has named its
    /// network so far.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn unlooked(&self, owner: Binding) -> bool {
        owner.slot == Slot::One && self.profiles.primary_home(owner).is_none()
    }

    /// The home of a card without a usable neighbour. The outer None: there
    /// is a pair.
    #[cfg(not(feature = "guest"))]
    fn only_home(&self, owner: Binding) -> Option<Option<a22x_profile_service::Home>> {
        #[cfg(feature = "service")]
        return self.alone(owner).then(|| self.card_home(owner));
        #[cfg(not(feature = "service"))]
        {
            let _ = owner;
            None
        }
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

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn mode_connect(&self) -> Option<Operation> {
        let op = self.service.connecting()?;
        (self.bindings[op.binding.slot as usize] == Some(op.binding)).then_some(op)
    }

    /// The CP can finish the handover well before NetworkManager's
    /// Connect. Do not treat carrier()'s fallback to the lane as a bearer.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn mode_connected(&self, slot: Slot) -> bool {
        self.service.selected() == Some(slot)
            && self.service.owner() == Some(slot)
            && self.service.bearer().connected(slot)
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn passive_bearer(&self) -> bool {
        self.retiring_idle()
            && self.settling.is_none()
            && self.files.uncertain().is_none()
            && self.link.uncertain().is_none()
            && !self.service.in_flight()
            && !self.service.wwan_pending()
            && self.service.reply_serial().is_none()
            && !self.choice_unsettled()
            && self.data_sim().is_some_and(|s| self.mode_connected(s))
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn deferred_sample(&self) -> Option<files::Error> {
        self.mode_sample_error
    }

    /// A fresh, explicit DDS authority. Observe only while the data
    /// controller has no unissued or unresolved external action.
    #[cfg(not(feature = "guest"))]
    pub(crate) fn mode_snapshot(
        &mut self,
        idle: bool,
    ) -> std::result::Result<files::Snapshot, ModeGap> {
        #[cfg(feature = "service")]
        if self.recovery.pending().is_some() {
            return Err(ModeGap::Busy);
        }
        if self.profiles.awaiting_primary()
            || self.live.is_some()
            || self.staged.is_some()
            || self.directed.is_some()
            || self.request_confirm.is_some()
            || self.service.uncertain().is_some()
            || (idle && self.service.pending().is_some())
        {
            return Err(ModeGap::Busy);
        }
        let t = clock().map_err(|_| ModeGap::Clock)?;
        // Mode publication does not own the data Store. A passive check
        // can occur while its directed NM settings walk is still running.
        let f = self
            .files
            .inspect(t.boot_ns, t.monotonic_ns)
            .map_err(ModeGap::Files)?;
        let selected = f.explicit.ok_or(ModeGap::Selection)?;
        let peer = if selected == Slot::One {
            Slot::Two
        } else {
            Slot::One
        };
        let attached = f.session.ok_or(ModeGap::Session)?;
        if self.bindings.iter().any(Option::is_none)
            || f.owner != Some(selected)
            || self.service.owner() != Some(selected)
            || self.service.selected() != f.selected
            || f.selected != Some(selected)
        {
            return Err(ModeGap::Owner);
        }
        if f.lane
            .is_none_or(|lane| lane.fail != 0 || lane.slot != selected)
        {
            return Err(ModeGap::Lane);
        }
        if !f.radio_on || !f.mobile_enabled {
            return Err(ModeGap::Offline);
        }
        if (attached.ipv4.is_none() && attached.ipv6.is_none()) || f.status.pdn != Some(5) {
            return Err(ModeGap::Session);
        }
        if self.service.bearer().connected(peer) {
            return Err(ModeGap::Peer);
        }
        if f.status.registered.is_none_or(|mask| mask & 8 == 0)
            || !matches!(f.status.state, Some(2 | 6))
        {
            return Err(ModeGap::Registration);
        }
        if f.status.faults != [Some(0); 4] {
            return Err(ModeGap::Fault);
        }
        Ok(f)
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn retire_survey(&mut self) -> Result<()> {
        if self.idle_except(self.service.pending()) {
            self.service.retire_survey()?;
        }
        Ok(())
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

    /// Which open work keeps `rest` from a pause, for the journal.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn rest_reason(&self, now: u64) -> &'static str {
        const START_NS: u64 = 300_000_000_000;
        [
            (
                self.profiles.attaching() && now < START_NS,
                "data: attaching",
            ),
            (self.staged.is_some(), "data: staged effect"),
            (self.resample, "data: resample"),
            (self.doubt.open(), "data: doubtful registration"),
            (self.next == 0, "data: lane sample"),
            (self.settling.is_some(), "data: settling"),
            (self.request_confirm.is_some(), "data: request confirm"),
            (self.live.is_some(), "data: link action"),
            (self.directed.is_some(), "data: NM action"),
            (self.recovery.pending().is_some(), "data: recovery"),
            (self.service.pending().is_some(), "data: pending operation"),
            (self.service.in_flight(), "data: NM read or effect"),
            (self.service.reply_serial().is_some(), "data: NM reply"),
            (self.service.wwan_pending(), "data: WWAN check"),
            (!self.profiles.resting(), "data: profile step"),
        ]
        .into_iter()
        .find(|(on, _)| *on)
        .map_or("data work", |(_, name)| name)
    }

    /// How long nothing here is due, apart from the regular samples. None
    /// while any request, profile step or confirmation is under way.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn rest(&self, now: u64) -> Option<u64> {
        // A card without any network must not keep the pace of a start.
        const START_NS: u64 = 300_000_000_000;
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if let Some(at) = self.rest.until() {
            return Some(at.saturating_sub(now));
        }
        if self.profiles.attaching() && now < START_NS {
            return None;
        }
        if self.staged.is_some()
            || self.resample
            || self.doubt.open()
            || self.next == 0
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

    /// Only align a normal sample with a timer we already wait for.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn inspection_deadline_ns(&self) -> Option<u64> {
        let at = self.service.target_sample_deadline_ns()?;
        (!self.resample && self.settling.is_none() && self.retiring_idle()).then_some(at)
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

    pub(super) fn packet_rat(radio: crate::source::Radio) -> service::net::PacketRat {
        use service::net::PacketRat::*;
        let crate::source::Witness::Secondary(owner) = radio.owner else {
            return Unconfirmed;
        };
        if owner.serial == 0
            || owner.card.run_ns == 0
            || owner.card.epoch == 0
            || owner.card.card_event == 0
            || radio.card != a22x_mm_sim_state::Status::Ready
            || radio.unlock != 1
            || radio.packet != 2
            || !matches!(radio.packet_code, Some(2 | 6))
        {
            return Unconfirmed;
        }
        match radio.packet_act {
            Some(33) => Lte,
            Some(36)
                if radio.access == a22x_radio_core::access::NR
                    && matches!(
                        (radio.packet_code, radio.registration),
                        (Some(2), 1) | (Some(6), 5)
                    ) =>
            {
                Standalone
            }
            Some(36) | None => Unconfirmed,
            Some(act) => Other(act),
        }
    }

    pub(super) fn primary_watch(&mut self, input: &crate::source::Publication) -> bool {
        #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
        let sure = !self.doubt.open();
        // Without a clock nothing is kept over a doubt.
        let now = clock().map_or(u64::MAX, |t| t.boot_ns);
        let code = self.doubt.proof(input, now);
        #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
        if sure && self.doubt.open() && self.mode_connected(Slot::One) {
            if let Some(([first, middle, last], ..)) = input.ps_gap {
                eprintln!("a22x-modemd: data SIM1 kept over {first}/{middle}/{last}");
            }
        }
        let proof = self.bindings[0].zip(code);
        self.service.set_primary_watch(proof)
    }

    fn snapshot(&mut self, work: &Work, lines: Lines) -> Result<service::Snapshot> {
        let t = clock()?;
        let f = self
            .files
            .snapshot(t.boot_ns, t.monotonic_ns)
            .map_err(|error| {
                #[cfg(all(feature = "service", not(feature = "guest")))]
                if self.passive_bearer() {
                    self.mode_sample_error = Some(error);
                }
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
            // The primary line only uses this field for change detection.
            if b.slot == Slot::Two {
                l.rat = Self::packet_rat(radio);
            } else if radio.access & a22x_radio_core::access::LTE != 0 {
                l.rat = service::net::PacketRat::Lte;
            }
            #[cfg(not(feature = "guest"))]
            {
                l.profile = self.lane_profile(b);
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
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if self.resting() {
            // Radio, session and lane stay visible, nothing is asked for.
            let _ = self.snapshot(work, lines);
            return Ok(());
        }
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
        #[cfg(all(feature = "service", not(feature = "guest")))]
        let waiting = fresh.files.selected == Some(Slot::Two)
            && !fresh.files.lane.is_some_and(|lane| lane.slot == Slot::Two);
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if !waiting {
            self.lane_notes.last.fill(None);
        } else if candidate.is_none() {
            let why = match () {
                _ if fresh.files.explicit != Some(Slot::Two) => "choice",
                _ if fresh.files.lane.is_none() => "no lane",
                _ if fresh.files.lane.is_some_and(|lane| lane.want != 0) => "moving",
                _ if !fresh.files.mobile_enabled || !fresh.files.radio_on => "disabled",
                _ if self.bindings[1].is_none() => "no owner",
                _ if self.service.uncertain().is_some() => "uncertain",
                _ if self.service.wwan_pending() => "WWAN",
                _ if self.service.reply_serial().is_some() => "pending reply",
                _ => "pending data operation",
            };
            self.lane_notes.note(LaneStage::Sample, why);
        }
        let update = self.service.observe(b, now, fresh).inspect_err(|_e| {
            #[cfg(not(feature = "service"))]
            if std::env::var_os("A22X_MM_TEST_STAGES").is_some() {
                eprintln!("service.observe {_e:?}")
            }
        })?;
        // observe can itself retire a retained invocation. Never turn its
        // first cut into an unrelated idle switch in the same pass.
        self.request_confirm = candidate.filter(|check| check.current(&self.service, now));
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if waiting && candidate.is_some() && self.request_confirm.is_none() {
            self.lane_notes.note(LaneStage::Sample, "superseded");
        }
        self.receive(work, update)
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn hold_second_radio(&mut self, hold: bool) {
        self.profiles.hold_radio = hold;
    }

    /// What SIM2 was given. None: another card is in the slot.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn note_given(&mut self, body: Option<&[u8; 320]>) {
        self.profiles.given = body.map(|b| Box::new(*b));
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

    /// A time limit on an observation, never a new packet or profile grant.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn secondary_sa_packet(&self, owner: Binding, now: u64) -> Option<u32> {
        let sampled = self.sample?.now_ns;
        if now.checked_sub(sampled)? >= SAMPLE
            || self.resample
            || self.settling.is_some()
            || !self.retiring_idle()
            || self.bindings[1] != Some(owner)
            || self.files.uncertain().is_some()
            || self.link.uncertain().is_some()
        {
            return None;
        }
        self.service.secondary_sa_packet(owner, sampled)
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn unregistered(&self, slot: Slot) -> bool {
        self.service.unregistered(slot)
    }

    /// The chosen line or its physical session is not ready yet.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn connect_waits(&self, owner: Binding) -> bool {
        if self.resting() {
            return true;
        }
        // Before the first whole sample nobody knows the chosen SIM. The
        // request for the other one is answered at once, so that it does not
        // take the place of the one that will get the data.
        let chosen = self.service.selected();
        if move_waits(
            owner.slot,
            chosen,
            self.moving_to(),
            self.service.choice_unsettled(),
            self.carrier(),
        ) {
            return true;
        }
        // The address can be there before the registration for it is known,
        // also after a loss of the network. A refusal then is one of the few
        // attempts of NetworkManager.
        let unregistered = self.unregistered(owner.slot);
        match owner.slot {
            Slot::One => chosen != Some(Slot::Two) && (!self.primary_session() || unregistered),
            Slot::Two => {
                chosen != Some(Slot::One)
                    && (unregistered
                        || self.lane_profile(owner) == service::net::ProfileWork::Pending
                        || clock().is_ok_and(|c| {
                            self.profiles.settling(owner, c.boot_ns, || {
                                self.secondary_sa_packet(owner, c.boot_ns)
                            })
                        })
                        // The module creates the interface with its first session.
                        || !self.link.ready()
                        // A refusal spends one of the four attempts after
                        // which NetworkManager pauses for five minutes.
                        || chosen == Some(Slot::Two) && !self.secondary_session())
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
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if self.resting() {
            note_refusal(owner, "mobile data starts again");
            return Err(Error::WrongState);
        }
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
                } else if owner.slot == Slot::One {
                    "no internet session yet"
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

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn read_point(&self) -> Option<service::ReadPoint> {
        if self.profiles.awaiting()
            || self.profiles.awaiting_primary()
            || self.recovery.pending().is_some()
            || self.recovery.uncertain().is_some()
            || self.live.is_some()
            || self.directed.is_some()
            || self.staged.is_some()
            || self.settling.is_some()
            || self.request_confirm.is_some()
            || self.resample
        {
            return None;
        }
        self.service.read_point()
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn walk_reply(&self, bus: &Connection, msg: &Message) -> Option<service::ReadPoint> {
        self.service.walk_reply(bus, clock().ok()?.boot_ns, msg)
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
    pub fn dispatch(
        &mut self,
        work: &mut Work,
        bus: &Connection,
        msg: &Message,
    ) -> std::result::Result<(), String> {
        // Only fixed stage names and a payload-free telephony error. Never
        // include D-Bus messages, sender, paths, settings or subscriber data.
        let at = |stage: &'static str| move |e: Error| format!("NM event ({stage} {e:?})");
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if self.recovery.park_apply_reply(msg).map_err(at("park"))? {
            return Ok(());
        }
        #[cfg(not(feature = "guest"))]
        {
            let done = self.profiles.dispatch(bus, msg);
            #[cfg(feature = "service")]
            self.rest.blame_profiles(done.is_err());
            done.map_err(at("profiles"))?;
        }
        let now = clock().map_err(at("clock"))?.boot_ns;
        self.recovery
            .dispatch(bus, now, msg)
            .map_err(at("recovery"))?;
        self.reconcile_recovery(work).map_err(at("settle"))?;
        let retiring = self.service.retiring_setup();
        let update = self
            .service
            .dispatch(bus, now, msg)
            .map_err(at("service"))?;
        if retiring.is_none() && self.service.retiring_setup().is_some() {
            crate::note("NM settings changed during data setup, awaiting the current child only");
        }
        let event = if update.owner_changed.is_some() {
            "owner"
        } else if update.settings_changed {
            "settings"
        } else if update.wwan_enabled.is_some() {
            "wwan"
        } else {
            "receive"
        };
        self.receive(work, update).map_err(at(event))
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
            work.io()?.data_unknown();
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
                #[cfg(all(feature = "service", not(test)))]
                {
                    let why = if issued != op || reserved != attempt {
                        "reservation"
                    } else {
                        link_change_reason(op.binding.slot, start, self.sample)
                    };
                    eprintln!("a22x-modemd: DataSetup final receipt refused ({why})");
                }
                work.io()?.data_unknown();
                return Err(Error::Aborted);
            }
        }
        let update = self
            .service
            .complete(op, fresh.files.now_ns, outcome, fresh)?;
        if self.service.uncertain().is_some() {
            work.io()?.data_unknown();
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
            #[cfg(all(feature = "service", not(test)))]
            if matches!(effect, Effect::Store(_)) {
                let why = if !self.profiles.idle() {
                    "profile busy"
                } else {
                    work.profile_wait(ctx.core, &ctx.profile_turn)
                };
                eprintln!("a22x-modemd: DataStore refused (first admission {why})");
            }
            #[cfg(feature = "service")]
            if owner.slot == Slot::Two && matches!(effect, Effect::Switch { .. }) {
                let why = if !self.profiles.idle() {
                    "profile busy"
                } else {
                    work.profile_wait(ctx.core, &ctx.profile_turn)
                };
                self.lane_notes.note(LaneStage::Admit, why);
            }
            return Ok(Selection::Reject);
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        let journal = if work.data_in_call(ctx.core, owner) {
            work.io()?.journal_in_call()
        } else {
            work.io()?.journal_idle()
        };
        #[cfg(any(feature = "guest", not(feature = "service")))]
        let journal = work.io()?.journal_idle();
        match journal {
            Ok(()) => {}
            Err(Error::InProgress) => {
                #[cfg(all(feature = "service", not(test)))]
                if matches!(effect, Effect::Store(_)) {
                    crate::note("DataStore refused (journal)");
                }
                #[cfg(feature = "service")]
                if owner.slot == Slot::Two && matches!(effect, Effect::Switch { .. }) {
                    self.lane_notes.note(LaneStage::Admit, "journal");
                }
                return Ok(Selection::Reject);
            }
            Err(e) => return Err(e),
        }
        let Effect::Switch { op, from } = effect else {
            return Ok(Selection::Existing);
        };
        Ok(match owner.slot {
            Slot::One if cfg!(feature = "service") || ctx.policy.operational() => {
                let found = self.check_primary_switch(*op, *from, ctx.source, work);
                #[cfg(all(feature = "service", not(feature = "guest")))]
                if found.is_none() {
                    let template = work.io().ok().map(|io| io.apn_control(owner).is_ok());
                    let reason = format!(
                        "idle={} selected={:?} home={} apn={} template={template:?}",
                        self.idle_except(Some(*op)),
                        self.service.selected(),
                        self.primary_home(owner).is_some(),
                        self.profile_apn(owner, ctx.source, work).is_some(),
                    );
                    let now = clock().map_or(0, |c| c.boot_ns);
                    if renewed_note(&mut self.refusal_note, reason, now) {
                        #[cfg(not(test))]
                        eprintln!(
                            "a22x-modemd: data to SIM1 refused ({})",
                            self.refusal_note.as_ref().map_or("", |n| n.0.as_str())
                        );
                    }
                }
                found.map_or(Selection::Reject, Selection::Primary)
            }
            Slot::Two if self.profile_apn(owner, ctx.source, work).is_none() => {
                #[cfg(feature = "service")]
                self.lane_notes.note(LaneStage::Admit, "profile recheck");
                Selection::Reject
            }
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
                        work.io()?.data_unknown();
                        return Err(Error::Aborted);
                    }
                }
            }
            Effect::Switch { .. } | Effect::Store(_) => {
                #[cfg(not(feature = "guest"))]
                if !ctx.switch_ready(work, op.binding) {
                    #[cfg(all(feature = "service", not(test)))]
                    if matches!(effect, Effect::Store(_)) {
                        crate::note("DataStore refused (second admission)");
                    }
                    #[cfg(feature = "service")]
                    if op.binding.slot == Slot::Two && matches!(effect, Effect::Switch { .. }) {
                        self.lane_notes.note(LaneStage::Handoff, "second admission");
                    }
                    return self.finish(work, lines, op, attempt, Outcome::Rejected);
                }
                #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
                let storing = matches!(effect, Effect::Store(_));
                let effect = match effect {
                    Effect::Switch { op, from } => {
                        #[cfg(not(feature = "guest"))]
                        let returning = if let Selection::Primary(original) = selection {
                            let Some(fresh) =
                                self.recheck_primary_switch(original, op, from, ctx.source, work)
                            else {
                                return self.finish(work, lines, op, attempt, Outcome::Rejected);
                            };
                            fresh.profile
                        } else {
                            None
                        };
                        #[cfg(feature = "guest")]
                        let returning = None;
                        #[cfg(not(feature = "guest"))]
                        let apn = if op.binding.slot == Slot::Two {
                            let only = self.only_home(op.binding);
                            match move_selection(
                                &mut self.profiles,
                                only,
                                op.binding,
                                ctx.source,
                                work,
                            ) {
                                Ok(apn) => Some(apn),
                                Err(_why) => {
                                    #[cfg(feature = "service")]
                                    self.lane_notes.note(LaneStage::Handoff, _why);
                                    return self.finish(
                                        work,
                                        lines,
                                        op,
                                        attempt,
                                        Outcome::Rejected,
                                    );
                                }
                            }
                        } else {
                            None
                        };
                        #[cfg(feature = "guest")]
                        let apn = None;
                        match returning {
                            Some(profile) => files::Effect::Return { op, from, profile },
                            None => files::Effect::Switch { op, from, apn },
                        }
                    }
                    Effect::Store(store) => files::Effect::Store(store),
                    _ => unreachable!(),
                };
                let t = clock()?;
                #[cfg(all(feature = "service", not(feature = "guest")))]
                let second =
                    op.binding.slot == Slot::Two && matches!(effect, files::Effect::Switch { .. });
                let result = self.files.apply(
                    op.binding,
                    attempt.tag,
                    t.boot_ns,
                    t.monotonic_ns,
                    effect,
                    &expected,
                );
                #[cfg(all(feature = "service", not(feature = "guest")))]
                if second {
                    let why = match result {
                        Ok(Outcome::Confirmed) => "accepted",
                        Ok(Outcome::Unknown) => "unknown",
                        Ok(Outcome::Rejected) => "refused",
                        Err(files::Error::Changed) => "files changed",
                        Err(files::Error::InvalidIntent) => "invalid selection",
                        Err(files::Error::Stale) => "files stale",
                        Err(_) => "file admission",
                    };
                    self.lane_notes.note(LaneStage::Handoff, why);
                }
                #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
                if let Err(error) = &result {
                    if storing {
                        eprintln!("a22x-modemd: DataStore refused (files {error:?})");
                    }
                }
                let result = result.unwrap_or(Outcome::Rejected);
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
        #[cfg(all(feature = "service", not(feature = "guest")))]
        {
            self.mode_sample_error = None;
            if self.resting_turn(work, lines)? {
                return Ok(());
            }
        }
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
        if let Some((op, attempt, start)) = self.live {
            let now = clock()?.boot_ns;
            if self.link.current()?.is_some_and(|link| link.may_poll(now)) {
                self.verify(work, bus, policy, op)?;
                let link = self.link.active()?;
                if let Some(retiring) = self.service.retiring_setup() {
                    // This is the only poll that may start another child.
                    // An edited grant now permits only the original receipt.
                    if retiring != op {
                        return Err(Error::Stale);
                    }
                    link.retire(op, attempt.tag)?;
                }
                let files = &mut self.files;
                let reply = link.poll_bound(clock()?.boot_ns, op, attempt.tag, |until| {
                    // Inspect never creates a write witness. No request is
                    // restarted and the original receipt still owns finish.
                    let cut = clock()
                        .ok()
                        .and_then(|t| files.inspect(t.boot_ns, t.monotonic_ns).ok());
                    let current = cut.is_some_and(|fresh| {
                        clock().is_ok_and(|t| {
                            can_begin_link_change(op.binding.slot, start, fresh, t.boot_ns, until)
                        })
                    });
                    #[cfg(all(feature = "service", not(test)))]
                    if !current {
                        eprintln!(
                            "a22x-modemd: DataSetup veto before first link change ({})",
                            link_change_reason(op.binding.slot, start, cut)
                        );
                    }
                    current
                })?;
                if let Some(reply) = reply {
                    self.complete_link(work, lines, reply)?;
                }
            }
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        let mut timed = false;
        if self.staged.is_none() && (self.resample || clock()?.boot_ns >= self.next) {
            #[cfg(all(feature = "service", not(feature = "guest")))]
            {
                timed = self.resample && self.service.sample_due();
                self.attach_first_link(work, policy, bus)?;
            }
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
            let polled = self.profiles.poll(work, &ctx, &mut self.files);
            #[cfg(feature = "service")]
            self.rest.blame_profiles(polled.is_err());
            if polled? {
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
                        self.move_profile(b),
                        service::net::ProfileWork::Pending | service::net::ProfileWork::Disabled
                    ))
                    && self.profiles.idle()
                    && ctx.switch_ready(work, b)
            });
            // The gap is over after the IMS turn that follows. Take both lane
            // views again on the next turn, with every check repeated.
            #[cfg(all(feature = "service", not(feature = "guest")))]
            if follow_lane_timer(
                timed,
                selected.is_none() && check.current(&self.service, now),
                || work.mode_wait_clear(ctx.core),
            ) {
                self.next = 0;
            }
            #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
            if selected.is_none() && now >= self.switch_note {
                self.switch_note = now + 10_000_000_000;
                if check.owner.slot == Slot::Two {
                    self.lane_notes.note(
                        LaneStage::Sample,
                        work.profile_wait(ctx.core, &ctx.profile_turn),
                    );
                }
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
                    let only = self.only_home(b);
                    match move_selection(&mut self.profiles, only, b, ctx.source, work) {
                        Ok(apn) => Some(apn),
                        Err(_why) => {
                            #[cfg(feature = "service")]
                            self.lane_notes.note(LaneStage::Confirm, _why);
                            None
                        }
                    }
                } else {
                    None
                };
                #[cfg(feature = "guest")]
                let apn = None;
                // HOME and policy checks can consume the rest of the wait.
                // The data service independently compares both lane views,
                // the profile, PS dwell and foreground operation before issue.
                if check.current(&self.service, clock()?.boot_ns) {
                    #[cfg(all(feature = "service", not(feature = "guest")))]
                    let approved = b.slot == Slot::Two && apn.is_some();
                    let update = self.service.confirm(b, second.files.now_ns, second, apn)?;
                    #[cfg(all(feature = "service", not(feature = "guest")))]
                    if approved {
                        let why = if update
                            .effects
                            .iter()
                            .any(|e| matches!(e, Effect::Switch { .. }))
                        {
                            "switch offered"
                        } else {
                            self.service.secondary_lane_wait()
                        };
                        self.lane_notes.note(LaneStage::Confirm, why);
                    }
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
