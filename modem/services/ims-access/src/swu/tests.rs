// SPDX-License-Identifier: GPL-2.0-or-later
use super::{
    inner,
    lab::{settings, unhex, Card, Gateway, Quirk, IMSI, LOCAL, PCSCF},
    wire, Basis, Disclosure, Distrust, End, Path, Versions, CALL_DEAD_NS, IDLE_NS, KEEPALIVE_NS,
    SECOND,
};
use crate::{
    lab::{Numbers, Registrar},
    Agent, Ask, Clock, Config, Kind, Net, Note, Opening, Socket,
};

use std::{io, net::Ipv6Addr, os::unix::net::UnixDatagram};

mod vectors;

struct Bench {
    path: Path,
    gateway: Gateway,
    card: Card,
    now: u64,
}

impl Bench {
    fn new(quirk: Quirk) -> Self {
        let gateway = Gateway::new(quirk);
        let link = gateway.link();
        let mut card = Card::new();
        card.auts = u8::from(quirk == Quirk::Resync);
        let mut settings = settings();
        settings.opaque = quirk == Quirk::OpaqueName;
        settings.proxies = (quirk == Quirk::OldProxy).then_some((16389, 16390));
        if let Quirk::Group(id @ ..14) = quirk {
            settings.groups = vec![id.into()];
        }
        settings.versions = match quirk {
            Quirk::Both | Quirk::OnlyV4 => Versions::Both,
            Quirk::AskV4 => Versions::Four,
            _ => Versions::Six,
        };
        Self {
            path: Path::new(settings, link, Box::new(Numbers(7)), SECOND),
            gateway,
            card,
            now: SECOND,
        }
    }
    fn step(&mut self) {
        self.path.poll(self.now, &mut self.card);
        self.gateway.poll();
        self.now += SECOND / 100;
    }
    fn run(&mut self) {
        for _ in 0..40 {
            self.step();
        }
    }
    fn up(quirk: Quirk) -> Self {
        let mut b = Self::new(quirk);
        b.run();
        assert!(
            b.path.assignment().is_some(),
            "{quirk:?} {:?}",
            b.path.ended()
        );
        b
    }
    /// Only timers. True once the path has ended.
    fn wait(&mut self, seconds: u64) -> bool {
        let end = self.now + seconds * SECOND;
        while self.now < end {
            self.path.poll(self.now, &mut self.card);
            self.gateway.wire.borrow_mut().out.clear();
            if self.path.ended().is_some() {
                return true;
            }
            self.now = self
                .path
                .deadline_ns()
                .unwrap_or(end)
                .clamp(self.now + 1, end);
        }
        false
    }
}

struct NoStreams;

impl Net for NoStreams {
    fn offer(&mut self, _: Ipv6Addr, _: Ipv6Addr) -> io::Result<Box<dyn Socket>> {
        panic!("the tunnel never uses another network")
    }
    fn esp(&mut self, _: Ipv6Addr, _: Ipv6Addr) -> io::Result<Box<dyn Socket>> {
        panic!("the tunnel never uses another network")
    }
    fn stream(&mut self, _: Ipv6Addr, _: Ipv6Addr, _: u16) -> io::Result<Box<dyn Opening>> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

fn ip(text: &str) -> Ipv6Addr {
    text.parse().unwrap()
}

#[test]
fn every_correct_gateway_gives_a_working_tunnel() {
    for quirk in [
        Quirk::None,
        Quirk::Cookie,
        Quirk::Old,
        Quirk::Group(2),
        Quirk::Group(16),
        Quirk::Xcbc,
        Quirk::Sha384,
        Quirk::Sha512,
        Quirk::Both,
        Quirk::OnlyV4,
        Quirk::AskV4,
        Quirk::OldProxy,
        Quirk::OpaqueName,
        Quirk::Fragments,
        Quirk::PlainIdentity,
        Quirk::Resync,
    ] {
        let mut b = Bench::up(quirk);
        let a = b.path.assignment().unwrap().clone();
        let standing = b.path.standing().unwrap();
        assert!(standing.heard_ns <= b.now && standing.duty_ns.unwrap() > b.now);
        let old = matches!(quirk, Quirk::OnlyV4 | Quirk::AskV4);
        let (own, proxy) = if old {
            ("::ffff:192.0.2.22", "::ffff:192.0.2.5")
        } else {
            (LOCAL, PCSCF)
        };
        assert_eq!((a.local, &a.pcscf[..]), (ip(own), &[ip(proxy)][..]));
        let expected: &[&str] = if quirk == Quirk::Resync {
            &["identity", "challenge", "challenge"]
        } else {
            &["identity", "challenge"]
        };
        assert_eq!(b.card.queries, expected);
        let mut net = b.path.net(Box::new(NoStreams)).unwrap();
        let mut esp = net.esp(a.local, a.pcscf[0]).unwrap();
        // One small packet and one which needs fragments, both ways.
        for size in [40, 3000] {
            let data: Vec<u8> = (0..size).map(|n| n as u8).collect();
            esp.send(&data).unwrap();
            b.step();
            let packets = std::mem::take(&mut b.gateway.inner);
            assert_eq!(packets.len(), if size > 1240 { 3 } else { 1 });
            assert!(packets.iter().all(|p| p.len() <= 1280));
            let mut reader = inner::Reader::default();
            let got = packets.iter().find_map(|p| reader.read(p, 1)).unwrap();
            assert_eq!((got.from, got.to, got.next), (a.local, a.pcscf[0], 50));
            assert_eq!(got.payload, data);
            for packet in inner::build((a.pcscf[0], a.local), 50, &data, 9)
                .iter()
                .rev()
            {
                b.gateway.inside(packet);
            }
            b.step();
            let mut buffer = [0; 4096];
            assert_eq!(esp.recv(&mut buffer).unwrap(), Some(size));
            assert_eq!(buffer[..size], data);
        }
    }
}

/// Everything here has to leave the line free for the cellular path.
#[test]
fn every_refusal_ends_the_attempt_without_a_tunnel() {
    for (quirk, end) in [
        (Quirk::WrongGroup, End::Group(1)),
        (Quirk::SameGroup, End::Agreement),
        (Quirk::NoProposal, End::Refused(14)),
        (Quirk::ForeignSuite, End::Agreement),
        (Quirk::NoCertificate, End::Certificate(Distrust::Missing)),
        (
            Quirk::ForeignCertificate,
            End::Certificate(Distrust::Issuer),
        ),
        (Quirk::WrongSignature, End::Certificate(Distrust::Signature)),
        (Quirk::WrongMac, End::Subscriber),
        (Quirk::EapFailure, End::Subscriber),
        (Quirk::EarlySuccess, End::Subscriber),
        (Quirk::WrongProof, End::Untrusted),
        (Quirk::NoProof, End::Untrusted),
        (Quirk::NotAllowed, End::Refused(9000)),
        (Quirk::ChildRefused, End::Refused(36)),
        (Quirk::NoAddress, End::Configuration),
        (Quirk::PrefixOnly, End::Configuration),
        (Quirk::NoPeer, End::Configuration),
        (Quirk::NarrowSelector, End::Configuration),
        (Quirk::WrongChildSuite, End::Agreement),
    ] {
        let mut b = Bench::new(quirk);
        b.run();
        assert_eq!(b.path.ended(), Some(end), "{quirk:?}");
        if quirk == Quirk::NotAllowed {
            // The journal says what came with the refusal.
            assert_eq!(b.path.seen(), "N(9000)");
        }
        assert!(b.path.assignment().is_none() && b.path.fds().is_empty());
        assert!(b.path.net(Box::new(NoStreams)).is_none());
        assert!(b.path.standing().is_none());
        assert_eq!(b.path.deadline_ns(), None);
        // No retry by itself, whatever happens later.
        let handled = b.gateway.handled;
        b.now += 100 * SECOND;
        b.run();
        assert_eq!((b.gateway.handled, b.path.ended()), (handled, Some(end)));
    }
}

#[test]
fn a_reachability_check_sends_one_exchange_and_no_identity() {
    for (quirk, end) in [
        (Quirk::None, End::Reachable),
        (Quirk::Cookie, End::Reachable),
        (Quirk::Old, End::Reachable),
        (Quirk::WrongGroup, End::Group(1)),
        (Quirk::Group(2), End::Group(2)),
        (Quirk::NoProposal, End::Refused(14)),
    ] {
        let mut gateway = Gateway::new(quirk);
        let entropy = Box::new(Numbers(5));
        let address = settings().gateway;
        let mut path = Path::reach(address, gateway.link(), entropy, SECOND).unwrap();
        let mut card = Card::new();
        for i in 0..10 {
            for (floated, bytes) in &gateway.wire.borrow().out {
                assert!(!floated && bytes[18] == wire::SA_INIT);
            }
            gateway.poll();
            path.poll(SECOND + i, &mut card);
        }
        assert_eq!(path.ended(), Some(end), "{quirk:?}");
        assert!(card.queries.is_empty() && path.assignment().is_none());
        assert_eq!(gateway.handled, 1 + u32::from(quirk == Quirk::Cookie));
    }
}

#[test]
fn a_card_name_needs_the_card_and_the_salt() {
    let card = super::card;
    let one = card(b"\x0f001010123456789\0", b"salt").unwrap();
    assert_eq!(card(b"\x0f001010123456789", b"salt"), Some(one));
    assert_ne!(card(b"\x0f001010123456788", b"salt"), Some(one));
    assert_ne!(card(b"\x0f001010123456789", b"tlas"), Some(one));
    assert_eq!(card(b"\x0f00101012345678x", b"salt"), None);
    assert_eq!(card(b"", b"salt"), None);
}

/// Neither the IMSI nor a SIM operation before the certificate is right.
#[test]
fn nobody_unproven_learns_who_calls() {
    for quirk in [
        Quirk::NoCertificate,
        Quirk::ForeignCertificate,
        Quirk::WrongSignature,
    ] {
        let mut b = Bench::new(quirk);
        b.run();
        assert!(matches!(b.path.ended(), Some(End::Certificate(_))));
        // IMSI is read to check the card, but AUTHENTICATE is not.
        assert_eq!(b.card.queries, ["identity"]);
        // SA_INIT and one IKE_AUTH, whose IDi the gateway has checked.
        assert_eq!((b.gateway.handled, b.gateway.named), (2, false));
    }
    // Right certificate, but for another name than the one which was asked.
    let mut b = Bench::new(Quirk::None);
    let mut other = settings();
    other.name = "epdg.epc.mnc002.mcc001.pub.3gppnetwork.org".into();
    b.path = Path::new(other, b.gateway.link(), Box::new(Numbers(7)), SECOND);
    b.run();
    assert_eq!(b.path.ended(), Some(End::Certificate(Distrust::Name)));
    assert_eq!(
        (&b.card.queries[..], b.gateway.named),
        (&["identity"][..], false)
    );
    // The default, and the explicit alternative with the same checks.
    assert!(!Bench::up(Quirk::None).gateway.named);
    for quirk in [Quirk::None, Quirk::WrongSignature] {
        let mut b = Bench::new(quirk);
        let mut known = settings();
        known.disclosure = Disclosure::AtOnce;
        b.path = Path::new(known, b.gateway.link(), Box::new(Numbers(7)), SECOND);
        b.run();
        assert!(b.gateway.named);
        assert_eq!(b.path.assignment().is_some(), quirk == Quirk::None);
        assert_eq!(b.card.queries.len(), 1 + usize::from(quirk == Quirk::None));
    }
}

#[test]
fn an_inspection_only_reads_the_certificate() {
    for (quirk, end) in [
        (Quirk::None, End::Certified),
        (Quirk::Fragments, End::Certified),
        (Quirk::NoCertificate, End::Certificate(Distrust::Missing)),
        (
            Quirk::ForeignCertificate,
            End::Certificate(Distrust::Issuer),
        ),
        (Quirk::NotAllowed, End::Refused(9000)),
    ] {
        let mut gateway = Gateway::new(quirk);
        let entropy = Box::new(Numbers(5));
        let mut asked = settings();
        asked.disclosure = Disclosure::AtOnce;
        let mut path = Path::inspect(asked, gateway.link(), entropy, SECOND).unwrap();
        let mut card = Card::new();
        for i in 0..10 {
            gateway.poll();
            path.poll(SECOND + i, &mut card);
        }
        assert_eq!(path.ended(), Some(end), "{quirk:?}");
        assert!(card.queries.is_empty() && !gateway.named);
        assert_eq!(gateway.handled, 2);
    }
}

/// One packet each way, on the child which each side prefers.
fn echo(b: &mut Bench, esp: &mut Box<dyn Socket>) {
    let (local, peer) = (ip(LOCAL), ip(PCSCF));
    let mut buffer = [0; 100];
    b.gateway.inner.clear();
    esp.send(&[8; 40]).unwrap();
    b.step();
    assert_eq!(b.gateway.inner.len(), 1);
    b.gateway
        .inside(&inner::build((peer, local), 50, &[9; 40], 1)[0]);
    b.step();
    assert_eq!(esp.recv(&mut buffer).unwrap(), Some(40));
    assert_eq!(buffer[..40], [9; 40]);
}

#[test]
fn the_epdg_can_replace_every_sa_at_any_time() {
    for quirk in [
        Quirk::None,
        Quirk::Old,
        Quirk::Group(2),
        Quirk::Group(16),
        Quirk::Xcbc,
        Quirk::Sha384,
        Quirk::Sha512,
        Quirk::Both,
        Quirk::OldProxy,
        Quirk::Fragments,
    ] {
        let mut b = Bench::up(quirk);
        let mut net = b.path.net(Box::new(NoStreams)).unwrap();
        let mut esp = net.esp(ip(LOCAL), ip(PCSCF)).unwrap();
        for round in 0..3 {
            b.gateway.renew(round != 1);
            // Its answer is on the way, so both children are still used.
            b.path.poll(b.now, &mut b.card);
            assert_eq!(b.path.children.len(), 2);
            esp.send(&[8; 40]).unwrap();
            b.run();
            assert_eq!(b.path.children.len(), 1);
            assert_eq!(b.gateway.children.len(), 1);
            echo(&mut b, &mut esp);
            b.gateway.rekey();
            b.run();
            echo(&mut b, &mut esp);
            assert_eq!(b.gateway.replaced, [round + 1, round + 1]);
        }
        // The new SA works in both directions, and its end is the end.
        b.path.close(b.now);
        b.run();
        assert_eq!(b.path.ended(), Some(End::Closed));
        assert_eq!(b.gateway.informed.last().unwrap().1, [1, 0, 0, 0]);
    }
    let mut b = Bench::up(Quirk::None);
    b.gateway.rekey();
    b.run();
    b.gateway.delete();
    b.run();
    assert_eq!(b.path.ended(), Some(End::Released));
}

/// Only timers, with a gateway which answers. Returns the passed time.
fn live(b: &mut Bench, done: impl Fn(&Bench) -> bool) -> u64 {
    let start = b.now;
    while !done(b) {
        assert_eq!(b.path.ended(), None);
        b.path.poll(b.now, &mut b.card);
        b.gateway.poll();
        b.path.poll(b.now, &mut b.card);
        b.now = b.path.deadline_ns().unwrap().max(b.now + 1);
        assert!(b.now - start < 100 * 3600 * SECOND);
    }
    b.run();
    b.now - start
}

#[test]
fn an_old_sa_is_replaced_before_the_epdg_drops_it() {
    const HOUR: u64 = 3600 * SECOND;
    let mut b = Bench::up(Quirk::None);
    let mut net = b.path.net(Box::new(NoStreams)).unwrap();
    let mut esp = net.esp(ip(LOCAL), ip(PCSCF)).unwrap();
    for round in 1..3 {
        let took = live(&mut b, |b| b.gateway.replaced[0] == 2 * round - 1);
        assert!((HOUR..=8 * HOUR + SECOND).contains(&took), "{took}");
        assert_eq!((b.path.children.len(), b.gateway.children.len()), (1, 1));
        echo(&mut b, &mut esp);
        live(&mut b, |b| b.gateway.replaced[1] == round);
        echo(&mut b, &mut esp);
        live(&mut b, |b| b.gateway.replaced[0] == 2 * round);
        echo(&mut b, &mut esp);
    }
    // The registration above it has not noticed anything.
    assert!(b.path.assignment().is_some());
    assert_eq!(b.card.queries, ["identity", "challenge"]);
}

#[test]
fn a_refused_replacement_keeps_what_works() {
    // Temporary: again within 30 seconds. Without a group: at once.
    for (kind, limit) in [(43, 31), (14, 1), (17, 1)] {
        let mut b = Bench::up(Quirk::None);
        b.gateway.refuse = Some(kind);
        live(&mut b, |b| b.gateway.refuse.is_none());
        let took = live(&mut b, |b| b.gateway.replaced[0] == 1);
        assert!(took <= limit * SECOND, "{kind} {took}");
    }
    // Refused for good: the old child stays, and no further attempt.
    let mut b = Bench::up(Quirk::None);
    let mut net = b.path.net(Box::new(NoStreams)).unwrap();
    let mut esp = net.esp(ip(LOCAL), ip(PCSCF)).unwrap();
    b.gateway.refuse = Some(35);
    live(&mut b, |b| b.gateway.refuse.is_none());
    live(&mut b, |b| b.gateway.replaced[1] == 1);
    assert_eq!(b.gateway.replaced[0], 0);
    echo(&mut b, &mut esp);
    // It does not know our child anymore.
    let mut b = Bench::up(Quirk::None);
    b.gateway.refuse = Some(44);
    for _ in 0..10_000 {
        b.path.poll(b.now, &mut b.card);
        b.gateway.poll();
        b.now = b.path.deadline_ns().unwrap_or(b.now).max(b.now + 1);
    }
    assert_eq!(b.path.ended(), Some(End::Released));
}

#[test]
fn two_replacements_at_once_end_in_one() {
    let mut b = Bench::up(Quirk::None);
    let mut net = b.path.net(Box::new(NoStreams)).unwrap();
    let mut esp = net.esp(ip(LOCAL), ip(PCSCF)).unwrap();
    // Run until our request is out, and let the gateway ask before it reads.
    loop {
        b.path.poll(b.now, &mut b.card);
        let create = |m: &(bool, Vec<u8>)| m.1.len() > 200 && m.1[4 + 18] == 36;
        if b.gateway.wire.borrow().out.iter().any(create) {
            break;
        }
        b.gateway.poll();
        b.now = b.path.deadline_ns().unwrap().max(b.now + 1);
    }
    b.gateway.renew(true);
    b.path.poll(b.now, &mut b.card);
    b.run();
    // Ours is complete, theirs got a temporary failure.
    let refused = |a: &(u32, Vec<u8>)| a.1 == [41, 0, 0, 0, 8, 0, 0, 0, 43];
    assert!(b.gateway.answers.iter().any(refused));
    assert_eq!(b.gateway.replaced, [1, 0]);
    assert_eq!((b.path.children.len(), b.gateway.children.len()), (1, 1));
    echo(&mut b, &mut esp);
}

#[test]
fn a_replacement_survives_lost_messages() {
    for lose in 0..4 {
        for ours in [false, true] {
            for ike in [false, true] {
                let mut b = Bench::up(Quirk::None);
                if ike {
                    b.gateway.rekey();
                } else {
                    b.gateway.renew(true);
                }
                let request = b.gateway.wire.borrow().back.clone();
                let mut count = 0;
                for i in 0..400 {
                    // The gateway of this test repeats its request by hand.
                    if i == 100 && b.gateway.replaced == [0, 0] {
                        b.gateway.wire.borrow_mut().back.extend(request.clone());
                    }
                    b.path.poll(b.now, &mut b.card);
                    let mut wire = b.gateway.wire.borrow_mut();
                    let queue = if ours { &mut wire.out } else { &mut wire.back };
                    if !queue.is_empty() {
                        if count == lose {
                            queue.pop_front();
                        }
                        count += 1;
                    }
                    drop(wire);
                    b.gateway.poll();
                    b.now += SECOND / 10;
                }
                assert_eq!(b.path.ended(), None, "{lose} {ours} {ike}");
                assert_eq!(b.gateway.replaced[usize::from(ike)], 1);
                let mut net = b.path.net(Box::new(NoStreams)).unwrap();
                let mut esp = net.esp(ip(LOCAL), ip(PCSCF)).unwrap();
                echo(&mut b, &mut esp);
            }
        }
    }
}

#[test]
fn an_unused_line_notices_a_dead_gateway_too() {
    let mut b = Bench::up(Quirk::None);
    let start = b.now;
    assert!(b.wait(2000));
    assert_eq!(b.path.ended(), Some(End::Silent));
    assert!((IDLE_NS..IDLE_NS + 17 * SECOND).contains(&(b.now - start)));
    // A living one is asked four times an hour.
    let mut b = Bench::up(Quirk::None);
    let start = b.now;
    while b.now - start < 3600 * SECOND {
        b.path.poll(b.now, &mut b.card);
        b.gateway.poll();
        b.path.poll(b.now, &mut b.card);
        b.now = b.path.deadline_ns().unwrap().max(b.now + 1);
    }
    assert_eq!(b.path.ended(), None);
    assert!(b.gateway.keepalives > 170);
}

#[test]
fn a_silent_gateway_or_sim_ends_in_bounded_time() {
    // No answer at all.
    let mut b = Bench::new(Quirk::None);
    let start = b.now;
    assert!(b.wait(60));
    assert_eq!(b.path.ended(), Some(End::Silent));
    assert!(b.now - start < 17 * SECOND);
    // The gateway disappears at every later step.
    for steps in 3..12 {
        let mut b = Bench::new(Quirk::None);
        for _ in 0..steps {
            b.step();
        }
        if b.path.assignment().is_some() {
            break;
        }
        b.gateway.wire.borrow_mut().back.clear();
        let start = b.now;
        assert!(b.wait(60), "{steps}");
        assert_eq!(b.path.ended(), Some(End::Silent));
        assert!(b.now - start < 31 * SECOND);
    }
    // The SIM never answers. The network is not told of any refusal.
    let mut b = Bench::new(Quirk::None);
    b.card.dead = true;
    b.run();
    let handled = b.gateway.handled;
    assert!(b.wait(20));
    b.gateway.poll();
    assert_eq!(b.path.ended(), Some(End::Subscriber));
    assert_eq!(b.gateway.handled, handled);
    // Another card in the slot, or a HOME which is not its own.
    let mut b = Bench::new(Quirk::None);
    b.card.imsi = "001020123456789";
    b.run();
    assert_eq!(b.path.ended(), Some(End::Subscriber));
    assert_eq!(b.gateway.handled, 0);
}

#[test]
fn lost_messages_are_repeated_and_answered_once() {
    for lose in 0..5 {
        for answers in [false, true] {
            let mut b = Bench::new(Quirk::None);
            let mut count = 0;
            for _ in 0..400 {
                b.path.poll(b.now, &mut b.card);
                if !answers && !b.gateway.wire.borrow().out.is_empty() {
                    if count == lose {
                        b.gateway.wire.borrow_mut().out.pop_front();
                    }
                    count += 1;
                }
                b.gateway.poll();
                if answers && !b.gateway.wire.borrow().back.is_empty() {
                    if count == lose {
                        b.gateway.wire.borrow_mut().back.clear();
                    }
                    count += 1;
                }
                b.now += SECOND / 100;
            }
            assert!(b.path.assignment().is_some(), "{lose} {answers}");
            assert_eq!(b.card.queries, ["identity", "challenge"]);
        }
    }
}

#[test]
fn forged_or_damaged_datagrams_change_nothing() {
    let mut b = Bench::new(Quirk::None);
    // Every answer is preceded by broken copies of itself.
    for _ in 0..40 {
        b.path.poll(b.now, &mut b.card);
        b.gateway.poll();
        let good: Vec<_> = b.gateway.wire.borrow_mut().back.drain(..).collect();
        for (floated, bytes) in good {
            if floated {
                let mut wire = b.gateway.wire.borrow_mut();
                for at in (0..bytes.len()).step_by(7) {
                    let mut bad = bytes.clone();
                    bad[at] ^= 0x10;
                    wire.back.push_back((true, bad));
                    wire.back.push_back((true, bytes[..at].to_vec()));
                }
                drop(wire);
                while !b.gateway.wire.borrow().back.is_empty() {
                    b.path.poll(b.now, &mut b.card);
                }
            }
            b.gateway.wire.borrow_mut().back.push_back((floated, bytes));
        }
        b.now += SECOND / 100;
    }
    assert!(b.path.assignment().is_some());
    // A replayed or foreign inner packet is lost, not delivered.
    let (local, peer) = (ip(LOCAL), ip(PCSCF));
    let mut net = b.path.net(Box::new(NoStreams)).unwrap();
    let mut esp = net.esp(local, peer).unwrap();
    let mut offer = net.offer(local, peer).unwrap();
    let mut buffer = [0; 4096];
    b.gateway
        .inside(&inner::build((peer, local), 50, &[1; 40], 1)[0]);
    let copy = b.gateway.wire.borrow().back[0].clone();
    b.gateway.wire.borrow_mut().back.push_back(copy);
    for (from, to, next) in [
        (ip("2001:db8:5::6"), local, 50),
        (peer, ip("2001:db8:1::a23"), 50),
        (peer, local, 6),
        (peer, local, 58),
        (peer, local, 17),
    ] {
        b.gateway
            .inside(&inner::build((from, to), next, &[2; 40], 1)[0]);
    }
    b.step();
    assert_eq!(esp.recv(&mut buffer).unwrap(), Some(40));
    assert_eq!(esp.recv(&mut buffer).unwrap(), None);
    assert_eq!(offer.recv(&mut buffer).unwrap(), None);
    assert_eq!(b.path.ended(), None);
}

#[test]
fn the_agent_sees_only_its_own_line() {
    let mut b = Bench::up(Quirk::None);
    let (local, peer) = (ip(LOCAL), ip(PCSCF));
    let mut net = b.path.net(Box::new(NoStreams)).unwrap();
    for (from, to) in [(peer, local), (local, local), (local, ip("2001:db8:5::6"))] {
        assert!(net.esp(from, to).is_err() && net.offer(from, to).is_err());
        assert!(net.stream(from, to, 5062).is_err());
    }
    let first = net.offer(local, peer).unwrap();
    assert!(net.offer(local, peer).is_err());
    drop(first);
    let mut again = net.offer(local, peer).unwrap();
    again.send(b"text").unwrap();
    b.step();
    let packet = &b.gateway.inner[0];
    assert_eq!(packet[40..46], [0x13, 0xc4, 0x13, 0xc4, 0, 12]);
    // The end of the path is the end of every descriptor which it gave out.
    b.path.network_lost();
    assert_eq!(b.path.ended(), Some(End::Network));
    assert!(again.send(b"text").is_err() && again.recv(&mut [0; 9]).is_err());
    assert!(net.esp(local, peer).is_err());
}

#[test]
fn an_idle_tunnel_keeps_its_mapping_and_notices_a_dead_gateway() {
    let mut b = Bench::up(Quirk::None);
    let before = b.gateway.handled;
    // Nothing but a keepalive every 20 seconds while nobody uses it.
    for _ in 0..10 {
        b.now = b.path.deadline_ns().unwrap();
        b.path.poll(b.now, &mut b.card);
        b.gateway.poll();
    }
    assert_eq!((b.gateway.keepalives, b.gateway.handled - before), (10, 10));
    assert!(b.path.deadline_ns().unwrap() - b.now == KEEPALIVE_NS);
    // Data without an answer asks the gateway, and an answer ends the worry.
    let mut net = b.path.net(Box::new(NoStreams)).unwrap();
    let mut esp = net.esp(ip(LOCAL), ip(PCSCF)).unwrap();
    esp.send(&[1; 40]).unwrap();
    b.step();
    b.now += 10 * SECOND;
    b.run();
    assert!(b.gateway.informed.is_empty() && b.path.ended().is_none());
    let start = b.now;
    esp.send(&[1; 40]).unwrap();
    assert!(b.wait(60));
    assert_eq!(b.path.ended(), Some(End::Silent));
    assert!(b.now - start < 27 * SECOND);
}

#[test]
fn both_sides_can_end_it() {
    let mut b = Bench::up(Quirk::None);
    b.path.close(b.now);
    assert!(b.path.assignment().is_none() && b.path.ended().is_none());
    b.step();
    b.step();
    assert_eq!(b.gateway.informed, [(wire::DELETE, vec![1, 0, 0, 0])]);
    assert_eq!(b.path.ended(), Some(End::Closed));
    // A lost answer costs 1.5 seconds.
    let mut b = Bench::up(Quirk::None);
    b.path.close(b.now);
    let start = b.now;
    assert!(b.wait(10) && b.now - start < 2 * SECOND);
    assert_eq!(b.path.ended(), Some(End::Closed));

    let mut b = Bench::up(Quirk::None);
    b.gateway.ask(37, 0, wire::Body::new());
    b.step();
    b.step();
    assert_eq!(b.gateway.answers, [(0, vec![0])]);
    // The same request again gets the same answer, a skipped one none.
    b.gateway.ask(37, 0, wire::Body::new());
    b.gateway.ask(37, 5, wire::Body::new());
    b.step();
    assert_eq!(b.gateway.answers.len(), 2);
    // One more child is refused, and so is a request without content.
    let mut more = wire::Body::new();
    more.put(wire::SA, &[&wire::offer(wire::ESP, &[1; 4], &[])])
        .put(wire::NONCE, &[&[2; 32]])
        .put(wire::TSI, &[&wire::EVERYTHING])
        .put(wire::TSR, &[&wire::EVERYTHING]);
    b.gateway.ask(36, 1, more);
    b.gateway.ask(36, 2, wire::Body::new());
    b.step();
    assert_eq!(b.gateway.answers[2], (1, vec![41, 0, 0, 0, 8, 0, 0, 0, 35]));
    assert_eq!(b.gateway.answers[3], (2, vec![41, 0, 0, 0, 8, 0, 0, 0, 7]));
    assert!(b.path.ended().is_none());
    let mut body = wire::Body::new();
    body.put(
        wire::DELETE,
        &[&[3, 4, 0, 1], &0x4444_5555u32.to_be_bytes()],
    );
    b.gateway.ask(37, 3, body);
    b.step();
    assert_eq!(b.path.ended(), Some(End::Released));

    let mut b = Bench::up(Quirk::None);
    let mut body = wire::Body::new();
    body.put(wire::DELETE, &[&[1, 0, 0, 0]]);
    b.gateway.ask(37, 0, body);
    b.step();
    assert_eq!(b.path.ended(), Some(End::Released));
}

#[test]
fn a_lost_uplink_ends_the_path_at_once_but_icmp_does_not() {
    for (kind, ends) in [
        (io::ErrorKind::ConnectionRefused, false),
        (io::ErrorKind::NetworkDown, true),
        (io::ErrorKind::NetworkUnreachable, true),
        (io::ErrorKind::NotFound, true),
    ] {
        let mut b = Bench::up(Quirk::None);
        b.gateway.wire.borrow_mut().error = Some(kind);
        b.step();
        assert_eq!(b.path.ended(), ends.then_some(End::Network));
    }
}

/// The unchanged SIP client registers and withdraws through the tunnel. Its
/// registrar only sees what leaves the ePDG.
#[test]
fn the_ims_agent_registers_through_the_tunnel() {
    let mut b = Bench::up(Quirk::None);
    let (local, peer) = (ip(LOCAL), ip(PCSCF));
    let (mut registrar, mut far) = Registrar::new(600_000);
    let mut offer = far.offer(peer, local).unwrap();
    let mut esp = far.esp(peer, local).unwrap();
    let config = Config {
        home: "00101".into(),
        domain: "ims.mnc001.mcc001.3gppnetwork.org".into(),
        policy: crate::sip::VoicePolicy::default(),
    };
    let net = b.path.net(Box::new(NoStreams)).unwrap();
    let mut agent = Agent::new(config, net, Box::new(Numbers(3)), b.now);
    agent.on_wlan([2, 0, 0, 0, 0, 1]);
    let mut sim = crate::lab::SimCard::new(IMSI);
    let mut notes = Vec::new();
    let mut begun = false;
    let (mut socket, mut statuses) = (None, Vec::new());
    let mut reader = inner::Reader::default();
    let mut buffer = vec![0; 65_536];
    for _ in 0..600 {
        let clock = Clock {
            boot_ns: b.now,
            mono_ns: b.now,
        };
        agent.poll(clock, Some(false), &mut sim);
        if agent.ready() && !begun {
            begun = true;
            let ask = Ask {
                kind: Kind::Initial,
                expires: 600_000,
                local,
                primary: peer,
                backup: None,
            };
            let first = agent.begin(&ask).unwrap().offer.unwrap().primary;
            socket = Some(attempt(&mut agent, first));
        }
        // The dispatcher: a released 401 has a new route, a 200 ends it.
        let heard = socket.as_ref().and_then(|s| s.recv(&mut buffer).ok());
        if let Some(n) = heard {
            let status = crate::sip::status(std::str::from_utf8(&buffer[..n]).unwrap());
            statuses.push(status);
            if status == 401 {
                let route = agent.protected(peer, 5061).unwrap().route;
                socket = Some(attempt(&mut agent, route));
            }
        }
        b.step();
        for packet in std::mem::take(&mut b.gateway.inner) {
            let Some(d) = reader.read(&packet, 1) else {
                continue;
            };
            assert_eq!((d.from, d.to), (local, peer));
            match d.next {
                17 => offer.send(&d.payload[8..]).unwrap(),
                50 => esp.send(&d.payload).unwrap(),
                _ => panic!(),
            }
        }
        registrar.poll();
        while let Ok(Some(n)) = offer.recv(&mut buffer) {
            let u = crate::esp::udp(peer, local, (5060, 5060), &buffer[..n]).unwrap();
            for p in inner::build((peer, local), 17, &u, 1) {
                b.gateway.inside(&p);
            }
        }
        while let Ok(Some(n)) = esp.recv(&mut buffer) {
            for p in inner::build((peer, local), 50, &buffer[..n], 2) {
                b.gateway.inside(&p);
            }
        }
        while let Some(note) = agent.note() {
            notes.push(note);
        }
    }
    assert_eq!(registrar.log, ["REGISTER 600000"], "{notes:?}");
    assert_eq!(statuses, [401, 200]);
    // The access is what the owner says, never a cell of the modem.
    assert!(notes.contains(&Note::Access(true)) && notes.contains(&Note::Registered(600_000)));
    assert_eq!(registrar.access, "IEEE-802.11;i-wlan-node-id=020000000001");
    assert_eq!(b.path.ended(), None);
}

fn attempt(agent: &mut Agent, route: u64) -> UnixDatagram {
    let record = agent.datagram(route, 1).unwrap();
    let socket = UnixDatagram::from(record.channel.unwrap());
    socket.set_nonblocking(true).unwrap();
    socket.send(&record.bytes).unwrap();
    socket
}

/// A short group is used only with an operator whose settings name it. An
/// answer which asks for one could come from anybody.
#[test]
fn a_gateway_gets_a_group_only_from_the_settings() {
    for (id, hellos) in [(14, 0), (15, 1), (16, 1), (5, 0), (2, 0)] {
        let b = Bench::up(Quirk::Group(id));
        assert_eq!((b.gateway.hellos, b.path.ended()), (hellos, None), "{id}");
    }
    for id in [2, 5] {
        let mut b = Bench::new(Quirk::Group(id));
        let link = b.gateway.link();
        b.path = Path::new(settings(), link, Box::new(Numbers(7)), SECOND);
        b.run();
        assert_eq!(b.path.ended(), Some(End::Group(id.into())));
        assert_eq!((b.gateway.hellos, b.gateway.named), (1, false));
    }
    for groups in [vec![], vec![1], vec![14, 19]] {
        let mut b = Bench::new(Quirk::None);
        let mut wrong = settings();
        wrong.groups = groups;
        b.path = Path::new(wrong, b.gateway.link(), Box::new(Numbers(7)), SECOND);
        b.run();
        assert!(b.path.ended().is_some() && b.gateway.handled == 0);
    }
}

/// Linux wrote these packets to a TUN interface with an MTU of 1280, for two
/// UDP datagrams: "hello", and 3000 octets of i % 251.
#[test]
fn an_ipv4_packet_is_the_one_of_the_kernel() {
    let ends = (ip("::ffff:192.0.2.22"), ip("::ffff:192.0.2.5"));
    let udp = |data: &[u8]| crate::esp::udp(ends.0, ends.1, (5060, 5060), data).unwrap();
    let small = udp(b"hello");
    let kernel = "4500002184de0000401171d2c0000216c000020513c413c4000d105e68656c6c6f";
    let mut kernel = unhex(kernel);
    assert_eq!(inner::build(ends, 17, &small, 0x84de)[..], [kernel.clone()]);
    let mut reader = inner::Reader::default();
    let d = reader.read(&kernel, 1).unwrap();
    assert_eq!(((d.from, d.to), d.next, d.payload), (ends, 17, small));
    for i in 0..20 {
        kernel[i] ^= 0x10;
        assert!(reader.read(&kernel, 1).is_none(), "{i}");
        kernel[i] ^= 0x10;
    }
    let large: Vec<u8> = (0..3000).map(|i| (i % 251) as u8).collect();
    let packets = inner::build(ends, 17, &udp(&large), 0x84df);
    let heads: Vec<_> = packets
        .iter()
        .map(|p| (p.len(), p[..40].to_vec()))
        .collect();
    let kernel = [
        (
            1276,
            "450004fc84df200040114cf6c0000216c000020513c413c40bc0be51000102030405060708090a0b",
        ),
        (
            1276,
            "450004fc84df209d40114c59c0000216c0000205f4f5f6f7f8f9fa000102030405060708090a0b0c",
        ),
        (
            516,
            "4500020484df013a40116eb4c0000216c0000205f5f6f7f8f9fa000102030405060708090a0b0c0d",
        ),
    ];
    assert_eq!(heads, kernel.map(|(size, head)| (size, unhex(head))));
    assert!(inner::build((ends.0, ip(PCSCF)), 17, &[0; 9], 1).is_empty());
}

/// The media gateway is no P-CSCF. Its packets have their own ports.
/// Two operators of one network can name the same proxy, and give the same
/// inner address. Nothing of either tunnel is known to the kernel or to the
/// other one.
#[test]
fn two_tunnels_to_the_same_proxy_stay_apart() {
    let mut lines = [Bench::up(Quirk::None), Bench::up(Quirk::None)];
    let (own, proxy) = (ip(LOCAL), ip(PCSCF));
    let mut open = Vec::new();
    for b in &mut lines {
        assert_eq!(b.path.assignment().unwrap().pcscf, [proxy]);
        let mut net = b.path.net(Box::new(NoStreams)).unwrap();
        let esp = net.esp(own, proxy).unwrap();
        open.push((esp, net.offer(own, proxy).unwrap()));
        b.gateway.inner.clear();
    }
    let mut buffer = [0; 100];
    for turn in [0, 1, 1, 0] {
        let data = [turn as u8 + 1; 40];
        open[turn].0.send(&data).unwrap();
        for b in &mut lines {
            b.step();
        }
        assert!(lines[1 - turn].gateway.inner.is_empty());
        let sent = std::mem::take(&mut lines[turn].gateway.inner);
        let mut reader = inner::Reader::default();
        assert_eq!(reader.read(&sent[0], 1).unwrap().payload, data);
        let back = inner::build((proxy, own), 50, &data, 1);
        lines[turn].gateway.inside(&back[0]);
        for b in &mut lines {
            b.step();
        }
        assert_eq!(open[1 - turn].0.recv(&mut buffer).unwrap(), None);
        assert_eq!(open[turn].0.recv(&mut buffer).unwrap(), Some(40));
        assert_eq!(buffer[..40], data);
    }
    // The end of one leaves the other one at work.
    lines[0].path.network_lost();
    assert!(open[0].0.send(b"late").is_err());
    let [_, b] = &mut lines;
    echo(b, &mut open[1].0);
}

#[test]
fn a_call_has_its_own_ports_inside_the_tunnel() {
    let mut b = Bench::up(Quirk::None);
    let (own, far) = (ip(LOCAL), ip("2001:db8:7::9"));
    let mut media = b.path.media(far, (20_000, 30_000)).unwrap();
    let mut reports = b.path.media(far, (20_001, 30_001)).unwrap();
    let kind = |r: io::Result<Box<dyn Socket>>| r.err().map(|e| e.kind());
    for (peer, ports, error) in [
        (far, (20_000, 30_002), io::ErrorKind::AddrInUse),
        (ip(PCSCF), (20_000, 5060), io::ErrorKind::AddrInUse),
        (far, (5060, 5060), io::ErrorKind::InvalidInput),
        (far, (20_002, 0), io::ErrorKind::InvalidInput),
        (own, (20_002, 9), io::ErrorKind::AddrNotAvailable),
        (
            ip("::ffff:192.0.2.5"),
            (20_002, 9),
            io::ErrorKind::AddrNotAvailable,
        ),
    ] {
        assert_eq!(
            kind(b.path.media(peer, ports)),
            Some(error),
            "{peer} {ports:?}"
        );
    }
    let mut buffer = [0; 100];
    media.send(b"speech").unwrap();
    reports.send(b"report").unwrap();
    b.step();
    let mut reader = inner::Reader::default();
    let mut sent = Vec::new();
    for packet in std::mem::take(&mut b.gateway.inner) {
        let d = reader.read(&packet, 1).unwrap();
        assert_eq!((d.from, d.to, d.next), (own, far, 17));
        sent.push(d.payload);
    }
    let udp = |from, to, ports, data: &[u8]| crate::esp::udp(from, to, ports, data).unwrap();
    assert!(sent.contains(&udp(own, far, (20_000, 30_000), b"speech")));
    assert!(sent.contains(&udp(own, far, (20_001, 30_001), b"report")));
    // Only the right pair of ports of the right address is heard.
    let other = ip("2001:db8:7::a");
    for (from, ports, data) in [
        (other, (30_000, 20_000), b"wrong 1"),
        (far, (30_001, 20_000), b"wrong 2"),
        (far, (30_000, 20_002), b"wrong 3"),
        (far, (30_000, 20_000), b"hearing"),
    ] {
        let u = udp(from, own, ports, data);
        b.gateway.inside(&inner::build((from, own), 17, &u, 1)[0]);
    }
    b.step();
    assert_eq!(media.recv(&mut buffer).unwrap(), Some(7));
    assert_eq!(&buffer[..7], b"hearing");
    assert_eq!(media.recv(&mut buffer).unwrap(), None);
    assert_eq!(reports.recv(&mut buffer).unwrap(), None);
    // The next call can have the same port, and none survives the path.
    drop(media);
    let mut media = b.path.media(far, (20_000, 30_004)).unwrap();
    b.path.network_lost();
    assert!(media.send(b"late").is_err());
    let late = kind(b.path.media(far, (20_006, 30_006)));
    assert_eq!(late, Some(io::ErrorKind::NotConnected));
}

/// RFC 5998. The certificate is not needed, but the proof at the end is.
#[test]
fn an_operator_without_certificates_still_has_to_prove_itself() {
    let run = |quirk, basis, disclosure| {
        let mut b = Bench::new(quirk);
        b.gateway.eap_only = basis == Basis::Eap;
        let mut asked = settings();
        (asked.basis, asked.disclosure) = (basis, disclosure);
        b.path = Path::new(asked, b.gateway.link(), Box::new(Numbers(7)), SECOND);
        b.run();
        b
    };
    let (eap, early) = (Basis::Eap, Disclosure::AtOnce);
    for (quirk, certified, answer) in [
        (Quirk::None, false, "IDr(2) EAP(1/23/1)"),
        (Quirk::Fragments, false, "IDr(2) EAP(1/23/1)"),
        (
            Quirk::ForeignCertificate,
            false,
            "IDr(2) CERT(4) AUTH(1) EAP(1/23/1) certificate-issuer",
        ),
        (Quirk::Cookie, true, "IDr(2) CERT(4) AUTH(1) EAP(1/23/1)"),
    ] {
        let b = run(quirk, eap, early);
        let assignment = b.path.assignment().map(|a| a.certified);
        assert_eq!((assignment, b.path.seen()), (Some(certified), answer));
    }
    for quirk in [Quirk::WrongProof, Quirk::NoProof] {
        let b = run(quirk, eap, early);
        assert_eq!(b.path.ended(), Some(End::Untrusted), "{quirk:?}");
        assert!(b.path.assignment().is_none());
    }
    let b = run(Quirk::WrongMac, eap, early);
    assert_eq!(b.path.ended(), Some(End::Subscriber));
    // The number does not go to somebody unproven without the user's word.
    let b = run(Quirk::None, eap, Disclosure::AfterCertificate);
    assert_eq!(b.path.ended(), Some(End::Subscriber));
    assert_eq!(b.gateway.handled, 0);
    // And without the operator's setting a missing certificate is the end.
    let b = run(Quirk::NoCertificate, Basis::Certificate, early);
    let missing = End::Certificate(Distrust::Missing);
    assert_eq!(b.path.ended(), Some(missing));
    assert_eq!(b.path.seen(), "IDr(2) AUTH(1) EAP(1/23/1)");
    assert_eq!(b.card.queries, ["identity"]);
    assert!(Bench::up(Quirk::None).path.assignment().unwrap().certified);
}

/// Nobody shall talk into a dead tunnel for half a minute. But a peer who is
/// only quiet, or an old idle path, is no dead one.
#[test]
fn a_call_ends_soon_after_its_tunnel_has_died() {
    let mut b = Bench::up(Quirk::None);
    let far = ip("2001:db8:7::9");
    // The path has rested, with keepalives only.
    while b.now < 800 * SECOND {
        b.now = b.path.deadline_ns().unwrap();
        b.path.poll(b.now, &mut b.card);
        b.gateway.poll();
    }
    let mut media = b.path.media(far, (1234, 30_000)).unwrap();
    let mut speak = |b: &mut Bench, seconds: u64, answers: bool| {
        let start = b.now;
        while b.now < start + seconds * SECOND && b.path.ended().is_none() {
            let _ = media.send(b"speech");
            b.now += SECOND / 50;
            b.path.poll(b.now, &mut b.card);
            if answers {
                b.gateway.poll();
            }
        }
        b.now - start
    };
    speak(&mut b, 60, true);
    assert_eq!(b.path.ended(), None);
    let took = speak(&mut b, 60, false);
    assert_eq!(b.path.ended(), Some(End::Silent));
    // The gateway has answered a question 3 seconds before at most.
    assert!(
        (9 * SECOND..=CALL_DEAD_NS + SECOND).contains(&took),
        "{took}"
    );
}
