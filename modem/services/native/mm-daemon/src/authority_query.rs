//! Authority lookups are calls to the bus daemon. In particular MM's name
//! is always an argument, never the destination of a synchronous self-call.
use super::{Connection, Duration, Message, MessageType, DBUS, DBUS_PATH, MM, OFONO};
use crate::bus::{failure, EXT, ROOT};
#[cfg(all(feature = "service", not(feature = "guest")))]
use crate::bus::{modem, sim};
#[cfg(all(feature = "service", not(feature = "guest")))]
use a22x_telephony::subscription::Slot;
use dbus::{
    arg::{Arg, ArgType, Get},
    blocking::BlockingSender,
};

enum Identity<'a> {
    Manager,
    Adapter,
    User(&'a str),
}

impl Identity<'_> {
    fn request(self) -> Option<Message> {
        let (member, name) = match self {
            Self::Manager => ("GetNameOwner", MM),
            Self::Adapter => ("GetNameOwner", OFONO),
            Self::User(sender) => ("GetConnectionUnixUser", sender),
        };
        let mut call = Message::new_method_call(DBUS, DBUS_PATH, DBUS, member).ok()?;
        call.set_auto_start(false);
        Some(call.append1(name))
    }

    fn query<T: Arg + for<'a> Get<'a>>(self, bus: &Connection) -> Option<T> {
        let response = bus
            .send_with_reply_and_block(self.request()?, Duration::from_millis(800))
            .ok()?;
        read(&response)
    }
}

fn read<'a, T: Arg + Get<'a>>(response: &'a Message) -> Option<T> {
    if response.msg_type() != MessageType::MethodReturn
        || response.sender().as_deref() != Some(DBUS)
    {
        return None;
    }
    let mut fields = response.iter_init();
    let result = fields.read::<T>().ok()?;
    (fields.arg_type() == ArgType::Invalid).then_some(result)
}

fn matches(owner: Option<String>, expected: &str) -> bool {
    expected.starts_with(':') && expected.len() > 1 && owner.as_deref() == Some(expected)
}

pub(super) fn owns_manager(bus: &Connection) -> bool {
    bus.channel().is_connected()
        && matches(Identity::Manager.query(bus), bus.unique_name().as_ref())
}

pub(super) fn owns_adapter(bus: &Connection, sender: &str) -> bool {
    matches(Identity::Adapter.query(bus), sender)
}

pub(super) fn uid(bus: &Connection, sender: &str) -> Option<u32> {
    if !sender.starts_with(':') || sender.len() == 1 {
        return None;
    }
    Identity::User(sender).query(bus)
}

/// What the bus daemon said about names, kept between its signals instead
/// of asked again for every request and turn (nine calls a second on an
/// idle phone). A unique name is never reused on a bus and its user never
/// changes. MM's name was requested without replacement or queueing, so
/// only this connection can give it up; the bus sends NameLost and
/// NameOwnerChanged before any later message, and the admission ends the
/// service on either. The service only keeps these answers (policy set);
/// a fresh question still precedes every turn that may settle a journal.
#[derive(Default)]
pub(crate) struct Names {
    /// MM's name confirmed by the bus and not reported lost since.
    manager: std::cell::Cell<bool>,
    /// oFono's owner as last reported; None: not known.
    adapter: std::cell::RefCell<Option<String>>,
    users: std::cell::RefCell<std::collections::HashMap<String, u32>>,
}

/// Unique names of clients that have gone are only forgotten in bulk.
const USERS: usize = 32;

impl Names {
    pub(crate) fn observe(&self, m: &Message) {
        if m.msg_type() != MessageType::Signal
            || m.sender().as_deref() != Some(DBUS)
            || m.interface().as_deref() != Some(DBUS)
        {
            return;
        }
        match m.member().as_deref() {
            Some("NameOwnerChanged") => {
                let Ok((name, _, now)) = m.read3::<String, String, String>() else {
                    // Unreadable: forget everything.
                    self.manager.set(false);
                    self.adapter.take();
                    self.users.borrow_mut().clear();
                    return;
                };
                match name.as_str() {
                    MM => self.manager.set(false),
                    OFONO => *self.adapter.borrow_mut() = Some(now),
                    unique => {
                        self.users.borrow_mut().remove(unique);
                    }
                }
            }
            Some("NameLost") if m.read1::<&str>().map_or(true, |name| name == MM) => {
                self.manager.set(false);
            }
            _ => {}
        }
    }
}

const RETIRE: &str = "ConfirmRetirement";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Transition {
    initial: [u64; 2],
    last: [u64; 2],
}
impl Transition {
    fn read(request: &Message, mm: &str) -> Option<Self> {
        if request.msg_type() != MessageType::MethodCall
            || request.interface().as_deref() != Some(EXT)
            || request.member().as_deref() != Some(RETIRE)
            || request.path().as_deref() != Some(ROOT)
            || request.get_no_reply()
            || request.get_auto_start()
            || request.get_serial().unwrap_or_default() == 0
            || !mm.starts_with(':')
            || request.destination().as_deref() != Some(mm)
        {
            return None;
        }
        let sender = request.sender()?;
        if sender.len() <= 1 || !sender.starts_with(':') || &*sender == mm {
            return None;
        }
        let mut f = request.iter_init();
        let initial = [f.read::<u64>().ok()?, f.read::<u64>().ok()?];
        let last = [f.read::<u64>().ok()?, f.read::<u64>().ok()?];
        (f.arg_type() == ArgType::Invalid
            && !initial.contains(&0)
            && last != initial
            && last[0] >= initial[0]
            && last[1] >= initial[1])
            .then_some(Self { initial, last })
    }

    fn reply(self, request: &Message) -> Message {
        request
            .method_return()
            .append2(self.initial[0], self.initial[1])
            .append2(self.last[0], self.last[1])
    }
}

// Keep direct MM clients and deferred completions on the same bounded,
// non-activating bus-daemon queries as Authority1. These methods provide
// evidence only. The caller still applies the existing client/peer policy.
impl super::super::Manager<'_> {
    /// A fresh answer of the bus: before an action or a journal entry.
    pub(in super::super) fn owns_mm(&self) -> bool {
        let owns = owns_manager(self.connection);
        self.names.manager.set(owns && self.policy.is_some());
        owns
    }

    /// The kept answer, for reads. Asks the bus only when nothing is kept.
    pub(in super::super) fn owns_mm_kept(&self) -> bool {
        if self.policy.is_none() || !self.names.manager.get() {
            return self.owns_mm();
        }
        self.connection.channel().is_connected()
    }

    pub(crate) fn observe_names(&self, m: &Message) {
        self.names.observe(m);
    }

    pub(in super::super) fn request_uid(&self, request: &Message) -> Option<u32> {
        self.user(&request.sender()?)
    }

    pub(in super::super) fn user(&self, sender: &str) -> Option<u32> {
        if self.policy.is_none() {
            return uid(self.connection, sender);
        }
        if let Some(&kept) = self.names.users.borrow().get(sender) {
            return Some(kept);
        }
        let found = uid(self.connection, sender)?;
        let mut users = self.names.users.borrow_mut();
        if users.len() >= USERS {
            users.clear();
        }
        users.insert(sender.to_owned(), found);
        Some(found)
    }

    pub(in super::super) fn current_adapter(&self, sender: &str) -> bool {
        self.policy
            .is_some_and(crate::admission::Admission::adapter)
            && self.adapter_is(sender)
    }

    pub(in super::super) fn adapter_is(&self, sender: &str) -> bool {
        if self.policy.is_none() {
            return owns_adapter(self.connection, sender);
        }
        if let Some(owner) = self.names.adapter.borrow().as_deref() {
            return matches(Some(owner.to_owned()), sender);
        }
        let owner = Identity::Adapter.query::<String>(self.connection);
        if let Some(found) = &owner {
            *self.names.adapter.borrow_mut() = Some(found.clone());
        }
        matches(owner, sender)
    }

    // Called after the mandatory sensitive-request sample. No update, poll,
    // new admission or transport submission is allowed while retiring.
    fn retirement_idle(&mut self, last: [u64; 2]) -> bool {
        #[cfg(any(not(feature = "service"), feature = "guest"))]
        {
            let _ = last;
            false
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        {
            if !self
                .policy
                .is_some_and(crate::admission::Admission::adapter_lost)
                || self.generations() != last
                || self.passive(self.radios).is_err()
                || !self.work.completed.is_empty()
                || !self.work.announce.is_empty()
                || self.backend.unresolved().is_some()
                || !self.work.mms_idle()
                || self.modes.as_ref().is_some_and(|m| !m.idle())
            {
                return false;
            }
            let (lines, objects) = self.snapshot();
            if lines.len() != 2 || objects.values().any(|entry| entry.2) {
                return false;
            }
            // Both slots must pass the same idle capabilities required
            // by the paired reader. Physical bindings use local epochs.
            for slot in Slot::ALL {
                let expected = (
                    sim(slot),
                    u32::from(slot.number()),
                    last[slot as usize],
                    0x47,
                );
                let Some(binding) = self.authority_binding(slot) else {
                    return false;
                };
                if lines.get(&modem(slot)) != Some(&expected)
                    || self
                        .work
                        .io()
                        .and_then(|io| io.confirm_line(binding))
                        .is_err()
                {
                    return false;
                }
            }
            self.work.io().and_then(|io| io.journal_idle()).is_ok()
        }
    }

    /// Dedicated reader for the terminal state. It cannot reach Invoke
    /// and has no access to the adapter's former permission to write.
    pub(in super::super) fn confirm_retirement(&mut self, request: &Message) -> Option<Message> {
        if request.interface().as_deref() != Some(EXT)
            || request.member().as_deref() != Some(RETIRE)
        {
            return None;
        }
        let bus = self.connection;
        let verified = (|| {
            let policy = self.policy?;
            let pair = Transition::read(request, bus.unique_name().as_ref())?;
            let sender = request.sender()?;
            if !policy.adapter_lost()
                || !self.owns_mm()
                || self.request_uid(request) != Some(self.uid)
                || !self.retirement_idle(pair.last)
            {
                return None;
            }
            policy
                .confirm_retirement(bus, &sender, pair.initial, pair.last)
                .ok()?;
            (self.retirement_idle(pair.last) && self.owns_mm()).then(|| pair.reply(request))
        })();
        Some(verified.unwrap_or_else(|| failure("Unauthorized").to_message(request)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbus::strings::BusName;

    #[test]
    fn exact_private_transition_and_four_separate_reply_fields() {
        let call = || {
            let mut m = Message::new_method_call(":1.3", ROOT, EXT, RETIRE).unwrap();
            m.set_sender(Some(BusName::new(":1.4").unwrap()));
            m.set_serial(18);
            m.set_auto_start(false);
            m
        };
        let valid = || call().append2(2u64, 5u64).append2(3u64, 5u64);
        let read = |m: &Message| Transition::read(m, ":1.3");
        let m = valid();
        let pair = read(&m).unwrap();
        assert_eq!(
            pair,
            Transition {
                initial: [2, 5],
                last: [3, 5]
            }
        );
        let reply = pair.reply(&m);
        assert_eq!(reply.get_reply_serial(), Some(18));
        let mut fields = reply.iter_init();
        for value in [2, 5, 3, 5] {
            assert_eq!(fields.read::<u64>().unwrap(), value);
        }
        assert_eq!(fields.arg_type(), ArgType::Invalid);
        assert!(Transition::read(&m, MM).is_none());
        assert!(Transition::read(&m, ":1.5").is_none());
        let mut auto = valid();
        auto.set_auto_start(true);
        let mut noreply = valid();
        noreply.set_no_reply(true);
        let mut own = valid();
        own.set_sender(Some(BusName::new(":1.3").unwrap()));
        for invalid in [
            auto,
            noreply,
            own,
            valid().append1(0u32),
            call().append1((2u64, 5u64, 3u64, 5u64)),
            call().append2(2u64, 5u64).append2(3u64, 5u32),
            call().append2(2u64, 5u64).append1(3u64),
            call().append2(0u64, 5u64).append2(3u64, 5u64),
            call().append2(2u64, 5u64).append2(2u64, 5u64),
            call().append2(2u64, 5u64).append2(3u64, 4u64),
        ] {
            assert_eq!(read(&invalid), None);
        }
    }

    #[test]
    fn only_the_daemon_receives_queries_and_no_activation_is_requested() {
        for (identity, expected_member, name) in [
            (Identity::Manager, "GetNameOwner", MM),
            (Identity::Adapter, "GetNameOwner", OFONO),
            (Identity::User(":1.9"), "GetConnectionUnixUser", ":1.9"),
        ] {
            let call = identity.request().unwrap();
            assert_eq!(call.destination().as_deref(), Some(DBUS));
            assert_ne!(call.destination().as_deref(), Some(MM));
            assert_eq!(call.path().as_deref(), Some(DBUS_PATH));
            assert_eq!(call.interface().as_deref(), Some(DBUS));
            assert_eq!(call.member().as_deref(), Some(expected_member));
            assert_eq!(call.read1::<&str>().unwrap(), name);
            assert!(!call.get_auto_start());
        }
    }

    #[test]
    fn changed_manager_or_malformed_daemon_reply_never_proves_ownership() {
        let mut call = Identity::Manager.request().unwrap();
        call.set_serial(9);
        let response = |sender: &str| {
            let mut answer = call.method_return();
            answer.set_sender(Some(BusName::new(sender).unwrap()));
            answer
        };
        assert!(!matches(None, ":1.9"));
        for sender in [DBUS, ":1.9", MM] {
            let current = response(sender).append1(":1.9");
            assert_eq!(matches(read(&current), ":1.9"), sender == DBUS);
            assert!(!matches(read(&current), ":1.10"));
            assert!(!matches(read(&current), MM));
            assert_eq!(read::<u32>(&current), None);
            assert_eq!(read::<String>(&response(sender)), None);
            let extra = response(sender).append2(":1.9", 0u32);
            assert_eq!(read::<String>(&extra), None);
            let user = response(sender).append1(19u32);
            assert_eq!(read::<u32>(&user), (sender == DBUS).then_some(19));
        }
    }

    #[test]
    fn kept_names_are_dropped_by_the_bus_signals_only() {
        let names = Names::default();
        names.manager.set(true);
        *names.adapter.borrow_mut() = Some(":1.40".into());
        names.users.borrow_mut().insert(":1.41".into(), 1000);
        let signal = |sender: &str, member: &str| {
            let mut m = Message::new_signal(DBUS_PATH, DBUS, member).unwrap();
            m.set_sender(Some(BusName::new(sender.to_owned()).unwrap()));
            m
        };
        let owner = |sender, name: &str, new: &str| {
            signal(sender, "NameOwnerChanged").append3(name, ":1.9", new)
        };
        // Only the bus daemon speaks for names.
        names.observe(&owner(":1.41", MM, ""));
        names.observe(&owner(":1.41", OFONO, ""));
        assert!(names.manager.get());
        assert_eq!(names.adapter.borrow().as_deref(), Some(":1.40"));
        names.observe(&owner(DBUS, OFONO, ":1.50"));
        assert_eq!(names.adapter.borrow().as_deref(), Some(":1.50"));
        names.observe(&owner(DBUS, ":1.41", ""));
        assert!(names.users.borrow().is_empty());
        names.observe(&signal(DBUS, "NameLost").append1("org.example.Other"));
        assert!(names.manager.get());
        names.observe(&signal(DBUS, "NameLost").append1(MM));
        assert!(!names.manager.get());
        names.manager.set(true);
        names.observe(&owner(DBUS, MM, ":1.7"));
        assert!(!names.manager.get());
        // A signal that cannot be read forgets everything.
        names.manager.set(true);
        names.observe(&signal(DBUS, "NameOwnerChanged").append1(MM));
        assert!(!names.manager.get() && names.adapter.borrow().is_none());
    }
}
