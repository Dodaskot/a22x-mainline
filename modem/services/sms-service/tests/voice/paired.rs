//! D18 routes two simultaneous, synthetic CALLS rows over the same Backend.
//! The sink retains the exact reader binding and the marker captured at read
//! time. It never writes or runs the returned voice intents.
use a22x_sms_service as sms;
use a22x_telephony::{
    backend::{Backend, CallState, Reason, State},
    subscription::{Binding, Line, LineState, Slot},
    Error,
};
use a22x_voice_service::{self as voice, d18};
use std::num::NonZeroU32;

const A: Binding = Binding {
    slot: Slot::One,
    generation: 3,
};
const B: Binding = Binding {
    slot: Slot::Two,
    generation: 7,
};
const OPEN: sms::Context = sms::Context {
    gate: sms::Gate {
        owns_bus_name: true,
        present: true,
        blocked: false,
    },
    now_ns: 10,
};
const RING: &[u8] = &[2, 2, 3];
const CENTRE: &[u8] = &[4, 10, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1];
const ACCEPT: &[u8] = &[4, 1, 3, 0, 0, 0, 9];

struct Captured {
    source: Binding,
    sequence: u64,
    command: u16,
    kind: u8,
    data: Vec<u8>,
}

impl Captured {
    fn event(&self) -> sms::Event<'_> {
        sms::Event {
            slot: self.source.slot,
            sequence: Some(self.sequence),
            command: self.command,
            kind: self.kind,
            data: &self.data,
        }
    }
}

#[derive(Default)]
struct Sink {
    read: Option<Captured>,
    ringing: Option<Binding>,
    polls: usize,
}

impl voice::PollSink for Sink {
    fn ussd_poll(&mut self) -> Result<(), Error> {
        self.polls += 1;
        Ok(())
    }
    fn radio_fault(&mut self) {
        panic!("unexpected source fault")
    }
    fn sms_reply(&mut self, source: Binding, frame: voice::cs::wire::Frame<'_>) -> bool {
        if !matches!(frame.command, 0x040a | 0x0401) {
            assert_eq!(frame.command, 0x0202);
            return false;
        }
        assert!(self
            .read
            .replace(Captured {
                source,
                sequence: frame.sequence,
                command: frame.command,
                kind: frame.kind,
                data: frame.data.to_vec(),
            })
            .is_none());
        true
    }
    fn voice(&mut self, source: Binding, value: Result<voice::Update<'static>, Error>) {
        let u = value.unwrap();
        assert!(u.reply.is_none());
        let Some(voice::Intent::Cs(voice::cs::Intent::Read(read))) = u.intent else {
            panic!("expected only a voice roster read")
        };
        assert_eq!(read.binding, source);
        assert!(self.ringing.replace(source).is_none());
    }
}

fn send(b: &mut Backend, s: &mut sms::Service, owner: Binding) -> sms::Intent {
    let call = sms::Call { owner, serial: 1 };
    let method = sms::Method::Create {
        number: "000".into(),
        text: "x".into(),
        options: Default::default(),
    };
    let sms::Admission::Created(msg) = s.prepare(b, None, call, OPEN, method).unwrap() else {
        panic!("create")
    };
    let d18::Route::Delegate(port) = d18::call(
        d18::Context {
            per_sim: true,
            ..Default::default()
        },
        d18::Path::Other,
        d18::Interface::Sms,
        "Send",
        d18::Args::Empty,
    )
    .unwrap() else {
        panic!("routing")
    };
    let sms::Admission::Sending(job) = port
        .dispatch(|port| {
            assert_eq!(port, d18::Port::PendingSend);
            s.prepare(b, None, call, OPEN, sms::Method::Send(msg.id))
                .map_err(d18::Fault::Core)
        })
        .unwrap()
    else {
        panic!("send")
    };
    job
}

fn paired(owner: Binding, other: Binding, lookup: bool, lost: bool) {
    let mut b = Backend::new(NonZeroU32::MIN);
    let mut s = sms::Service::default();
    let mut v = voice::Service::new(true, false);
    v.set_gate(voice::Gate {
        owns_bus_name: true,
        present: true,
        local_audio_ready: true,
        sec_floor: Some(1),
        ..Default::default()
    });
    for line in [A, B] {
        b.update_line(Line {
            owner: line,
            state: LineState::Home,
        })
        .unwrap();
        v.seed(line, 0).unwrap();
        v.registration(line, true, false, false).unwrap();
    }
    let job = send(&mut b, &mut s, owner);
    let mut prior = None;
    for (n, bytes) in [(1, CENTRE), (2, ACCEPT)] {
        let p = s.send_next(&mut b, OPEN).unwrap().next.unwrap();
        let marker = sms::Marker { owner, tag: n };
        assert_eq!(s.reserve(p, marker), Ok(prior.map(sms::Journal::Settle)));
        let floor = v.cursor(owner).unwrap().unwrap();
        assert_eq!(floor, n - 1);
        assert!(matches!(
            s.request_from(&mut b, OPEN, marker, Some((owner, floor)))
                .unwrap(),
            sms::Dispatch::Issue(_)
        ));
        let issued = s.issued(&b).unwrap();
        let simultaneous = (n == 1) == lookup;
        let sms = [voice::Row { sequence: n, bytes }];
        let ring = [voice::Row {
            sequence: 1,
            bytes: RING,
        }];
        let rows = |line| {
            if line == owner {
                voice::Poll::Rows(&sms)
            } else if simultaneous {
                voice::Poll::Rows(&ring)
            } else {
                voice::Poll::Rows(&[])
            }
        };
        let mut sink = Sink::default();
        for duplicate in [false, true] {
            let counts = v
                .poll_pair(&mut b, OPEN.now_ns, (A, rows(A)), (B, rows(B)), &mut sink)
                .unwrap();
            assert_eq!(counts[owner.slot as usize], usize::from(!duplicate));
            assert_eq!(
                counts[other.slot as usize],
                usize::from(simultaneous && !duplicate)
            );
        }
        assert_eq!(sink.polls, 2);
        assert_eq!(sink.ringing, simultaneous.then_some(other));
        let captured = sink.read.unwrap();
        let source = captured.source;
        assert_eq!((source, captured.sequence), (owner, n));
        assert_eq!(s.issued(&b), Some(issued));
        assert_eq!(v.cursor(owner), Ok(Some(n)));
        assert_eq!(v.cursor(other), Ok(Some(u64::from(simultaneous))));
        if simultaneous {
            let id = v.current_call(&b, other).unwrap().unwrap();
            assert_eq!(
                b.object(id).unwrap().state,
                State::Call(CallState::Incoming, Reason::Incoming)
            );
            assert_eq!(v.current_call(&b, owner), Ok(None));
            if lost {
                let fresh = Binding {
                    generation: owner.generation + 1,
                    ..owner
                };
                b.update_line(Line {
                    owner: fresh,
                    state: LineState::Home,
                })
                .unwrap();
            }
        }
        let mut update = s
            .observe_from(&mut b, OPEN, marker, source, captured.event())
            .unwrap();
        if !simultaneous {
            assert_eq!(update.step, sms::Step::Ready);
            assert!(update.replies.is_empty() && update.journal.is_none());
            prior = Some(marker);
            continue;
        }
        if lookup && !lost {
            assert_eq!(update.step, sms::Step::Ready);
            update = s.send_next(&mut b, OPEN).unwrap();
        }
        let uncertain = lost && !lookup;
        let result = if lost {
            Err(Error::Aborted)
        } else if lookup {
            Err(Error::Rejected)
        } else {
            Ok(9)
        };
        assert_eq!(
            update.replies,
            [sms::Completion {
                intent: job,
                result,
                uncertain
            }]
        );
        assert_eq!(
            update.journal,
            Some(if uncertain {
                sms::Journal::Fence(marker)
            } else {
                sms::Journal::Settle(marker)
            })
        );
        assert_eq!(b.unresolved(), uncertain.then_some(p.ticket));
        assert_eq!(
            s.observe_from(&mut b, OPEN, marker, source, captured.event())
                .unwrap_err(),
            Error::Stale
        );
        let empty = s.send_next(&mut b, OPEN).unwrap();
        assert!(empty.next.is_none() && empty.replies.is_empty() && empty.journal.is_none());
        return;
    }
    panic!("simultaneous batch not processed")
}

#[test]
fn d18_pair_preserves_reader_and_pending_invocation_across_both_poll_orders() {
    for (owner, other) in [(A, B), (B, A)] {
        for lookup in [true, false] {
            for lost in [true, false] {
                paired(owner, other, lookup, lost);
            }
        }
    }
}
