//! Only typed observations in memory. No bus, sockets or profile files.
use super::{authority::View, projection_due};
use crate::startup_tests::ready;

#[test]
fn unchanged_cards_do_not_preserve_a_stale_preclaim_radio_grant() {
    let rows = ready();
    for off in [Some(false), None] {
        let mut authority = View::default();
        let mut prior = [None; 2];
        for (marker, expected) in [(Some(true), [1, 1]), (off, [0, 0]), (Some(true), [2, 2])] {
            if projection_due(&prior, &rows, false, true, true) {
                authority.update([1, 1], marker, || 0).unwrap();
            }
            assert_eq!(authority.generations(), expected);
            prior = rows;
        }
    }
}

#[test]
fn identical_cuts_do_not_rebind_or_bypass_the_regular_deadline() {
    let rows = ready();
    let mut authority = View::default();
    for _ in 0..3 {
        assert!(projection_due(&rows, &rows, false, true, true));
        authority
            .update([1, 1], Some(true), || unreachable!())
            .unwrap();
        assert_eq!(authority.generations(), [1, 1]);
    }
    assert!(!projection_due(&rows, &rows, false, true, false));
    assert!(!projection_due(&rows, &rows, false, false, true));
    assert!(projection_due(&rows, &rows, true, false, false));
    assert!(projection_due(&rows, &[None, rows[1]], false, false, false));
}

#[test]
fn introspection_lists_only_registered_branches_including_a_retained_tray() {
    use super::exported_nodes;
    use crate::bus::{describe, methods, root, signals};
    use a22x_telephony::subscription::Service::{Data, Messaging, Voice};

    let rows = [Voice, Messaging, Voice, Messaging];
    let none = exported_nodes(false, false, false, rows.into_iter());
    assert!(none.is_empty());
    assert!(!describe(&root(), &none, methods, signals).contains("<node name="));
    let tray = exported_nodes(false, true, false, rows.into_iter());
    assert_eq!(tray, ["Modem"]);
    let retained = exported_nodes(false, true, true, rows.into_iter());
    assert_eq!(retained, ["Modem", "Bearer"]);

    let visible = exported_nodes(true, false, false, [Data].into_iter());
    assert_eq!(visible, ["Modem", "SIM"]);
    let populated = exported_nodes(true, false, true, rows.into_iter());
    let xml = describe(&root(), &populated, methods, signals);
    for name in ["Modem", "SIM", "Call", "SMS", "Bearer"] {
        assert_eq!(xml.matches(&format!("<node name=\"{name}\"/>")).count(), 1);
    }
    let sms_only = exported_nodes(true, false, false, [Messaging].into_iter());
    assert_eq!(sms_only, ["Modem", "SIM", "SMS"]);
}
