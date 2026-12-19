//! Public consequences of the n084 card report. No subscriber information.
use super::*;

const LIVE: &[u8] = b"registered=12 domain=3 state=2 act=33 scg=1";
const SECOND: &str = "SIM2 PUK_REQUIRED events=7 latest=PUK_REQUIRED query=NOT_SENT\n";

fn card(state: &str, event: u32) -> String {
    format!("SIM1 {state} events={event} latest={state} query=NOT_SENT\n{SECOND}")
}

fn paired(input: &str) -> Option<Radio> {
    let report = primary_card(input.as_bytes());
    Primary::publish(LIVE, report, report)
}

#[test]
fn unlock_required_is_derived_from_the_first_card_only() {
    for (state, line, lock) in [
        ("READY", LineState::Home, 1),
        ("PIN_REQUIRED", LineState::Pin, 2),
        ("PUK_REQUIRED", LineState::Puk, 4),
        ("CARD_BLOCKED", LineState::Pin, 0),
        ("SIM_LOCK_REQUIRED", LineState::Pin, 0),
        ("LOCK_FD", LineState::Pin, 0),
        ("LOCK_PN", LineState::Pin, 0),
        ("LOCK_PU", LineState::Pin, 0),
        ("LOCK_PP", LineState::Pin, 0),
        ("LOCK_PC", LineState::Pin, 0),
        ("LOCK_SC", LineState::Pin, 0),
    ] {
        let row = card(state, 6);
        for latest in [state, "INIT_COMPLETE", "PB_INIT_COMPLETE"] {
            let input = row.replacen(&format!("latest={state}"), &format!("latest={latest}"), 1);
            let radio = paired(&input).unwrap();
            assert_eq!(radio.owner, Witness::Primary(6));
            assert_eq!((radio.status, radio.unlock), (line, lock));
            if lock == 1 {
                assert_eq!((radio.state(), radio.registration, radio.packet), (8, 1, 2));
            } else {
                assert_eq!((radio.state(), radio.registration, radio.packet), (2, 4, 0));
                assert!(!radio.circuit && radio.access == 0 && radio.packet_code.is_none());
            }
        }
    }
}

#[test]
fn absent_or_ambiguous_evidence_never_becomes_an_unlocked_line() {
    let row = card("PIN_REQUIRED", 6);
    let primary = row.strip_suffix(SECOND).unwrap();
    for invalid in [
        row.replace("SIM2", "SIM1"),
        primary.into(),
        format!("{primary}{SECOND}{SECOND}"),
        row.replace("SIM2 ", "SIM2  "),
        row.replace("SIM1 ", "SIM1  "),
        row.replace("PUK_REQUIRED", "UNDEFINED"),
        row.replace("events=6", "events=06"),
        row.replace("events=6", "events=+6"),
        row.replace("latest=PIN_REQUIRED", "latest=READY"),
        card("UNKNOWN", 6),
        card("LOCKED", 6),
        card("ABSENT", 6),
        card("READY", 0),
    ] {
        assert_eq!(primary_card(invalid.as_bytes()), Err(Fault::Malformed));
    }
    for status in ["CARD_ERROR", "INSIDE_PF_ERROR", "CARD_NOT_PRESENT"] {
        assert!(paired(&card(status, 6)).is_none());
    }
    assert!(paired(&card("NO_REPORT", 0)).is_none());
    let good = primary_card(row.as_bytes());
    let next = primary_card(card("READY", 7).as_bytes());
    for unreadable in [Err(Fault::Source), Err(Fault::Malformed), next] {
        assert!(Primary::publish(LIVE, good, unreadable).is_none());
        assert!(Primary::publish(LIVE, unreadable, good).is_none());
    }
}

#[test]
fn contradictory_or_older_status_cannot_release_an_existing_lock() {
    let mut last = None;
    let locked = Primary::observe(&mut last, card("PIN_REQUIRED", 9).as_bytes()).unwrap();
    for event in [8, 9] {
        assert_eq!(
            Primary::observe(&mut last, card("READY", event).as_bytes()),
            Err(Fault::Incoherent)
        );
        assert_eq!(last, Some(locked));
    }
    let fresh = Primary::observe(&mut last, card("READY", 10).as_bytes()).unwrap();
    assert!(Primary::publish(LIVE, Ok(locked), Ok(fresh)).is_none());
    assert_eq!(
        Primary::publish(LIVE, Ok(fresh), Ok(fresh)).unwrap().unlock,
        1
    );
    let last_event = Primary::observe(&mut last, card("READY", u32::MAX).as_bytes());
    assert!(Primary::publish(LIVE, last_event, last_event).is_none());
    assert_eq!(
        Primary::observe(&mut last, card("READY", 11).as_bytes()),
        Err(Fault::Incoherent)
    );
}
