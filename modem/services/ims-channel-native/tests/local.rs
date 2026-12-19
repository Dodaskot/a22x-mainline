//! All descriptors are unnamed local pairs. The real dispatcher, registrar,
//! route table, framing and syscall adapter run without a service or network.
#[allow(dead_code)]
#[path = "../../ims-registration/tests/common/mod.rs"]
mod common;
#[path = "local/inbound.rs"]
mod inbound_tests;
use a22x_ims_channel_native::*;
use common::{one, response, session, Sim, A, B};
use registration::dispatch::{
    client::{ResultOf, SECOND},
    Feedback,
};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixDatagram, UnixStream};
const WORKER: u64 = 11;

fn setup(owner: Binding) -> (Sim, Native) {
    let mut sim = Sim::new(owner);
    sim.grant(60);
    sim.confirm();
    (sim, Native::new(owner, WORKER, 1).unwrap())
}
fn datagram(native: &mut Native, id: u64) -> UnixDatagram {
    let (a, b) = UnixDatagram::pair().unwrap();
    native.attach(Route::datagram(id), a.into()).unwrap();
    b.set_nonblocking(true).unwrap();
    b
}
fn stream(epoch: u64) -> Route {
    Route {
        path: 2,
        stream: Some(epoch),
    }
}
fn attach_stream(native: &mut Native, epoch: u64) -> UnixStream {
    let (a, b) = UnixStream::pair().unwrap();
    native.attach(stream(epoch), a.into()).unwrap();
    b.set_nonblocking(true).unwrap();
    b
}
fn options(transport: &str, call: u8) -> String {
    sip_request("OPTIONS", transport, call)
}
fn sip_request(method: &str, transport: &str, call: u8) -> String {
    format!(
        "{method} sip:local@example.invalid SIP/2.0\r\n\
         Via: SIP/2.0/{transport} host.invalid;branch=z9hG4bK{call}\r\n\
         From: <sip:test@example.invalid>;tag=tag\r\nTo: <sip:local@example.invalid>\r\n\
         Call-ID: {call}@example.invalid\r\nCSeq: 1 {method}\r\nContent-Length: 0\r\n\r\n"
    )
}
fn packet(owner: Binding, serial: u64, answer: bool, text: String) -> Output {
    Output::Send {
        key: Key {
            binding: owner,
            serial,
        },
        deadline_ns: 5 * SECOND,
        source: Source::Idle,
        transmission: Transmission::Packet {
            epoch: 1,
            answer,
            text,
        },
    }
}
fn delivery(input: &Input<'_>, expected: Outcome) {
    assert!(matches!(input,Input::Delivery{outcome,..} if *outcome==expected));
}
fn empty(peer: &UnixDatagram) {
    assert_eq!(
        peer.recv(&mut [0; 8]).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
}
fn received(sim: &mut Sim, native: &mut Native) -> String {
    let Some(Incoming::Application(item)) = native.read(&mut sim.reg, session(), sim.now).unwrap()
    else {
        panic!("missing packet")
    };
    item.message
}

#[test]
fn real_dispatcher_packet_local_receipt_and_one_datagram_per_key() {
    for owner in [A, B] {
        let (mut sim, mut native) = setup(owner);
        let peer = datagram(&mut native, 2);
        assert!(native
            .read(&mut sim.reg, session(), sim.now)
            .unwrap()
            .is_none());
        let request = options("UDP", 1);
        peer.send(request.as_bytes()).unwrap();
        let text = received(&mut sim, &mut native);
        assert_eq!(text, request);
        let reply = one(sim.step(Input::Packet {
            epoch: 1,
            text: &text,
        }));
        let result = native
            .send(&mut sim.reg, session(), sim.now, WORKER, &reply)
            .unwrap();
        delivery(&result, Outcome::Confirmed);
        assert!(sim.step(result).is_empty());
        assert!(matches!(
            native.send(&mut sim.reg, session(), sim.now, WORKER, &reply),
            Err(Error::Stale)
        ));
        let mut bytes = [0; 1024];
        let n = peer.recv(&mut bytes).unwrap();
        assert!(bytes[..n].starts_with(b"SIP/2.0 200 OK\r\n"));
        empty(&peer);
    }
}

#[test]
fn fragmented_and_coalesced_stream_records_reply_only_on_the_original_generation() {
    for owner in [A, B] {
        let (mut sim, mut native) = setup(owner);
        let peer = datagram(&mut native, 2);
        let mut server = attach_stream(&mut native, 3);
        assert_eq!(native.poll_fds().count(), 2);
        let a = options("TCP", 2);
        let b = options("TCP", 3);
        server.write_all(&a.as_bytes()[..9]).unwrap();
        assert!(native
            .read(&mut sim.reg, session(), sim.now)
            .unwrap()
            .is_none());
        assert!(!native.buffered());
        server
            .write_all(format!("{}{b}", &a[9..]).as_bytes())
            .unwrap();
        assert_eq!(received(&mut sim, &mut native), a);
        assert!(native.buffered());
        assert_eq!(received(&mut sim, &mut native), b);
        assert!(!native.buffered());
        let reply = one(sim.step(Input::Packet { epoch: 1, text: &a }));
        let receipt = native
            .send(&mut sim.reg, session(), sim.now, WORKER, &reply)
            .unwrap();
        delivery(&receipt, Outcome::Confirmed);
        assert!(sim.step(receipt).is_empty());
        let mut bytes = [0; 1024];
        let n = server.read(&mut bytes).unwrap();
        assert!(bytes[..n].starts_with(b"SIP/2.0 200 OK\r\n"));
        let old = native.detach(stream(3)).unwrap();
        assert_eq!(native.attach(stream(3), old), Err(Error::Stale));
        let mut replacement = attach_stream(&mut native, 4);
        let late = one(sim.step(Input::Packet { epoch: 1, text: &b }));
        assert!(matches!(
            native.send(&mut sim.reg, session(), sim.now, WORKER, &late),
            Err(Error::Stale)
        ));
        empty(&peer);
        assert_eq!(
            replacement.read(&mut bytes).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
    }
}

#[test]
fn initial_submission_is_only_a_local_receipt_and_never_opens_application_input() {
    for owner in [A, B] {
        let mut sim = Sim::new(owner);
        let mut native = Native::new(owner, WORKER, 1).unwrap();
        let peer = datagram(&mut native, 1);
        let send = sim.start(1, Kind::Initial);
        let sub = sim.reg.submit(&send, sim.now).unwrap();
        let ticket = sub.ticket;
        // A prebuilt synthetic record. No public metadata is sent.
        let bytes = b"synthetic-authorized-record";
        let result = native
            .send_submission(&mut sim.reg, sim.now, WORKER, sub, bytes)
            .unwrap();
        delivery(&result, Outcome::Confirmed);
        assert!(sim.step(result).is_empty());
        assert_eq!(sim.reg.state(), ExchangeState::Watching(ticket));
        assert_eq!(sim.reg.epoch(), None);
        assert!(!sim.d.online());
        let mut buffer = [0; 64];
        let n = peer.recv(&mut buffer).unwrap();
        assert_eq!(&buffer[..n], bytes);
        empty(&peer);
        assert!(native
            .read_initial(&mut sim.reg, sim.now)
            .unwrap()
            .is_none());
        let other = options("UDP", 7);
        peer.send(other.as_bytes()).unwrap();
        assert!(matches!(
            native.read(&mut sim.reg, session(), sim.now),
            Err(Error::Stale)
        ));
        let before = native.read_initial(&mut sim.reg, sim.now).unwrap().unwrap();
        assert_eq!((before.ticket, before.packet.message), (ticket, other));
        peer.send(response(403, 1, 0).as_bytes()).unwrap();
        let item = native.read_initial(&mut sim.reg, sim.now).unwrap().unwrap();
        let feedback = one(sim.receive(item.source, &item.packet.message));
        assert!(matches!(
            feedback,
            Output::Observe {
                value: Feedback::Complete {
                    result: ResultOf::Refused,
                    ..
                },
                ..
            }
        ));
        assert_eq!(sim.reg.epoch(), None);
        assert!(matches!(
            native.read_initial(&mut sim.reg, sim.now),
            Err(Error::Stale)
        ));
    }
}

#[test]
fn refresh_response_returns_to_registration_without_consuming_the_active_packet() {
    for owner in [A, B] {
        let (mut sim, mut native) = setup(owner);
        let active = datagram(&mut native, 2);
        let next = datagram(&mut native, 7);
        let send = sim.start(3, Kind::Refresh);
        let old = sim.confirm_send(&send);
        let sub = sim.handoff(old.path, 3, 7, 5071);
        let ordinary = options("UDP", 4);
        next.send(ordinary.as_bytes()).unwrap();
        assert!(native
            .read(&mut sim.reg, session(), sim.now)
            .unwrap()
            .is_none());
        active.send(ordinary.as_bytes()).unwrap();
        next.send(response(200, 4, 80).as_bytes()).unwrap();
        assert_eq!(received(&mut sim, &mut native), ordinary);
        let Some(Incoming::Registration {
            ticket,
            source,
            packet,
        }) = native.read(&mut sim.reg, session(), sim.now).unwrap()
        else {
            panic!("not a registration response")
        };
        assert_eq!(ticket, sub.ticket);
        assert!(source == sub.path);
        let receipt = one(sim.receive(source, &packet.message));
        assert!(matches!(
            receipt,
            Output::Observe {
                value: Feedback::Complete {
                    result: ResultOf::Granted(_),
                    ..
                },
                ..
            }
        ));
        assert_eq!(native.poll_fds().count(), 2);
        let _ = native
            .read(&mut sim.reg, session(), sim.now + 32 * SECOND)
            .unwrap();
        assert_eq!(native.poll_fds().count(), 1);
    }
}

#[test]
fn short_stream_write_is_unknown_and_never_replayed_or_filled_in() {
    for owner in [A, B] {
        let (mut sim, mut native) = setup(owner);
        let (local, mut peer) = UnixStream::pair().unwrap();
        peer.set_nonblocking(true).unwrap();
        let size: libc::c_int = 4096;
        // SAFETY: only this synthetic endpoint is affected. The value points
        // to an initialized c_int and its exact length is supplied.
        assert_eq!(
            unsafe {
                libc::setsockopt(
                    local.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_SNDBUF,
                    (&size as *const libc::c_int).cast(),
                    std::mem::size_of_val(&size) as libc::socklen_t,
                )
            },
            0
        );
        native.attach(stream(9), local.into()).unwrap();
        let request = options("TCP", 5);
        peer.write_all(request.as_bytes()).unwrap();
        assert_eq!(received(&mut sim, &mut native), request);
        let mut reply = request
            .replacen(
                "OPTIONS sip:local@example.invalid SIP/2.0",
                "SIP/2.0 200 OK",
                1,
            )
            .replace("Content-Length: 0", "Content-Length: 60000");
        reply.push_str(&"X".repeat(60_000));
        let out = packet(owner, 42, true, reply.clone());
        let result = native
            .send(&mut sim.reg, session(), sim.now, WORKER, &out)
            .unwrap();
        delivery(&result, Outcome::Unknown);
        assert_eq!(
            native.uncertain(),
            Some(Key {
                binding: owner,
                serial: 42
            })
        );
        assert_eq!(native.poll_fds().count(), 0);
        let mut data = vec![0; reply.len()];
        let n = peer.read(&mut data).unwrap();
        assert!(n > 0 && n < reply.len());
        assert_eq!(&data[..n], &reply.as_bytes()[..n]);
        assert!(matches!(
            native.send(&mut sim.reg, session(), sim.now, WORKER, &out),
            Err(Error::Aborted)
        ));
        assert!(matches!(
            native.send(
                &mut sim.reg,
                session(),
                sim.now,
                WORKER,
                &packet(owner, 43, true, reply)
            ),
            Err(Error::Aborted)
        ));
        assert_eq!(
            peer.read(&mut data).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
    }
}

#[test]
fn stale_binding_worker_epoch_or_deadline_never_touches_a_peer() {
    for (owner, other) in [(A, B), (B, A)] {
        let (mut sim, mut native) = setup(owner);
        let peer = datagram(&mut native, 2);
        let text = options("UDP", 7);
        let foreign = packet(other, 21, false, text.clone());
        let old = packet(
            Binding {
                generation: 2,
                ..owner
            },
            21,
            false,
            text.clone(),
        );
        let local = packet(owner, 21, false, text.clone());
        for (request, worker) in [(&foreign, WORKER), (&old, WORKER), (&local, WORKER + 1)] {
            assert!(matches!(
                native.send(&mut sim.reg, session(), sim.now, worker, request),
                Err(Error::Stale)
            ));
        }
        let mut wrong = setup(other).0;
        peer.send(text.as_bytes()).unwrap();
        assert!(matches!(
            native.read(&mut wrong.reg, session(), wrong.now),
            Err(Error::Stale)
        ));
        assert_eq!(received(&mut sim, &mut native), text);
        assert!(matches!(
            native.send(&mut sim.reg, session(), 5 * SECOND, WORKER, &local),
            Err(Error::Timeout)
        ));
        assert!(matches!(
            native.send(&mut sim.reg, session(), sim.now, WORKER, &local),
            Err(Error::Stale)
        ));
        assert_eq!(native.uncertain(), None);
        empty(&peer);
    }
}

#[test]
fn one_reader_rejects_aliases_disconnected_sockets_and_wrong_types() {
    let mut native = Native::new(A, WORKER, 1).unwrap();
    let (a, _) = UnixDatagram::pair().unwrap();
    let alias = a.try_clone().unwrap();
    native.attach(Route::datagram(2), a.into()).unwrap();
    assert_eq!(
        native.attach(Route::datagram(3), alias.into()),
        Err(Error::Stale)
    );
    assert_eq!(
        native.attach(Route::datagram(3), UnixDatagram::unbound().unwrap().into()),
        Err(Error::InvalidArgs)
    );
    let (stream_fd, _peer) = UnixStream::pair().unwrap();
    assert_eq!(
        native.attach(Route::datagram(3), stream_fd.into()),
        Err(Error::InvalidArgs)
    );
    assert_eq!(native.poll_fds().count(), 1);
}

#[test]
fn invalid_stream_is_dropped_and_truncated_datagrams_are_never_returned() {
    let (mut sim, mut native) = setup(A);
    let peer = datagram(&mut native, 2);
    let mut server = attach_stream(&mut native, 6);
    let bad = options("TCP", 8).replace("Content-Length: 0", "Content-Length: 1\r\nl: 1");
    server.write_all(bad.as_bytes()).unwrap();
    assert!(matches!(
        native.read(&mut sim.reg, session(), sim.now),
        Err(Error::Protocol)
    ));
    assert_eq!(native.poll_fds().count(), 1);
    let mut large = options("UDP", 9);
    large.push_str(&"X".repeat(32768));
    peer.send(large.as_bytes()).unwrap();
    assert!(matches!(
        native.read(&mut sim.reg, session(), sim.now),
        Err(Error::Protocol)
    ));
    let next = options("UDP", 10);
    peer.send(next.as_bytes()).unwrap();
    assert_eq!(received(&mut sim, &mut native), next);
}

#[test]
fn refused_unentered_registration_and_uncertain_submission_are_distinct() {
    for owner in [A, B] {
        for case in ["absent", "late", "closed"] {
            let mut sim = Sim::new(owner);
            let mut native = Native::new(owner, WORKER, 1).unwrap();
            let peer = match case {
                "late" => Some(datagram(&mut native, 1)),
                "closed" => {
                    drop(datagram(&mut native, 1));
                    None
                }
                _ => None,
            };
            let send = sim.start(1, Kind::Initial);
            let sub = sim.reg.submit(&send, sim.now).unwrap();
            let key = sub.key;
            let now = if case == "late" {
                sub.deadline_ns
            } else {
                sim.now
            };
            let result = native
                .send_submission(&mut sim.reg, now, WORKER, sub, b"approved")
                .unwrap();
            if case == "absent" {
                delivery(&result, Outcome::Rejected);
                assert_eq!(native.uncertain(), None);
            } else {
                delivery(&result, Outcome::Unknown);
                assert_eq!(native.uncertain(), Some(key));
                assert_eq!(sim.reg.uncertain(), Some(key));
                assert!(sim.reg.stopped());
            }
            if let Some(peer) = peer {
                empty(&peer);
            }
            assert!(sim.reg.submit(&send, now).is_err());
        }
    }
}

#[test]
fn synchronous_packet_can_overtake_a_queued_packet_without_double_delivery() {
    for owner in [A, B] {
        let (mut sim, mut native) = setup(owner);
        let peer = datagram(&mut native, 2);
        let text = options("UDP", 4);
        let event = || Inline {
            key: Key {
                binding: owner,
                serial: 7,
            },
            epoch: 1,
            source: Source::Subscription,
            answer: false,
            packet: &text,
        };
        assert_eq!(
            native.inline(&mut sim.reg, session(), sim.now, WORKER, event()),
            Outcome::Confirmed
        );
        assert_eq!(
            native.inline(&mut sim.reg, session(), sim.now, WORKER, event()),
            Outcome::Rejected
        );
        let out = packet(owner, 6, false, options("UDP", 3));
        delivery(
            &native
                .send(&mut sim.reg, session(), sim.now, WORKER, &out)
                .unwrap(),
            Outcome::Confirmed,
        );
        let mut buffer = [0; 512];
        for expected in [text, options("UDP", 3)] {
            let n = peer.recv(&mut buffer).unwrap();
            assert_eq!(&buffer[..n], expected.as_bytes());
        }
        empty(&peer);
    }
}

#[test]
fn poll_snapshot_omits_spares_and_schedules_already_framed_data() {
    for owner in [A, B] {
        let mut sim = Sim::new(owner);
        let mut native = Native::new(owner, WORKER, 1).unwrap();
        let initial = datagram(&mut native, 1);
        let backup = datagram(&mut native, 20);
        let primary_fd = native.poll_fds().next().unwrap();
        let send = sim.start(1, Kind::Initial);
        assert!(native
            .interests(&mut sim.reg, session(), sim.now)
            .unwrap()
            .fds
            .is_empty());
        let sub = sim.reg.submit(&send, sim.now).unwrap();
        let input = native
            .send_submission(&mut sim.reg, sim.now, WORKER, sub, b"approved")
            .unwrap();
        assert!(sim.step(input).is_empty());
        backup.send(options("UDP", 8).as_bytes()).unwrap();
        let ready = native.interests(&mut sim.reg, session(), sim.now).unwrap();
        assert_eq!(ready.fds, [primary_fd]);
        assert!(!ready.buffered);
        assert!(native
            .read_initial(&mut sim.reg, sim.now)
            .unwrap()
            .is_none());
        initial.send(response(403, 1, 0).as_bytes()).unwrap();
        let item = native.read_initial(&mut sim.reg, sim.now).unwrap().unwrap();
        let _ = sim.receive(item.source, &item.packet.message);
        assert!(native
            .interests(&mut sim.reg, session(), sim.now)
            .unwrap()
            .fds
            .is_empty());

        let (mut sim, mut native) = setup(owner);
        let _active = datagram(&mut native, 2);
        let _spare = datagram(&mut native, 99);
        let mut peer = attach_stream(&mut native, 1);
        let text = options("TCP", 2);
        peer.write_all(text.repeat(2).as_bytes()).unwrap();
        assert_eq!(received(&mut sim, &mut native), text);
        let next = native.interests(&mut sim.reg, session(), sim.now).unwrap();
        assert!(next.buffered);
        assert_eq!(next.fds.len(), 2);
        assert_eq!(received(&mut sim, &mut native), text);
        assert!(
            !native
                .interests(&mut sim.reg, session(), sim.now)
                .unwrap()
                .buffered
        );
    }
}
