// SPDX-License-Identifier: GPL-2.0-or-later
//! Synthetic port only. No file descriptors or Linux adapter are opened.
use super::*;
mod retirement;
mod unfinished;
mod v4;
use controller::{
    Controller,
    Readiness::{Ready, Waiting},
};
use std::cell::Cell;

pub(super) fn local(iid: u16) -> Ipv6Addr {
    Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, iid)
}
pub(super) fn global(subnet: u16, iid: u16) -> Ipv6Addr {
    Ipv6Addr::new(0x2001, 0xdb8, 0, subnet, 0, 0, 0, iid)
}
fn alias_text(link: Ipv6Addr, first: Ipv6Addr, second: Ipv6Addr) -> String {
    format!("{link} {first} {second}\n")
}
pub(super) fn owner(subnet: u16) -> Binding {
    let raw = alias_text(local(3), global(subnet, 4), global(subnet, 5));
    Binding {
        iface: Identity {
            device: 1,
            inode: 2,
            index: 3,
        },
        alias: Alias::parse(raw.as_bytes()).unwrap(),
    }
}
pub(super) fn lease(subnet: u16) -> Lease {
    Lease {
        source: Source {
            address: global(subnet, 3),
            created: u32::from(subnet),
        },
        valid_s: 42,
    }
}
pub(super) fn route() -> Route {
    Route {
        iface: owner(1).iface,
        peer: global(1, 4),
        source: lease(1).source,
    }
}

#[test]
fn cli_selects_only_fixed_lane_and_runtime_pairs() {
    let normal = OsStr::new("/run/a22x");
    let selected = OsStr::new("/run/a22x-selected");
    let none = std::iter::empty::<&str>;
    assert_eq!(Mode::select(Some(normal), none()), Some(Mode::Service));
    assert_eq!(Mode::Service.name(), "a22x1");
    assert_eq!(Mode::Sim2Once.name(), "a22x2");
    assert!(Mode::select(Some(selected), none()).is_none());
    assert!(Mode::select(None, none()).is_none());
    for path in [normal, selected] {
        assert_eq!(
            Mode::select(Some(path), ["--sim2-once"].into_iter()),
            Some(Mode::Sim2Once)
        );
        for arg in ["", "--sim2", "a22x1", "a22x2", "--help", "--sim2-once "] {
            assert!(Mode::select(Some(path), [arg].into_iter()).is_none());
        }
        assert!(Mode::select(Some(path), ["--sim2-once", "more"].into_iter()).is_none());
    }
    for path in ["/run/a22x/", "/run/a22x-selected/", "", "/run/a22x/../a22x"] {
        assert!(Mode::select(Some(OsStr::new(path)), none()).is_none());
        assert!(Mode::select(Some(OsStr::new(path)), ["--sim2-once"].into_iter()).is_none());
    }
}

#[test]
fn alias_is_exactly_link_local_and_two_validated_slots() {
    let a = global(1, 4);
    let b = Ipv6Addr::new(0xfd01, 0, 0, 0, 0, 0, 0, 6);
    let empty = Ipv6Addr::UNSPECIFIED;
    for (first, second, expected) in [
        (a, a, [Some(a), None]),
        (a, empty, [Some(a), None]),
        (empty, a, [Some(a), None]),
        (a, b, [Some(a), Some(b)]),
    ] {
        let raw = alias_text(local(3), first, second);
        let parsed = Alias::parse(raw.as_bytes()).unwrap().unwrap();
        assert!(
            parsed.local == local(3) && parsed.peers == expected && &*parsed.raw == raw.as_bytes()
        );
    }
    for bad in [
        local(7),
        Ipv6Addr::LOCALHOST,
        Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1),
        Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0, 1),
    ] {
        assert!(Alias::parse(alias_text(local(3), a, bad).as_bytes()).is_err());
    }
    for bad in [
        alias_text(a, a, b),
        alias_text(local(3), empty, empty),
        format!("{} {a}\n", local(3)),
        format!("{} {a} {b}", local(3)),
        format!("{} {a} {b}\n\n", local(3)),
        format!("{} {a} {b} {b}\n", local(3)),
        format!("{} {a}  {b}\n", local(3)),
        format!("{} {a}%zone {b}\n", local(3)),
        format!("{} {a}/128 {b}\n", local(3)),
        format!("{} {a} {b}\0\n", local(3)),
        format!("{}\n", "0".repeat(256)),
    ] {
        assert!(Alias::parse(bad.as_bytes()).is_err());
    }
    assert!(Alias::parse(b"\n").unwrap().is_none());
    assert!(Alias::parse(b"\xff\n").is_err());
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Action {
    Retire,
    Configure(Setting),
    Add(u32),
    Refresh(u32),
    Remove,
}
#[derive(Clone, Copy, Eq, PartialEq)]
enum Damage {
    LostAck,
    MissingReadback,
    Alias,
    Index,
    Inode,
    Source,
}
struct Fake {
    evidence: retirement::Evidence,
    owner: Binding,
    lease: Option<Lease>,
    attrs: [u32; 8],
    routes: Vec<Route>,
    /// Remaining lifetime of each route of `routes`, by destination.
    left: std::collections::HashMap<Ipv6Addr, u32>,
    foreign: Option<Ipv6Addr>,
    /// Destinations whose entry has lost its preferred source.
    orphans: Vec<Ipv6Addr>,
    stopped: bool,
    log: Vec<Action>,
    failure: Option<(usize, Damage)>,
    reads: Cell<usize>,
    replace_before: Option<usize>,
}

/// Two of the settings are one knob.
fn place(which: Setting) -> usize {
    match which {
        Setting::Rest => Setting::Pause as usize,
        _ => which as usize,
    }
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            evidence: Default::default(),
            owner: owner(1),
            lease: Some(lease(1)),
            attrs: [1, 1, 0, 0, 0, 4, 3600, 0],
            routes: vec![],
            left: Default::default(),
            foreign: None,
            orphans: vec![],
            stopped: false,
            log: vec![],
            failure: None,
            reads: Cell::new(0),
            replace_before: None,
        }
    }
}
impl Fake {
    fn effect(&mut self, action: Action, update: impl FnOnce(&mut Self)) -> Result<()> {
        self.log.push(action);
        let damage = self.failure.filter(|v| v.0 == self.log.len()).map(|v| v.1);
        if damage != Some(Damage::MissingReadback) {
            update(self)
        }
        match damage {
            Some(Damage::LostAck) => return Err(Fault::Unknown),
            Some(Damage::Alias) => self.owner = owner(2),
            Some(Damage::Index) => self.owner.iface.index += 1,
            Some(Damage::Inode) => self.owner.iface.inode += 1,
            Some(Damage::Source) => self.lease = Some(lease(2)),
            _ => (),
        }
        Ok(())
    }
}
impl Port for Fake {
    fn attached(&self) -> bool {
        true
    }
    fn binding(&self) -> Result<Binding> {
        let count = self.reads.get() + 1;
        self.reads.set(count);
        if self.replace_before == Some(count) {
            return Ok(owner(2));
        }
        Ok(self.owner.clone())
    }
    fn setting(&self, which: Setting) -> Result<u32> {
        Ok(self.attrs[place(which)])
    }
    fn configure(&mut self, which: Setting) -> Result<()> {
        self.effect(Action::Configure(which), |p| {
            p.attrs[place(which)] = which.value()
        })
    }
    fn leases(&self, owner: &Binding) -> Result<Leases> {
        assert!(&self.owner == owner);
        Ok(Leases {
            usable: self.lease,
            multiple: self.evidence.multiple(owner),
        })
    }
    fn route(&self, r: Route) -> Result<Match> {
        assert!(r.iface == self.owner.iface);
        Ok(if self.foreign == Some(r.peer) {
            Match::Foreign
        } else if self.orphans.contains(&r.peer) {
            Match::Orphan
        } else if self.routes.contains(&r) {
            Match::Exact(self.left.get(&r.peer).copied().unwrap_or(42))
        } else if self.routes.iter().any(|v| v.peer == r.peer) {
            Match::Foreign
        } else {
            Match::Missing
        })
    }
    fn add(&mut self, r: Route, valid_s: u32) -> Result<()> {
        assert!(self
            .owner
            .alias
            .as_ref()
            .unwrap()
            .peers
            .contains(&Some(r.peer)));
        assert!(self.lease.unwrap().source == r.source);
        let mut set = Setting::ORDER.map(Setting::value);
        // The questions of a line which has waited for long are rare.
        if self.attrs[place(Setting::Rest)] == Setting::Rest.value() {
            set[place(Setting::Rest)] = Setting::Rest.value();
        }
        assert!(self.attrs == set);
        assert_eq!(self.route(r)?, Match::Missing);
        self.effect(Action::Add(valid_s), |p| {
            p.routes.push(r);
            p.left.insert(r.peer, valid_s);
        })
    }
    fn refresh(&mut self, r: Route, valid_s: u32) -> Result<()> {
        assert!(matches!(self.route(r)?, Match::Exact(_)));
        assert!(self.lease.unwrap().source == r.source);
        self.effect(Action::Refresh(valid_s), |p| {
            p.left.insert(r.peer, valid_s);
        })
    }
    fn remove(&mut self, r: Route) -> Result<()> {
        assert!(matches!(self.route(r)?, Match::Exact(_) | Match::Orphan));
        self.effect(Action::Remove, |p| {
            if p.orphans.contains(&r.peer) {
                p.orphans.retain(|v| *v != r.peer);
                p.routes.retain(|v| v.peer != r.peer)
            } else {
                p.routes.retain(|v| *v != r)
            }
        })
    }
    fn primary_capture(&self, owner: &Binding) -> Result<cid3::Snapshot> {
        self.evidence.capture(owner)
    }
    fn retire(&mut self, owner: &Binding, plan: &cid3::Plan) -> Result<()> {
        assert!(plan.targets(owner.iface.index));
        let old = plan.remove();
        assert!(self.owner == *owner && self.routes.is_empty());
        self.effect(Action::Retire, |p| {
            p.lease = p.evidence.retire(owner, old);
        })
    }
    fn stopping(&self) -> bool {
        self.stopped
    }
}

#[test]
fn stable_lane_is_idempotent_and_stop_releases_only_service_routes() {
    for mode in [Mode::Service, Mode::Sim2Once] {
        let mut c = Controller::new(mode);
        let mut p = Fake::default();
        assert_eq!(c.tick(&mut p), Ok(Ready));
        assert_eq!(p.log[..8], Setting::ORDER.map(Action::Configure));
        assert_eq!(p.log[8..], [Action::Add(42); 2]);
        assert_eq!(c.tick(&mut p), Ok(Ready));
        assert_eq!(p.log.len(), 10);
        p.stopped = true;
        assert_eq!(c.stop(&mut p), Ok(()));
        assert_eq!(c.stop(&mut p), Ok(()));
        if mode == Mode::Service {
            assert_eq!(p.log[10..], [Action::Remove; 2]);
            assert!(p.routes.is_empty());
        } else {
            assert_eq!(p.log.len(), 10);
            assert_eq!(p.routes.len(), 2);
        }
    }
}

#[test]
fn one_shot_waits_only_for_slaac_and_rejects_rebinding() {
    let mut c = Controller::new(Mode::Sim2Once);
    let mut p = Fake {
        lease: None,
        ..Fake::default()
    };
    p.owner.alias = None;
    assert_eq!(c.tick(&mut p), Err(Fault::Missing));
    assert!(p.log.is_empty());
    assert_eq!(c.failed(Fault::Missing), Exit::Unavailable);
    p.owner = owner(1);
    let mut c = Controller::new(Mode::Sim2Once);
    for _ in 0..7 {
        assert_eq!(c.tick(&mut p), Ok(Waiting))
    }
    assert_eq!(p.log.len(), 8);
    assert_eq!(c.failed(Fault::Missing), Exit::Unknown);
    p.owner = owner(2);
    p.lease = Some(lease(2));
    assert_eq!(c.tick(&mut p), Err(Fault::Stale));
    assert_eq!(p.log.len(), 8);
}

#[test]
fn changed_lifetime_before_dispatch_or_stop_never_delivers() {
    for read in 2..=3 {
        let mut c = Controller::new(Mode::Service);
        let mut p = Fake {
            replace_before: Some(read),
            ..Fake::default()
        };
        assert_eq!(c.tick(&mut p), Err(Fault::Stale));
        assert!(p.log.is_empty());
    }
    for change in [Damage::Alias, Damage::Inode, Damage::Index] {
        let mut c = Controller::new(Mode::Service);
        let mut p = Fake::default();
        assert_eq!(c.tick(&mut p), Ok(Ready));
        match change {
            Damage::Alias => p.owner = owner(2),
            Damage::Index => p.owner.iface.index += 1,
            _ => p.owner.iface.inode += 1,
        }
        assert_eq!(c.stop(&mut p), Err(Fault::Stale));
        assert_eq!(p.log.len(), 10);
    }
}

#[test]
fn uncertainty_latches_at_every_mutation_including_last_release() {
    for damage in [
        Damage::LostAck,
        Damage::MissingReadback,
        Damage::Alias,
        Damage::Index,
        Damage::Inode,
        Damage::Source,
    ] {
        for mutation in 1..=12 {
            if damage == Damage::Source && !(9..=10).contains(&mutation) {
                continue;
            }
            let mut c = Controller::new(Mode::Service);
            let mut p = Fake {
                failure: Some((mutation, damage)),
                ..Fake::default()
            };
            if mutation <= 10 {
                assert_eq!(c.tick(&mut p), Err(Fault::Unknown))
            } else {
                assert_eq!(c.tick(&mut p), Ok(Ready));
                p.stopped = true;
                assert_eq!(c.stop(&mut p), Err(Fault::Unknown));
            }
            assert_eq!(c.failed(Fault::Busy), Exit::Unknown);
            let reads = p.reads.get();
            assert_eq!(c.tick(&mut p), Err(Fault::Unknown));
            assert_eq!(c.stop(&mut p), Err(Fault::Unknown));
            assert_eq!(p.log.len(), mutation);
            assert_eq!(p.reads.get(), reads);
        }
    }
}

#[test]
fn new_alias_never_reuses_old_source_even_if_iid_is_identical() {
    let mut c = Controller::new(Mode::Service);
    let mut p = Fake::default();
    assert_eq!(c.tick(&mut p), Ok(Ready));
    p.owner = owner(2);
    assert_eq!(c.tick(&mut p), Ok(Waiting));
    assert_eq!(p.log[10..], [Action::Remove; 2]);
    assert!(p.routes.is_empty());
    p.lease = Some(lease(2));
    assert_eq!(c.tick(&mut p), Ok(Ready));
    assert!(p.routes.iter().all(|r| r.source == lease(2).source));
    p.lease = Some(lease(1));
    assert_eq!(c.tick(&mut p), Ok(Waiting));
    assert!(p.routes.is_empty());
    p.lease = Some(lease(2));
    assert_eq!(c.tick(&mut p), Ok(Waiting));
    p.lease = Some(lease(3));
    assert_eq!(c.tick(&mut p), Ok(Ready));
    p.owner.alias = None;
    assert_eq!(c.tick(&mut p), Ok(Waiting));
    assert!(p.routes.is_empty());
    p.owner = owner(2);
    assert_eq!(c.tick(&mut p), Ok(Waiting));
}

#[test]
fn replacement_index_or_inode_cannot_inherit_source_or_ownership() {
    for change_index in [true, false] {
        let mut c = Controller::new(Mode::Service);
        let mut p = Fake::default();
        assert_eq!(c.tick(&mut p), Ok(Ready));
        if change_index {
            p.owner.iface.index += 1
        } else {
            p.owner.iface.inode += 1
        }
        assert_eq!(c.tick(&mut p), Ok(Waiting));
        assert_eq!(p.log.len(), 10);
        assert_eq!(c.stop(&mut p), Ok(()));
        assert_eq!(p.routes.len(), 2);
    }
}

#[test]
fn preexisting_and_foreign_entries_are_never_adopted_or_replaced() {
    for preset in [true, false] {
        let mut c = Controller::new(Mode::Service);
        let mut p = Fake {
            attrs: Setting::ORDER.map(Setting::value),
            ..Fake::default()
        };
        if preset {
            p.routes.push(route())
        } else {
            p.foreign = Some(global(1, 5))
        }
        assert_eq!(c.tick(&mut p), Err(Fault::Busy));
        assert_eq!(c.failed(Fault::Busy), Exit::Busy);
        assert_eq!(c.stop(&mut p), Ok(()));
        assert!(p.log.is_empty());
    }
    let mut c = Controller::new(Mode::Service);
    let mut p = Fake::default();
    assert_eq!(c.tick(&mut p), Ok(Ready));
    p.foreign = Some(global(1, 4));
    assert_eq!(c.stop(&mut p), Ok(()));
    assert_eq!(p.log[10..], [Action::Remove]);
    assert!(p.routes.len() == 1 && p.routes[0].peer == global(1, 4));
}

#[test]
fn no_reapply_on_external_policy_drift_and_lifetimes_stay_finite() {
    let mut c = Controller::new(Mode::Service);
    let mut p = Fake::default();
    p.lease.as_mut().unwrap().valid_s = u32::MAX;
    assert_eq!(c.tick(&mut p), Ok(Ready));
    assert_eq!(p.log[8..], [Action::Add(MAX_ROUTE_SECONDS); 2]);
    p.attrs[0] = 1;
    assert_eq!(c.tick(&mut p), Err(Fault::Stale));
    assert_eq!(p.log.len(), 10);
}

#[test]
fn a_link_taken_down_with_its_session_is_set_up_again() {
    for alias in [1, 2] {
        let mut c = Controller::new(Mode::Service);
        let mut p = Fake::default();
        assert_eq!(c.tick(&mut p), Ok(Ready));
        let done = p.log.len();
        // Down: the kernel drops the address and the routes.
        p.attrs[Setting::Up as usize] = 0;
        p.routes.clear();
        p.lease = None;
        p.owner = owner(alias);
        assert_eq!(c.tick(&mut p), Ok(Waiting));
        assert_eq!(p.log[done..], [Action::Configure(Setting::Up)]);
        // The address of the ended session cannot come back.
        p.lease = Some(lease(1));
        assert_eq!(c.tick(&mut p), Ok(Waiting));
        p.lease = Some(lease(2));
        assert_eq!(c.tick(&mut p), Ok(Ready));
        assert!(p.routes.iter().all(|r| r.source == lease(2).source));
        assert_eq!(p.log[done + 1..], [Action::Add(42), Action::Add(42)]);
    }
    // The one-shot lane has no life of its own: SIM2's owner decides.
    let mut c = Controller::new(Mode::Sim2Once);
    let mut p = Fake::default();
    assert_eq!(c.tick(&mut p), Ok(Ready));
    p.attrs[Setting::Up as usize] = 0;
    assert_eq!(c.tick(&mut p), Err(Fault::Stale));
}

fn simulate(mode: Mode, fixture: Result<Fake>, stop_at: u64) -> (Exit, Vec<u64>) {
    use std::time::Duration;
    let now = Cell::new(0);
    let mut waits = Vec::new();
    let mut available = Some(fixture);
    let status = controller::drive(
        mode,
        |requested| {
            assert_eq!(requested, mode);
            available.take().expect("unexpected reopen")
        },
        || now.get() >= stop_at,
        |d| {
            assert!(!d.is_zero());
            waits.push(d.as_secs());
            now.set(now.get() + d.as_secs());
            assert!(now.get() < 1000);
            false
        },
        || Duration::from_secs(now.get()),
    );
    (status, waits)
}

#[test]
fn one_shot_has_one_open_and_a_bounded_read_only_wait() {
    let mode = Mode::Sim2Once;
    for (fault, exit) in [
        (Fault::Missing, Exit::Unavailable),
        (Fault::Busy, Exit::Busy),
        (Fault::Invalid, Exit::Unavailable),
        (Fault::Unknown, Exit::Unknown),
    ] {
        assert_eq!(simulate(mode, Err(fault), 20), (exit, vec![]));
    }
    assert_eq!(
        simulate(mode, Ok(Fake::default()), 20),
        (Exit::Success, vec![])
    );
    let unavailable = Fake {
        attrs: Setting::ORDER.map(Setting::value),
        lease: None,
        ..Fake::default()
    };
    assert_eq!(
        simulate(mode, Ok(unavailable), 20),
        (Exit::Unavailable, vec![2, 2, 2, 2, 2, 2, 2, 1])
    );
    let pending = Fake {
        lease: None,
        ..Fake::default()
    };
    // Its own settings are all read back: late, but nothing is uncertain.
    assert_eq!(
        simulate(mode, Ok(pending), 20),
        (Exit::Unfinished, vec![2, 2, 2, 2, 2, 2, 2, 1])
    );
    let cancelled = Fake {
        lease: None,
        ..Fake::default()
    };
    assert_eq!(
        simulate(mode, Ok(cancelled), 4),
        (Exit::Unknown, vec![2; 2])
    );
    let uncertain = Fake {
        failure: Some((9, Damage::LostAck)),
        ..Fake::default()
    };
    assert_eq!(simulate(mode, Ok(uncertain), 20), (Exit::Unknown, vec![]));
}

#[test]
fn foreground_loop_parks_after_unknown_and_verifies_orderly_shutdown() {
    let mode = Mode::Service;
    assert_eq!(
        simulate(mode, Ok(Fake::default()), 10),
        (Exit::Success, vec![5, 5])
    );
    let stop_changed = Fake {
        failure: Some((12, Damage::Alias)),
        ..Fake::default()
    };
    assert_eq!(
        simulate(mode, Ok(stop_changed), 5),
        (Exit::Unknown, vec![5])
    );
    let lost = Fake {
        failure: Some((1, Damage::LostAck)),
        ..Fake::default()
    };
    assert_eq!(simulate(mode, Ok(lost), 8), (Exit::Unknown, vec![1; 8]));
    let no_alias = || Fake {
        owner: Binding {
            iface: owner(1).iface,
            alias: None,
        },
        ..Fake::default()
    };
    assert_eq!(
        simulate(mode, Ok(no_alias()), 10),
        (Exit::Success, vec![1; 10])
    );
    // Nothing happens for long: no reason to look every second any more.
    let (exit, waits) = simulate(mode, Ok(no_alias()), 300);
    assert_eq!(exit, Exit::Success);
    assert_eq!(waits[..120], [1; 120]);
    assert_eq!(waits[120..], [5; 36]);
}

/// The kernel does not report the name of a new session on a link which is
/// there already. On 24 December it was seen 4 s late, while the network mode
/// of SIM1 was changing, and the questions for a router were lost.
#[test]
fn a_new_session_on_an_old_link_is_seen_within_a_second() {
    for old in [0, 30, 119] {
        let mut p = Fake {
            owner: Binding {
                iface: owner(1).iface,
                alias: None,
            },
            ..Fake::default()
        };
        p.lease = None;
        assert_eq!(unfinished::seen(p, old), old + 1);
    }
}

#[test]
fn unchanged_alias_requires_forward_source_generation_after_loss() {
    let mut c = Controller::new(Mode::Service);
    let mut p = Fake::default();
    p.lease.as_mut().unwrap().source.created = u32::MAX - 1;
    assert_eq!(c.tick(&mut p), Ok(Ready));
    p.lease = None;
    assert_eq!(c.tick(&mut p), Ok(Waiting));
    p.lease = Some(lease(1));
    p.lease.as_mut().unwrap().source.created = u32::MAX - 1;
    assert_eq!(c.tick(&mut p), Ok(Waiting));
    assert!(p.routes.is_empty());
    p.lease = Some(lease(2));
    assert_eq!(c.tick(&mut p), Ok(Ready));
    p.lease = Some(lease(3));
    assert_eq!(c.tick(&mut p), Ok(Ready));
    assert_eq!(
        p.log[14..],
        [
            Action::Remove,
            Action::Remove,
            Action::Add(42),
            Action::Add(42)
        ]
    );
    assert!(p.routes.iter().all(|r| r.source == lease(3).source));
    p.lease.as_mut().unwrap().source.created += 1 << 31;
    assert_eq!(c.tick(&mut p), Ok(Waiting));
    assert!(p.routes.is_empty());
}

#[test]
fn service_renews_its_routes_at_half_life_and_not_before() {
    let mut c = Controller::new(Mode::Service);
    let mut p = Fake::default();
    assert_eq!(c.tick(&mut p), Ok(Ready));
    assert_eq!(p.log[8..], [Action::Add(42); 2]);
    // More than half of the 42 s lifetime left: nothing to do.
    for left in [42, 30, 22] {
        p.left.values_mut().for_each(|v| *v = left);
        assert_eq!(c.tick(&mut p), Ok(Ready));
        assert_eq!(p.log.len(), 10);
    }
    // At half-life both entries are renewed in place, never re-created.
    p.left.values_mut().for_each(|v| *v = 21);
    assert_eq!(c.tick(&mut p), Ok(Ready));
    assert_eq!(p.log[10..], [Action::Refresh(42); 2]);
    assert_eq!(p.routes.len(), 2);
    assert!(p.left.values().all(|v| *v == 42));
    // Renewed: the next tick has nothing to do.
    assert_eq!(c.tick(&mut p), Ok(Ready));
    assert_eq!(p.log.len(), 12);
    // Only one due: only that one.
    *p.left.get_mut(&global(1, 5)).unwrap() = 3;
    assert_eq!(c.tick(&mut p), Ok(Ready));
    assert_eq!(p.log[12..], [Action::Refresh(42)]);
    // The lane still releases them on stop.
    p.stopped = true;
    assert_eq!(c.stop(&mut p), Ok(()));
    assert!(p.routes.is_empty());
}

#[test]
fn one_shot_renews_existing_identical_routes_instead_of_refusing() {
    // A later call for the same lane finds the routes of the first one.
    let configured = || Fake {
        attrs: Setting::ORDER.map(Setting::value),
        routes: vec![
            route(),
            Route {
                peer: global(1, 5),
                ..route()
            },
        ],
        left: [(global(1, 4), 7), (global(1, 5), 40)]
            .into_iter()
            .collect(),
        ..Fake::default()
    };
    let mut c = Controller::new(Mode::Sim2Once);
    let mut p = configured();
    assert_eq!(c.tick(&mut p), Ok(Ready));
    // No setting written, nothing added or removed: both lifetimes renewed.
    assert_eq!(p.log, [Action::Refresh(42); 2]);
    assert_eq!(p.routes.len(), 2);
    assert!(p.left.values().all(|v| *v == 42));
    assert_eq!(
        simulate(Mode::Sim2Once, Ok(configured()), 20),
        (Exit::Success, vec![])
    );

    // One lapsed, one still there: add the one, renew the other.
    let mut p = configured();
    p.routes.retain(|r| r.peer != global(1, 4));
    let mut c = Controller::new(Mode::Sim2Once);
    assert_eq!(c.tick(&mut p), Ok(Ready));
    assert_eq!(p.log, [Action::Add(42), Action::Refresh(42)]);

    // Anything not exactly ours is still never touched.
    let mut p = configured();
    p.foreign = Some(global(1, 5));
    let mut c = Controller::new(Mode::Sim2Once);
    assert_eq!(c.tick(&mut p), Err(Fault::Busy));
    assert!(p.log.is_empty());
    // An entry for an older source of the same lane is someone else's.
    let mut p = configured();
    p.routes[0].source = lease(2).source;
    let mut c = Controller::new(Mode::Sim2Once);
    assert_eq!(c.tick(&mut p), Err(Fault::Busy));
    assert!(p.log.is_empty());
}

#[test]
fn a_renewal_without_proof_of_the_new_lifetime_is_uncertain() {
    for damage in [Damage::MissingReadback, Damage::LostAck, Damage::Source] {
        let mut c = Controller::new(Mode::Service);
        let mut p = Fake::default();
        assert_eq!(c.tick(&mut p), Ok(Ready));
        p.left.values_mut().for_each(|v| *v = 10);
        p.failure = Some((11, damage));
        assert_eq!(c.tick(&mut p), Err(Fault::Unknown));
        assert_eq!(c.failed(Fault::Busy), Exit::Unknown);
        assert_eq!(p.log[10..], [Action::Refresh(42)]);
        // Latched: no further effect, not even the second renewal.
        assert_eq!(c.tick(&mut p), Err(Fault::Unknown));
        assert_eq!(p.log.len(), 11);
    }
}
