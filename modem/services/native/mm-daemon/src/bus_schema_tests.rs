//! All property requests, method signatures and signals stay in memory.
use crate::{bus::*, mm_properties};
use a22x_telephony::{
    backend::{Backend, CallState, Reason},
    subscription::{Binding, Line, LineState, Slot},
};
use dbus::Message;
use std::num::NonZeroU32;

fn check_read_only(
    path: &ObjectPath,
    iface: &str,
    name: &str,
    expected: bool,
    management: bool,
    fields: impl Fn(Option<&str>) -> Props,
) -> String {
    let lookup = voice_methods(management);
    let view = |key| Interfaces::from([(iface.into(), fields(key)), (PROPS.into(), Props::new())]);
    let xml = describe(&view(None), &[], lookup, signals);
    let property = format!(r#"<property name="{name}" type="b" access="read"/>"#);
    assert_eq!(xml.matches(&property).count(), 1);
    assert_eq!(
        xml.matches(r#"<signal name="PropertiesChanged">"#).count(),
        1
    );
    for member in ["Get", "GetAll", "Set"] {
        let mut req = Message::new_method_call(MM, path.clone(), PROPS, member)
            .unwrap()
            .append1(iface);
        let key = (member != "GetAll").then_some(name);
        if let Some(key) = key {
            req = req.append1(key);
        }
        if member == "Set" {
            req = req.append1(value(!expected));
        }
        req.set_serial(1);
        validate_with(&req, PROPS, member, lookup).unwrap();
        let target = ServiceRead::target(&req);
        if iface == VOICE && member != "Set" {
            let target = target.unwrap();
            assert_eq!(modem(target.slot), *path);
            assert_eq!((target.interface, target.key), (iface, key));
        } else {
            assert!(target.is_none());
        }
        let result = mm_properties::property(&req, member, view(key));
        if member == "Set" {
            let mut denied = result.unwrap_err().to_message(&req);
            assert_eq!(
                denied.as_result().unwrap_err().name(),
                Some("org.freedesktop.DBus.Error.PropertyReadOnly")
            );
            continue;
        }
        let reply = result.unwrap();
        let got = if member == "Get" {
            reply.read1::<Value>().unwrap()
        } else {
            reply.read1::<Props>().unwrap().remove(name).unwrap()
        };
        assert_eq!(&*got.0.signature(), "b");
        assert_eq!(got.0.as_u64(), Some(u64::from(expected)));
    }
    xml
}

#[test]
fn profile_changes_only_the_extension_and_keeps_standard_mm_signatures() {
    for slot in Slot::ALL {
        for enabled in [false, true] {
            let lookup = voice_methods(enabled);
            let xml = check_read_only(
                &modem(slot),
                VOICE,
                "A22xCallManagement",
                enabled,
                enabled,
                |key| {
                    voice_fields(enabled, key, || {
                        assert!(key.is_none());
                        vec![]
                    })
                },
            );
            for name in ["HoldAndAccept", "HangupAndAccept"] {
                assert!(xml.contains(&format!(r#"<method name="{name}"></method>"#)));
            }
            assert_eq!(lookup(VOICE), methods(VOICE));
            assert_eq!(lookup(EXT), methods(EXT));
            let standard = methods(CALL);
            let all = lookup(CALL);
            assert_eq!(&all[..standard.len()], standard);
            assert_eq!(all.len(), standard.len() + usize::from(enabled));
            let path: ObjectPath = format!("{ROOT}/Call/{}", slot.number()).into();
            let held = || Message::new_method_call(MM, path.clone(), CALL, "A22xSetHeld").unwrap();
            assert_eq!(
                validate_with(&held().append1(true), CALL, "A22xSetHeld", lookup).is_ok(),
                enabled
            );
            assert!(validate_with(&held().append1(1u32), CALL, "A22xSetHeld", lookup).is_err());
            assert!(
                validate_with(&held().append2(true, true), CALL, "A22xSetHeld", lookup).is_err()
            );
        }
    }
}

#[test]
fn call_local_decline_is_a_read_only_boolean() {
    let path: ObjectPath = format!("{ROOT}/Call/1").into();
    for enabled in [false, true] {
        for declined in [false, true] {
            check_read_only(&path, CALL, "A22xLocalDecline", declined, enabled, |_| {
                let mut fields = Props::new();
                fields.insert("A22xLocalDecline".into(), value(declined));
                fields
            });
        }
    }
}

#[test]
fn call_local_hangup_is_a_read_only_boolean() {
    let path: ObjectPath = format!("{ROOT}/Call/1").into();
    for enabled in [false, true] {
        for ended in [false, true] {
            check_read_only(&path, CALL, "A22xLocalHangup", ended, enabled, |_| {
                let mut fields = Props::new();
                fields.insert("A22xLocalHangup".into(), value(ended));
                fields
            });
        }
    }
}

#[test]
fn call_missed_is_a_read_only_boolean() {
    let path: ObjectPath = format!("{ROOT}/Call/1").into();
    for enabled in [false, true] {
        for missed in [false, true] {
            check_read_only(&path, CALL, "A22xMissed", missed, enabled, |_| {
                let mut fields = Props::new();
                fields.insert("A22xMissed".into(), value(missed));
                fields
            });
        }
    }
}

#[test]
fn call_read_and_delta_agree_through_hold_and_release() {
    for slot in Slot::ALL {
        for enabled in [false, true] {
            let mut b = Backend::new(NonZeroU32::MIN);
            let owner = Binding {
                slot,
                generation: 1,
            };
            b.update_line(Line {
                owner,
                state: LineState::Home,
            })
            .unwrap();
            let id = b.incoming(owner, 1, "0001".into(), None).unwrap();
            let path: ObjectPath = format!("{ROOT}/Call/{}", id.raw()).into();
            let mut prior = false;
            for (phase, reason, ready) in [
                (CallState::Incoming, Reason::Incoming, false),
                (CallState::Active, Reason::Accepted, true),
                (CallState::Active, Reason::Accepted, false),
                (CallState::Held, Reason::Accepted, true),
                (CallState::Ended, Reason::Ended, false),
            ] {
                b.call_observed(owner, id, phase, reason).unwrap();
                let expected = enabled && ready;
                let allowed = hold_value(phase, || {
                    assert!(matches!(phase, CallState::Active | CallState::Held));
                    enabled && ready
                });
                let xml = check_read_only(&path, CALL, CAN_HOLD, expected, enabled, |_| {
                    let (name, mut fields) = mm_child(b.object(id).unwrap());
                    assert_eq!(name, CALL);
                    fields.insert(CAN_HOLD.into(), value(allowed));
                    fields
                });
                let extension =
                    r#"<method name="A22xSetHeld"><arg direction="in" type="b"/></method>"#;
                assert_eq!(xml.matches(extension).count(), usize::from(enabled));
                let delta = hold_changed(&path, prior, allowed);
                assert_eq!(delta.is_some(), prior != expected);
                if let Some(m) = delta {
                    assert_eq!(m.path().unwrap(), path);
                    assert_eq!(m.interface().as_deref(), Some(PROPS));
                    assert_eq!(m.member().as_deref(), Some("PropertiesChanged"));
                    let (iface, fields, invalid) = m.read3::<String, Props, Vec<String>>().unwrap();
                    assert_eq!(iface, CALL);
                    assert_eq!(fields.len(), 1);
                    assert_eq!(&*fields[CAN_HOLD].0.signature(), "b");
                    assert_eq!(fields[CAN_HOLD].0.as_u64(), Some(u64::from(expected)));
                    assert!(invalid.is_empty());
                }
                prior = allowed;
            }
        }
    }
}

#[test]
fn waiting_answer_hint_is_always_a_read_only_boolean() {
    let path: ObjectPath = format!("{ROOT}/Call/1").into();
    for enabled in [false, true] {
        for available in [false, true] {
            let ready = enabled && available;
            check_read_only(&path, CALL, CAN_ACCEPT_WAITING, ready, enabled, |_| {
                let mut fields = Props::new();
                fields.insert(CAN_ACCEPT_WAITING.into(), value(ready));
                fields
            });
        }
    }
}
