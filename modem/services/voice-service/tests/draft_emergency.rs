//! An emergency number that was entered but not handed over yet, and a
//! caller at that moment. A model only: nothing here can reach a modem.
mod support;
use support::*;

const EPOCH: u64 = 79;
const RING: &[u8] = &[2, 2, 3];

fn caller_waits(line: Binding, peer: Binding, worker: bool) {
    // `line` is called. The draft is on the other SIM, then on the same.
    for dialing in [peer, line] {
        for number in ["112", "110", "0000001"] {
            let mut r = Rig::new(line, false);
            if worker {
                r.epoch = Some(EPOCH);
                r.online();
            }
            r.owner = dialing;
            let id = r.req(R::Create(number)).unwrap().created.unwrap();
            r.owner = line;
            r.b.drain().for_each(drop);
            let u = if worker {
                r.worker(None, N::Voice(E::Incoming(None)), None).unwrap()
            } else {
                r.frame(1, RING).unwrap()
            };
            if number == "0000001" {
                assert_eq!(r.state(id), Phase::Ended, "an ordinary draft yields");
                continue;
            }
            assert_eq!(r.state(id), Phase::Draft, "{number} is still to be dialed");
            assert!(u.announce == [None; 2] && u.intent.is_none());
            assert_eq!(r.b.drain().count(), 0);
            assert_eq!(u.automatic, worker.then_some(Automatic::Busy));
            if worker {
                // The refusal of the caller comes first, then the dial.
                let busy = token(r.req(Request::Automatic(Automatic::Busy)).unwrap());
                assert!(matches!(r.start(busy), ims::Command::Busy));
                let _ = r.finish(busy, Outcome::Confirmed);
                let _ = r
                    .worker(None, N::Voice(E::Ended("busy".into())), None)
                    .unwrap();
            }
            r.owner = dialing;
            let dial = r.req(R::Start(id)).unwrap();
            assert!(dial.intent.is_some(), "one Start is enough");
            assert!(r.b.unresolved().is_some());
            assert!(r.req(R::Start(id)).is_err(), "and there is only one");
        }
    }
}

#[test]
fn a_circuit_caller_on_sim1_does_not_end_an_emergency_draft() {
    caller_waits(ONE, TWO, false);
}

#[test]
fn a_circuit_caller_on_sim2_does_not_end_an_emergency_draft() {
    caller_waits(TWO, ONE, false);
}

#[test]
fn an_ims_caller_on_sim1_does_not_end_an_emergency_draft() {
    caller_waits(ONE, TWO, true);
}

#[test]
fn an_ims_caller_on_sim2_does_not_end_an_emergency_draft() {
    caller_waits(TWO, ONE, true);
}

/// In flight mode the card has no network. Only a call for help gets its
/// draft then, and it is dialed once there is one. Nothing leaves before.
#[test]
fn a_call_for_help_has_its_draft_in_flight_mode_and_one_dial_after_it() {
    for slot in Slot::ALL {
        for flight in [false, true] {
            for number in ["112", "110", "0008"] {
                let owner = Binding {
                    slot,
                    generation: 1,
                };
                let mut b = Backend::new(std::num::NonZeroU32::MIN);
                let line = |state| Line { owner, state };
                b.update_line(line(LineState::Searching)).unwrap();
                let mut v = Service::new(false, false);
                v.seed(owner, 0).unwrap();
                v.set_gate(Gate {
                    owns_bus_name: true,
                    present: true,
                    local_audio_ready: true,
                    sec_floor: Some(1),
                    flight,
                    ..Gate::default()
                });
                v.registration(owner, false, false, false).unwrap();
                let made = v.prepare(&mut b, owner, 1, 1, cs::Request::Create(number));
                if !flight || number == "0008" {
                    assert!(made.is_err(), "{number}");
                    assert_eq!(b.objects().count(), 0);
                    continue;
                }
                let id = made.unwrap().created.unwrap();
                b.update_line(line(LineState::Home)).unwrap();
                v.registration(owner, true, false, false).unwrap();
                let u = v
                    .prepare(&mut b, owner, 2, 2, cs::Request::Start(id))
                    .unwrap();
                assert!(matches!(u.intent, Some(Intent::Cs(cs::Intent::Submit {
                        ticket, .. })) if ticket.object() == id && ticket.owner() == owner));
                let again = v.prepare(&mut b, owner, 3, 3, cs::Request::Start(id));
                assert!(again.is_err() || again.is_ok_and(|u| u.intent.is_none()));
            }
        }
    }
}
