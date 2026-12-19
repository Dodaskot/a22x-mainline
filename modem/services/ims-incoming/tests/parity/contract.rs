//! Bound the documented differences. Every common prefix, including all
//! packet bytes, is checked before inspecting the differing suffixes.
use super::*;
use a22x_ims_dispatch::adapters::incoming::{End, Event, Incoming as Dialog, Intent, Report};

// The worker consumes Quit/SessionLost before the driver acts. Also check
// the raw state machine's terminal report before the duplicate filter.
pub fn before_filter(
    ctx: Context<'_>,
    invite: &str,
    actions: &VecDeque<&str>,
    expected: &[String],
) {
    let owner = ctx.binding;
    let config = State::new()
        .incoming(ctx, invite.into(), false, &mut Sample::new(owner))
        .unwrap();
    let (mut call, _) = Dialog::new(config.incoming, 0, invite).unwrap();
    call.observe(owner, 0, Event::Prepared(true)).unwrap();
    let active = actions.contains(&"answer");
    if active {
        call.observe(owner, 0, Event::Answer).unwrap();
        call.observe(owner, 0, Event::MediaStarted(true)).unwrap();
        let ack = actions
            .iter()
            .find_map(|op| op.strip_prefix("packet:"))
            .unwrap();
        call.observe(owner, 0, Event::Request(&decode(ack)))
            .unwrap();
    }
    let lost = actions.contains(&"lost");
    let end = if lost {
        Event::SessionLost
    } else {
        Event::Quit
    };
    let out = call.observe(owner, 0, end).unwrap();
    if lost {
        assert!(matches!(
            out.first(),
            Some(Intent::Report(Report::Ended(End::SessionLost)))
        ));
    }
    let mut trace = Vec::new();
    for intent in out {
        trace.push(match intent {
            Intent::Report(Report::Ended(End::SessionLost)) if lost => continue,
            Intent::Report(r) => format!("say {r}"),
            Intent::Reply(packet) => format!("sip {packet}"),
            Intent::Bye(bye) => format!(
                "bye {}",
                bye.render(
                    config.pc,
                    config.bye_branch,
                    config.bye_cseq,
                    &config.security_verify
                )
                .unwrap()
            ),
            Intent::Clear => "clear".into(),
            Intent::Reset => "reset".into(),
            Intent::MediaStop => "stop".into(),
            Intent::Quit if !lost => "exit Stop".into(),
            _ => panic!("unexpected terminal effect"),
        });
    }
    assert!(call.is_done());
    if !lost {
        assert_eq!(trace.pop().unwrap(), "exit Stop");
    }
    assert_eq!(trace.len(), if lost { 2 } else { 4 });
    assert!(expected[..expected.len() - 2].ends_with(&trace));
}

fn packet(value: &str, code: u16, cseq: &str) {
    let text = value.strip_prefix("sip ").unwrap();
    assert_eq!(sip::status(text), code);
    assert_eq!(sip::header(text, "CSeq"), cseq);
}

pub fn compare(name: &str, python: &[String], io: &Effects) {
    let rust = io.trace.as_slice();
    let prefix = python.iter().zip(rust).take_while(|(a, b)| a == b).count();
    let (a, b) = (&python[prefix..], &rust[prefix..]);
    match name {
        "quit-ringing" | "stopping" | "quit-active" => {
            let (at, report, plan) = if name == "quit-active" {
                (11, "say ended local", "stop")
            } else {
                (7, "say ended declined", "reset")
            };
            assert_eq!(prefix, at);
            assert_eq!(a, [report, plan, "clear", "version 2", "exit Stop"]);
            assert_eq!(b, [plan, "clear", "version 2", "exit Quit"]);
        }
        "active-update-refused" => {
            assert_eq!(prefix, 13);
            assert!(python[prefix - 1].starts_with("bye BYE "));
            assert_eq!(a, ["stop", "clear", "version 3", "exit MediaRefused"]);
            assert_eq!(
                b,
                [
                    "say ended failed:media-unavailable",
                    "stop",
                    "clear",
                    "version 3",
                    "exit ok"
                ]
            );
        }
        "wrong-cancel" | "wrong-update" | "wrong-bye" => {
            let (at, cseq) = match name {
                "wrong-cancel" => (10, "2 CANCEL"),
                "wrong-update" => (6, "2 UPDATE"),
                _ => (10, "32 BYE"),
            };
            assert_eq!(prefix, at);
            packet(&a[0], 200, cseq);
            packet(&b[0], 481, cseq);
            assert_eq!(sip::header(&a[0][4..], "To"), sip::header(&b[0][4..], "To"));
            if name == "wrong-bye" {
                assert!(a[4].starts_with("idle BYE "));
                assert_eq!(sip::header(&a[4][5..], "CSeq"), "33 BYE");
                packet(&b[1], 200, "33 BYE");
                assert_eq!(a[1..4], b[2..5]);
                assert_eq!(a[5..], b[5..]);
            } else {
                assert_eq!(a[1..], b[1..]);
            }
        }
        "replayed-update" => {
            assert_eq!(prefix, 7);
            packet(&a[0], 200, "4 UPDATE");
            assert_ne!(a[0], python[prefix - 1]);
            assert_eq!(b[0], rust[prefix - 1]);
            assert_eq!(a[1..5], b[1..5]);
            assert_eq!(&a[5..], ["version 4", "exit ok"]);
            assert_eq!(&b[5..], ["version 3", "exit ok"]);
        }
        "ack-before-prack" => {
            assert_eq!(prefix, 11);
            packet(&python[prefix - 1], 200, "2 PRACK");
            assert!(b[..7].iter().all(|s| s.starts_with("handoff ")));
            assert!(b[7].starts_with("cache PRACK "));
            assert_eq!(b[8], format!("cache {}", &rust[prefix - 1][4..]));
            assert_eq!(b[9], "say multi 1-1 active");
            assert_eq!(b[10], a[0]);
            assert_eq!(
                &a[1..],
                ["say ended remote", "stop", "clear", "version 2", "exit ok"]
            );
            assert_eq!(
                &b[11..],
                [
                    "stop",
                    "say multi 1-1 ended remote",
                    "clear",
                    "say multi done",
                    "version 2",
                    "exit ok"
                ]
            );
        }
        "private-display" => {
            assert_eq!(prefix, 4);
            assert_eq!(&a[..2], ["list 5 123", "say incoming 123"]);
            assert_eq!(&b[..2], ["list 5 ", "say incoming "]);
            assert_eq!(a[2..], b[2..]);
        }
        _ if name.starts_with("uncertain-") => uncertain(name, prefix, a, b, io.leases),
        _ => assert_eq!(python, rust, "{name}"),
    }
}

fn uncertain(name: &str, prefix: usize, python: &[String], rust: &[String], leases: usize) {
    assert_eq!(python.last().unwrap(), "exit OSError");
    assert_eq!(rust.last().unwrap(), "exit Failed/Aborted/true");
    let (a, b) = (&python[..python.len() - 1], &rust[..rust.len() - 1]);
    let (at, pending_media) = match name {
        "uncertain-trying" => {
            assert_eq!(a, ["version 1"]);
            assert_eq!(b, ["version 2"]);
            (2, 0)
        }
        "uncertain-negotiation-failure" => {
            assert!(a.is_empty() && b.is_empty());
            (4, 0)
        }
        "uncertain-ringing" => {
            assert_eq!(a, ["reset", "clear", "version 2"]);
            assert_eq!(b, ["version 2"]);
            (4, 0)
        }
        "uncertain-accepted" => {
            assert_eq!(a, ["stop", "clear", "version 2"]);
            assert_eq!(b, ["version 2"]);
            (8, 1)
        }
        "uncertain-media" => {
            packet(&a[0], 480, "1 INVITE");
            assert_eq!(&a[1..], ["stop", "clear", "version 2"]);
            assert_eq!(b, ["version 2"]);
            (7, 0)
        }
        "uncertain-media-cancel" => {
            packet(&a[0], 200, "1 CANCEL");
            packet(&a[1], 487, "1 INVITE");
            assert_eq!(&a[2..5], ["say ended remote", "stop", "clear"]);
            assert_eq!(a[5], b[0]);
            assert!(b[0].starts_with("idle OPTIONS "));
            assert!(b[1].starts_with("idle CANCEL "));
            assert_eq!(&a[6..], ["version 2"]);
            assert_eq!(&b[2..], ["version 2"]);
            (7, 0)
        }
        "uncertain-update" => {
            assert!(a[0].starts_with("bye BYE "));
            assert_eq!(&a[1..], ["stop", "clear", "version 3"]);
            assert_eq!(b, ["version 3"]);
            (11, 1)
        }
        _ => panic!("unknown uncertainty"),
    };
    assert_eq!(prefix, at);
    assert_eq!(leases, pending_media);
}
