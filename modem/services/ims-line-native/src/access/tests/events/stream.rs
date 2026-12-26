// SPDX-License-Identifier: GPL-2.0-or-later
//! A memory-only, short-I/O transcript. Nothing opens a socket or device.
use super::*;
use crate::access::vici::{Interest, Port, Step};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{self, ErrorKind, Read, Write};
use std::rc::Rc;

struct State {
    chunk: usize,
    rx: VecDeque<u8>,
    tx: Vec<u8>,
    next_error: Option<ErrorKind>,
    closed: bool,
    calls: usize,
}

#[derive(Clone)]
struct Memory(Rc<RefCell<State>>);

impl State {
    fn size(&mut self, n: usize) -> io::Result<usize> {
        self.calls += 1;
        if let Some(err) = self.next_error.take() {
            return Err(err.into());
        }
        Ok(if self.closed { 0 } else { self.chunk.min(n) })
    }
}
impl Read for Memory {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let mut io = self.0.borrow_mut();
        let limit = io.size(bytes.len())?;
        if limit > 0 && io.rx.is_empty() {
            return Err(ErrorKind::WouldBlock.into());
        }
        let n = limit.min(io.rx.len());
        for v in &mut bytes[..n] {
            *v = io.rx.pop_front().unwrap();
        }
        Ok(n)
    }
}
impl Write for Memory {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut io = self.0.borrow_mut();
        let n = io.size(bytes.len())?;
        io.tx.extend(&bytes[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        panic!()
    }
}

fn start(t: &mut Turn<'_>, chunk: usize) -> (Ticket, Memory, Port<Memory>) {
    let k = connect(t, Slot::One);
    let stream = Memory(Rc::new(RefCell::new(State {
        chunk,
        rx: VecDeque::new(),
        tx: Vec::new(),
        next_error: None,
        closed: false,
        calls: 0,
    })));
    let port = Port::new(t, k, nz(SERVICE), stream.clone()).unwrap();
    (k, stream, port)
}

fn step(t: &mut Turn<'_>, m: &Memory, p: &mut Port<Memory>) -> Result<Step> {
    let before = m.0.borrow().calls;
    let r = p.advance(t, nz(SERVICE));
    assert!(m.0.borrow().calls <= before + 1);
    r
}
fn poll(t: &mut Turn<'_>, m: &Memory, p: &mut Port<Memory>) -> Result<Step> {
    for _ in 0..2048 {
        match step(t, m, p)? {
            Step::Progress => (),
            x => return Ok(x),
        }
    }
    panic!("memory fixture did not settle")
}
fn arm_port(t: &mut Turn<'_>, m: &Memory, p: &mut Port<Memory>) {
    for (i, name) in TYPES.iter().enumerate() {
        assert_eq!(p.interest(), Interest::Write);
        m.0.borrow_mut().next_error = Some(ErrorKind::WouldBlock);
        assert_eq!(step(t, m, p), Ok(Step::Wait));
        assert_eq!(step(t, m, p), Ok(Step::Progress));
        if p.interest() == Interest::Write {
            m.0.borrow_mut().next_error = Some(ErrorKind::Interrupted);
            assert_eq!(step(t, m, p), Ok(Step::Wait));
        }
        assert_eq!(poll(t, m, p), Ok(Step::Wait));
        assert_eq!(p.interest(), Interest::Read);
        assert_eq!(
            std::mem::take(&mut m.0.borrow_mut().tx),
            segment(&named(3, name))
        );
        m.0.borrow_mut().rx.extend(CONFIRM);
        let expected = if i == 4 {
            Update::Subscribed
        } else {
            Update::Confirmed
        };
        assert_eq!(poll(t, m, p), Ok(Step::Event(expected)));
    }
}

fn feed_pair(m: &Memory, p: &Port<Memory>) {
    let mut io = m.0.borrow_mut();
    io.rx
        .extend(Message::new(p.names(), "child-updown").bytes());
    io.rx.extend(Message::new(p.names(), "ike-updown").bytes());
}

#[test]
fn short_writes_and_fragmented_or_coalesced_events_preserve_order() {
    for size in [1, 2, 3, 4, 7, 63, 512, 1024] {
        let mut s = selector();
        let mut t = s.turn(10, frame()).unwrap();
        let (k, m, mut port) = start(&mut t, size);
        arm_port(&mut t, &m, &mut port);
        feed_pair(&m, &port);
        let tunnel = t.connected(config(k, 120), link(k)).unwrap();
        assert_eq!(
            poll(&mut t, &m, &mut port),
            Ok(Step::Event(Update::Partial))
        );
        assert_eq!(poll(&mut t, &m, &mut port), Ok(Step::Event(Update::Pair)));
        assert_eq!(
            port.corroborate(&mut t, &tunnel, assoc()),
            Err(Error::InProgress)
        );
        m.0.borrow_mut().next_error = Some(ErrorKind::Interrupted);
        assert_eq!(step(&mut t, &m, &mut port), Ok(Step::Wait));
        assert_eq!(
            port.corroborate(&mut t, &tunnel, assoc()),
            Err(Error::InProgress)
        );
        assert_eq!(poll(&mut t, &m, &mut port), Ok(Step::Wait));
        let mut t = s.turn(11, frame()).unwrap();
        assert_eq!(
            port.corroborate(&mut t, &tunnel, assoc()),
            Err(Error::InProgress)
        );
        assert_eq!(poll(&mut t, &m, &mut port), Ok(Step::Wait));
        port.corroborate(&mut t, &tunnel, assoc()).unwrap();
        assert_eq!(t.reserve(Slot::One, 50), Ok(Some(Work::Register(k))));
        t.attach(k, scope(k), &tunnel).unwrap();
        t.registered(k, scope(k), 99).unwrap();
        assert!(matches!(
            t.choice(Slot::One, Destination::Ordinary, Some(media(k))),
            Choice::Wifi { until_ns: 99, .. }
        ));
        assert!(m.0.borrow().tx.is_empty());
        m.0.borrow_mut().closed = true;
        assert_eq!(step(&mut t, &m, &mut port), Err(Error::Aborted));
        assert_eq!(port.interest(), Interest::Closed);
        assert_eq!(t.reserve(Slot::One, 60), Ok(Some(Work::Release(k))));
    }
}

#[test]
fn a_queued_down_event_prevents_confirmation_even_after_both_up_events() {
    for cut in [1, 3, 4, 7, 20] {
        let mut s = selector();
        let mut t = s.turn(10, frame()).unwrap();
        let (k, m, mut port) = start(&mut t, 3);
        arm_port(&mut t, &m, &mut port);
        feed_pair(&m, &port);
        let tunnel = t.connected(config(k, 120), link(k)).unwrap();
        let mut bye = Message::new(port.names(), "child-updown");
        bye.up = None;
        let bytes = bye.bytes();
        m.0.borrow_mut().rx.extend(&bytes[..cut]);
        assert_eq!(
            poll(&mut t, &m, &mut port),
            Ok(Step::Event(Update::Partial))
        );
        assert_eq!(poll(&mut t, &m, &mut port), Ok(Step::Event(Update::Pair)));
        assert_eq!(poll(&mut t, &m, &mut port), Ok(Step::Wait));
        assert_eq!(
            port.corroborate(&mut t, &tunnel, assoc()),
            Err(Error::InProgress)
        );
        assert_eq!(t.reserve(Slot::One, 40), Ok(None));
        m.0.borrow_mut().rx.extend(&bytes[cut..]);
        assert_eq!(
            poll(&mut t, &m, &mut port),
            Ok(Step::Event(Update::Retired))
        );
        assert_eq!(port.interest(), Interest::Closed);
        assert_eq!(
            port.corroborate(&mut t, &tunnel, assoc()),
            Err(Error::Stale)
        );
        assert_eq!(t.reserve(Slot::One, 40), Ok(Some(Work::Release(k))));
    }
}

#[test]
fn transport_loss_does_not_repeat_a_partial_request_or_consume_the_peer() {
    for failure in 0..7 {
        let mut s = selector();
        let mut t = s.turn(10, frame()).unwrap();
        let (k, m, mut port) = start(&mut t, 1);
        let (other, _watch) = established(&mut t, Slot::Two);
        assert_eq!(step(&mut t, &m, &mut port), Ok(Step::Progress));
        assert_eq!(m.0.borrow().tx.len(), 1);
        if failure >= 2 {
            assert_eq!(poll(&mut t, &m, &mut port), Ok(Step::Wait));
        }
        match failure {
            0 | 2 => m.0.borrow_mut().next_error = Some(ErrorKind::BrokenPipe),
            1 | 3 => m.0.borrow_mut().closed = true,
            4 => m.0.borrow_mut().rx.extend([0, 0, 0, 0]),
            5 => {
                m.0.borrow_mut()
                    .rx
                    .extend((512_u32 * 1024 + 1).to_be_bytes())
            }
            _ => {
                m.0.borrow_mut().rx.extend([0, 0, 0, 8, 7]);
                assert_eq!(poll(&mut t, &m, &mut port), Ok(Step::Wait));
                m.0.borrow_mut().closed = true;
            }
        }
        let sent = m.0.borrow().tx.len();
        assert!(poll(&mut t, &m, &mut port).is_err());
        assert_eq!(port.interest(), Interest::Closed);
        let count = m.0.borrow().calls;
        assert!(step(&mut t, &m, &mut port).is_err());
        assert_eq!(m.0.borrow().calls, count);
        assert_eq!(m.0.borrow().tx.len(), sent);
        assert_eq!(t.reserve(Slot::One, 40), Ok(Some(Work::Release(k))));
        assert!(
            matches!(t.choice(Slot::Two,Destination::Ordinary,Some(media(other))),
                         Choice::Wifi{ticket,..} if ticket==other)
        );
    }
}

#[test]
fn wrong_daemon_or_expired_attempt_is_rejected_before_io() {
    for stale_clock in [false, true] {
        let mut s = selector();
        let mut t = s.turn(10, frame()).unwrap();
        let (k, m, mut port) = start(&mut t, 32);
        let mut t = s.turn(if stale_clock { 30 } else { 11 }, frame()).unwrap();
        let current = if stale_clock {
            nz(SERVICE)
        } else {
            nz(SERVICE + 1)
        };
        assert_eq!(port.advance(&mut t, current), Err(Error::Stale));
        assert_eq!(m.0.borrow().calls, 0);
        assert_eq!(t.reserve(Slot::One, 50), Ok(Some(Work::Release(k))));
    }
}

#[test]
fn same_timestamp_is_not_a_new_event_drain() {
    let mut s = selector();
    let mut t = s.turn(10, frame()).unwrap();
    let (k, m, mut port) = start(&mut t, 32);
    arm_port(&mut t, &m, &mut port);
    feed_pair(&m, &port);
    let tunnel = t.connected(config(k, 120), link(k)).unwrap();
    assert_eq!(
        poll(&mut t, &m, &mut port),
        Ok(Step::Event(Update::Partial))
    );
    assert_eq!(poll(&mut t, &m, &mut port), Ok(Step::Event(Update::Pair)));
    assert_eq!(poll(&mut t, &m, &mut port), Ok(Step::Wait));
    let mut t = s.turn(10, frame()).unwrap();
    assert_eq!(
        port.corroborate(&mut t, &tunnel, assoc()),
        Err(Error::InProgress)
    );
    assert_eq!(poll(&mut t, &m, &mut port), Ok(Step::Wait));
    port.corroborate(&mut t, &tunnel, assoc()).unwrap();
    // Registration reservation and attachment are separate owner actions.
    let mut t = s.turn(11, frame()).unwrap();
    assert_eq!(t.reserve(Slot::One, 50), Ok(None));
    assert_eq!(poll(&mut t, &m, &mut port), Ok(Step::Wait));
    assert_eq!(t.reserve(Slot::One, 50), Ok(Some(Work::Register(k))));
    let mut t = s.turn(12, frame()).unwrap();
    assert!(matches!(
        t.attach(k, scope(k), &tunnel),
        Err(Error::InProgress)
    ));
    assert_eq!(poll(&mut t, &m, &mut port), Ok(Step::Wait));
    t.attach(k, scope(k), &tunnel).unwrap();
    // The SIP owner can report success in a later turn than attachment.
    let mut t = s.turn(12, frame()).unwrap();
    assert_eq!(t.registered(k, scope(k), 99), Err(Error::InProgress));
    assert_eq!(poll(&mut t, &m, &mut port), Ok(Step::Wait));
    assert!(t.choice(Slot::One, Destination::Ordinary, Some(media(k))) == Choice::Hold);
    t.registered(k, scope(k), 99).unwrap();
    // A new call on an established line also needs a current empty queue.
    let mut t = s.turn(13, frame()).unwrap();
    assert!(t.choice(Slot::One, Destination::Ordinary, Some(media(k))) == Choice::Hold);
    assert_eq!(poll(&mut t, &m, &mut port), Ok(Step::Wait));
    assert!(matches!(
        t.choice(Slot::One, Destination::Ordinary, Some(media(k))),
        Choice::Wifi { .. }
    ));
    let bye = Message::new(port.names(), "ike-update").bytes();
    m.0.borrow_mut().rx.extend(&bye[..3]);
    assert_eq!(poll(&mut t, &m, &mut port), Ok(Step::Wait));
    assert!(t.choice(Slot::One, Destination::Ordinary, Some(media(k))) == Choice::Hold);
    m.0.borrow_mut().rx.extend(&bye[3..]);
    assert_eq!(
        poll(&mut t, &m, &mut port),
        Ok(Step::Event(Update::Retired))
    );
    assert_eq!(t.reserve(Slot::One, 50), Ok(Some(Work::Release(k))));
}
