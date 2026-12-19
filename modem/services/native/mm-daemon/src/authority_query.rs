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
    pub(in super::super) fn owns_mm(&self) -> bool {
        owns_manager(self.connection)
    }

    pub(in super::super) fn request_uid(&self, request: &Message) -> Option<u32> {
        uid(self.connection, &request.sender()?)
    }

    pub(in super::super) fn current_adapter(&self, sender: &str) -> bool {
        self.policy
            .is_some_and(crate::admission::Admission::adapter)
            && owns_adapter(self.connection, sender)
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
}
