use a22x_radio_core::{
    access::{
        primary, primary_with_ps, secondary_nr, secondary_technologies, secondary_with_nr, Changes,
        LTE, NR,
    },
    modes::Modes,
    Binding, Error, Slot,
};
use a22x_telephony::registration::Snapshot;

const A: Binding = Binding {
    slot: Slot::One,
    generation: 8,
};
const B: Binding = Binding {
    slot: Slot::Two,
    generation: 8,
};
const V2:&str = "version=2 run_ns=100 channel=195 boundary=2 card_event=2 cs_event=3 ps_event=4 epoch=2 events=4 status=READY cs=2 ps=2 cs_act=3 ps_act=33\n";
const BASE: u32 = LTE | 16;

#[test]
fn nr_packet_registration_is_independent_of_scg_and_circuit_access() {
    for code in ["2", "6"] {
        let current = V2
            .replace("ps_act=33", "ps_act=36")
            .replace("cs_act=3", "cs_act=33")
            .replace("ps=2", &format!("ps={code}"));
        let raw = current.as_bytes();
        let key = Snapshot::parse(raw).unwrap().key();
        let old_scg = record(V2, "100", "1");
        for scg in [None, Some(old_scg.as_slice())] {
            let access = secondary_with_nr(B, key, true, raw, scg, raw, 100).unwrap();
            assert_eq!(access.technologies(), NR);
            assert_eq!(access.scg(), None);
            assert_eq!(secondary_technologies(NR, raw, scg, raw, 100), NR);
            assert_eq!(secondary_technologies(0, raw, scg, raw, 100), 0);
            assert_eq!(
                secondary_with_nr(B, key, false, raw, scg, raw, 100)
                    .unwrap()
                    .technologies(),
                0
            );
            assert_eq!(secondary_technologies(NR, V2.as_bytes(), scg, raw, 100), 0);
            assert_eq!(
                secondary_with_nr(B, key, true, V2.as_bytes(), scg, raw, 100)
                    .unwrap()
                    .technologies(),
                0
            );
        }
    }
}

#[test]
fn a_circuit_event_or_unregistered_packet_cannot_claim_standalone_nr() {
    for current in [
        V2.replace("cs_act=3", "cs_act=36"),
        V2.replace("ps=2", "ps=1").replace("ps_act=33", "ps_act=36"),
    ] {
        let raw = current.as_bytes();
        let key = Snapshot::parse(raw).unwrap().key();
        let access = secondary_with_nr(B, key, true, raw, None, raw, 100).unwrap();
        assert_eq!(access.technologies() & NR, 0);
        assert_eq!(secondary_technologies(NR, raw, None, raw, 100), 0);
    }
}

fn record(v2: &str, observed: &str, scg: &str) -> Vec<u8> {
    let source = v2
        .strip_suffix('\n')
        .unwrap()
        .replacen("version=2", "version=1", 1);
    format!("{source} observed_boot_ns={observed} scg={scg}\n").into_bytes()
}

fn missing(before: &[u8], nr: Option<&[u8]>, after: &[u8], now: u64) {
    assert_eq!(secondary_nr(before, nr, after, now), None);
    assert_eq!(
        secondary_technologies(BASE | NR, before, nr, after, now),
        BASE
    );
}

#[test]
fn identical_lte_samples_can_change_scg_independently_on_both_slots() {
    let v2 = V2.as_bytes();
    let on = record(V2, "111", "1");
    let off = record(V2, "112", "0");
    let one = Modes::new(A).unwrap();
    let two = Modes::new(B).unwrap();
    let card = Snapshot::parse(v2).unwrap().key();
    let mut previous1 = primary(A, true, 33, 0).unwrap().properties(&one).unwrap();
    let mut previous2 = secondary_with_nr(B, card, true, v2, None, v2, 110)
        .unwrap()
        .properties(&two)
        .unwrap();
    let mut last1 = LTE;
    let mut last2 = BASE;
    let mut count = 0;
    for (first, second) in [
        (0, Some(true)),
        (1, Some(true)),
        (1, Some(false)),
        (0, Some(false)),
        (1, None),
        (0, Some(true)),
        (0, None),
        (0, None),
    ] {
        let line = second.map(|active| {
            if active {
                on.as_slice()
            } else {
                off.as_slice()
            }
        });
        let a = primary_with_ps(A, true, true, 33, first).unwrap();
        let b = secondary_with_nr(B, card, true, v2, line, v2, 200).unwrap();
        assert_eq!(b.scg(), second);
        let expected1 = LTE | if first == 1 { NR } else { 0 };
        let expected2 = BASE | if second == Some(true) { NR } else { 0 };
        assert_eq!(a.technologies(), expected1);
        assert_eq!(b.technologies(), expected2);
        assert_eq!(secondary_technologies(last2, v2, line, v2, 200), expected2);
        let new1 = a.properties(&one).unwrap();
        let new2 = b.properties(&two).unwrap();
        assert_eq!(
            new1.changes(previous1).unwrap(),
            Changes {
                access_technologies: (expected1 != last1).then_some(expected1),
                current_modes: None
            }
        );
        assert_eq!(
            new2.changes(previous2).unwrap(),
            Changes {
                access_technologies: (expected2 != last2).then_some(expected2),
                current_modes: None
            }
        );
        assert_eq!(b.simple_status(8), Some(expected2));
        assert_eq!(new2.current_modes, (0, 0));
        previous1 = new1;
        previous2 = new2;
        last1 = expected1;
        last2 = expected2;
        count += 1;
    }
    println!("unchanged SIM1/SIM2 registration and v2 witnesses, {count} independent SCG turns");
}

#[test]
fn observed_clock_inclusive_boundaries_and_no_ttl() {
    let v = V2.as_bytes();
    for (now, time) in [
        (100, 100),
        (101, 100),
        (101, 101),
        (u64::MAX - 1, 100),
        (u64::MAX - 1, u64::MAX - 1),
    ] {
        for active in [false, true] {
            let line = record(V2, &time.to_string(), if active { "1" } else { "0" });
            assert_eq!(secondary_nr(v, Some(&line), v, now), Some(active));
        }
    }
    for (now, time) in [
        (0, 100),
        (99, 100),
        (100, 0),
        (101, 99),
        (101, 102),
        (u64::MAX, 100),
        (u64::MAX, u64::MAX),
    ] {
        missing(v, Some(&record(V2, &time.to_string(), "1")), v, now);
    }
    for malformed in [
        "",
        " 100",
        "100 ",
        "+100",
        "-1",
        "0100",
        "1e2",
        "0x64",
        "18446744073709551616",
        "123456789012345678901",
    ] {
        missing(v, Some(&record(V2, malformed, "1")), v, u64::MAX - 1);
    }
}

#[test]
fn exact_ascii_single_line_and_canonical_suffix() {
    let v = V2.as_bytes();
    let record_ok = record(V2, "100", "1");
    for cut in 0..record_ok.len() {
        missing(v, Some(&record_ok[..cut]), v, 100);
    }
    for invalid in [
        "", "true", "01", "2", "-1", "0 ", "1\r", "1\n", "1\nscg=0", "1 scg=0", "1\0", "１",
    ] {
        missing(v, Some(&record(V2, "100", invalid)), v, 100);
    }
    for suffix in [
        " observed_boot_ns=100\tscg=1\n",
        " observed_boot_ns=100  scg=1\n",
        " scg=1 observed_boot_ns=100\n",
        " observed_boot_ns=100 observed_boot_ns=100 scg=1\n",
    ] {
        let raw = format!(
            "{}{suffix}",
            V2.trim_end().replacen("version=2", "version=1", 1)
        );
        missing(v, Some(raw.as_bytes()), v, 100);
    }
    let mut bad = record_ok.clone();
    bad[15] = 0xff;
    missing(v, Some(&bad), v, 100);
    missing(v, None, v, 100);
    missing(v, Some(&[b' '; 513]), v, 100);
    missing(v, Some(&[b' '; 512]), v, 100);
    missing(&[b' '; 513], Some(&record_ok), v, 100);
    missing(v, Some(&record_ok), &[b' '; 513], 100);
}

#[test]
fn every_bracket_byte_and_every_witness_byte_must_agree() {
    let v = V2.as_bytes();
    let nr = record(V2, "100", "1");
    let mut comparisons = 0;
    for idx in 0..v.len() {
        let mut other = v.to_vec();
        other[idx] ^= 1;
        missing(&other, Some(&nr), v, 100);
        missing(v, Some(&nr), &other, 100);
        comparisons += 2;
        if idx < v.len() - 1 {
            let mut other_nr = nr.clone();
            other_nr[idx] ^= 1;
            missing(v, Some(&other_nr), v, 100);
            comparisons += 1;
        }
    }
    println!("record and witness mismatch checks {comparisons}");
}

#[test]
fn valid_but_changed_sample_revokes_previous_nr_immediately() {
    let v = V2.as_bytes();
    let nr = record(V2, "105", "1");
    for (key, next) in [
        ("run_ns=100", "run_ns=101"),
        ("cs=2", "cs=6"),
        ("ps=2", "ps=6"),
        ("cs_act=3", "cs_act=33"),
        ("events=4", "events=5"),
        ("epoch=2", "epoch=1"),
    ] {
        let updated = V2.replace(key, next);
        let other = updated.as_bytes();
        assert!(Snapshot::parse(other).is_ok());
        missing(v, Some(&nr), other, 105);
        missing(other, Some(&nr), v, 105);
        missing(other, Some(&nr), other, 105);
        assert_eq!(
            secondary_nr(other, Some(&record(&updated, "105", "1")), other, 105),
            Some(true)
        );
    }
}

#[test]
fn requires_ready_ps_lte_newer_than_card_even_if_cs_has_lte() {
    for line in [
        V2.replace("channel=195", "channel=194"),
        V2.replace("run_ns=100", "run_ns=0"),
        V2.replace("run_ns=100", "run_ns=18446744073709551615"),
        V2.replace("status=READY", "status=PIN_REQUIRED"),
        V2.replace("status=READY", "status=UNKNOWN"),
        V2.replace("ps=2", "ps=1"),
        V2.replace("ps=2", "ps=3"),
        V2.replace("ps_act=33", "ps_act=3")
            .replace("cs_act=3", "cs_act=33"),
        V2.replace("ps_event=4", "ps_event=0")
            .replace("ps=2", "ps=-1")
            .replace("ps_act=33", "ps_act=-1"),
        V2.replace("card_event=2", "card_event=4"),
        V2.replace("card_event=2", "card_event=5")
            .replace("events=4", "events=5"),
        V2.replace("version=2", "version=3"),
        V2.replace("channel=195", "channel=0195"),
        V2.replace("epoch=2", "epoch=2 epoch=2"),
    ] {
        let v = line.as_bytes();
        missing(v, Some(&record(&line, "100", "1")), v, 100);
    }
    let roaming = V2.replace("ps=2", "ps=6");
    let v = roaming.as_bytes();
    assert_eq!(
        secondary_nr(v, Some(&record(&roaming, "100", "1")), v, 100),
        Some(true)
    );
}

#[test]
fn valid_nr_never_grants_lte_or_crosses_binding_and_stale_card() {
    let v = V2.as_bytes();
    let nr = record(V2, "100", "1");
    let sample = Snapshot::parse(v).unwrap();
    for base in [0, 2, 8, 16, NR, NR | 16] {
        assert_eq!(
            secondary_technologies(base, v, Some(&nr), v, 100),
            base & !NR
        );
    }
    assert_eq!(
        secondary_with_nr(A, sample.key(), true, v, Some(&nr), v, 100),
        Err(Error::InvalidArgs)
    );
    let mut stale = sample.key();
    stale.card_event += 1;
    assert_eq!(
        secondary_with_nr(B, stale, true, v, Some(&nr), v, 100),
        Err(Error::Stale)
    );
    let suppressed = secondary_with_nr(B, sample.key(), false, v, Some(&nr), v, 100).unwrap();
    assert_eq!((suppressed.scg(), suppressed.technologies()), (None, 0));
    let failed = secondary_with_nr(B, sample.key(), true, v, Some(b"bad"), v, 100).unwrap();
    assert_eq!((failed.scg(), failed.technologies()), (None, BASE));
    assert_eq!(
        secondary_with_nr(B, sample.key(), true, v, Some(&nr), b"bad", 100),
        Err(Error::Protocol)
    );
}
