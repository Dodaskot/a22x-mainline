use a22x_radio_core::{
    access::{primary, secondary, LTE},
    modes::{
        n086::{
            Boundary, Confirmation, Fault, Kind, Phase, Record, Sample, Update, Witness, FRESH_NS,
        },
        Modes, Reading, Unavailable,
    },
    Binding, Error, Slot,
};
use a22x_telephony::registration::Snapshot;

const A: Witness = Witness {
    owner: Binding {
        slot: Slot::One,
        generation: 42,
    },
    run_ns: 7,
    card_epoch: 11,
    card_event: 19,
};
const B: Witness = Witness {
    owner: Binding {
        slot: Slot::Two,
        generation: 42,
    },
    ..A
};
const INITIAL: &str =
    "id=0 seq=0 phase=0 type=0 requested=0 value=-1 sent_ns=0 active_ns=0 received_ns=0 faults=0";
const REPLY: &str = "id=1 seq=254 phase=2 type=2 requested=0 value=75 sent_ns=100 active_ns=100 received_ns=101 faults=0";
const NEXT: &str = "id=2 seq=0 phase=2 type=2 requested=0 value=11 sent_ns=103 active_ns=104 received_ns=105 faults=0";
const SET: &str = "id=1 seq=17 phase=2 type=3 requested=11 value=32768 sent_ns=100 active_ns=100 received_ns=101 faults=0";
const FRESH: Boundary = Boundary::InitialOrGet;

fn line(w: Witness, body: &str) -> String {
    let (slot, channel) = match w.owner.slot {
        Slot::One => (1, 193),
        Slot::Two => (2, 195),
    };
    format!(
        "version=1 slot={slot} channel={channel} run_ns={} card_epoch={} card_event={} {body}\n",
        w.run_ns, w.card_epoch, w.card_event
    )
}

fn sample(witness: Witness, line: &str) -> Sample<'_> {
    Sample {
        witness,
        line: line.as_bytes(),
    }
}

fn observe(
    modes: &mut Modes,
    w: Witness,
    base: &str,
    reply: &str,
    now: u64,
    boundary: Boundary,
) -> Update {
    modes.observe_n086(
        sample(w, &line(w, base)),
        sample(w, &line(w, reply)),
        now,
        boundary,
    )
}

fn rejected(w: Witness, base: &str, reply: &str, now: u64, boundary: Boundary) -> Fault {
    let mut modes = Modes::new(w.owner).unwrap();
    let update = observe(&mut modes, w, base, reply, now, boundary);
    assert_eq!(update.changed, None);
    assert_eq!(modes.current(), (0, 0));
    assert_eq!(modes.confirmed_at(w.owner, now), None);
    assert_eq!(modes.mode_expiry_ns(), None);
    assert_eq!(modes.allowed_mask(w.owner), 0);
    update.result.unwrap_err()
}

#[test]
fn exact_initial_record_and_nonreply_phases() {
    for w in [A, B] {
        let start = Record::parse(line(w, INITIAL).as_bytes()).unwrap();
        assert_eq!(
            (start.slot, start.id, start.phase, start.kind, start.value),
            (w.owner.slot, 0, Phase::None, Kind::None, None)
        );
        for key in [
            "id",
            "seq",
            "phase",
            "type",
            "requested",
            "value",
            "sent_ns",
            "active_ns",
            "received_ns",
            "faults",
        ] {
            let from = if key == "value" { "-1" } else { "0" };
            let broken = INITIAL.replace(&format!("{key}={from}"), &format!("{key}=2"));
            assert_eq!(
                Record::parse(line(w, &broken).as_bytes()),
                Err(Fault::Malformed),
                "{broken}"
            );
        }
        for (code, phase) in [
            (1, Phase::Wait),
            (3, Phase::Expired),
            (4, Phase::Ambiguous),
            (5, Phase::Unconfirmed),
        ] {
            let pending = REPLY.replace("phase=2", &format!("phase={code}"));
            assert_eq!(
                Record::parse(line(w, &pending).as_bytes()),
                Err(Fault::Malformed)
            );
            let pending = pending.replace("value=75", "value=-1");
            assert_eq!(
                Record::parse(line(w, &pending).as_bytes()).unwrap().phase,
                phase
            );
            assert_eq!(
                rejected(w, INITIAL, &pending, 102, FRESH),
                Fault::NotGetReply
            );
            assert_eq!(rejected(w, &pending, NEXT, 106, FRESH), Fault::Boundary);
        }
    }
}

#[test]
fn strict_schema_denies_duplicated_fields_records_and_noncanonical_numbers() {
    let source = line(A, REPLY);
    let valid = source.as_bytes();
    for cut in 0..valid.len() {
        assert_eq!(Record::parse(&valid[..cut]), Err(Fault::Malformed));
    }
    for (from, to) in [
        ("version=1", "version=01"),
        ("slot=1", "slot=2"),
        ("channel=193", "channel=195"),
        ("run_ns=7", "run_ns=0"),
        ("card_epoch=11", "card_epoch=0"),
        ("card_event=19", "card_event=0"),
        ("id=1", "id=0"),
        ("id=1", "id=+1"),
        ("id=1", "id=01"),
        ("id=1", "id=-1"),
        ("seq=254", "seq=255"),
        ("seq=254", "seq=256"),
        ("phase=2", "phase=6"),
        ("type=2", "type=1"),
        ("type=2", "type=0"),
        ("requested=0", "requested=1"),
        ("value=75", "value=-1"),
        ("value=75", "value=256"),
        ("value=75", "value=0x4b"),
        ("value=75", "value=+75"),
        ("value=75", "value=075"),
        ("value=75", "value=-2"),
        ("value=75", "value=７５"),
        ("value=75", "value=75 value=75"),
        ("value=75", "extra=75"),
        ("value=75", "value=75\0"),
        (" seq=", "  seq="),
        (" seq=", "\tseq="),
        ("id=1 seq=254", "seq=254 id=1"),
        ("\n", "\r\n"),
        ("\n", "\n\n"),
        ("\n", " \n"),
        ("\n", " extra=0\n"),
    ] {
        let bad = source.replace(from, to);
        assert_ne!(bad, source);
        assert_eq!(
            Record::parse(bad.as_bytes()),
            Err(Fault::Malformed),
            "{bad:?}"
        );
    }
    for field in [
        "run_ns=7",
        "card_epoch=11",
        "card_event=19",
        "id=1",
        "sent_ns=100",
        "active_ns=100",
        "received_ns=101",
        "faults=0",
    ] {
        for value in [
            "18446744073709551615",
            "18446744073709551616",
            "999999999999999999999",
        ] {
            let bad = source.replace(
                field,
                &format!("{}={value}", field.split('=').next().unwrap()),
            );
            assert_eq!(Record::parse(bad.as_bytes()), Err(Fault::Malformed));
        }
    }
    let mut bad = valid.to_vec();
    bad[0] = 255;
    assert_eq!(Record::parse(&bad), Err(Fault::Malformed));
    assert_eq!(Record::parse(&[b'0'; 513]), Err(Fault::Malformed));
    let double = source.repeat(2);
    assert_eq!(Record::parse(double.as_bytes()), Err(Fault::Malformed));
    let mut modes = Modes::new(A.owner).unwrap();
    let invalid = modes.observe_n086(sample(A, &line(A, INITIAL)), sample(A, &double), 102, FRESH);
    assert_eq!(invalid.result, Err(Fault::Malformed));
    assert_eq!(modes.confirmed_at(A.owner, 102), None);
}

#[test]
fn all_get_values_are_mapped_only_on_the_matching_slot() {
    let mut accepted = 0;
    for w in [A, B] {
        for value in 0..=255 {
            let mut modes = Modes::new(w.owner).unwrap();
            let raw = REPLY.replace("value=75", &format!("value={value}"));
            let observed = observe(&mut modes, w, INITIAL, &raw, 102, FRESH);
            let pair = match value {
                1 => Some((2, 0)),
                3 => Some((6, 0)),
                11 => Some((14, 0)),
                75 => Some((30, 0)),
                _ => None,
            };
            assert_eq!(observed.changed, pair);
            assert_eq!(modes.current(), pair.unwrap_or((0, 0)));
            assert_eq!(modes.confirmed_at(w.owner, 102), pair);
            assert_eq!(
                modes.confirmed_at(if w == A { B.owner } else { A.owner }, 102),
                None
            );
            if let Some(pair) = pair {
                accepted += 1;
                assert_eq!(
                    observed.result,
                    Ok(Confirmation {
                        pair,
                        set_matches: None
                    })
                );
                assert_eq!(modes.unavailable(), None);
            } else {
                assert_eq!(observed.result, Err(Fault::UnknownMode));
                assert_eq!(modes.unavailable(), Some(Unavailable::InvalidReport));
            }
        }
    }
    assert_eq!(accepted, 8);
    println!("n086 GET projections: 512 values across both SIMs, {accepted} known, 504 unknown");
}

#[test]
fn wrong_slot_changed_run_card_and_generation_never_confirm() {
    for w in [A, B] {
        let other = if w == A { B } else { A };
        for altered in [
            other,
            Witness {
                owner: Binding {
                    generation: 43,
                    ..w.owner
                },
                ..w
            },
            Witness { run_ns: 8, ..w },
            Witness {
                card_epoch: 12,
                ..w
            },
            Witness {
                card_event: 20,
                ..w
            },
        ] {
            for (before, after) in [(w, altered), (altered, w), (altered, altered)] {
                let mut modes = Modes::new(w.owner).unwrap();
                let result = modes.observe_n086(
                    sample(before, &line(w, INITIAL)),
                    sample(after, &line(w, REPLY)),
                    102,
                    FRESH,
                );
                assert_eq!(result.result, Err(Fault::Binding));
                assert_eq!(modes.current(), (0, 0));
            }
            if altered.owner == w.owner {
                let mut modes = Modes::new(w.owner).unwrap();
                observe(&mut modes, w, INITIAL, REPLY, 102, FRESH)
                    .result
                    .unwrap();
                let bad = observe(&mut modes, altered, REPLY, NEXT, 106, FRESH);
                assert_eq!(bad.changed, Some((0, 0)));
                assert_eq!(bad.result, Err(Fault::Binding));
            }
        }
        for (before, after) in [(other, w), (w, other), (other, other)] {
            let mut modes = Modes::new(w.owner).unwrap();
            let bad = modes.observe_n086(
                sample(w, &line(before, INITIAL)),
                sample(w, &line(after, REPLY)),
                102,
                FRESH,
            );
            assert_eq!(bad.result, Err(Fault::Binding));
        }
    }
}

#[test]
fn exact_five_second_clock_boundary_and_invalidation() {
    for w in [A, B] {
        let mut modes = Modes::new(w.owner).unwrap();
        let limit = 100 + FRESH_NS;
        let ok = observe(&mut modes, w, INITIAL, REPLY, 101, FRESH);
        assert!(ok.result.is_ok());
        assert_eq!(modes.mode_expiry_ns(), Some(limit + 1));
        assert_eq!(modes.confirmed_at(w.owner, 100), None);
        assert_eq!(modes.confirmed_at(w.owner, limit), Some((30, 0)));
        assert_eq!(modes.confirmed_at(w.owner, limit + 1), None);
        assert_eq!(modes.expire_n086(limit), None);
        assert_eq!(modes.expire_n086(limit + 1), Some((0, 0)));
        assert_eq!(modes.unavailable(), Some(Unavailable::Expired));
        assert_eq!(modes.expire_n086(limit + 2), None);
        let mut fresh = Modes::new(w.owner).unwrap();
        assert_eq!(
            observe(&mut fresh, w, INITIAL, REPLY, limit, FRESH).changed,
            Some((30, 0))
        );
        assert_eq!(fresh.expire_n086(limit - 1), Some((0, 0)));
        assert_eq!(
            rejected(w, INITIAL, REPLY, limit + 1, FRESH),
            Fault::Expired
        );
        for (now, bad) in [
            (100, REPLY.to_owned()),
            (102, REPLY.replace("sent_ns=100", "sent_ns=101")),
            (102, REPLY.replace("active_ns=100", "active_ns=101")),
            (102, REPLY.replace("active_ns=100", "active_ns=102")),
            (102, REPLY.replace("sent_ns=100", "sent_ns=0")),
            (u64::MAX, REPLY.to_owned()),
        ] {
            assert_eq!(rejected(w, INITIAL, &bad, now, FRESH), Fault::Clock);
        }
    }
}

#[test]
fn exact_successor_fault_count_and_consumed_receipts() {
    for w in [A, B] {
        assert_eq!(rejected(w, INITIAL, NEXT, 106, FRESH), Fault::Identifier);
        assert_eq!(rejected(w, REPLY, REPLY, 106, FRESH), Fault::Identifier);
        assert_eq!(
            rejected(
                w,
                INITIAL,
                &REPLY.replace("faults=0", "faults=1"),
                102,
                FRESH
            ),
            Fault::FaultsChanged
        );
        assert_eq!(
            rejected(
                w,
                &REPLY.replace("id=1", "id=18446744073709551614"),
                NEXT,
                106,
                FRESH
            ),
            Fault::Identifier
        );
        let mut modes = Modes::new(w.owner).unwrap();
        let previous = REPLY.replace("faults=0", "faults=7");
        let reply = NEXT.replace("faults=0", "faults=7");
        assert_eq!(
            observe(&mut modes, w, &previous, &reply, 106, FRESH).changed,
            Some((14, 0))
        );
        let duplicate = observe(&mut modes, w, &previous, &reply, 107, FRESH);
        assert_eq!(duplicate.result, Err(Fault::Replay));
        assert_eq!(duplicate.changed, Some((0, 0)));
        assert_eq!(modes.confirmed_at(w.owner, 107), None);
        let mut modes = Modes::new(w.owner).unwrap();
        let bad = observe(
            &mut modes,
            w,
            INITIAL,
            &REPLY.replace("value=75", "value=71"),
            102,
            FRESH,
        );
        assert_eq!(bad.result, Err(Fault::UnknownMode));
        assert_eq!(
            observe(&mut modes, w, INITIAL, REPLY, 102, FRESH).result,
            Err(Fault::Replay)
        );
        let later = observe(&mut modes, w, REPLY, NEXT, 106, FRESH);
        assert_eq!(later.changed, Some((14, 0)));
        assert_eq!(modes.invalidate_n086(), Some((0, 0)));
        assert_eq!(modes.invalidate_n086(), None);
        assert_eq!(
            observe(&mut modes, w, REPLY, NEXT, 106, FRESH).result,
            Err(Fault::Replay)
        );
    }
}

#[test]
fn expired_get_as_a_boundary_needs_explicit_admission_and_no_other_phase_works() {
    let expired = REPLY
        .replace("phase=2", "phase=3")
        .replace("value=75", "value=-1");
    let reply = NEXT
        .replace("sent_ns=103", "sent_ns=5000000101")
        .replace("active_ns=104", "active_ns=5000000101")
        .replace("received_ns=105", "received_ns=5000000102");
    let now = FRESH_NS + 102;
    for w in [A, B] {
        assert_eq!(rejected(w, &expired, &reply, now, FRESH), Fault::Boundary);
        assert_eq!(rejected(w, REPLY, &reply, now, FRESH), Fault::Expired);
        assert_eq!(
            rejected(w, &expired, NEXT, 106, Boundary::AuthorizedExpiredGet),
            Fault::Boundary
        );
        let mut modes = Modes::new(w.owner).unwrap();
        let update = observe(
            &mut modes,
            w,
            &expired,
            &reply,
            now,
            Boundary::AuthorizedExpiredGet,
        );
        assert_eq!(
            update.result,
            Ok(Confirmation {
                pair: (14, 0),
                set_matches: None
            })
        );
        for phase in ["1", "4", "5"] {
            let prior = expired.replace("phase=3", &format!("phase={phase}"));
            assert_eq!(
                rejected(w, &prior, &reply, now, Boundary::AuthorizedExpiredGet),
                Fault::Boundary
            );
        }
        let stale_set = expired.replace("type=2", "type=3");
        assert_eq!(
            rejected(w, &stale_set, &reply, now, Boundary::AuthorizedExpiredGet),
            Fault::Boundary
        );
    }
}

#[test]
fn set_never_publishes_any_mode_and_only_fresh_ack_can_precede_a_distinct_get() {
    for w in [A, B] {
        for ack in [0, 1, 255, 32767, 32768, 32769, 65535] {
            let raw = SET.replace("value=32768", &format!("value={ack}"));
            assert_eq!(rejected(w, INITIAL, &raw, 102, FRESH), Fault::NotGetReply);
            assert_eq!(rejected(w, &raw, NEXT, 106, FRESH), Fault::Boundary);
            if ack != 32768 {
                assert_eq!(
                    rejected(w, &raw, NEXT, 106, Boundary::VerifySet),
                    Fault::Boundary
                );
            }
        }
        for invalid in [
            SET.replace("value=32768", "value=65536"),
            SET.replace("requested=11", "requested=256"),
        ] {
            assert_eq!(
                Record::parse(line(w, &invalid).as_bytes()),
                Err(Fault::Malformed)
            );
        }
        assert_eq!(
            rejected(
                w,
                SET,
                &NEXT.replace("sent_ns=103", "sent_ns=101"),
                106,
                Boundary::VerifySet
            ),
            Fault::Clock
        );
        assert_eq!(
            rejected(w, SET, NEXT, 101 + FRESH_NS, Boundary::VerifySet),
            Fault::Expired
        );
        for (requested, matched) in [(11, true), (75, false), (255, false)] {
            let prior = SET.replace("requested=11", &format!("requested={requested}"));
            let mut modes = Modes::new(w.owner).unwrap();
            let update = observe(&mut modes, w, &prior, NEXT, 106, Boundary::VerifySet);
            assert_eq!(
                update.result,
                Ok(Confirmation {
                    pair: (14, 0),
                    set_matches: Some(matched)
                })
            );
            assert_eq!(modes.current(), (14, 0));
            assert_eq!(modes.preference(), None);
        }
    }
}

#[test]
fn read_only_current_is_independent_of_access_preference_and_supported_modes() {
    let mut one = Modes::new(A.owner).unwrap();
    let mut two = Modes::new(B.owner).unwrap();
    one.set_preference(A.owner, Some((6, 0))).unwrap();
    assert_eq!(
        two.set_preference(B.owner, Some((30, 0))),
        Err(Error::Unsupported)
    );
    let first = primary(A.owner, true, 33, 0).unwrap();
    let raw=b"version=2 run_ns=7 channel=195 boundary=11 card_event=19 cs_event=0 ps_event=20 epoch=11 events=20 status=READY cs=-1 ps=2 cs_act=-1 ps_act=33\n";
    let card = Snapshot::parse(raw).unwrap();
    let second = secondary(B.owner, card.key(), card, true).unwrap();
    let old1 = first.properties(&one).unwrap();
    let old2 = second.properties(&two).unwrap();
    assert_eq!(
        observe(&mut one, A, INITIAL, REPLY, 102, FRESH).changed,
        Some((30, 0))
    );
    assert_eq!(
        observe(&mut two, B, INITIAL, REPLY, 102, FRESH).changed,
        Some((30, 0))
    );
    let new1 = first.properties(&one).unwrap();
    let new2 = second.properties(&two).unwrap();
    for (old, new) in [(old1, new1), (old2, new2)] {
        assert_eq!(new.access_technologies, LTE);
        assert_eq!(new.changes(old).unwrap().access_technologies, None);
        assert_eq!(new.changes(old).unwrap().current_modes, Some((30, 0)));
    }
    assert_eq!(one.preference(), Some((6, 0)));
    assert_eq!(two.preference(), None);
    assert_eq!(one.supported(), [(2, 0), (6, 0), (14, 0), (30, 0)]);
    assert!(two.supported().is_empty());
    assert_eq!(two.allowed_mask(B.owner), 0);
    assert_eq!(
        one.observe(A.owner, 5, Reading::Confirmed((6, 0))),
        Err(Error::WrongState)
    );
    assert_eq!(
        two.observe(B.owner, 5, Reading::Confirmed((6, 0))),
        Err(Error::Unsupported)
    );
    assert_eq!(
        observe(&mut two, B, REPLY, NEXT, 106, FRESH).changed,
        Some((14, 0))
    );
    assert_eq!(one.current(), (30, 0));
    assert_eq!(second.properties(&two).unwrap().current_modes, (14, 0));
    assert_eq!(second.technologies(), LTE);
    assert_eq!(
        primary(A.owner, true, 33, 1)
            .unwrap()
            .properties(&one)
            .unwrap()
            .current_modes,
        (30, 0)
    );
}

#[test]
fn absent_extension_keeps_original_contract_and_old_selection_is_not_n086_confirmation() {
    let mut modes = Modes::new(A.owner).unwrap();
    assert_eq!(modes.unavailable(), Some(Unavailable::NoReadback));
    assert_eq!(
        modes.observe(A.owner, 1, Reading::Confirmed((14, 0))),
        Ok(Some((14, 0)))
    );
    assert_eq!(modes.confirmed_at(A.owner, 1), None);
    assert_eq!(modes.mode_expiry_ns(), None);
    assert_eq!(modes.expire_n086(1), None);
    assert_eq!(modes.invalidate_n086(), None);
    assert_eq!(modes.current(), (14, 0));
    assert_eq!(modes.allowed_mask(A.owner), 14);
    assert_eq!(
        Modes::new(B.owner).unwrap().unavailable(),
        Some(Unavailable::ObserverOnly)
    );
}

#[test]
fn same_mode_new_id_renews_a_readback_without_a_spurious_property_signal() {
    for w in [A, B] {
        let mut modes = Modes::new(w.owner).unwrap();
        let initial = observe(&mut modes, w, INITIAL, REPLY, 101, FRESH);
        assert!(initial.result.is_ok());
        let next = NEXT.replace("value=11", "value=75");
        let renewed = observe(&mut modes, w, REPLY, &next, 106, FRESH);
        assert!(renewed.result.is_ok());
        assert_eq!(renewed.changed, None);
        assert_eq!(modes.mode_expiry_ns(), Some(FRESH_NS + 104));
        assert_eq!(modes.confirmed_at(w.owner, FRESH_NS + 103), Some((30, 0)));
        assert_eq!(modes.confirmed_at(w.owner, FRESH_NS + 104), None);
    }
}

#[test]
fn sequence_space_and_high_counters_are_checked_without_wrapping() {
    for seq in 0..=254 {
        let mut modes = Modes::new(A.owner).unwrap();
        let line = REPLY.replace("seq=254", &format!("seq={seq}"));
        let receipt = observe(&mut modes, A, INITIAL, &line, 102, FRESH);
        assert_eq!(receipt.changed, Some((30, 0)));
    }
    let top = u64::MAX - 1;
    let base = REPLY
        .replace("id=1", &format!("id={}", top - 1))
        .replace("faults=0", &format!("faults={top}"));
    let next = NEXT
        .replace("id=2", &format!("id={top}"))
        .replace("faults=0", &format!("faults={top}"));
    let mut modes = Modes::new(B.owner).unwrap();
    assert!(observe(&mut modes, B, &base, &next, 106, FRESH)
        .result
        .is_ok());
    assert_eq!(
        observe(&mut modes, B, &next, &next, 107, FRESH).result,
        Err(Fault::Identifier)
    );
    let huge = REPLY
        .replace("sent_ns=100", &format!("sent_ns={}", top - 1))
        .replace("active_ns=100", &format!("active_ns={}", top - 1))
        .replace("received_ns=101", &format!("received_ns={top}"));
    let mut modes = Modes::new(A.owner).unwrap();
    assert_eq!(
        observe(&mut modes, A, INITIAL, &huge, top, FRESH).changed,
        Some((30, 0))
    );
    assert_eq!(modes.mode_expiry_ns(), Some(u64::MAX));
    assert_eq!(modes.expire_n086(u64::MAX), Some((0, 0)));
}

#[test]
fn ambiguity_revokes_active_pair_even_if_a_late_correction_supplies_the_same_id() {
    let mut modes = Modes::new(A.owner).unwrap();
    observe(&mut modes, A, INITIAL, REPLY, 102, FRESH)
        .result
        .unwrap();
    let ambiguous = NEXT
        .replace("phase=2", "phase=4")
        .replace("value=11", "value=-1");
    let lost = observe(&mut modes, A, REPLY, &ambiguous, 106, FRESH);
    assert_eq!(lost.result, Err(Fault::NotGetReply));
    assert_eq!(lost.changed, Some((0, 0)));
    assert_eq!(modes.allowed_mask(A.owner), 0);
    assert_eq!(modes.mode_expiry_ns(), None);
    assert_eq!(
        observe(&mut modes, A, REPLY, NEXT, 107, FRESH).result,
        Err(Fault::Replay)
    );
    assert_eq!(
        modes.observe(A.owner, 9, Reading::Confirmed((30, 0))),
        Err(Error::WrongState)
    );
    let mut modes = Modes::new(B.owner).unwrap();
    let late = observe(&mut modes, B, INITIAL, NEXT, 106, FRESH);
    assert_eq!(late.result, Err(Fault::Identifier));
    assert_eq!(
        observe(&mut modes, B, REPLY, NEXT, 107, FRESH).result,
        Err(Fault::Replay)
    );
}
