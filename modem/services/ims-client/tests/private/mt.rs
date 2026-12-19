//! Exercise the private-before-public read order in the production Client.
use super::*;

fn await_both(c: &Client) {
    // No other reader. Once readable, a pipe stays readable until step().
    // Wait for each in turn so the first ready descriptor cannot mask the other.
    for fd in c.poll_fds() {
        assert!(fd >= 0);
        let mut p = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: p is a live writable pollfd. The client owns the borrowed FD.
        assert_eq!(unsafe { libc::poll(&mut p, 1, 8000) }, 1);
        assert_eq!(p.revents, libc::POLLIN);
    }
}

fn admission(event: &Event, owner: Binding, serial: u64) -> u64 {
    assert_eq!((event.binding, event.serial), (owner, Some(serial)));
    let EventKind::Voice {
        dialog,
        action: Voice::Incoming { .. },
    } = event.kind
    else {
        panic!("expected private incoming action");
    };
    dialog
}

fn publish(p: &mut Peer, dialog: u64, display: Option<&str>) {
    p.tell(Observation::Voice {
        dialog,
        report: Report::Incoming(display),
    });
    let event = p.next();
    assert_eq!(event.binding, p.c.owner());
    assert!(matches!(event.kind,EventKind::Incoming(n) if n.as_deref()==display));
    assert!(p.c.owns_voice());
}

fn finish(p: &mut Peer, dialog: u64) {
    p.tell(Observation::Voice {
        dialog,
        report: Report::Ended("remote"),
    });
}

fn ended(event: &Event, owner: Binding) {
    assert_eq!((event.binding, event.serial), (owner, None));
    assert!(matches!(&event.kind,EventKind::Ended(cause) if cause=="remote"));
}

#[test]
#[ignore = "explicit separate a22x-ims ELF required"]
fn overlapping_private_admission_keeps_its_dialog_on_both_slots() {
    let dir = Fixture::new();
    let mut peers = Slot::ALL.map(|slot| Peer::start(&dir, slot));
    for p in &mut peers {
        p.register();
    }
    let presentations = [None, Some("0008")];
    let mut previous = 0;
    for delayed in [false, true] {
        for first in presentations {
            for next in presentations {
                // Both children have the same serials and live calls at once.
                for p in &mut peers {
                    let owner = p.c.owner();
                    let n = p.tell(Observation::Incoming {
                        epoch: p.c.epoch().unwrap(),
                    });
                    let dialog = admission(&p.next(), owner, n);
                    assert_eq!(dialog, previous + 1);
                    publish(p, dialog, first);
                }
                let mut serials = [0; 2];
                for (p, serial) in peers.iter_mut().zip(&mut serials) {
                    let owner = p.c.owner();
                    finish(p, previous + 1);
                    if !delayed {
                        ended(&p.next(), owner);
                    }
                    assert!(p.messages.is_empty());
                    *serial = p.tell(Observation::Incoming {
                        epoch: p.c.epoch().unwrap(),
                    });
                }
                for (p, n) in peers.iter_mut().zip(serials) {
                    let owner = p.c.owner();
                    let dialog = if delayed {
                        await_both(&p.c);
                        let events = p.c.step(owner, boot()).unwrap();
                        let [new, old] = events.as_slice() else {
                            panic!("both streams must be drained")
                        };
                        ended(old, owner);
                        admission(new, owner, n)
                    } else {
                        admission(&p.next(), owner, n)
                    };
                    assert_eq!(dialog, previous + 2);
                    println!(
                        "PIPE\t{}\t{}\t{}{}\t{}",
                        owner.slot.number(),
                        u8::from(delayed),
                        u8::from(first.is_some()),
                        u8::from(next.is_some()),
                        u8::from(p.c.owns_voice())
                    );
                }
                for p in &mut peers {
                    assert!(p.c.owns_voice(), "public end cleared the private admission");
                    publish(p, previous + 2, next);
                }
                for p in peers.iter_mut().rev() {
                    let owner = p.c.owner();
                    finish(p, previous + 2);
                    ended(&p.next(), owner);
                    assert!(!p.c.owns_voice());
                    assert!(p.c.uncertain().is_none());
                }
                previous += 2;
            }
        }
    }
    for p in &mut peers {
        p.stop();
    }
}
