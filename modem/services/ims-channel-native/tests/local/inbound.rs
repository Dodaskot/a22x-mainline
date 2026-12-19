//! No addresses are opened. Every descriptor is an unnamed Unix pair.
use super::*;
use a22x_ims_channel_native::{
    inbound::{Event, Note, Peer, Scope},
    registration::timing::Arrival,
};

const INPUT: u64 = 10;
const OUTPUT: u64 = 20;
const CLIENT: u16 = 5055;

struct Local {
    sim: Sim,
    native: Native,
    scope: Scope,
    server: u16,
    link: UnixDatagram,
    forward: UnixDatagram,
    ordinary: UnixDatagram,
}

fn scope(binding: Binding) -> Scope {
    Scope {
        key: Key {
            binding,
            serial: 901,
        },
        worker_epoch: WORKER,
        registration_epoch: 1,
        path: 2,
    }
}

fn pair() -> (UnixDatagram, UnixDatagram) {
    let (a, b) = UnixDatagram::pair().unwrap();
    b.set_nonblocking(true).unwrap();
    (a, b)
}

fn attach(link: UnixDatagram, forward: UnixDatagram) -> Event<'static> {
    Event::Attach {
        input_channel: INPUT,
        output_channel: OUTPUT,
        peer_port: CLIENT,
        link: link.into(),
        forward: forward.into(),
    }
}

fn offer() -> (Event<'static>, UnixStream) {
    let (socket, peer) = UnixStream::pair().unwrap();
    peer.set_nonblocking(true).unwrap();
    (
        Event::Connected {
            peer: Peer {
                address: session().primary(),
                port: CLIENT,
            },
            stream: socket.into(),
        },
        peer,
    )
}

impl Local {
    fn new(binding: Binding) -> Self {
        let (mut sim, mut native) = setup(binding);
        let ordinary = datagram(&mut native, 2);
        let server = sim.reg.profile(binding, 1, session(), sim.now).unwrap().ps;
        let scope = scope(binding);
        let (a, link) = pair();
        let (b, forward) = pair();
        native
            .inbound(&mut sim.reg, session(), sim.now, scope, attach(a, b))
            .unwrap();
        assert_eq!(native.poll_fds().count(), 1);
        Self {
            sim,
            native,
            scope,
            server,
            link,
            forward,
            ordinary,
        }
    }

    fn accept(&mut self, event: Event<'_>) -> Result<(), Error> {
        self.native.inbound(
            &mut self.sim.reg,
            session(),
            self.sim.now,
            self.scope,
            event,
        )
    }

    fn poll(&mut self) -> Result<Option<Incoming>, Error> {
        self.native.read(&mut self.sim.reg, session(), self.sim.now)
    }

    fn note(&mut self) -> Option<Note> {
        self.native.inbound_note(self.scope).unwrap()
    }

    fn observation(&self) -> [u8; 20] {
        // A synthetic local observation supplied to the existing parser.
        let mut item = [0; 20];
        item[..2].copy_from_slice(&CLIENT.to_be_bytes());
        item[2..4].copy_from_slice(&self.server.to_be_bytes());
        item[12] = 0x50;
        item[13] = 2;
        item
    }

    fn open(&mut self) {
        let item = self.observation();
        self.accept(Event::Receive {
            channel: INPUT + 1,
            data: &item,
            timing: None,
        })
        .unwrap();
        empty(&self.link);
        assert_eq!(self.note(), None);
        self.accept(Event::Receive {
            channel: INPUT,
            data: &item,
            timing: Some(Arrival {
                received_ns: 7,
                age_ns: 2,
            }),
        })
        .unwrap();
        let mut buffer = [0; 80];
        assert_eq!(self.link.recv(&mut buffer).unwrap(), 60);
        assert_eq!(buffer[40..60], item);
        empty(&self.link);
        assert_eq!(self.note(), Some(Note::Listening));
        assert_eq!(self.native.poll_fds().count(), 2);
    }

    fn stream(&mut self) -> UnixStream {
        let (next, peer) = offer();
        self.accept(next).unwrap();
        let interests = self
            .native
            .interests(&mut self.sim.reg, session(), self.sim.now)
            .unwrap();
        assert!(interests.buffered);
        assert_eq!(interests.fds.len(), 2);
        assert!(self.poll().unwrap().is_none());
        assert_eq!(self.note(), Some(Note::Connected));
        assert_eq!(self.native.poll_fds().count(), 3);
        peer
    }

    fn reply(&mut self, request: &str) -> Output {
        one(self.sim.step(Input::Packet {
            epoch: 1,
            text: request,
        }))
    }

    fn send(&mut self, output: &Output) -> Result<Input<'static>, Error> {
        self.native
            .send(&mut self.sim.reg, session(), self.sim.now, WORKER, output)
    }

    fn local_output(&self, port: u16) -> [u8; 60] {
        let mut item = [0; 60];
        item[0] = 0x60;
        item[5] = 20;
        item[6] = 6;
        item[8..24].copy_from_slice(&session().local().octets());
        item[24..40].copy_from_slice(&session().primary().octets());
        item[40..42].copy_from_slice(&self.server.to_be_bytes());
        item[42..44].copy_from_slice(&port.to_be_bytes());
        item[52] = 0x50;
        item
    }
}

#[test]
fn local_listener_fragments_batches_and_replies_on_the_exact_stream() {
    for owner in [A, B] {
        let mut f = Local::new(owner);
        f.open();
        let mut stream = f.stream();
        let a = options("TCP", 11);
        let b = options("TCP", 12);
        stream.write_all(&a.as_bytes()[..9]).unwrap();
        assert!(f.poll().unwrap().is_none());
        stream
            .write_all(format!("{}{b}", &a[9..]).as_bytes())
            .unwrap();
        assert_eq!(received(&mut f.sim, &mut f.native), a);
        assert!(f.native.buffered());
        let datagram = options("UDP", 13);
        f.ordinary.send(datagram.as_bytes()).unwrap();
        assert_eq!(received(&mut f.sim, &mut f.native), b);
        assert!(!f.native.buffered());
        assert_eq!(received(&mut f.sim, &mut f.native), datagram);
        assert_eq!(f.note(), Some(Note::Received("OPTIONS")));
        assert_eq!(f.note(), Some(Note::Received("OPTIONS")));
        let reply = f.reply(&a);
        let result = f.send(&reply).unwrap();
        delivery(&result, Outcome::Confirmed);
        assert!(f.sim.step(result).is_empty());
        assert_eq!(f.note(), Some(Note::Reply(200)));
        let mut data = [0; 1024];
        let n = stream.read(&mut data).unwrap();
        assert!(data[..n].starts_with(b"SIP/2.0 200 OK\r\n"));
        assert!(matches!(f.send(&reply), Err(Error::Stale)));
        assert_eq!(
            stream.read(&mut data).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
        drop(stream);
        assert!(f.poll().unwrap().is_none());
        assert_eq!(f.note(), Some(Note::Closed));
        let mut fresh = f.stream();
        let late = f.reply(&b);
        assert!(matches!(f.send(&late), Err(Error::Stale)));
        assert_eq!(
            fresh.read(&mut data).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
        empty(&f.ordinary);
        f.native.close_inbound(f.scope).unwrap();
        assert_eq!(f.note(), Some(Note::Closed));
        assert_eq!(fresh.read(&mut data).unwrap(), 0);
        assert_eq!(f.native.poll_fds().count(), 1);
        f.native.retire(2);
        assert_eq!(f.native.poll_fds().count(), 0);
    }
}

#[test]
fn one_sim_cannot_read_offer_or_close_the_other_sim() {
    assert_sim_isolation(A, B);
    assert_sim_isolation(B, A);
}

fn assert_sim_isolation(invite_owner: Binding, options_owner: Binding) {
    let mut both = [Local::new(invite_owner), Local::new(options_owner)];
    for f in &mut both {
        let s = f.scope;
        let other = if s.key.binding == A { B } else { A };
        for stale in [
            scope(other),
            scope(Binding {
                generation: 2,
                ..s.key.binding
            }),
            Scope { path: 1, ..s },
            Scope {
                registration_epoch: 9,
                ..s
            },
            Scope {
                worker_epoch: WORKER + 1,
                ..s
            },
            Scope {
                key: Key {
                    serial: 902,
                    ..s.key
                },
                ..s
            },
        ] {
            let (pending, _) = offer();
            assert_eq!(
                f.native.inbound(
                    &mut f.sim.reg,
                    session(),
                    f.sim.now + 90 * SECOND,
                    stale,
                    pending
                ),
                Err(Error::Stale)
            );
            assert_eq!(f.native.close_inbound(stale), Err(Error::Stale));
            assert_eq!(f.native.inbound_note(stale), Err(Error::Stale));
        }
        f.open();
    }
    let mut streams = [both[0].stream(), both[1].stream()];
    let a = sip_request("INVITE", "TCP", 21);
    let b = options("TCP", 22);
    streams[0].write_all(a.as_bytes()).unwrap();
    streams[1].write_all(b.as_bytes()).unwrap();
    let Some(Incoming::Application(item)) = both[1].poll().unwrap() else {
        panic!()
    };
    assert_eq!(item.message, b);
    assert!(item.timing.is_none());
    assert_eq!(both[1].note(), Some(Note::Received("OPTIONS")));
    both[1].native.retire(2);
    let Some(Incoming::Application(item)) = both[0].poll().unwrap() else {
        panic!()
    };
    assert_eq!(item.message, a);
    assert!(
        item.timing
            == Some(Arrival {
                received_ns: 7,
                age_ns: 2
            })
    );
    assert_eq!(both[0].note(), Some(Note::Received("INVITE")));
    assert_eq!(both[0].native.poll_fds().count(), 3);
    assert_eq!(both[1].native.poll_fds().count(), 0);
}

#[test]
fn invite_with_options_cseq_is_rejected_on_either_sim() {
    for owner in [A, B] {
        let mut f = Local::new(owner);
        f.open();
        let mut stream = f.stream();
        // The call identifier is 21, but the request sequence is 1.
        let malformed = options("TCP", 21).replacen("OPTIONS ", "INVITE ", 1);
        assert!(malformed.contains("\r\nCSeq: 1 OPTIONS\r\n"));
        stream.write_all(malformed.as_bytes()).unwrap();
        assert!(matches!(f.poll(), Err(Error::Protocol)));
        assert_eq!(f.note(), None);
        assert!(f.poll().unwrap().is_none());
    }
}

#[test]
fn owner_can_transfer_a_connected_input_to_the_existing_poll_cycle() {
    for owner in [A, B] {
        let mut f = Local::new(owner);
        let (source, peer) = pair();
        f.accept(Event::Input {
            channel: INPUT,
            socket: source.into(),
        })
        .unwrap();
        let (next, mut stream) = offer();
        f.accept(next).unwrap();
        let first = f
            .native
            .interests(&mut f.sim.reg, session(), f.sim.now)
            .unwrap();
        assert_eq!(first.fds.len(), 2);
        assert!(!first.buffered);
        let item = f.observation();
        assert_eq!(
            f.accept(Event::Receive {
                channel: INPUT,
                data: &item,
                timing: None
            }),
            Err(Error::InProgress)
        );
        empty(&f.link);
        peer.send(&item).unwrap();
        assert!(f.poll().unwrap().is_none());
        assert_eq!(f.note(), Some(Note::Listening));
        let mut record = [0; 80];
        assert_eq!(f.link.recv(&mut record).unwrap(), 60);
        assert_eq!(&record[40..60], &item);
        let second = f
            .native
            .interests(&mut f.sim.reg, session(), f.sim.now)
            .unwrap();
        assert!(second.buffered);
        assert_eq!(second.fds.len(), 3);
        assert!(f.poll().unwrap().is_none());
        assert_eq!(f.note(), Some(Note::Connected));
        assert_eq!(f.native.poll_fds().count(), 4);
        let request = options("TCP", 28);
        stream.write_all(request.as_bytes()).unwrap();
        assert_eq!(received(&mut f.sim, &mut f.native), request);
        assert!(f.poll().unwrap().is_none());
        empty(&f.link);
        empty(&f.ordinary);
        f.native.close_inbound(f.scope).unwrap();
        assert_eq!(f.native.poll_fds().count(), 1);
        assert_eq!(stream.read(&mut record).unwrap(), 0);
    }
}

#[test]
fn replacement_retires_offers_but_preserves_the_original_transaction() {
    for owner in [A, B] {
        let mut f = Local::new(owner);
        f.open();
        let mut stream = f.stream();
        let request = options("TCP", 29);
        stream.write_all(request.as_bytes()).unwrap();
        assert_eq!(received(&mut f.sim, &mut f.native), request);
        let (pending, mut unused) = offer();
        f.accept(pending).unwrap();
        let next = datagram(&mut f.native, 7);
        let send = f.sim.start(3, Kind::Refresh);
        let old = f.sim.confirm_send(&send);
        let sub = f.sim.handoff(old.path, 3, 7, 5071);
        let _ = one(f.sim.receive(sub.path, &response(200, 4, 80)));
        let fresh = f
            .native
            .interests(&mut f.sim.reg, session(), f.sim.now)
            .unwrap();
        assert!(!fresh.buffered);
        assert_eq!(unused.read(&mut [0]).unwrap(), 0);
        let (pending, _) = offer();
        assert_eq!(f.accept(pending), Err(Error::Stale));
        let reply = f.reply(&request);
        let result = f.send(&reply).unwrap();
        delivery(&result, Outcome::Confirmed);
        let mut data = [0; 1024];
        let n = stream.read(&mut data).unwrap();
        assert!(data[..n].starts_with(b"SIP/2.0 200 OK\r\n"));
        empty(&f.ordinary);
        empty(&next);
        let later = f
            .native
            .interests(&mut f.sim.reg, session(), f.sim.now + 32 * SECOND)
            .unwrap();
        assert_eq!(later.fds.len(), 1);
        assert_eq!(stream.read(&mut data).unwrap(), 0);
        assert_eq!(f.native.inbound_note(f.scope), Err(Error::Stale));
    }
}

#[test]
fn incomplete_reply_fences_the_actual_send_key_even_after_release() {
    for owner in [A, B] {
        let mut f = Local::new(owner);
        f.open();
        let mut stream = f.stream();
        let item = options("TCP", 27);
        stream.write_all(item.as_bytes()).unwrap();
        assert_eq!(received(&mut f.sim, &mut f.native), item);
        let reply = f.reply(&item);
        let Output::Send { key, .. } = &reply else {
            panic!()
        };
        assert_ne!(*key, f.scope.key);
        // The socket vanishes after authorization but before the only send.
        drop(stream);
        delivery(&f.send(&reply).unwrap(), Outcome::Unknown);
        assert_eq!(f.native.uncertain(), Some(*key));
        assert_eq!(f.note(), Some(Note::Received("OPTIONS")));
        assert_eq!(f.note(), Some(Note::TxError));
        assert_eq!(f.note(), Some(Note::Closed));
        f.native.close_inbound(f.scope).unwrap();
        assert_eq!(f.native.uncertain(), Some(*key));
        assert!(matches!(f.send(&reply), Err(Error::Aborted)));
        assert!(matches!(f.poll(), Err(Error::Aborted)));
        assert_eq!(f.native.poll_fds().count(), 0);
        empty(&f.ordinary);
    }
}

#[test]
fn close_before_first_packet_releases_a_pending_stream_and_blocks_replacement() {
    for owner in [A, B] {
        let mut f = Local::new(owner);
        let (next, mut stream) = offer();
        f.accept(next).unwrap();
        assert!(!f.native.buffered());
        f.native.close_inbound(f.scope).unwrap();
        assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        assert_eq!(f.native.poll_fds().count(), 1);
        let (next, _) = offer();
        assert_eq!(f.accept(next), Err(Error::Aborted));
        let (a, _) = pair();
        let (b, _) = pair();
        assert_eq!(f.accept(attach(a, b)), Err(Error::Stale));
        let (replacement, _peer) = UnixStream::pair().unwrap();
        assert_eq!(
            f.native.attach(super::stream(1), replacement.into()),
            Err(Error::Stale)
        );
        assert!(f.native.uncertain().is_none());
        empty(&f.ordinary);
    }
}

#[test]
fn only_the_matching_local_link_output_is_forwarded_and_unknown_is_fenced() {
    for owner in [A, B] {
        let mut f = Local::new(owner);
        f.open();
        f.link.send(&f.local_output(CLIENT + 1)).unwrap();
        let valid = f.local_output(CLIENT);
        f.link.send(&valid).unwrap();
        assert!(f.poll().unwrap().is_none());
        let mut output = [0; 80];
        let n = f.forward.recv(&mut output).unwrap();
        assert_eq!(&output[..n], &valid[40..]);
        empty(&f.forward);
        empty(&f.ordinary);
        drop(f.forward);
        f.link.send(&valid).unwrap();
        assert!(matches!(
            f.native.read(&mut f.sim.reg, session(), f.sim.now),
            Err(Error::Aborted)
        ));
        assert_eq!(f.native.uncertain(), Some(f.scope.key));
        assert_eq!(f.native.poll_fds().count(), 0);
        f.native.close_inbound(f.scope).unwrap();
        f.native.retire(2);
        assert_eq!(f.native.uncertain(), Some(f.scope.key));
        assert!(matches!(
            f.native.read(&mut f.sim.reg, session(), f.sim.now),
            Err(Error::Aborted)
        ));
        empty(&f.ordinary);
    }
}

#[test]
fn aliases_wrong_socket_type_and_foreign_stream_cannot_replace_the_reader() {
    for owner in [A, B] {
        let (mut sim, mut native) = setup(owner);
        let s = scope(owner);
        let (a, _peer) = pair();
        let alias = a.try_clone().unwrap();
        assert_eq!(
            native.inbound(&mut sim.reg, session(), sim.now, s, attach(a, alias)),
            Err(Error::Stale)
        );
        let (a, _peer) = pair();
        let (b, _other) = pair();
        native
            .attach(Route::datagram(2), a.try_clone().unwrap().into())
            .unwrap();
        assert_eq!(
            native.inbound(&mut sim.reg, session(), sim.now, s, attach(a, b)),
            Err(Error::Stale)
        );
        let mut f = Local::new(owner);
        f.open();
        let (bad, _) = pair();
        assert_eq!(
            f.accept(Event::Connected {
                peer: Peer {
                    address: session().primary(),
                    port: CLIENT
                },
                stream: bad.into(),
            }),
            Err(Error::InvalidArgs)
        );
        let (mut next, mut wrong) = offer();
        let Event::Connected { peer, .. } = &mut next else {
            unreachable!()
        };
        peer.port += 1;
        f.accept(next).unwrap();
        let (overfull, _) = offer();
        assert_eq!(f.accept(overfull), Err(Error::InProgress));
        assert!(f.poll().unwrap().is_none());
        assert_eq!(wrong.read(&mut [0]).unwrap(), 0);
        assert_eq!(f.note(), None);
        let mut active = f.stream();
        let (next, mut second) = offer();
        f.accept(next).unwrap();
        assert!(f.poll().unwrap().is_none());
        assert_eq!(second.read(&mut [0]).unwrap(), 0);
        let valid = options("TCP", 23);
        active.write_all(valid.as_bytes()).unwrap();
        assert_eq!(received(&mut f.sim, &mut f.native), valid);
        empty(&f.ordinary);
    }
}
