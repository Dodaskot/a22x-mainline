//! SimManager uses the SIM object of the discovered line. MM alone decides
//! whether the card asks for a code and whether the caller may give one.
use super::*;

fn refusal(request: &Message, method: &str, sim: &ObjectPath) -> Option<MethodErr> {
    let expected = match method {
        "SetProperty" => {
            return Some(
                (
                    "org.ofono.Error.NotImplemented",
                    "SIM properties are read-only in this adapter",
                )
                    .into(),
            )
        }
        "EnterPin" | "ChangePin" | "LockPin" | "UnlockPin" => "pin",
        "ResetPin" => "puk",
        _ => return Some(MethodErr::no_method(method)),
    };
    let Ok(kind) = request.read1::<&str>() else {
        return Some(invalid());
    };
    if kind != expected {
        let detail = if expected == "puk" {
            "only \"puk\""
        } else {
            "only \"pin\""
        };
        return Some(("org.ofono.Error.NotImplemented", detail).into());
    }
    (&**sim == "/").then(|| ("org.ofono.Error.NotImplemented", "no SIM object").into())
}

/// Called only after validate_with has checked the complete wire signature.
pub(super) fn control_error(request: &Message, method: &str, sim: &ObjectPath) -> MethodErr {
    refusal(request, method, sim).unwrap_or_else(|| of_error(Error::Unsupported))
}

/// The same request for the SIM object of MM's current owner. The codes pass
/// from one message into the other and are kept nowhere.
pub(super) fn forward(
    request: &Message,
    method: &str,
    sim: &ObjectPath,
    owner: &str,
) -> std::result::Result<Message, MethodErr> {
    if let Some(error) = refusal(request, method, sim) {
        return Err(error);
    }
    let call = |name: &str| {
        Message::new_method_call(owner, sim.clone(), "org.freedesktop.ModemManager1.Sim", name)
            .map_err(|_| invalid())
            .map(|mut m| {
                m.set_auto_start(false);
                m
            })
    };
    let two = || request.read2::<&str, &str>().map_err(|_| invalid());
    let three = || request.read3::<&str, &str, &str>().map_err(|_| invalid());
    Ok(match method {
        "EnterPin" => call("SendPin")?.append1(two()?.1),
        "LockPin" => call("EnablePin")?.append2(two()?.1, true),
        "UnlockPin" => call("EnablePin")?.append2(two()?.1, false),
        "ResetPin" => {
            let (_, puk, pin) = three()?;
            call("SendPuk")?.append2(puk, pin)
        }
        "ChangePin" => {
            let (_, old, new) = three()?;
            call("ChangePin")?.append2(old, new)
        }
        _ => return Err(MethodErr::no_method(method)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn properties_are_published_read_only_with_or_without_a_card() {
        for slot in Slot::ALL {
            let request = Message::new_method_call(OFONO, model::path(slot), OF_SIM, "SetProperty")
                .unwrap()
                .append2("Present", value(false));
            validate_with(&request, OF_SIM, "SetProperty", methods).unwrap();
            for path in ["/", "/org/freedesktop/ModemManager1/SIM/7"] {
                let err = control_error(&request, "SetProperty", &ObjectPath::from(path));
                assert_eq!(&**err.errorname(), "org.ofono.Error.NotImplemented");
                assert_eq!(
                    err.description(),
                    "SIM properties are read-only in this adapter"
                );
            }
        }
    }

    #[test]
    fn sim_manager_recognizes_the_facility_before_checking_the_bound_sim() {
        for (slot, path) in [
            (Slot::One, "/org/freedesktop/ModemManager1/SIM/7"),
            (Slot::Two, "/org/freedesktop/ModemManager1/SIM/9"),
        ] {
            let present = ObjectPath::from(path);
            let absent = ObjectPath::from("/");
            for (method, kind, arity) in [
                ("EnterPin", "pin", 2),
                ("ResetPin", "puk", 3),
                ("ChangePin", "pin", 3),
                ("LockPin", "pin", 2),
                ("UnlockPin", "pin", 2),
            ] {
                let call =
                    || Message::new_method_call(OFONO, model::path(slot), OF_SIM, method).unwrap();
                let wrong = call().append2(kind, false);
                let invalid = validate_with(&wrong, OF_SIM, method, methods).unwrap_err();
                assert_eq!(
                    &**invalid.errorname(),
                    "org.freedesktop.DBus.Error.InvalidArgs"
                );

                for label in [kind, "unsupported"] {
                    // The remaining fields are deliberately empty.
                    let request = call().append2(label, "");
                    let request = if arity == 3 {
                        request.append1("")
                    } else {
                        request
                    };
                    validate_with(&request, OF_SIM, method, methods).unwrap();
                    for target in [&present, &absent] {
                        let error = control_error(&request, method, target);
                        assert_eq!(&**error.errorname(), "org.ofono.Error.NotImplemented");
                        let detail = match (label == kind, kind, target == &absent) {
                            (false, "puk", _) => "only \"puk\"",
                            (false, _, _) => "only \"pin\"",
                            (true, _, true) => "no SIM object",
                            (true, _, false) => "operation unavailable",
                        };
                        assert_eq!(error.description(), detail);
                    }
                }
            }
        }
    }

    #[test]
    fn each_code_reaches_the_matching_mm_method_once() {
        let sim = ObjectPath::from("/org/freedesktop/ModemManager1/SIM/1");
        let request = |method: &str| {
            Message::new_method_call(OFONO, model::path(Slot::Two), OF_SIM, method).unwrap()
        };
        let check = |m: Message, method: &str, name: &str| {
            let out = forward(&m, method, &sim, ":1.7").unwrap();
            assert_eq!(out.destination().as_deref(), Some(":1.7"));
            assert_eq!(out.path().as_deref(), Some(&*sim));
            assert_eq!(out.member().as_deref(), Some(name));
            out
        };
        let pin = request("EnterPin").append2("pin", "0000");
        assert_eq!(check(pin, "EnterPin", "SendPin").read1(), Ok("0000"));
        for (method, on) in [("LockPin", true), ("UnlockPin", false)] {
            let m = request(method).append2("pin", "0000");
            assert_eq!(check(m, method, "EnablePin").read2(), Ok(("0000", on)));
        }
        let puk = request("ResetPin").append3("puk", "11111111", "0000");
        assert_eq!(
            check(puk, "ResetPin", "SendPuk").read2(),
            Ok(("11111111", "0000"))
        );
        let change = request("ChangePin").append3("pin", "0000", "1111");
        assert_eq!(
            check(change, "ChangePin", "ChangePin").read2(),
            Ok(("0000", "1111"))
        );
        let wrong = request("EnterPin").append2("puk", "0000");
        assert!(forward(&wrong, "EnterPin", &sim, ":1.7").is_err());
        let absent = request("EnterPin").append2("pin", "0000");
        assert!(forward(&absent, "EnterPin", &ObjectPath::from("/"), ":1.7").is_err());
    }
}
