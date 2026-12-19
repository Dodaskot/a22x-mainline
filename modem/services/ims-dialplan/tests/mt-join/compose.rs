//! Exercise the real inbound parser, dispatcher, both worker streams and MM objects.
//! No process, socket, modem, external clock or actual subscriber data.
#![forbid(unsafe_code)]
mod channel;
mod dialog;
#[allow(dead_code)]
#[path = "../../../ims-dispatch/tests/support/mod.rs"]
mod dispatch;
mod objects;
mod policy;
#[path = "../../../ims-worker/tests/common/mod.rs"]
mod worker;

use a22x_ims_dispatch::{client, Binding, Error, Feedback};
use channel::Channel;
use dialog::{Caller, Dialog};
use objects::Objects;

const HIDDEN: Caller = Caller {
    label: "withheld",
    from: "\"Anonymous\" <sip:anonymous@anonymous.invalid>",
    extra: "P-Asserted-Identity: <tel:0008;phone-context=example.invalid>\r\nPrivacy: id\r\n",
    display: None,
};
const LOCAL: Caller = Caller {
    label: "local",
    from: "<tel:0008;phone-context=example.invalid>",
    extra: "",
    display: Some("0008"),
};

#[test]
fn joins_by_dialog_not_caller() {
    let mut stale = 0;
    for owner in [worker::ONE, worker::TWO] {
        for first in [&HIDDEN, &LOCAL] {
            for next in [&HIDDEN, &LOCAL] {
                for delayed in [false, true] {
                    let mut mm = Objects::registered(owner, false);
                    let mut d = Dialog::registered(owner);
                    let invite = first.packet(1, "INVITE");
                    let action = d.offer(&mut mm.wire, &invite);
                    let ring = d.ring(action, 1, first.display, None);
                    let line = mm.wire.report(&ring).unwrap();
                    let event = d.publish(mm.wire.public(&line).unwrap());
                    let id = mm.incoming(event, first.display);
                    let end = d.cancel(1, first);
                    let ended = mm.wire.report(&end).unwrap();
                    assert!(mm.wire.service.voice().is_none());
                    let invite = next.packet(2, "INVITE");
                    let start = if delayed {
                        // Client::step drains actions first, then stdout. Both
                        // decodes finish before Lane dispatches the same FIFO.
                        let second = d.offer(&mut mm.wire, &invite);
                        let terminal = mm.wire.public(&ended).unwrap();
                        let start = d.start(second, None);
                        mm.end(d.publish(terminal), id);
                        start
                    } else {
                        let event = d.publish(mm.wire.public(&ended).unwrap());
                        mm.end(event, id);
                        let second = d.offer(&mut mm.wire, &invite);
                        d.start(second, None)
                    };
                    let ring = d.ring_from(start, 2, next.display);
                    let before = mm.wire.writes;
                    let result = mm.wire.report(&ring);
                    let verdict = if matches!(result, Err(Error::Stale)) {
                        assert!(delayed);
                        assert_eq!(mm.wire.writes, before);
                        assert_eq!(mm.wire.service.voice(), Some(2));
                        assert!(!mm.wire.client.owns_voice());
                        stale += 1;
                        "stale"
                    } else {
                        let event = d.publish(mm.wire.public(&result.unwrap()).unwrap());
                        let second_id = mm.incoming(event, next.display);
                        assert_ne!(id, second_id);
                        assert_eq!(mm.wire.writes, before + 1);
                        let end = d.cancel(2, next);
                        let line = mm.wire.report(&end).unwrap();
                        let event = d.publish(mm.wire.public(&line).unwrap());
                        mm.end(event, second_id);
                        assert!(!mm.wire.client.owns_voice());
                        assert!(mm.wire.service.voice().is_none());
                        "published"
                    };
                    println!(
                        "MT\torder\t{}\t{}.{}\t{}\t{verdict}",
                        owner.slot.number(),
                        first.label,
                        next.label,
                        u8::from(delayed)
                    );
                }
            }
        }
    }
    assert_eq!(
        stale, 0,
        "a previous public end erased a new private dialog"
    );
}

#[test]
fn presentation_is_independent_of_outgoing_number_eligibility() {
    let edge = "0".repeat(32);
    let at = format!("<sip:{edge}@example.invalid>");
    let over = format!("<sip:{edge}0@example.invalid>");
    let anon = HIDDEN.from;
    let local = LOCAL.from;
    let cases = [
        HIDDEN,
        LOCAL,
        Caller {
            label: "anonymous",
            from: anon,
            extra: "",
            display: None,
        },
        Caller {
            label: "private-list",
            from: local,
            extra: "Privacy: id;critical\r\n",
            display: None,
        },
        Caller {
            label: "private-header",
            from: local,
            extra: "PRIVACY: hEaDeR\r\n",
            display: None,
        },
        Caller {
            label: "private-user",
            from: local,
            extra: "Privacy: session\r\nPrivacy: USER\r\n",
            display: None,
        },
        Caller {
            label: "none",
            from: local,
            extra: "Privacy: none\r\n",
            display: Some("0008"),
        },
        Caller {
            label: "asserted-tel",
            from: anon,
            extra: "P-Asserted-Identity: <tel:0008;phone-context=example.invalid>\r\n",
            display: Some("0008"),
        },
        Caller {
            label: "asserted-sip",
            from: local,
            extra: "P-Asserted-Identity: <sip:0009@example.invalid>\r\n",
            display: Some("0009"),
        },
        Caller {
            label: "asserted-hidden",
            from: local,
            extra: "P-Asserted-Identity: <sip:anonymous@anonymous.invalid>\r\n",
            display: None,
        },
        Caller {
            label: "quoted",
            from: "\"ignored <tel:0007>\" <sip:0008@example.invalid>",
            extra: "",
            display: Some("0008"),
        },
        Caller {
            label: "sip-params",
            from: "<SIP:0008@example.invalid;user=phone>",
            extra: "",
            display: Some("0008"),
        },
        Caller {
            label: "single-digit",
            from: "<sip:0@example.invalid>",
            extra: "",
            display: Some("0"),
        },
        Caller {
            label: "national",
            from: "<sip:00000000@example.invalid>",
            extra: "",
            display: Some("00000000"),
        },
        Caller {
            label: "limit",
            from: &at,
            extra: "",
            display: Some(&edge),
        },
        Caller {
            label: "too-long",
            from: &over,
            extra: "",
            display: None,
        },
        Caller {
            label: "plus-zero",
            from: "<sip:+0008@example.invalid>",
            extra: "",
            display: Some("+0008"),
        },
        Caller {
            label: "alphanumeric",
            from: "<sip:t0008@example.invalid>",
            extra: "",
            display: None,
        },
        Caller {
            label: "separators",
            from: "<tel:00-08;phone-context=example.invalid>",
            extra: "",
            display: None,
        },
        Caller {
            label: "sips",
            from: "<sips:0008@example.invalid>",
            extra: "",
            display: None,
        },
    ];
    let plan = ims_dialplan::DialPlan::default();
    for caller in cases {
        // Counterfactual only. The caller presentation is never a dial target.
        let shown = caller.display.unwrap_or_default();
        assert!(!ims_dialplan::is_e164(shown));
        assert!(plan
            .full_number_with(shown, "", |_, _| panic!("no home supplied"))
            .is_none());
        for owner in [worker::ONE, worker::TWO] {
            for public_first in [false, true] {
                for duplicate in [false, true] {
                    let mut mm = Objects::registered(owner, public_first);
                    let mut d = Dialog::registered(owner);
                    let invite = caller.packet(1, "INVITE");
                    let action = d.offer(&mut mm.wire, &invite);
                    let ring = d.ring(
                        action,
                        1,
                        caller.display,
                        duplicate.then_some(invite.as_str()),
                    );
                    let line = mm.wire.report(&ring).unwrap();
                    assert!(
                        line == caller
                            .display
                            .map_or("incoming".into(), |n| format!("incoming {n}"))
                    );
                    let event = d.publish(mm.wire.public(&line).unwrap());
                    let id = mm.incoming(event, caller.display);
                    assert!(mm.wire.public(&line).is_none());
                    let end = d.cancel(1, &caller);
                    let ended = mm.wire.report(&end).unwrap();
                    let event = d.publish(mm.wire.public(&ended).unwrap());
                    mm.end(event, id);
                    assert!(mm.wire.public(&ended).is_none());
                    assert!(mm.wire.service.voice().is_none() && !mm.wire.client.owns_voice());
                    println!(
                        "MT\tpresentation\t{}\t{}\t{}{}\t{}",
                        owner.slot.number(),
                        caller.label,
                        u8::from(public_first),
                        u8::from(duplicate),
                        if caller.display.is_some() {
                            "shown"
                        } else {
                            "withheld"
                        }
                    );
                }
            }
        }
    }
}
