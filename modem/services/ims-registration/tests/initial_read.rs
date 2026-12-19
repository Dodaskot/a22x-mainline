//! Initial REGISTER, using only synthetic transactions on a virtual clock.
//! A completed direct read timeout differs from a datagram of length zero
//! and from a scheduler tick before the receive deadline.
use a22x_ims_registration::{
    dispatch::{
        adapters::sip,
        client::{Slot, SECOND},
        Binding, Error, Key, Outcome,
    },
    timing::{Arrived, Pending},
    Attempt, ReadSource, ReadStep, Request, RequestKind, RequestPort, RequestState, Turn,
};

const EARLY: u64 = SECOND / 4;
const WAIT: u64 = 4 * SECOND;
const FIRST: &str = "REGISTER sip:example.invalid SIP/2.0\r\n\
    Via: SIP/2.0/UDP local;branch=reg\r\nCall-ID: r\r\nCSeq: 1 REGISTER\r\n\r\n";
const REPLY: &str = "SIP/2.0 401 Test\r\n\
    Via: SIP/2.0/UDP local;branch=reg\r\nCall-ID: r\r\nCSeq: 1 REGISTER\r\n\r\n";

fn key(slot: Slot) -> Key {
    Key {
        binding: Binding {
            slot,
            generation: 7,
        },
        serial: 1,
    }
}

type Read<'a> = (u64, Result<Option<&'a str>, Error>);

struct Port<'a> {
    now: u64,
    request: &'a str,
    sent: Vec<(Attempt, u64)>,
    budgets: Vec<u64>,
    receipt: Result<Outcome, Error>,
    next: Option<Read<'a>>,
}

impl<'a> Port<'a> {
    fn new(request: &'a str) -> Self {
        Self {
            now: 0,
            request,
            sent: Vec::new(),
            budgets: Vec::new(),
            receipt: Ok(Outcome::Confirmed),
            next: None,
        }
    }
}
impl RequestPort for Port<'_> {
    fn now_ns(&self) -> u64 {
        self.now
    }
    fn dialog(&self) -> bool {
        false
    }
    fn refreshing(&self) -> bool {
        false
    }
    fn tick_refresh(&mut self) -> Result<(), Error> {
        unreachable!()
    }
    fn subscription(&mut self, _: Arrived) -> Result<(), Error> {
        unreachable!()
    }
    fn submit(&mut self, a: Attempt, text: &str) -> Result<Outcome, Error> {
        assert_eq!(text, self.request);
        self.sent.push((a, self.now));
        self.receipt
    }
    fn read(&mut self, step: ReadStep) -> Result<Option<Arrived>, Error> {
        assert_eq!(step.source, ReadSource::Initial);
        self.budgets.push(step.timeout_ns);
        let (end, data) = self.next.take().expect("unexpected read");
        self.now = end;
        data.map(|v| v.map(|text| Arrived::new(text.to_owned(), None)))
    }
}

fn start(k: Key, first: &str) -> (Request<'_>, Port<'_>, Pending) {
    let mut request = Request::start(k, 0, RequestKind::Initial, first).unwrap();
    let mut port = Port::new(first);
    let mut pending = Pending::default();
    assert!(matches!(
        request.turn(k, &mut port, &mut pending),
        Ok(Turn::Pending)
    ));
    assert_eq!(request.state(), RequestState::Waiting { deadline_ns: WAIT });
    (request, port, pending)
}

#[test]
fn empty_datagram_uses_the_same_attempt_and_remaining_budget() {
    let mut invalid = Vec::new();
    for slot in Slot::ALL {
        let k = key(slot);
        for at in [EARLY - 1, EARLY, EARLY + 1] {
            let (mut r, mut port, mut pending) = start(k, FIRST);
            port.next = Some((at, Ok(Some(""))));
            let got = r.turn(k, &mut port, &mut pending);
            println!(
                "datagram slot={} t={at} error={:?} state={:?}",
                slot.number(),
                got.as_ref().err(),
                r.state()
            );
            if !matches!(got, Ok(Turn::Pending)) {
                invalid.push((slot, at));
                continue;
            }
            assert_eq!(r.state(), RequestState::Waiting { deadline_ns: WAIT });
            assert_eq!(r.tick(k, at), Ok(None));
            port.next = Some((2 * EARLY, Ok(Some(REPLY))));
            let result = r.turn(k, &mut port, &mut pending);
            assert!(matches!(result, Ok(Turn::Final(p)) if p.message == REPLY));
            assert_eq!(port.sent, [(Attempt { key: k, number: 1 }, 0)]);
            assert_eq!(port.budgets, [WAIT, WAIT - at]);
            assert!(!pending.has_pending());
        }
    }
    assert!(invalid.is_empty(), "unexpected transitions {invalid:?}");
}

#[test]
fn no_retry_after_ambiguous_second_submission_or_read_failure() {
    for slot in Slot::ALL {
        let k = key(slot);
        for receipt in [
            Ok(Outcome::Unknown),
            Ok(Outcome::Rejected),
            Err(Error::Aborted),
        ] {
            let (mut r, mut port, mut pending) = start(k, FIRST);
            port.next = Some((EARLY, Ok(None)));
            assert!(matches!(
                r.turn(k, &mut port, &mut pending),
                Ok(Turn::Pending)
            ));
            let second = Attempt { key: k, number: 2 };
            assert_eq!(r.state(), RequestState::Sending(second));
            port.receipt = receipt;
            let turn = r.turn(k, &mut port, &mut pending);
            match receipt {
                Ok(Outcome::Rejected) => assert!(matches!(turn, Ok(Turn::Rejected))),
                Ok(Outcome::Unknown) => assert!(matches!(turn, Ok(Turn::Unknown))),
                Err(e) => assert!(matches!(turn, Err(f) if e == f)),
                _ => unreachable!(),
            }
            assert_eq!(
                port.sent,
                [(Attempt { key: k, number: 1 }, 0), (second, EARLY)]
            );
            let terminal = if receipt == Ok(Outcome::Rejected) {
                RequestState::Rejected
            } else {
                RequestState::Unknown
            };
            assert_eq!(r.state(), terminal);
            assert_eq!(
                r.delivery(second, 2 * EARLY, Outcome::Confirmed),
                Err(Error::Stale)
            );
            assert_eq!(r.tick(k, 2 * WAIT), Ok(None));
            assert_eq!(r.state(), terminal);
        }
        let (mut r, mut port, mut pending) = start(k, FIRST);
        port.next = Some((EARLY, Err(Error::Aborted)));
        assert!(matches!(
            r.turn(k, &mut port, &mut pending),
            Err(Error::Aborted)
        ));
        assert_eq!(r.state(), RequestState::Rejected);
        assert_eq!(r.tick(k, 2 * WAIT), Ok(None));
        assert_eq!(port.sent.len(), 1);
    }
}

#[test]
fn empty_packet_is_ignored_only_for_an_admitted_initial_read() {
    for slot in Slot::ALL {
        let k = key(slot);
        for kind in [
            RequestKind::Initial,
            RequestKind::Ordinary { timeout_ns: WAIT },
        ] {
            let mut r = Request::start(k, 0, kind, FIRST).unwrap();
            let mut q = Pending::default();
            let empty = || Arrived::new(String::new(), None);
            assert!(matches!(
                r.receive(k, 0, empty(), &mut q),
                Err(Error::WrongState)
            ));
            let first = Attempt { key: k, number: 1 };
            r.delivery(first, 0, Outcome::Confirmed).unwrap();
            let foreign = Key {
                serial: k.serial + 1,
                ..k
            };
            assert!(matches!(
                r.receive(foreign, EARLY, empty(), &mut q),
                Err(Error::Stale)
            ));
            let event = r.receive(k, EARLY, empty(), &mut q);
            if kind == RequestKind::Initial {
                assert!(matches!(
                    event,
                    Ok(a22x_ims_registration::RequestEvent::Ignored)
                ));
                assert_eq!(r.tick(k, EARLY - 1), Err(Error::Stale));
            } else {
                assert!(matches!(event, Err(Error::Protocol)));
            }
            assert!(matches!(
                r.receive(k, EARLY, Arrived::new("\0".into(), None), &mut q),
                Err(Error::Protocol)
            ));
            assert!(matches!(
                r.receive(k, WAIT, empty(), &mut q),
                Err(Error::Timeout)
            ));
            assert!(!q.has_pending());
        }
    }
}

#[test]
fn polling_without_a_completed_read_preserves_the_original_deadline() {
    for slot in Slot::ALL {
        let k = key(slot);
        let (mut r, mut port, mut queue) = start(k, FIRST);
        port.now = EARLY;
        assert_eq!(r.tick(k, port.now), Ok(None));
        assert!(port.budgets.is_empty());
        port.next = Some((2 * EARLY, Ok(Some(REPLY))));
        let result = r.turn(k, &mut port, &mut queue);
        assert!(matches!(result, Ok(Turn::Final(p)) if p.message == REPLY));
        assert_eq!(port.sent, [(Attempt { key: k, number: 1 }, 0)]);
        assert_eq!(port.budgets, [WAIT - EARLY]);
        assert!(!queue.has_pending());
    }
}

fn unpack(value: &str) -> String {
    assert!(value.is_ascii() && value.len().is_multiple_of(2));
    let bytes = (0..value.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&value[i..i + 2], 16).unwrap())
        .collect();
    String::from_utf8(bytes).unwrap()
}

// The sealed late trace represents socket.timeout. Proxy.recv raises
// TimeoutError on its explicit empty result. It never returned b"" there.
#[test]
#[ignore = "uses the two Ims.register/late rows of tests/roll25.py via A22X_ROLL25_CASES"]
fn direct_timeout_pairs_the_second_offer_and_wait_with_d18() {
    let source = std::env::var_os("A22X_ROLL25_CASES").unwrap();
    let rows = std::fs::read_to_string(source).unwrap();
    for slot in Slot::ALL {
        let prefix = format!("{}\tIms.register\tlate\t", slot.number());
        let mut selected = rows.lines().filter_map(|line| line.strip_prefix(&prefix));
        let (_, events) = selected.next().unwrap().split_once('\t').unwrap();
        assert!(selected.next().is_none());
        let trace: Vec<_> = events.split(',').map(unpack).collect();
        let first = trace[5].strip_prefix("send 1 0 ").unwrap();
        let k = key(slot);
        let (mut r, mut port, mut pending) = start(k, first);
        let mut sends = 0;
        for (index, event) in trace.iter().enumerate() {
            if let Some(sent) = event.strip_prefix("send 1 ") {
                let (at, projection) = sent.split_once(' ').unwrap();
                sends += 1;
                if sends == 2 {
                    assert_eq!(
                        r.state(),
                        RequestState::Sending(Attempt { key: k, number: 2 })
                    );
                    assert!(matches!(
                        r.turn(k, &mut port, &mut pending),
                        Ok(Turn::Pending)
                    ));
                }
                let (attempt, submitted) = port.sent[sends - 1];
                assert_eq!(attempt.key, k);
                assert_eq!(projection, first);
                let d18 = (at.parse::<u64>().unwrap(), sends);
                let rust = (submitted, usize::from(attempt.number));
                assert_eq!(d18, rust);
                if sends == 2 {
                    println!(
                        "PAIR\t{}\tIms.register\tlate\t{index:02}\toffer\t{d18:?}\t{rust:?}\tMATCH",
                        slot.number()
                    );
                }
            } else if let Some(read) = event.strip_prefix("read initial 1 ") {
                let mut fields = read.splitn(4, ' ');
                let [start, budget, end] =
                    std::array::from_fn(|_| fields.next().unwrap().parse::<u64>().unwrap());
                let message = fields.next().unwrap();
                assert_eq!(start, port.now);
                if message == "-" {
                    assert_eq!((sends, end), (1, EARLY));
                    assert_eq!(r.state(), RequestState::Waiting { deadline_ns: WAIT });
                    port.next = Some((end, Ok(None)));
                    assert!(matches!(
                        r.turn(k, &mut port, &mut pending),
                        Ok(Turn::Pending)
                    ));
                } else {
                    assert_eq!((sends, end), (2, 2 * EARLY));
                    assert!(sip::matches_response(first, message));
                    port.next = Some((end, Ok(Some(message))));
                    let result = r.turn(k, &mut port, &mut pending);
                    assert!(matches!(result, Ok(Turn::Final(p)) if p.message == message));
                }
                let left = port.budgets[sends - 1];
                assert_eq!(budget, left);
                if sends == 2 {
                    println!("PAIR\t{}\tIms.register\tlate\t{index:02}\tremaining_ns\t{budget}\t{left}\tMATCH",slot.number());
                }
            }
        }
        assert_eq!((sends, r.state()), (2, RequestState::Complete));
        assert_eq!(port.budgets, [WAIT, WAIT]);
        assert!(!pending.has_pending());
    }
}
