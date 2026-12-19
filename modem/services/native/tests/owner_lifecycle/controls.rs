//! Public calls against the unmodified owner on two synthetic MM lines.
//! The SIM commands use empty, non-credential fields. The authority exposes
//! no SIM control capability, so neither a direct call nor Invoke is valid.
use super::*;
use dbus::blocking::BlockingSender;
use producer::{waiting, Argument, Card};

const SIM_MANAGER: &str = "org.ofono.SimManager";
const NOT_IMPLEMENTED: &str = "org.ofono.Error.NotImplemented";
const NOT_AVAILABLE: &str = "org.ofono.Error.NotAvailable";
const BAD_ARGS: &str = "org.freedesktop.DBus.Error.InvalidArgs";
const OLD_PATH: &str = "org.freedesktop.DBus.Error.UnknownObject";
const IN_PROGRESS: &str = "org.ofono.Error.InProgress";
const INVALID_FORMAT: &str = "org.ofono.Error.InvalidFormat";
const HOLD: &str = "HoldAndAnswer";
const RELEASE: &str = "ReleaseAndAnswer";
const TONES: &str = "SendTones";
const SIM_METHODS: [(&str, &str, usize); 5] = [
    ("EnterPin", "pin", 2),
    ("ResetPin", "puk", 3),
    ("ChangePin", "pin", 3),
    ("LockPin", "pin", 2),
    ("UnlockPin", "pin", 2),
];

fn refused(result: Result<(), dbus::Error>, expected: &str) {
    assert_eq!(result.unwrap_err().name(), Some(expected));
}

fn declaration(xml: &str, iface: &str, member: &str, arity: usize) {
    let node = xml
        .split_once(&format!("<interface name=\"{iface}\">"))
        .unwrap()
        .1
        .split_once("</interface>")
        .unwrap()
        .0;
    let args = "<arg direction=\"in\" type=\"s\"/>".repeat(arity);
    let method = format!("<method name=\"{member}\">{args}</method>");
    assert_eq!(node.matches(&method).count(), 1);
}

impl Lab {
    fn xml(&self, slot: usize) -> String {
        let (doc,): (String,) = self
            .client
            .with_proxy(OF, &*self.radios[slot - 1], WAIT)
            .method_call("org.freedesktop.DBus.Introspectable", "Introspect", ())
            .unwrap();
        doc
    }

    fn sim_controls(&self, slot: usize, present: bool, lock: Option<&str>) {
        let proxy = self.client.with_proxy(OF, &*self.radios[slot - 1], WAIT);
        let (props,): (PropMap,) = proxy.method_call(SIM_MANAGER, "GetProperties", ()).unwrap();
        assert_eq!(
            props["Present"].0.as_any().downcast_ref::<bool>(),
            Some(&present)
        );
        assert_eq!(props.get("PinRequired").and_then(|v| v.0.as_str()), lock);
        assert!(props
            .keys()
            .all(|k| matches!(k.as_str(), "Present" | "PinRequired")));
        let doc = self.xml(slot);
        for (method, kind, arity) in SIM_METHODS {
            declaration(&doc, SIM_MANAGER, method, arity);
            for label in [kind, "unsupported"] {
                let result = if arity == 2 {
                    proxy.method_call(SIM_MANAGER, method, (label, ""))
                } else {
                    proxy.method_call(SIM_MANAGER, method, (label, "", ""))
                };
                refused(result, NOT_IMPLEMENTED);
            }
            refused(proxy.method_call(SIM_MANAGER, method, (kind,)), BAD_ARGS);
            let typed = if arity == 2 {
                proxy.method_call(SIM_MANAGER, method, (kind, false))
            } else {
                proxy.method_call(SIM_MANAGER, method, (kind, "", false))
            };
            refused(typed, BAD_ARGS);
            assert!(self.peer.requests().is_empty());
            println!("SIM{slot} present={present} lock={lock:?} {method} NotImplemented InvalidArgs Invoke=0");
        }
    }

    fn dispatch(&self, slot: usize, member: &str, text: Option<&str>) -> Result<(), dbus::Error> {
        let proxy = self.client.with_proxy(OF, &*self.radios[slot - 1], WAIT);
        match text {
            Some(s) => proxy.method_call(VC, member, (s,)),
            None => proxy.method_call(VC, member, ()),
        }
    }

    fn no_owner(&self, slot: usize) {
        let path = self.radios[slot - 1].clone();
        let make = |iface: &str, member: &str| {
            Message::new_method_call(OF, path.clone(), iface, member).unwrap()
        };
        let sim = SIM_METHODS.into_iter().map(|(method, kind, arity)| {
            let request = make(SIM_MANAGER, method).append2(kind, "");
            if arity == 3 {
                request.append1("")
            } else {
                request
            }
        });
        for mut request in sim.chain([
            make(VC, HOLD),
            make(VC, RELEASE),
            make(VC, TONES).append1("a"),
        ]) {
            request.set_auto_start(false);
            let result = self.client.send_with_reply_and_block(request, WAIT);
            assert_eq!(
                result.unwrap_err().name(),
                Some("org.freedesktop.DBus.Error.NameHasNoOwner")
            );
        }
        println!("SIM{slot} absent owner: 8 NameHasNoOwner, activation disabled");
    }

    fn states(&self, slot: usize) -> HashMap<Object<'static>, String> {
        self.list(slot)
            .into_iter()
            .map(|(path, p)| (path, p["State"].0.as_str().unwrap().to_owned()))
            .collect()
    }

    fn pair(&self, slot: usize) {
        self.peer.secondary_call(Voice {
            state: 6,
            ..Voice::incoming(slot)
        });
        let mut states: Vec<_> = self
            .list(slot)
            .into_iter()
            .map(|(_, p)| p["State"].0.as_str().unwrap().to_owned())
            .collect();
        states.sort();
        assert_eq!(states, ["active", "waiting"]);
    }
}

#[test]
#[ignore = "isolated replay only"]
fn sim_visibility_and_denied_controls() {
    for slot in 1..=2 {
        let mut f = Lab::new();
        f.sim_controls(slot, true, Some("none"));
        let other = f.radios[2 - slot].clone();
        for (card, present, label) in [
            (Card::Pin, true, Some("pin")),
            (Card::Puk, true, Some("puk")),
            (Card::Absent, false, None),
        ] {
            let old = f.radios[slot - 1].clone();
            f.peer.card(slot, card);
            f.radios = f.modems();
            assert_eq!(f.radios[2 - slot], other);
            assert_ne!(f.radios[slot - 1], old);
            let stale = f.client.with_proxy(OF, old, WAIT);
            for (method, kind, arity) in SIM_METHODS {
                let result = if arity == 2 {
                    stale.method_call(SIM_MANAGER, method, (kind, ""))
                } else {
                    stale.method_call(SIM_MANAGER, method, (kind, "", ""))
                };
                refused(result, OLD_PATH);
            }
            f.sim_controls(slot, present, label);
            f.peer.replace(slot);
            f.radios = f.modems();
            assert_eq!(f.radios[2 - slot], other);
            f.sim_controls(slot, true, Some("none"));
        }
        f.peer.release();
        assert_eq!(f.owner.failed(), "Error: Owner");
        f.no_owner(slot);
        assert!(f.peer.requests().is_empty());
    }
}

#[test]
#[ignore = "isolated replay only"]
fn typed_errors_with_and_without_voice_operations() {
    for slot in 1..=2 {
        let mut f = Lab::new();
        let other = f.radios[2 - slot].clone();
        f.peer.replace(slot);
        f.radios = f.modems();
        assert_eq!(f.radios[2 - slot], other);
        // D-Bus rejects wrong signatures before any profile checks.
        let radio = f.client.with_proxy(OF, &*f.radios[slot - 1], WAIT);
        refused(radio.method_call(VC, TONES, (false,)), BAD_ARGS);
        refused(radio.method_call(VC, TONES, ("a", "b")), BAD_ARGS);
        for action in [HOLD, RELEASE] {
            refused(f.dispatch(slot, action, Some("extra")), BAD_ARGS);
        }
        // The public MM has no optional operation profile. Reject all
        // well-typed operations even if the proposed topology is correct.
        for text in ["a", "", "invalid"] {
            refused(f.dispatch(slot, TONES, Some(text)), NOT_IMPLEMENTED);
        }
        f.start(Voice {
            state: 4,
            ..Voice::incoming(slot)
        });
        for text in ["a", "invalid"] {
            refused(f.dispatch(slot, TONES, Some(text)), NOT_IMPLEMENTED);
        }
        f.pair(slot);
        for action in [HOLD, RELEASE] {
            refused(f.dispatch(slot, action, None), NOT_IMPLEMENTED);
        }
        assert!(f.peer.requests().is_empty());
        println!(
            "SIM{slot} profile=none typed=NotImplemented wrong-signature=InvalidArgs Invoke=0"
        );

        f.peer.replace(slot);
        f.radios = f.modems();
        let lifecycle = f.events();
        assert_eq!(lifecycle.iter().filter(|e| *e == "removed").count(), 2);
        assert!(f.list(slot).is_empty());
        f.peer.voice_profile(1, 7);
        refused(f.dispatch(slot, TONES, Some("invalid")), INVALID_FORMAT);
        refused(f.dispatch(slot, TONES, Some("a")), NOT_AVAILABLE);
        assert!(f.peer.requests().is_empty());
        f.start(Voice {
            state: 4,
            ..Voice::incoming(slot)
        });
        f.dispatch(slot, TONES, Some("a")).unwrap();
        assert_eq!(f.peer.take_arguments(), [Argument::Tones("A".into())]);
        assert_eq!(f.peer.requests(), [(slot, 3, "SendDtmf".into())]);
        println!("SIM{slot} profile=v1 invalid-tone=InvalidFormat no-active=NotAvailable active=SendDtmf generation=3 Invoke=1");
    }
}

#[test]
#[ignore = "isolated replay only"]
fn exact_line_tones_and_atomic_answer() {
    for slot in 1..=2 {
        for (method, bit, member) in [(HOLD, 2, "HoldAndAccept"), (RELEASE, 4, "HangupAndAccept")] {
            let f = Lab::new();
            let doc = f.xml(slot);
            declaration(&doc, VC, TONES, 1);
            declaration(&doc, VC, method, 0);
            refused(f.dispatch(slot, TONES, None), BAD_ARGS);
            refused(f.dispatch(slot, method, Some("")), BAD_ARGS);
            refused(f.dispatch(slot, method, None), NOT_IMPLEMENTED);
            f.peer.voice_profile(1, 7);
            refused(f.dispatch(slot, TONES, Some("a")), NOT_AVAILABLE);
            refused(f.dispatch(slot, method, None), NOT_AVAILABLE);
            let original = f.start(Voice {
                state: 4,
                ..Voice::incoming(slot)
            });
            for text in ["", "+", "é", "w", &"1".repeat(4097)] {
                refused(f.dispatch(slot, TONES, Some(text)), INVALID_FORMAT);
            }
            refused(f.dispatch(3 - slot, TONES, Some("b")), NOT_AVAILABLE);
            refused(f.dispatch(slot, method, None), NOT_AVAILABLE);
            assert!(f.peer.requests().is_empty());
            f.dispatch(slot, TONES, Some("aBCd*#01")).unwrap();
            assert_eq!(
                f.peer.take_arguments(),
                [Argument::Tones("ABCD*#01".into())]
            );
            assert_eq!(f.peer.requests(), [(slot, 1, "SendDtmf".into())]);
            f.pair(slot);
            let before = f.states(slot);
            let survivor = before
                .iter()
                .find(|(_, state)| *state == "waiting")
                .unwrap()
                .0
                .clone();
            assert_eq!(before[&original], "active");
            refused(f.dispatch(slot, TONES, Some("a")), NOT_AVAILABLE);
            refused(f.dispatch(3 - slot, method, None), NOT_AVAILABLE);
            for (version, flags) in [(1, 0), (1, 7 ^ bit), (2, 7), (1, 15)] {
                f.peer.voice_profile(version, flags);
                refused(f.dispatch(slot, method, None), NOT_IMPLEMENTED);
            }
            f.peer.voice_profile(1, bit);
            f.peer.foreign_waiter(true);
            refused(f.dispatch(slot, method, None), NOT_AVAILABLE);
            f.peer.foreign_waiter(false);
            assert_eq!(f.peer.requests().len(), 1);
            f.dispatch(slot, method, None).unwrap();
            assert_eq!(f.peer.take_arguments(), [Argument::Waiting(waiting(slot))]);
            // Acceptance by the authority changes neither state nor its guard.
            refused(f.dispatch(slot, method, None), IN_PROGRESS);
            assert_eq!(f.states(slot), before);
            f.report_result(slot, method, original, survivor);
            assert_eq!(
                f.peer.requests(),
                [(slot, 1, "SendDtmf".into()), (slot, 1, member.into())]
            );
            println!("SIM{slot} SendTones -> SendDtmf(s) {method} -> {member}(o) no duplicate");
        }
    }
}

impl Lab {
    fn report_result(
        &self,
        slot: usize,
        method: &str,
        original: Object<'static>,
        survivor: Object<'static>,
    ) {
        self.peer.report_pair(method == RELEASE);
        let after = self.states(slot);
        assert_eq!(after[&survivor], "active");
        if method == RELEASE {
            assert_eq!(after.len(), 1);
            let events = self.events();
            assert!(events.iter().any(|e| e == "local"));
            assert!(events.iter().any(|e| e == "removed"));
        } else {
            assert_eq!(after.len(), 2);
            assert_eq!(after[&original], "held");
        }
        assert!(self.list(3 - slot).is_empty());
        println!(
            "SIM{slot} {method} observed held={} terminated={} waiting-to-active=true",
            method == HOLD,
            method == RELEASE
        );
    }
}

#[test]
#[ignore = "isolated replay only"]
fn uncertain_registration_preserves_existing_calls_without_commands() {
    for slot in 1..=2 {
        let f = Lab::new();
        f.peer.voice_profile(1, 7);
        let path = f.start(Voice {
            state: 4,
            ..Voice::incoming(slot)
        });
        f.peer.unknown_registration(slot, true);
        let rows = f.list(slot);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, path);
        refused(f.dispatch(slot, TONES, Some("b")), NOT_AVAILABLE);
        f.peer.secondary_call(Voice {
            state: 6,
            ..Voice::incoming(slot)
        });
        assert_eq!(f.list(slot).len(), 1);
        for member in [HOLD, RELEASE] {
            refused(f.dispatch(slot, member, None), NOT_AVAILABLE);
        }
        assert!(f.peer.requests().is_empty());
        f.peer.unknown_registration(slot, false);
        let restored = f.list(slot);
        assert_eq!(restored.len(), 2);
        assert!(restored.iter().any(|(call, _)| call == &path));
        assert!(f.peer.requests().is_empty());
        f.dispatch(slot, HOLD, None).unwrap();
        assert_eq!(f.peer.requests(), [(slot, 1, "HoldAndAccept".into())]);
        println!("SIM{slot} unknown registration: existing object retained, new child withheld, Invoke=0; explicit HoldAndAnswer after restoration");
    }
}

#[test]
#[ignore = "isolated replay only"]
fn uncertain_voice_is_never_replayed_or_rebound() {
    for slot in 1..=2 {
        for (method, member, arg) in [
            (HOLD, "HoldAndAccept", None),
            (RELEASE, "HangupAndAccept", None),
            (TONES, "SendDtmf", Some("d")),
        ] {
            let f = Lab::new();
            f.peer.voice_profile(1, 7);
            f.start(Voice {
                state: 4,
                ..Voice::incoming(slot)
            });
            if arg.is_none() {
                f.pair(slot);
            }
            f.peer.timeout();
            refused(f.dispatch(slot, method, arg), "org.ofono.Error.Timedout");
            refused(f.dispatch(slot, method, arg), IN_PROGRESS);
            f.peer.replace(slot);
            let current = f.modems();
            assert_ne!(current[slot - 1], f.radios[slot - 1]);
            assert_eq!(current[2 - slot], f.radios[2 - slot]);
            refused(f.dispatch(slot, method, arg), OLD_PATH);
            assert_eq!(f.peer.requests(), [(slot, 1, member.into())]);
            println!("SIM{slot} {method} Timedout InProgress UnknownObject Invoke=1");
        }
    }
}
