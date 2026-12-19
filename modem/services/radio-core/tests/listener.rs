//! An in-memory loop. No descriptors, kernel paths or runtime clocks.
use a22x_radio_core::events::*;
use std::cell::RefCell;
use std::rc::Rc;
pub const WATCH: u32 = 73;

#[derive(Default)]
pub struct Loop {
    pub timer: Option<u32>,
    pub watch: bool,
    pub open: bool,
    pub issue: &'static str,
    pub token: Option<[u8; 3]>,
    pub before: Pending,
    pub after: Pending,
    next: u32,
    pub log: String,
}
#[derive(Clone, Default)]
pub struct Fake(pub Rc<RefCell<Loop>>);
pub struct Input;
pub struct Identity(Rc<RefCell<Loop>>, u64);

impl PartialEq for Identity {
    fn eq(&self, other: &Self) -> bool {
        self.0.borrow_mut().log.push('i');
        self.1 == other.1
    }
}
impl Eq for Identity {}

impl Port for Fake {
    type Id = u32;
    type Input = Input;
    type Identity = Identity;
    fn open_v1(&mut self) -> Result<Input, OpenError> {
        let mut env = self.0.borrow_mut();
        env.log.push('o');
        match env.issue {
            "missing" => Err(OpenError::Missing),
            "open" => Err(OpenError::Fault),
            _ => {
                assert!(!env.open);
                env.open = true;
                Ok(Input)
            }
        }
    }
    fn token(&mut self, _: &Input) -> Option<[u8; 3]> {
        let mut env = self.0.borrow_mut();
        assert!(env.open);
        env.log.push('r');
        env.token
    }
    fn input_identity(&mut self, _: &Input) -> Option<Identity> {
        let mut env = self.0.borrow_mut();
        assert!(env.open);
        env.log.push('f');
        (env.issue != "fstat").then(|| Identity(self.0.clone(), 7))
    }
    fn name_identity(&mut self) -> Option<Identity> {
        let mut env = self.0.borrow_mut();
        assert!(env.open);
        env.log.push('p');
        if env.issue == "stat" {
            return None;
        }
        Some(Identity(
            self.0.clone(),
            if env.issue == "replace" { 8 } else { 7 },
        ))
    }
    fn watch(&mut self, _: &Input) -> Option<u32> {
        let mut env = self.0.borrow_mut();
        assert!(env.open && !env.watch);
        env.log.push('w');
        if matches!(env.issue, "install" | "watch-throw") {
            return None;
        }
        env.watch = true;
        Some(WATCH)
    }
    fn timer(&mut self, ns: u64) -> u32 {
        let mut env = self.0.borrow_mut();
        assert_eq!(ns, 150_000_000);
        assert!(env.timer.is_none());
        env.log.push('a');
        env.next += 1;
        let id = 100 + env.next;
        env.timer = Some(id);
        id
    }
    fn remove(&mut self, id: u32) {
        let mut env = self.0.borrow_mut();
        if id == WATCH {
            assert!(env.watch);
            env.watch = false;
            env.log.push('u')
        } else {
            assert_eq!(env.timer.take(), Some(id));
            env.log.push('t')
        }
    }
    fn close(&mut self, _: Input) {
        let mut env = self.0.borrow_mut();
        assert!(env.open);
        env.open = false;
        env.log.push('c');
    }
    fn pending(&self) -> Pending {
        self.0.borrow().before
    }
    fn scan(&mut self) -> bool {
        let mut env = self.0.borrow_mut();
        env.log.push('s');
        env.before = env.after;
        !matches!(env.issue, "mark" | "throw")
    }
}

#[test]
fn ready_failure_removes_its_own_watch_without_unregistering_it_twice() {
    let port = Fake::default();
    let mut listener = Listener::new(port.clone(), true);
    port.0.borrow_mut().token = Some(*b"v1\n");
    assert_eq!(listener.check(), Check::Complete);
    assert!(!listener.tick(101));
    port.0.borrow_mut().timer = None;
    assert!(!listener.ready(
        WATCH,
        Condition {
            input: true,
            error: true,
            ..Condition::default()
        }
    ));
    port.0.borrow_mut().watch = false;
    assert!(!listener.ready(
        WATCH,
        Condition {
            input: true,
            ..Condition::default()
        }
    ));
    assert_eq!(listener.mode(), Mode::Polling);
    assert_eq!(listener.check(), Check::Complete);
    listener.stop();
    listener.stop();
    drop(listener);
    assert_eq!(port.0.borrow().log, "aorwscat");
}

#[test]
fn old_deadline_cannot_consume_a_rearmed_timer() {
    let port = Fake::default();
    port.0.borrow_mut().token = Some(*b"v1\n");
    let mut listener = Listener::new(port.clone(), true);
    assert_eq!(listener.check(), Check::Complete);
    assert!(!listener.tick(101));
    port.0.borrow_mut().timer = None;
    listener.arm();
    listener.arm();
    assert!(!listener.tick(101));
    assert!(listener.timer_armed());
    assert!(!listener.ready(
        WATCH + 1,
        Condition {
            input: true,
            ..Condition::default()
        }
    ));
    assert_eq!(listener.mode(), Mode::Watching);
    drop(listener);
    assert_eq!(port.0.borrow().log, "aorwsauct");
}

#[test]
fn missing_is_transient_only_before_attachment() {
    let port = Fake::default();
    port.0.borrow_mut().issue = "missing";
    let mut listener = Listener::new(port.clone(), true);
    assert_eq!(listener.check(), Check::Complete);
    assert_eq!(listener.mode(), Mode::Probing);
    port.0.borrow_mut().issue = "";
    port.0.borrow_mut().token = Some(*b"v1\n");
    assert_eq!(listener.check(), Check::Complete);
    port.0.borrow_mut().issue = "replace";
    assert_eq!(listener.check(), Check::Fallback);
    assert_eq!(listener.check(), Check::Complete);
    drop(listener);
    assert_eq!(port.0.borrow().log, "aoorwsfpiuct")
}

#[test]
fn bad_token_never_installs_a_source_or_scans() {
    for token in [None, Some(*b"v2\n")] {
        let port = Fake::default();
        port.0.borrow_mut().token = token;
        let mut listener = Listener::new(port.clone(), true);
        assert_eq!(listener.check(), Check::Fallback);
        assert_eq!(listener.mode(), Mode::Polling);
        drop(listener);
        assert_eq!(port.0.borrow().log, "aorct")
    }
}

#[test]
fn no_v1_stays_on_the_single_timer() {
    let port = Fake::default();
    let mut listener = Listener::new(port.clone(), false);
    listener.arm();
    assert_eq!(listener.check(), Check::Complete);
    assert!(listener.tick(101));
    listener.stop();
    listener.arm();
    assert!(!listener.tick(101));
    assert_eq!(port.0.borrow().log, "ast");
}
