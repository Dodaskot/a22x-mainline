//! Optional, exact-target operations. The public oFono request lacks object
//! paths, so the active and (if applicable) waiting call must agree in the
//! published view, fresh MM inventory and authority. The authority must
//! atomically check both once more at admission.
use super::*;

fn tones(text: &str) -> ActionResult<String> {
    if !(1..=4096).contains(&text.len())
        || !text
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'*' | b'#' | b'A'..=b'D' | b'a'..=b'd'))
    {
        return Err(("org.ofono.Error.InvalidFormat", "invalid tone sequence").into());
    }
    Ok(text.to_ascii_uppercase())
}

enum Operation {
    SendTones(String),
    HoldAndAnswer,
    ReleaseAndAnswer,
}

impl Operation {
    // The D-Bus signature has already been checked. Check the exact
    // operation bit before inspecting any argument. In particular a direct
    // MM Call.SendDtmf is not a grant to invoke it through Authority1.
    fn admitted(request: &Message, method: &str, flags: u32) -> ActionResult<Self> {
        match method {
            "SendTones" if flags & 1 != 0 => {
                let text = request.read1::<&str>().map_err(|_| invalid())?;
                Ok(Self::SendTones(tones(text)?))
            }
            "HoldAndAnswer" if flags & 2 != 0 => Ok(Self::HoldAndAnswer),
            "ReleaseAndAnswer" if flags & 4 != 0 => Ok(Self::ReleaseAndAnswer),
            _ => Err(of_error(Error::Unsupported)),
        }
    }

    fn pair(&self) -> bool {
        !matches!(self, Self::SendTones(_))
    }

    fn invocation(self, waiting: Option<&ObjectPath>) -> ActionResult<(&'static str, Value)> {
        match (self, waiting) {
            (Self::SendTones(text), None) => Ok(("SendDtmf", value(text))),
            (Self::HoldAndAnswer, Some(path)) => Ok(("HoldAndAccept", value(path.clone()))),
            (Self::ReleaseAndAnswer, Some(path)) => Ok(("HangupAndAccept", value(path.clone()))),
            _ => Err(unavailable()),
        }
    }
}

impl Calls {
    fn published_targets(
        &self,
        key: Binding,
        radio: &ObjectPath,
        pair: bool,
    ) -> ActionResult<(ObjectPath, Option<ObjectPath>)> {
        if key.generation == 0 {
            return Err(unavailable());
        }
        let mut active = None;
        let mut waiting = None;
        for (path, call) in &self.items {
            if call.key != key || &call.radio != radio || call.fields.multiparty {
                return Err(unavailable());
            }
            // submitted protects legacy Start/Accept. It may still be set
            // after Active if the receipt arrived later. Require an exact
            // fresh authority check below, and track our own dispatches.
            if call.operation_pending || call.release_sent {
                return Err(of_error(Error::InProgress));
            }
            match call.fields.state {
                "active" if active.is_none() => active = Some(path.clone()),
                "waiting" if pair && waiting.is_none() => waiting = Some(path.clone()),
                _ => return Err(unavailable()),
            }
        }
        let active = active.ok_or_else(unavailable)?;
        if waiting.is_some() != pair {
            return Err(unavailable());
        }
        Ok((active, waiting))
    }
}

impl Bridge<'_> {
    fn voice_targets(
        &self,
        key: Binding,
        pair: bool,
    ) -> ActionResult<(ObjectPath, Option<ObjectPath>)> {
        let line = self
            .radios
            .get(&key.slot)
            .filter(|r| r.key == key)
            .ok_or_else(unavailable)?;
        let (active, waiting) = self.calls.published_targets(key, &line.path(), pair)?;
        let mut inventory = BTreeMap::new();
        let mut live = 0;
        for radio in self
            .radios
            .values()
            .filter(|r| r.view.properties.contains_key(OF_VOICE))
        {
            for path in self.call_list(&radio.view.modem)? {
                if inventory.insert(path.clone(), radio.key).is_some() {
                    return Err(unavailable());
                }
                let proxy = crate::pinned::proxy(self.bus, self.peer.owner, &path);
                let (props,): (Props,) = proxy
                    .method_call(PROPS, "GetAll", (CALL,))
                    .map_err(remote)?;
                let state = props
                    .get("State")
                    .and_then(|v| v.0.as_any().downcast_ref::<i32>());
                if state == Some(&7) {
                    // A terminal history entry is never a target.
                    continue;
                }
                let direction = props
                    .get("Direction")
                    .and_then(|v| v.0.as_any().downcast_ref::<i32>());
                let multiparty = props
                    .get("Multiparty")
                    .and_then(|v| v.0.as_any().downcast_ref::<bool>());
                if radio.key != key || multiparty != Some(&false) {
                    return Err(unavailable());
                }
                match state {
                    Some(4) if path == active && matches!(direction, Some(1 | 2)) => (),
                    Some(6) if waiting.as_ref() == Some(&path) && direction == Some(&1) => (),
                    _ => return Err(unavailable()),
                }
                live += 1;
            }
        }
        if live != self.calls.items.len() {
            return Err(unavailable());
        }
        self.check_voice_targets(key, &active, waiting.as_ref(), &inventory)?;
        Ok((active, waiting))
    }

    pub(super) fn extended_voice(
        &mut self,
        request: &Message,
        key: Binding,
        method: &str,
    ) -> ActionResult<(pending::Step, u32)> {
        let operation = Operation::admitted(request, method, self.voice_support())?;
        self.voice_work.available()?;
        let (active, waiting) = self.voice_targets(key, operation.pair())?;
        let release = matches!(operation, Operation::ReleaseAndAnswer);
        let (member, argument) = operation.invocation(waiting.as_ref())?;
        let step = pending::Step::control(&self.calls, key, member, &active, waiting.as_ref())?;
        // One dispatch, never a sequence of Hold/Hangup and Answer. Keep
        // both calls fenced until an observed transition, even on timeout.
        for path in std::iter::once(&active).chain(&waiting) {
            let item = self.calls.items.get_mut(path).ok_or_else(unavailable)?;
            item.operation_pending = true;
            if release && path == &active {
                item.release_sent = true;
            }
        }
        let serial = self.submit_voice(key, &active, member, argument)?;
        Ok((step, serial))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(key: Binding, radio: &ObjectPath, state: &'static str) -> Call {
        Call {
            path: ObjectPath::from(format!("{radio}/{state}")),
            radio: radio.clone(),
            key,
            fields: Fields {
                state,
                caller: String::new(),
                multiparty: false,
                emergency: false,
                start_time: None,
            },
            submitted: false,
            operation_pending: false,
            release_sent: false,
            release_accepted: false,
        }
    }

    #[test]
    fn no_wrapped_grant_means_no_operation_even_for_valid_mm_methods() {
        for slot in Slot::ALL {
            for (method, bit) in [
                ("SendTones", 1),
                ("HoldAndAnswer", 2),
                ("ReleaseAndAnswer", 4),
            ] {
                let request =
                    Message::new_method_call(OFONO, model::path(slot), OF_VOICE, method).unwrap();
                let request = if bit == 1 {
                    request.append1("aBcD*#")
                } else {
                    request
                };
                validate_with(&request, OF_VOICE, method, methods).unwrap();
                for flags in 0..=7 {
                    let result = Operation::admitted(&request, method, flags);
                    if flags & bit == 0 {
                        assert_eq!(
                            &**result.err().unwrap().errorname(),
                            "org.ofono.Error.NotImplemented"
                        );
                    } else {
                        let op = result.unwrap();
                        assert_eq!(op.pair(), bit != 1);
                        let wait = ObjectPath::from("/org/freedesktop/ModemManager1/Call/17");
                        let (member, arg) = op.invocation((bit != 1).then_some(&wait)).unwrap();
                        match bit {
                            1 => {
                                assert_eq!(member, "SendDtmf");
                                assert_eq!(arg.0.arg_type(), ArgType::String);
                                assert_eq!(arg.0.as_str(), Some("ABCD*#"));
                            }
                            _ => {
                                assert_eq!(
                                    member,
                                    if bit == 2 {
                                        "HoldAndAccept"
                                    } else {
                                        "HangupAndAccept"
                                    }
                                );
                                assert_eq!(arg.0.arg_type(), ArgType::ObjectPath);
                                assert_eq!(
                                    arg.0.as_any().downcast_ref::<ObjectPath>(),
                                    Some(&wait)
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn matching_slot_and_generation_alone_cannot_reuse_a_different_owner_path() {
        for (slot, other) in [(Slot::One, Slot::Two), (Slot::Two, Slot::One)] {
            let key = Binding {
                slot,
                generation: 3,
            };
            let line = ObjectPath::from(format!("{}_m8_g3", model::path(slot)));
            let stale_line = ObjectPath::from(format!("{}_m7_g3", model::path(slot)));
            let active = ObjectPath::from("/org/freedesktop/ModemManager1/Call/42");
            let waiting = ObjectPath::from("/org/freedesktop/ModemManager1/Call/17");
            let mut calls = Calls::default();
            calls
                .items
                .insert(active.clone(), call(key, &line, "active"));
            assert_eq!(
                calls.published_targets(key, &line, false).unwrap(),
                (active.clone(), None)
            );
            assert!(calls.published_targets(key, &stale_line, false).is_err());
            assert!(calls.published_targets(key, &line, true).is_err());
            calls
                .items
                .insert(waiting.clone(), call(key, &line, "waiting"));
            assert_eq!(
                calls.published_targets(key, &line, true).unwrap(),
                (active, Some(waiting.clone()))
            );
            assert!(calls.published_targets(key, &line, false).is_err());
            for (wrong_key, wrong_line) in [
                (Binding { slot: other, ..key }, &line),
                (
                    Binding {
                        generation: 4,
                        ..key
                    },
                    &line,
                ),
                (key, &stale_line),
            ] {
                calls
                    .items
                    .insert(waiting.clone(), call(wrong_key, wrong_line, "waiting"));
                assert!(calls.published_targets(key, &line, true).is_err());
            }
            let mut pending = call(key, &line, "waiting");
            pending.operation_pending = true;
            calls.items.insert(waiting, pending);
            assert_eq!(
                &**calls
                    .published_targets(key, &line, true)
                    .unwrap_err()
                    .errorname(),
                "org.ofono.Error.InProgress"
            );
        }
    }

    #[test]
    fn exact_tone_alphabet_and_size() {
        assert_eq!(tones("0123456789*#AbCd").unwrap(), "0123456789*#ABCD");
        assert_eq!(tones(&"d".repeat(4096)).unwrap(), "D".repeat(4096));
        for text in ["", "+", "é", "１", "e", "\n", "w", &"1".repeat(4097)] {
            assert!(tones(text).is_err());
        }
    }
}
