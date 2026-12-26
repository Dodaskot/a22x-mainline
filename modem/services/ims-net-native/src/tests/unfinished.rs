//! A one-shot call that ends too early: what it may say about its own link,
//! and what the next call does with what is left.
use super::*;

use std::{cell::RefCell, rc::Rc, time::Duration};

struct Shared(Rc<RefCell<Fake>>);
impl Port for Shared {
    fn attached(&self) -> bool {
        self.0.borrow().attached()
    }
    fn binding(&self) -> Result<Binding> {
        self.0.borrow().binding()
    }
    fn setting(&self, which: Setting) -> Result<u32> {
        self.0.borrow().setting(which)
    }
    fn configure(&mut self, which: Setting) -> Result<()> {
        self.0.borrow_mut().configure(which)
    }
    fn leases(&self, owner: &Binding) -> Result<Leases> {
        self.0.borrow().leases(owner)
    }
    fn route(&self, target: Route) -> Result<Match> {
        self.0.borrow().route(target)
    }
    fn add(&mut self, target: Route, valid_s: u32) -> Result<()> {
        self.0.borrow_mut().add(target, valid_s)
    }
    fn refresh(&mut self, target: Route, valid_s: u32) -> Result<()> {
        self.0.borrow_mut().refresh(target, valid_s)
    }
    fn remove(&mut self, target: Route) -> Result<()> {
        self.0.borrow_mut().remove(target)
    }
    fn primary_capture(&self, owner: &Binding) -> Result<cid3::Snapshot> {
        self.0.borrow().primary_capture(owner)
    }
    fn retire(&mut self, owner: &Binding, plan: &cid3::Plan) -> Result<()> {
        self.0.borrow_mut().retire(owner, plan)
    }
    fn stopping(&self) -> bool {
        false
    }
}

/// The port with a script: at these seconds the address comes or goes.
fn at(script: &'static [(u64, bool)], mut p: Fake, mode: Mode, stop: u64) -> (Exit, u64, Fake) {
    p.lease = None;
    let port = Rc::new(RefCell::new(p));
    let now = Cell::new(0);
    let exit = controller::drive(
        mode,
        |_| Ok(Shared(port.clone())),
        || now.get() >= stop,
        |d| {
            now.set(now.get() + d.as_secs());
            if let Some((_, up)) = script.iter().filter(|(t, _)| *t <= now.get()).last() {
                port.borrow_mut().lease = up.then(|| lease(1));
            }
            false
        },
        || Duration::from_secs(now.get()),
    );
    let port = std::mem::take(&mut *port.borrow_mut());
    (exit, now.get(), port)
}

#[test]
fn a_late_address_leaves_a_known_link_and_the_next_call_completes_it() {
    // Live 22.12: solicitations without an answer until the end of the call.
    let once = Mode::Sim2Once;
    let (exit, end, p) = at(&[(17, true)], Fake::default(), once, 99);
    assert_eq!((exit, end), (Exit::Unfinished, 15));
    assert_eq!(p.log, Setting::ORDER.map(Action::Configure));
    let (exit, end, p) = at(&[(0, true), (2, true)], p, once, 99);
    assert_eq!((exit, end), (Exit::Success, 2));
    // Nothing is set a second time.
    assert_eq!(p.log[8..], [Action::Add(42); 2]);
}

#[test]
fn the_deadline_itself_is_looked_at() {
    for (up, exit, at_s) in [
        (13, Exit::Success, 14),
        (15, Exit::Success, 15),
        (16, Exit::Unfinished, 15),
    ] {
        let script: &'static [(u64, bool)] = match up {
            13 => &[(13, true)],
            15 => &[(15, true)],
            _ => &[(16, true)],
        };
        let (seen, end, _) = at(script, Fake::default(), Mode::Sim2Once, 99);
        assert_eq!((seen, end), (exit, at_s));
    }
}

#[test]
fn the_primary_service_waits_for_an_address_without_a_limit() {
    let (exit, end, p) = at(&[(60, true)], Fake::default(), Mode::Service, 80);
    assert_eq!((exit, end), (Exit::Success, 80));
    assert_eq!(
        p.log[8..],
        [
            Action::Configure(Setting::Rest),
            Action::Add(42),
            Action::Add(42),
            Action::Remove,
            Action::Remove
        ]
    );
}

#[test]
fn unfinished_needs_a_complete_readback_of_the_same_link() {
    let fresh = || {
        let mut c = Controller::new(Mode::Sim2Once);
        let mut p = Fake {
            lease: None,
            ..Fake::default()
        };
        assert_eq!(c.tick(&mut p), Ok(Waiting));
        (c, p)
    };
    let (c, p) = fresh();
    assert_eq!(c.conclude(&p, Fault::Missing), Exit::Unfinished);
    assert_eq!(c.conclude(&p, Fault::Invalid), Exit::Unfinished);
    // Stopped from outside: nobody asked for another call.
    assert_eq!(c.conclude(&p, Fault::Stopped), Exit::Unknown);
    for n in 0..8 {
        let (c, mut p) = fresh();
        p.attrs[n] ^= 1;
        assert_eq!(c.conclude(&p, Fault::Missing), Exit::Unknown);
    }
    for change in [Damage::Alias, Damage::Index, Damage::Inode] {
        let (c, mut p) = fresh();
        match change {
            Damage::Alias => p.owner = owner(2),
            Damage::Index => p.owner.iface.index += 1,
            _ => p.owner.iface.inode += 1,
        }
        assert_eq!(c.conclude(&p, Fault::Stale), Exit::Unknown);
    }
    // A change without its own proof stays uncertain, whatever a later
    // look shows.
    for damage in [Damage::LostAck, Damage::MissingReadback] {
        for mutation in 1..=10 {
            let mut c = Controller::new(Mode::Sim2Once);
            let mut p = Fake {
                failure: Some((mutation, damage)),
                ..Fake::default()
            };
            assert_eq!(c.tick(&mut p), Err(Fault::Unknown));
            assert_eq!(c.conclude(&p, Fault::Unknown), Exit::Unknown);
            assert_eq!(p.log.len(), mutation);
        }
    }
}

#[test]
fn an_entry_without_its_source_is_replaced_only_by_its_owner() {
    let left = || Fake {
        attrs: Setting::ORDER.map(Setting::value),
        routes: vec![Route {
            source: lease(9).source,
            ..route()
        }],
        orphans: vec![global(1, 4)],
        ..Fake::default()
    };
    let mut c = Controller::new(Mode::Sim2Once);
    let mut p = left();
    assert_eq!(c.tick(&mut p), Ok(Ready));
    assert_eq!(p.log, [Action::Remove, Action::Add(42), Action::Add(42)]);
    assert!(p.routes.len() == 2 && p.routes.iter().all(|r| r.source == lease(1).source));
    // The service has a memory. An entry it does not know is not its own.
    let mut c = Controller::new(Mode::Service);
    let mut p = left();
    assert_eq!(c.tick(&mut p), Err(Fault::Busy));
    assert!(p.log.is_empty());
    // Its own ones are released when their address is gone.
    let mut c = Controller::new(Mode::Service);
    let mut p = Fake::default();
    assert_eq!(c.tick(&mut p), Ok(Ready));
    p.lease = None;
    p.orphans = vec![global(1, 4), global(1, 5)];
    assert_eq!(c.tick(&mut p), Ok(Waiting));
    assert_eq!(p.log[10..], [Action::Remove; 2]);
    p.lease = Some(lease(2));
    assert_eq!(c.tick(&mut p), Ok(Ready));
    assert_eq!(p.log[12..], [Action::Add(42); 2]);
}

/// A session begins at this second without a word of the kernel. When is the
/// link up, which makes the kernel ask for a router?
pub(super) fn seen(p: Fake, begins: u64) -> u64 {
    let (now, up) = (Cell::new(0), Cell::new(None));
    let port = Rc::new(RefCell::new(p));
    controller::drive(
        Mode::Service,
        |_| Ok(Shared(port.clone())),
        || up.get().is_some(),
        |d| {
            now.set(now.get() + d.as_secs());
            assert!(now.get() < 1000);
            if now.get() > begins {
                port.borrow_mut().owner = owner(1);
            }
            if !port.borrow().log.is_empty() {
                up.set(Some(now.get() - d.as_secs()));
            }
            false
        },
        || Duration::from_secs(now.get()),
    );
    up.get().unwrap()
}

/// A network which never answers does not keep the radio awake for good, and
/// the next session asks often again.
#[test]
fn a_line_without_a_router_soon_asks_less_and_less() {
    let (_, _, mut p) = at(&[(500, true)], Fake::default(), Mode::Service, 300);
    let set = Setting::ORDER.map(Action::Configure);
    assert_eq!(p.log[..8], set);
    assert_eq!(p.log[8..], [Action::Configure(Setting::Rest)]);
    assert_eq!(p.setting(Setting::Pause), Ok(60));
    // Not before its time, and not for a line which has its address.
    let (never, soon): (&[_], &[_]) = (&[(500, true)], &[(20, true)]);
    for (script, stop) in [(never, 30), (soon, 300)] {
        let (_, _, p) = at(script, Fake::default(), Mode::Service, stop);
        assert!(!p.log.contains(&Action::Configure(Setting::Rest)));
    }
    p.log.clear();
    p.owner = owner(2);
    let (_, _, p) = at(&[(500, true)], p, Mode::Service, 30);
    assert_eq!(p.log, [Action::Configure(Setting::Pause)]);
}
