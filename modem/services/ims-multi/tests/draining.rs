#[path = "support/dialog.rs"]
mod dialog;
mod support;

use a22x_ims_multi::{Binding, Error, State};
use a22x_telephony::subscription::Slot;
use support::{config, Fake, OWNER};

// The primary has already ended. The replacement owns media, but has not
// yet been announced as active. Build its ACK from the actual final reply.
fn replaced(owner: Binding, io: &mut Fake) -> (State, String) {
    let mut group = State::new(owner, config(), 0).unwrap();
    group.start(owner, 0, dialog::primary(), io).unwrap();
    group.inbound(owner, 1, &dialog::incoming(""), io).unwrap();
    group.command(owner, 2, "replace 2-2", io).unwrap();
    assert!(io
        .events
        .iter()
        .any(|e| e == &["line", "multi 1-1 ended local"]));
    let final_reply = io.events.last().unwrap();
    assert_eq!(final_reply[0], "answer");
    assert!(final_reply[1].starts_with("SIP/2.0 200 "));
    let to = final_reply[1]
        .lines()
        .find(|line| line.starts_with("To:"))
        .unwrap();
    let ack = format!("ACK sip:a@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::3]:5060;branch=z9hG4bKack\r\nCall-ID: other\r\nCSeq: 8 ACK\r\nFrom: <sip:0000@example.invalid>;tag=c\r\n{to}\r\n\r\n");
    io.events.clear();
    (group, ack)
}

#[test]
fn rejected_replacement_cannot_become_active_on_a_crossed_ack() {
    for slot in Slot::ALL {
        let owner = Binding { slot, ..OWNER };
        for draining in [false, true] {
            for tick in [false, true] {
                let mut io = Fake::new();
                let (mut group, ack) = replaced(owner, &mut io);
                if draining {
                    group.command(owner, 3, "drop-all", &mut io).unwrap();
                }
                io.loss = true;
                io.rejected = "sip:a@example.invalid".into();
                let stale = Binding {
                    generation: 2,
                    ..owner
                };
                let before = io.events.len();
                assert_eq!(group.inbound(stale, 4, &ack, &mut io), Err(Error::Stale));
                assert_eq!(io.events.len(), before);
                assert!(group.deadline_ns().unwrap() > 4);
                if tick {
                    group.tick(owner, 4, &mut io).unwrap();
                }
                group.inbound(owner, 4, &ack, &mut io).unwrap();
                assert!(!group.active() && !io.playing);
                assert_eq!(group.deadline_ns(), None);
                assert_eq!(io.events.len(), 5);
                assert_eq!(io.events[0], ["release"]);
                assert_eq!(io.events[1][0], "send");
                assert!(io.events[1][1].starts_with("BYE "));
                assert!(io.events[1][1].contains("\r\nCall-ID: other\r\n"));
                assert_eq!(io.events[2], ["line", "multi 2-2 ended local"]);
                assert_eq!(io.events[3], ["clear"]);
                assert_eq!(io.events[4], ["line", "multi done"]);
                group.session_lost(owner, 4, &mut io).unwrap();
                assert_eq!(io.events.len(), 5);
            }
        }
    }
}

#[test]
fn an_unrelated_rejection_does_not_take_the_replacement() {
    for slot in Slot::ALL {
        let owner = Binding { slot, ..OWNER };
        let mut io = Fake::new();
        let (mut group, ack) = replaced(owner, &mut io);
        io.loss = true;
        io.rejected = "sip:other@example.invalid".into();
        group.inbound(owner, 3, &ack, &mut io).unwrap();
        assert!(group.active() && io.playing);
        assert_eq!(io.events.len(), 1);
        assert_eq!(io.events[0], ["line", "multi 2-2 active"]);
        group.session_lost(owner, 3, &mut io).unwrap();
        assert_eq!(io.events[1], ["release"]);
        assert_eq!(io.events[2], ["line", "multi 2-2 ended failed-session"]);
        assert_eq!(io.events[3], ["clear"]);
        assert_eq!(io.events[4], ["line", "multi done"]);
        assert_eq!(io.events.len(), 5);
    }
}
