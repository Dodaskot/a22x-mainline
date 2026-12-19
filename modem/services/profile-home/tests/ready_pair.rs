// SPDX-License-Identifier: MIT
use a22x_profile_home::{ready_pair, ready_pair_follows};

const PAIR: &str = concat!(
    "version=1 run_ns=100 channel=193 boundary=2 card_event=3 cs_event=0 ps_event=0 epoch=1 events=3 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1 gaps=0 card_ns=200 cs_ns=0 ps_ns=0\n",
    "version=1 run_ns=100 channel=195 boundary=4 card_event=5 cs_event=6 ps_event=0 epoch=2 events=6 status=READY cs=1 ps=-1 cs_act=3 ps_act=-1 gaps=0 card_ns=210 cs_ns=220 ps_ns=0\n",
);

#[test]
fn registration_moves_without_reidentifying_a_card() {
    let update = PAIR
        .replace("cs_event=6", "cs_event=7")
        .replace("events=6", "events=7")
        .replace("cs=1 ", "cs=2 ")
        .replace("cs_ns=220", "cs_ns=230");
    let follows =
        |a: &str, b: &str| ready_pair_follows(a.as_bytes(), b.as_bytes(), 100, 240).is_ok();
    assert!(follows(PAIR, &update));
    assert!(!follows(&update, PAIR));
    for (from, to) in [
        ("card_ns=210", "card_ns=211"),
        ("epoch=2", "epoch=3"),
        ("boundary=4", "boundary=3"),
        ("card_event=5", "card_event=4"),
        ("cs_ns=230", "cs_ns=219"),
        ("cs_ns=230", "cs_ns=241"),
        ("cs_event=7", "cs_event=6"),
        ("gaps=0", "gaps=1"),
        ("status=READY", "status=PIN_REQUIRED"),
        ("run_ns=100", "run_ns=101"),
    ] {
        assert!(!follows(PAIR, &update.replace(from, to)), "{from}");
    }
    for (from, to) in [
        ("cs=1 ", "cs=2 "),
        ("cs_act=3", "cs_act=4"),
        ("cs_ns=220", "cs_ns=221"),
        ("events=6", "events=5"),
    ] {
        assert!(!follows(PAIR, &PAIR.replace(from, to)), "{from}");
    }
}

#[test]
fn clear_owns_an_event_before_the_next_visible_domain() {
    let cleared = PAIR
        .replace("cs_event=6", "cs_event=0")
        .replace("events=6", "events=7")
        .replace("cs=1 ", "cs=-1 ")
        .replace("cs_act=3", "cs_act=-1")
        .replace("cs_ns=220", "cs_ns=0");
    let follows = |b: &str| ready_pair_follows(PAIR.as_bytes(), b.as_bytes(), 100, 240).is_ok();
    assert!(follows(&cleared));
    assert!(!follows(&cleared.replace("events=7", "events=6")));
    let next = cleared
        .replace("events=7", "events=8")
        .replace(
            "epoch=2 events=8 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1",
            "epoch=2 events=8 status=READY cs=-1 ps=6 cs_act=-1 ps_act=33",
        )
        .replace("ps_event=0 epoch=2", "ps_event=8 epoch=2")
        .replace(
            "card_ns=210 cs_ns=0 ps_ns=0",
            "card_ns=210 cs_ns=0 ps_ns=239",
        );
    assert!(follows(&next));
    assert!(!follows(&next.replace("ps_event=8", "ps_event=7")));
}

#[test]
fn ready_without_packet_registration() {
    let [a, b] = ready_pair(PAIR.as_bytes(), 100, 220).unwrap();
    assert_eq!(
        (a.epoch, a.boundary, a.card_event, a.card_ns, a.status),
        (1, 2, 3, 200, 2)
    );
    assert_eq!(
        (b.epoch, b.boundary, b.card_event, b.card_ns, b.status),
        (2, 4, 5, 210, 2)
    );
    assert!(ready_pair(PAIR.as_bytes(), 100, 219).is_err());
    assert!(ready_pair(PAIR.as_bytes(), 99, 220).is_err());
    for (a, b) in [
        ("gaps=0", "gaps=1"),
        ("channel=195", "channel=193"),
        ("READY", "PIN_REQUIRED"),
        ("ps=-1", "ps=2"),
    ] {
        assert!(ready_pair(PAIR.replacen(a, b, 1).as_bytes(), 100, 220).is_err());
    }
}

fn domains(channel: u16) -> String {
    format!(
        "version=1 run_ns=100 channel={channel} boundary=2 card_event=3 \
         cs_event=4 ps_event=5 epoch=1 events=5 status=READY \
         cs=2 ps=6 cs_act=3 ps_act=33 gaps=0 card_ns=110 cs_ns=120 ps_ns=130\n"
    )
}

#[test]
fn does_not_use_domain_registration_as_a_card_gate() {
    // Registration may be unknown, in flux, or disagree across domains.
    let both = domains(193) + &domains(195);
    let cards = ready_pair(both.as_bytes(), 100, 130).unwrap();
    let empty = both
        .replace("cs_event=4 ps_event=5", "cs_event=0 ps_event=0")
        .replace(
            "cs=2 ps=6 cs_act=3 ps_act=33",
            "cs=-1 ps=-1 cs_act=-1 ps_act=-1",
        )
        .replace("cs_ns=120 ps_ns=130", "cs_ns=0 ps_ns=0")
        .replace("events=5", "events=3");
    assert!(ready_pair(empty.as_bytes(), 100, 110).unwrap() == cards);
    assert!(ready_pair(empty.as_bytes(), 100, 109).is_err());
    let searching = both
        .replace("ps=6", "ps=1")
        .replace("ps_act=33", "ps_act=0");
    assert!(ready_pair(searching.as_bytes(), 100, 130).unwrap() == cards);
}

#[test]
fn validate_each_card_and_domain_independently() {
    for slot in 0..2 {
        let rows = [domains(193), domains(195)];
        for (old, new) in [
            ("version=1", "version=2"),
            ("run_ns=100", "run_ns=101"),
            ("epoch=1", "epoch=0"),
            ("epoch=1", "epoch=3"),
            ("boundary=2", "boundary=4"),
            ("card_event=3", "card_event=1"),
            ("card_event=3", "card_event=6"),
            ("cs_event=4", "cs_event=2"),
            ("cs_event=4", "cs_event=5"),
            ("ps_event=5", "ps_event=3"),
            ("ps_event=5", "ps_event=6"),
            ("ps_event=5", "ps_event=0"),
            ("cs_event=4", "cs_event=0"),
            ("cs=2", "cs=-1"),
            ("cs_act=3", "cs_act=256"),
            ("ps=6", "ps=256"),
            ("ps_act=33", "ps_act=-1"),
            ("gaps=0", "gaps=1"),
            ("card_ns=110", "card_ns=99"),
            ("card_ns=110", "card_ns=131"),
            ("cs_ns=120", "cs_ns=99"),
            ("cs_ns=120", "cs_ns=131"),
            ("ps_ns=130", "ps_ns=99"),
            ("ps_ns=130", "ps_ns=131"),
        ] {
            let mut mutated = rows.clone();
            mutated[slot] = rows[slot].replace(old, new);
            assert!(
                ready_pair(mutated.concat().as_bytes(), 100, 130).is_err(),
                "slot {slot}: {new}"
            );
        }
    }
}

#[test]
fn pin_required_or_absent_is_not_a_ready_peer_even_with_no_domains() {
    let absent = "version=1 run_ns=100 channel=193 boundary=2 card_event=2 \
                  cs_event=0 ps_event=0 epoch=1 events=2 status=READY \
                  cs=-1 ps=-1 cs_act=-1 ps_act=-1 gaps=0 card_ns=110 cs_ns=0 ps_ns=0\n";
    for slot in 0..2 {
        let mut rows = [absent.to_string(), absent.replace("193", "195")];
        assert!(ready_pair(rows.concat().as_bytes(), 100, 110).is_ok());
        let original = rows[slot].clone();
        for bad in [
            "status=PIN_REQUIRED",
            "status=CARD_NOT_PRESENT",
            "status=UNKNOWN",
            "status=2",
            "gaps=1",
            "cs_ns=100",
            "ps_ns=100",
            "ps=0",
            "cs_act=1",
        ] {
            let key = bad.split_once('=').unwrap().0;
            rows[slot] = original
                .split_ascii_whitespace()
                .map(|w| {
                    if w.split_once('=').unwrap().0 == key {
                        bad
                    } else {
                        w
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
                + "\n";
            assert!(
                ready_pair(rows.concat().as_bytes(), 100, 110).is_err(),
                "slot {slot}: {bad}"
            );
        }
    }
}

#[test]
fn reject_torn_or_noncanonical_dual_record() {
    let bytes = PAIR.as_bytes();
    for end in 0..bytes.len() {
        assert!(ready_pair(&bytes[..end], 100, 220).is_err());
    }
    let one = domains(193);
    let two = domains(195);
    for data in [
        two.clone() + &one,
        one.clone() + &one,
        one.clone() + &two + &one,
        PAIR.to_owned() + "\n",
        PAIR.replace('\n', "\r\n"),
        PAIR.replace(" cs=", "  cs="),
        PAIR.replace(" ps=", "\tps="),
        PAIR.replace(" ps=", " cs="),
        PAIR.replace(" cs=", " çs="),
        PAIR.replace(" ps=", " \0ps="),
        PAIR.replace("gaps=0", "gaps=00"),
        PAIR.replace("epoch=1", "epoch=+1"),
        PAIR.replace("events=3", "events=18446744073709551615"),
        PAIR.replace("events=3", "events=18446744073709551616"),
        PAIR.replace("events=3", "events=-1"),
        " ".repeat(1600) + PAIR,
    ] {
        assert!(ready_pair(data.as_bytes(), 100, 220).is_err());
    }
    for bad in ["0", "18446744073709551615"] {
        let zero = PAIR.replace("run_ns=100", &format!("run_ns={bad}"));
        assert!(ready_pair(zero.as_bytes(), bad.parse().unwrap(), u64::MAX).is_err());
    }
}
