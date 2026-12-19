#![allow(dead_code)]
#[path = "../../../ims-call-out/tests/common/mod.rs"]
pub mod plans;
use a22x_ims_media::{
    cp, multi, Action, Binding, Error, Events, Failure, Key, Receipt, Route, Scope,
};
use std::cell::RefCell;
use std::rc::Rc;

pub fn config() -> multi::Config {
    multi::Config {
        me: plans::LOCAL,
        pc: 5060,
        contact: "<sip:local@example.invalid>".into(),
        server: "test-suite".into(),
        ringing_ns: 120_000_000_000,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Effect {
    Packet(Route, String),
    Plan(Vec<(cp::Command, Vec<u8>)>),
    Sdp(String, u64, String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Inject {
    None,
    Reserve,
    Duplicate,
    Changed,
    Stale,
    Unknown,
    Refuse,
    Pending,
    Timeout,
    Partial,
    Sdp,
    Start,
    Send,
    Answer,
}

pub struct Trace {
    pub scope: Scope,
    pub next: u64,
    pub now: u64,
    pub fail: Inject,
    pub keys: Vec<Key>,
    pub effects: Vec<Effect>,
    pub queued: Option<(usize, String)>,
    pub lost: bool,
    pub rejected: String,
}

pub type Log = Rc<RefCell<Trace>>;

pub struct Synthetic {
    inner: plans::Driver,
    trace: Log,
    random: u64,
}

impl Synthetic {
    pub fn new(binding: Binding, epoch: u64, dialog: u64) -> (Self, Log) {
        let trace = Rc::new(RefCell::new(Trace {
            scope: Scope {
                binding,
                epoch,
                dialog,
            },
            next: 0,
            now: 0,
            fail: Inject::None,
            keys: vec![],
            effects: vec![],
            queued: None,
            lost: false,
            rejected: String::new(),
        }));
        (
            Self {
                inner: plans::Driver {
                    owner: binding,
                    state: cp::State::new(binding),
                    ..plans::Driver::new(binding.slot)
                },
                trace: trace.clone(),
                random: 16,
            },
            trace,
        )
    }
}

impl Events for Synthetic {
    fn owner(&self) -> Scope {
        self.trace.borrow().scope
    }
    fn now_ns(&self) -> u64 {
        self.trace.borrow().now
    }
    fn random(&mut self) -> u64 {
        self.random += 1;
        self.random
    }
    fn reserve(&mut self, scope: Scope, action: Action) -> Result<u64, Error> {
        let mut t = self.trace.borrow_mut();
        assert_eq!(scope, t.scope);
        match t.fail {
            Inject::Reserve => return Err(Error::Rejected),
            Inject::Duplicate => return Ok(t.next),
            _ => {}
        }
        t.next += 1;
        let serial = t.next;
        t.keys.push(Key {
            scope,
            serial,
            action,
        });
        Ok(serial)
    }
    fn packet(&mut self, mut key: Key, message: &str) -> Receipt<multi::Delivery> {
        let mut t = self.trace.borrow_mut();
        assert_eq!(Some(&key), t.keys.last());
        let Action::Packet(route) = key.action else {
            panic!("packet reservation")
        };
        // The Python API uses its answer callback for cached responses too.
        let kind = if route == Route::Replay {
            Route::Answer
        } else {
            route
        };
        t.effects.push(Effect::Packet(kind, message.to_owned()));
        let mut value = multi::Delivery::Sent;
        match t.fail {
            Inject::Changed => t.scope.epoch += 1,
            Inject::Stale => key.scope.epoch += 1,
            Inject::Unknown => value = multi::Delivery::Unknown,
            Inject::Send if kind == Route::Send => value = multi::Delivery::Refused,
            Inject::Answer if kind == Route::Answer => value = multi::Delivery::Refused,
            Inject::Refuse => value = multi::Delivery::Refused,
            _ => return Receipt { key, value },
        }
        t.fail = Inject::None;
        Receipt { key, value }
    }
    fn media(&mut self, mut key: Key, plan: cp::Plan) -> Receipt<Result<cp::Report, Failure>> {
        let mut t = self.trace.borrow_mut();
        assert_eq!(Some(&key), t.keys.last());
        assert_eq!(key.action, Action::Media);
        assert!(self.inner.serial < key.serial);
        self.inner.serial = key.serial - 1;
        let mut observed = vec![];
        let mut report = self.inner.drive(plan, |intent| {
            assert_eq!(intent.binding, key.scope.binding);
            assert_eq!(intent.token.serial, key.serial);
            assert_eq!(usize::from(intent.token.step), observed.len());
            observed.push((intent.command, intent.data.clone()));
            match t.fail {
                Inject::Unknown => cp::Verdict::SendUnknown,
                Inject::Refuse => cp::Verdict::Refused,
                Inject::Start
                    if intent.command == cp::Command::Channel
                        && observed[0].0 == cp::Command::CallInfo =>
                {
                    t.fail = Inject::None;
                    cp::Verdict::Refused
                }
                _ => cp::Verdict::Accepted,
            }
        });
        t.effects.push(Effect::Plan(observed));
        match t.fail {
            Inject::Stale => key.scope.epoch += 1,
            Inject::Changed => t.scope.epoch += 1,
            Inject::Partial => report.receipts[0] = None,
            Inject::Pending | Inject::Timeout => {
                let error = if t.fail == Inject::Timeout {
                    Error::Timeout
                } else {
                    Error::InProgress
                };
                t.fail = Inject::None;
                return Receipt {
                    key,
                    value: Err(Failure {
                        error,
                        uncertain: false,
                    }),
                };
            }
            Inject::Refuse | Inject::Unknown => {}
            _ => {
                return Receipt {
                    key,
                    value: Ok(report),
                }
            }
        }
        t.fail = Inject::None;
        Receipt {
            key,
            value: Ok(report),
        }
    }
    fn binding_loss(&self) -> bool {
        self.trace.borrow().lost
    }
    fn dialog_rejected(&self, identity: &str) -> bool {
        let t = self.trace.borrow();
        !t.rejected.is_empty() && t.rejected == identity
    }
    fn queued_cancel(&mut self, _: &str) -> Option<String> {
        let mut t = self.trace.borrow_mut();
        let (remaining, _) = t.queued.as_mut()?;
        if *remaining == 0 {
            t.queued.take().map(|(_, packet)| packet)
        } else {
            *remaining -= 1;
            None
        }
    }
}
