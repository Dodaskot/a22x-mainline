//! Consume the MM owner's one-use observation of a changed pair. Only the
//! original live adapter could have established that observation. The stop
//! client must not reconstruct it from its own read-only snapshots.
use super::*;
use dbus::arg::ArgType;
use dbus::blocking::BlockingSender;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Change([u64; 4]);

impl Change {
    fn new(original: &Selection, current: &Observation) -> Result<Self> {
        let [a, b] = original.generation;
        let [x, y] = current.selection.generation;
        let expected = Selection {
            generation: [x, y],
            ..original.clone()
        };
        if expected != current.selection
            || [a, b].contains(&0)
            || x < a
            || y < b
            || (x, y) == (a, b)
            || current.lines.len() != 2
            || current.children.values().any(|entry| entry.2)
        {
            return Err(Fail::Reconcile);
        }
        // The shared snapshot decoder checks object types, uniqueness and
        // parentage. Require each active binding at the exact idle profile.
        const IDLE: u32 = authority::SMS_AVAILABLE
            | authority::VOICE_AVAILABLE
            | authority::USSD_AVAILABLE
            | authority::RELEASE_AFTER_ANSWER;
        for (physical, token) in [(1, x), (2, y)] {
            if !current.lines.values().any(|(_, slot, generation, flags)| {
                (*slot, *generation, *flags) == (physical, token, IDLE)
            }) {
                return Err(Fail::Reconcile);
            }
        }
        Ok(Self([a, b, x, y]))
    }

    fn request(self, owner: &str) -> Result<Message> {
        let [a, b, x, y] = self.0;
        let mut request =
            Message::new_method_call(owner, ROOT, authority::EXT, "ConfirmRetirement")
                .map_err(|_| Fail::Read)?;
        request.set_auto_start(false);
        Ok(request.append3(a, b, x).append1(y))
    }

    fn verify(self, reply: &Message) -> Result<()> {
        if reply.msg_type() != MessageType::MethodReturn {
            return Err(Fail::Reconcile);
        }
        let mut fields = reply.iter_init();
        for expected in self.0 {
            if fields.read::<u64>().map_err(|_| Fail::Shape)? != expected {
                return Err(Fail::Reconcile);
            }
        }
        if fields.arg_type() != ArgType::Invalid {
            return Err(Fail::Shape);
        }
        Ok(())
    }

    fn consume(self, bus: &Connection, original: &Selection) -> Result<()> {
        let peer =
            Peer::new(MM, &original.owner, &original.pid.to_string()).map_err(|_| Fail::Owner)?;
        let proof = native_r::Proof::retiring(original.pid)?;
        let stop = proof.stop(bus, original.pid)?;
        original.peer(bus)?;
        // One attempt. A timeout, unknown method, late response or changed
        // identity leaves active.v1 in place even if MM consumed the proof.
        let reply = bus
            .send_with_reply_and_block(self.request(peer.owner)?, WAIT)
            .map_err(|_| Fail::Reconcile)?;
        authority::current(bus, &peer, &reply)?;
        self.verify(&reply)?;
        if proof.stop(bus, original.pid)? != stop {
            return Err(Fail::Owner);
        }
        original.peer(bus)
    }
}

pub(super) fn confirm(
    native: bool,
    mut read_active: impl FnMut() -> Result<Active>,
    mut idle: impl FnMut(&Selection) -> Result<Observation>,
    consume: impl FnOnce(&Selection, Change) -> Result<()>,
) -> Result<()> {
    let active = read_active()?;
    let original = &active.selection;
    let before = idle(original)?;
    if before.selection != *original {
        if !native {
            return Err(Fail::Reconcile);
        }
        let change = Change::new(original, &before)?;
        if read_active()? != active {
            return Err(Fail::Reconcile);
        }
        consume(original, change)?;
        // Check the entire idle inventory again. A new object with a
        // recycled slot number, or any change to a child, is not a match.
        if idle(original)? != before {
            return Err(Fail::Stale);
        }
    }
    if read_active()? != active {
        return Err(Fail::Reconcile);
    }
    Ok(())
}

pub(super) fn check(bus: &Connection, paths: &Paths, native: bool) -> Result<()> {
    confirm(
        native,
        || Active::read(paths, native),
        |record| {
            let current =
                quiet_observation(bus, paths.uid, &record.owner, record.pid, record.client)?;
            let peer =
                Peer::new(MM, &record.owner, &record.pid.to_string()).map_err(|_| Fail::Owner)?;
            if ownership::check(bus, &[OFONO], Some(&peer))? != record.daemon {
                return Err(Fail::Conflict);
            }
            Ok(current)
        },
        |original, change| {
            paths.allow(original.client)?;
            change.consume(bus, original)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn active() -> Active {
        Active {
            identity: Stamp(5, 200, 80, 4),
            selection: Selection {
                bus: "a".repeat(32),
                owner: ":1.31".into(),
                pid: 70,
                client: 23456,
                generation: [3, 8],
                daemon: Some([10, 1, 2, 3, 4, 5, 6]),
            },
        }
    }

    fn observation(generation: [u64; 2]) -> Observation {
        let lines = [(1u32, 42, 7, generation[0]), (2, 17, 9, generation[1])]
            .into_iter()
            .map(|(slot, modem, sim, token)| {
                (
                    format!("/org/freedesktop/ModemManager1/Modem/{modem}").into(),
                    (
                        format!("/org/freedesktop/ModemManager1/SIM/{sim}").into(),
                        slot,
                        token,
                        71,
                    ),
                )
            })
            .collect();
        Observation {
            selection: Selection {
                generation,
                ..active().selection
            },
            lines,
            children: authority::Children::default(),
        }
    }

    #[test]
    fn existing_activation_or_one_proof_for_the_exact_slot_order() {
        for generation in [[3, 8], [4, 8], [3, 9], [4, 11]] {
            let (mut guards, mut snapshots, mut uses) = (0, 0, 0);
            confirm(
                true,
                || {
                    guards += 1;
                    Ok(active())
                },
                |record| {
                    assert!(record == &active().selection);
                    snapshots += 1;
                    Ok(observation(generation))
                },
                |record, change| {
                    assert!(record == &active().selection);
                    assert_eq!(change.0, [3, 8, generation[0], generation[1]]);
                    uses += 1;
                    Ok(())
                },
            )
            .unwrap();
            let expected = if generation == [3, 8] {
                (2, 1, 0)
            } else {
                (3, 2, 1)
            };
            assert_eq!((guards, snapshots, uses), expected);
        }
    }

    #[test]
    fn mismatches_have_no_authority_to_consume_an_observation() {
        for generation in [[0, 9], [4, 0], [2, 9], [4, 7], [8, 3]] {
            let state = observation(generation);
            assert_eq!(
                Change::new(&active().selection, &state),
                Err(Fail::Reconcile)
            );
        }
        for fault in 0..11 {
            let result = confirm(
                true,
                || Ok(active()),
                |_| {
                    let mut now = observation([4, 9]);
                    match fault {
                        0 => now.selection.pid += 1,
                        1 => now.selection.client += 1,
                        2 => now.selection.bus = "b".repeat(32),
                        3 => now.selection.owner = ":1.32".into(),
                        4 => now.selection.daemon = None,
                        5 => now.lines.retain(|_, r| r.1 == 1),
                        6 => now.lines.values_mut().next().unwrap().3 = 0,
                        7 => now.lines.values_mut().next().unwrap().2 += 1,
                        8 => now.lines.values_mut().next().unwrap().3 |= authority::SMS_UNCERTAIN,
                        9 => now.lines.values_mut().next().unwrap().3 |= authority::USSD_BOUND,
                        _ => {
                            now.children.insert(
                                "/org/freedesktop/ModemManager1/Call/8".into(),
                                (1, 4, true),
                            );
                        }
                    }
                    Ok(now)
                },
                |_, _| panic!("no proof for a mismatched guard"),
            );
            assert_eq!(result, Err(Fail::Reconcile));
        }
    }

    #[test]
    fn unknown_outcome_never_retries_or_retires_on_a_later_idle_state() {
        for fault in 0..6 {
            let (mut guards, mut snapshots, mut uses) = (0, 0, 0);
            let result = confirm(
                true,
                || {
                    guards += 1;
                    let mut row = active();
                    if (fault == 0 && guards == 2) || (fault == 5 && guards == 3) {
                        row.identity.1 += 1;
                    }
                    Ok(row)
                },
                |_| {
                    snapshots += 1;
                    let mut now = observation([3, 9]);
                    if snapshots == 2 {
                        match fault {
                            2 => return Err(Fail::Owner),
                            3 => {
                                now.lines.values_mut().next().unwrap().0 =
                                    "/org/freedesktop/ModemManager1/SIM/90".into()
                            }
                            4 => {
                                now.children.insert(
                                    "/org/freedesktop/ModemManager1/SMS/7".into(),
                                    (2, 9, false),
                                );
                            }
                            _ => (),
                        }
                    }
                    Ok(now)
                },
                |_, _| {
                    uses += 1;
                    if fault == 1 {
                        Err(Fail::Read)
                    } else {
                        Ok(())
                    }
                },
            );
            assert!(result.is_err());
            assert_eq!(uses, usize::from(fault != 0));
            assert_eq!(snapshots, if fault <= 1 { 1 } else { 2 });
        }
    }

    #[test]
    fn pinned_request_and_reply_are_four_distinct_u64_arguments() {
        let change = Change([3, 8, 4, 9]);
        let mut req = change.request(":1.31").unwrap();
        assert_eq!(req.destination().as_deref(), Some(":1.31"));
        assert_eq!(req.path().as_deref(), Some(ROOT));
        assert_eq!(req.interface().as_deref(), Some(authority::EXT));
        assert_eq!(req.member().as_deref(), Some("ConfirmRetirement"));
        assert!(!req.get_auto_start() && !req.get_no_reply());
        assert_eq!(req.read4::<u64, u64, u64, u64>().unwrap(), (3, 8, 4, 9));
        req.set_serial(5);
        let reply = || req.method_return().append3(3u64, 8u64, 4u64);
        assert_eq!(change.verify(&reply().append1(9u64)), Ok(()));
        for invalid in [
            reply(),
            reply().append1(8u64),
            reply().append1(9u32),
            reply().append2(9u64, 0u64),
            req.method_return().append1((3u64, 8u64, 4u64, 9u64)),
            req.method_return().append3(8u64, 3u64, 4u64).append1(9u64),
        ] {
            assert!(change.verify(&invalid).is_err());
        }
    }
}
