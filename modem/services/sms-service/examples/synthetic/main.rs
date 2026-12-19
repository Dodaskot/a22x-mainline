//! Test-only synthetic D18 client and receipts. No real command sink.
#![forbid(unsafe_code)]
mod incoming;
use a22x_sms_service::*;
use a22x_telephony::{
    backend::{Backend, SmsOptions},
    subscription::{Binding, Line, LineState, Service as Preference, Slot},
    Error,
};
use std::num::NonZeroU32;

const CTX: Context = Context {
    gate: Gate {
        owns_bus_name: true,
        present: true,
        blocked: false,
    },
    now_ns: 1,
};
const FIRST: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const SECOND: Binding = Binding {
    slot: Slot::Two,
    generation: 1,
};
fn fixture(routing: Routing) -> (Backend, Service) {
    let mut b = Backend::new(NonZeroU32::MIN);
    for owner in [FIRST, SECOND] {
        b.update_line(Line {
            owner,
            state: LineState::Home,
        })
        .unwrap()
    }
    (b, Service::new(routing))
}
fn mask(t: Targets) -> u8 {
    u8::from(t.contains(Slot::One)) | (u8::from(t.contains(Slot::Two)) << 1)
}
fn outgoing(routing: Routing, sms: u8, voice: u8, modem: Binding, length: usize, case: u8) {
    let (mut b, mut s) = fixture(routing);
    for (name, pref) in [(Preference::Messaging, sms), (Preference::Voice, voice)] {
        if let Ok(slot) = Slot::try_from(pref) {
            b.prefer(name, slot)
        }
    }
    let mut ids = Vec::new();
    let mut routes = 0;
    for (serial, owner, len) in [(1, modem, length), (2, FIRST, 161)] {
        let options = SmsOptions::new((serial == 2).then_some(720), serial == 1).unwrap();
        let method = Method::Create {
            number: "(0) 00".into(),
            text: "a".repeat(len),
            options,
        };
        let call = Call { owner, serial };
        let Admission::Created(msg) = s.prepare(&mut b, None, call, CTX, method).unwrap() else {
            panic!()
        };
        ids.push(msg.id);
        routes = routes * 100
            + 10 * usize::from(msg.owner.slot.number())
            + usize::from(mask(msg.targets));
        // Change the preference before sending. The created object must stay bound.
        b.prefer(
            Preference::Messaging,
            if msg.owner.slot == Slot::One {
                Slot::Two
            } else {
                Slot::One
            },
        );
        assert!(matches!(
            s.prepare(
                &mut b,
                None,
                Call {
                    owner: msg.owner,
                    ..call
                },
                CTX,
                Method::Send(msg.id)
            ),
            Ok(Admission::Sending(_))
        ));
        assert_eq!(
            s.prepare(
                &mut b,
                None,
                Call { serial: 9, ..call },
                CTX,
                Method::Delete(msg.id)
            ),
            Err(Error::InProgress)
        );
    }
    let mut lists = 0;
    for owner in [FIRST, SECOND] {
        let Admission::Listed(on) = s
            .prepare(&mut b, None, Call { owner, serial: 0 }, CTX, Method::List)
            .unwrap()
        else {
            panic!()
        };
        lists =
            10 * lists + usize::from(on.contains(&ids[0])) + 2 * usize::from(on.contains(&ids[1]));
    }
    let (mut tag, mut lookups, mut parts, mut digest) = (0u64, 0, 0, 0u64);
    let mut callbacks = 0;
    let mut answers = [(0, 0); 2];
    let mut pending = None;
    let mut accept = |u: Update| {
        for c in u.replies {
            let n = c.intent.serial as usize - 1;
            assert_eq!(c.intent.id, ids[n]);
            assert_eq!(answers[n], (0, 0));
            callbacks = callbacks * 10 + c.intent.serial;
            answers[n] = match c.result {
                Ok(r) => (1, r),
                Err(Error::Rejected) => (2, 0),
                Err(Error::Aborted) => (3, 0),
                Err(Error::Timeout) => (4, 0),
                Err(Error::WrongState) => (5, 0),
                other => panic!("{other:?}"),
            };
        }
    };
    let mut ctx = CTX;
    loop {
        let u = s.send_next(&mut b, ctx).unwrap();
        let next = u.next;
        accept(u);
        let Some(p) = next else { break };
        tag += 1;
        assert!(tag < 12);
        let owner = p.intent.owner;
        let marker = Marker { owner, tag };
        assert_eq!(
            s.reserve(p, marker).unwrap(),
            pending.take().map(Journal::Settle)
        );
        let Dispatch::Issue(request) = s.request(&mut b, ctx, marker, Some(tag)).unwrap() else {
            panic!()
        };
        let lookup = match request {
            Request::Lookup { .. } => {
                lookups += 1;
                true
            }
            Request::Submit { centre, part, .. } => {
                parts += 1;
                for x in [owner.slot.number(), u8::from(part.number == part.total)]
                    .iter()
                    .chain(centre)
                    .chain(part.bytes)
                {
                    digest = digest.wrapping_mul(257).wrapping_add(u64::from(*x));
                }
                false
            }
        };
        let reference = if p.intent.serial == 1 { 0 } else { 255 };
        let rejection = case == 1 && p.part == p.total || case == 6;
        let ack = [0, u8::from(rejection), 0, reference];
        let (command, kind, data): (u16, u8, &[u8]) = match (lookup, case) {
            (true, 5) => (0x040a, 2, &[0; 12]),
            (true, _) => (0x040a, 2, &[1; 12]),
            (false, 7) => (0x8001, 0, &[4, 1, 0, 1, 0]),
            (false, _) => (0x0401, 3, &ack),
        };
        let update = if case == 2 || !lookup && matches!(case, 3 | 4 | 8) {
            match case {
                2 | 8 => ctx.now_ns = p.intent.deadline_ns,
                3 => ctx.gate.blocked = true,
                4 => b
                    .update_line(Line {
                        owner: Binding {
                            generation: 2,
                            ..owner
                        },
                        state: LineState::Home,
                    })
                    .unwrap(),
                _ => unreachable!(),
            }
            s.poll(&mut b, ctx, None).unwrap().0
        } else {
            let event = |seq| Event {
                slot: owner.slot,
                sequence: Some(seq),
                command,
                kind,
                data,
            };
            assert_eq!(
                s.observe(&mut b, ctx, marker, event(tag)).unwrap().step,
                Step::Ignored
            );
            s.observe(&mut b, ctx, marker, event(tag + 1)).unwrap()
        };
        if update.step == Step::Ready {
            assert_eq!(update.journal, None);
            pending = Some(marker);
        } else {
            assert_eq!(
                update.journal,
                Some(if update.replies[0].uncertain {
                    Journal::Fence(marker)
                } else {
                    Journal::Settle(marker)
                })
            );
        }
        accept(update);
    }
    assert!(s.outbox().head().is_none() && pending.is_none());
    let fences = Slot::ALL.into_iter().fold(0u8, |a, slot| {
        a | (u8::from(s.outbox().uncertain(slot)) << slot as u8)
    });
    print!("O {routes} {lists} {lookups} {parts} {digest} {fences} {callbacks}");
    for (id, (verdict, reference)) in ids.into_iter().zip(answers) {
        let state = s.view(&b, None, id).map_or(0, |v| {
            assert_eq!(v.object.sms_reference.unwrap_or_default(), reference);
            v.state.mm()
        });
        print!(" {state} {reference} {verdict}");
    }
    println!();
}
fn main() {
    for mode in [
        Routing::Explicit,
        Routing::LegacySend,
        Routing::LegacyMirror,
    ] {
        for sms in 0..=2 {
            for voice in 0..=2 {
                for modem in [FIRST, SECOND] {
                    for length in [1, 161, 307] {
                        for case in 0..=8 {
                            outgoing(mode, sms, voice, modem, length, case);
                        }
                    }
                }
            }
        }
        incoming::run(mode);
    }
}
