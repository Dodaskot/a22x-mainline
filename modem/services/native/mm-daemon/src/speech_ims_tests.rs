//! No bus connection or device. A verified private worker is opt-in.
use super::*;
use a22x_telephony::{
    backend::{Change, Direction, Reason},
    subscription::{Line, LineState, Slot},
};
use std::num::NonZeroU32;
use std::time::{Duration, Instant};

const LINES: [Binding; 2] = [
    Binding {
        slot: Slot::One,
        generation: 2,
    },
    Binding {
        slot: Slot::Two,
        generation: 3,
    },
];

fn lines(io: Option<Transport>) -> (Work, Backend) {
    let mut work = Work::new(io);
    let mut b = Backend::new(NonZeroU32::new(1).unwrap());
    for owner in LINES {
        b.update_line(Line {
            owner,
            state: LineState::Home,
        })
        .unwrap();
        work.voice.seed(owner, 0).unwrap();
        work.voice.registration(owner, true, false, false).unwrap();
        work.ussd.bind_at(owner, 0, clocks().unwrap()).unwrap();
    }
    b.drain().for_each(drop);
    (work, b)
}

fn incoming_properties(b: &Backend, id: Id, number: &str) {
    let object = b.object(id).unwrap();
    let (interface, fields) = crate::bus::mm_child(object);
    assert_eq!(interface, crate::bus::CALL);
    assert_eq!(fields["Direction"].0.as_i64(), Some(1));
    assert_eq!(
        fields["State"].0.as_i64(),
        Some(CallState::Incoming.mm().into())
    );
    assert_eq!(fields["Number"].0.as_str(), Some(number));
}

#[test]
fn other_lines_claimed_draft_does_not_open_a_second_cs_owner_or_a_timer() {
    use a22x_telephony::subscription::Selection;
    for [peer, owner] in [LINES, [LINES[1], LINES[0]]] {
        let (mut work, mut b) = lines(None);
        let draft = b
            .create_call(Selection::Explicit(peer.slot), "0".into())
            .unwrap();
        // An unclaimed draft yields to this ring instead.
        b.begin(draft, Action::Start, 1).unwrap();
        work.event(
            &mut b,
            Event {
                sec: None,
                owner,
                tag: 0,
                kind: 3,
                command: 0x0202,
                sequence: 1,
                stamp_ms: 0,
                data: vec![],
            },
        )
        .unwrap();
        assert!(work.voice.list(&b, owner).unwrap().is_empty());
        assert_eq!(work.voice.list(&b, peer).unwrap(), [draft]);
        assert_eq!(work.voice.deadline(), None);
        assert!(work.announce.is_empty());
        assert!(work.inventory.is_none());
        assert!(matches!(
            b.object(draft).unwrap().state,
            State::Call(CallState::Draft, _)
        ));
    }
}

#[test]
fn the_modems_own_incoming_code_and_a_damaged_list_keep_the_call() {
    for owner in LINES {
        // SM-A226B reports an incoming call as direction 2. Only 1 is MO.
        for direction in [0, 2] {
            let (mut work, mut b) = lines(None);
            let frame = |sequence, command, kind, data| Event {
                sec: None,
                owner,
                tag: 0,
                kind,
                command,
                sequence,
                stamp_ms: 0,
                data,
            };
            let row = |direction, state| {
                let mut row = vec![1, 0, 1, 0, direction, state, 0, 6, 0x11];
                row.extend(b"+00008");
                row
            };
            work.event(&mut b, frame(1, 0x0202, 3, vec![0, 1, 0, 0]))
                .unwrap();
            let id = work.voice.list(&b, owner).unwrap()[0];
            let mut short = row(direction, 5);
            short.pop();
            for (sequence, bad) in [(2, short), (3, row(3, 5)), (4, row(1, 5))] {
                work.event(&mut b, frame(sequence, 0x0206, 2, bad)).unwrap();
                assert_eq!(work.voice.list(&b, owner).unwrap(), [id]);
                incoming_properties(&b, id, "");
            }
            work.event(&mut b, frame(5, 0x0206, 2, row(direction, 5)))
                .unwrap();
            assert_eq!(work.voice.list(&b, owner).unwrap(), [id]);
            incoming_properties(&b, id, "+00008");
            work.event(&mut b, frame(6, 0x0205, 3, vec![0, 1, 0, 4, 0, 0x10]))
                .unwrap();
            assert!(matches!(
                b.object(id).unwrap().state,
                State::Call(CallState::Ended, _)
            ));
        }
    }
}

#[test]
fn cs_number_before_or_after_announcement_updates_the_same_mm_path_once() {
    for owner in LINES {
        for late in [false, true] {
            let (mut work, mut b) = lines(None);
            let frame = |sequence, command, kind, data| Event {
                sec: None,
                owner,
                tag: 0,
                kind,
                command,
                sequence,
                stamp_ms: 0,
                data,
            };
            work.event(&mut b, frame(1, 0x0202, 3, vec![])).unwrap();
            let id = work.voice.list(&b, owner).unwrap()[0];
            let path = crate::api::child(id, b.object(id).unwrap().state);
            incoming_properties(&b, id, "");
            assert!(matches!(b.drain().collect::<Vec<_>>().as_slice(),
                [Change::Added { id: added, owner: line, direction:Direction::Incoming,.. }] if *added == id && *line == owner));
            assert!(work.announce.is_empty());
            assert_eq!(work.inventory.as_ref().unwrap().binding, owner);
            if late {
                let at = work.voice.deadline_ns().unwrap();
                std::thread::sleep(Duration::from_nanos(at.saturating_sub(boottime().unwrap())));
                work.voice_timer(&mut b, boottime().unwrap()).unwrap();
                assert_eq!(std::mem::take(&mut work.announce), [id]);
                incoming_properties(&b, id, "");
            }
            let list = vec![1, 0, 0, 7, 0, 5, 0, 3, 0x10, b'4', b'5', b'6'];
            work.event(&mut b, frame(2, 0x0206, 2, list.clone()))
                .unwrap();
            incoming_properties(&b, id, "+456");
            assert_eq!(crate::api::child(id, b.object(id).unwrap().state), path);
            assert!(matches!(b.drain().collect::<Vec<_>>().as_slice(),
                [Change::Number { id: changed, owner: line }] if *changed == id && *line == owner));
            assert_eq!(
                std::mem::take(&mut work.announce),
                if late { vec![] } else { vec![id] }
            );
            work.event(&mut b, frame(3, 0x0206, 2, list)).unwrap();
            assert!(work.announce.is_empty() && b.drain().next().is_none());
            assert_eq!(work.voice.list(&b, owner).unwrap(), [id]);
            println!(
                "CS|{:?}|late={late}|one_path|one_number|one_announcement",
                owner.slot
            );
        }
    }
}

// The deployed CS policy grants no IMS group permission. Exercise the
// separately admitted worker input with the voice service's in-memory rig.
use crate::voice_fixture as group_fixture;

#[test]
fn calls1_without_caller_id_announces_each_new_mm_object_once() {
    let owner = LINES[1];
    let mut r = group_fixture::Rig::with_groups(owner, true, false);
    let draft = r.draft();
    let mut work = Work::new(None);
    work.voice = r.s;
    let mut b = r.b;
    b.update_line(Line {
        owner,
        state: LineState::Searching,
    })
    .unwrap();
    let mut history = vec![draft];
    for seq in [1, 4] {
        let now = seq * 1_000_000_000;
        let apply = |work: &mut Work, b: &mut Backend, time, event| {
            let u = work.voice.observe(b, owner, time, event).unwrap();
            work.voice_update(u).unwrap();
        };
        let ring = |n| {
            let f = voice::wire::Frame::new(n, &[2, 2, 3]).unwrap();
            calls::Event::Cs(voice::Event::Frame(f))
        };
        apply(&mut work, &mut b, now, ring(seq));
        let id = work.voice.current_call(&b, owner).unwrap().unwrap();
        assert!(!history.contains(&id));
        history.push(id);
        assert_eq!(work.voice.list(&b, owner).unwrap(), history);
        assert!(work.voice.list(&b, LINES[0]).unwrap().is_empty());
        apply(&mut work, &mut b, now + 1, ring(seq + 1));
        let at = now + 700_000_000;
        apply(&mut work, &mut b, at - 1, calls::Event::Tick);
        assert!(work.announce.is_empty());
        apply(&mut work, &mut b, at, calls::Event::Tick);
        assert_eq!(std::mem::take(&mut work.announce), [id]);
        incoming_properties(&b, id, "");
        apply(&mut work, &mut b, at + 1, calls::Event::Tick);
        let end = voice::wire::Frame::new(seq + 2, &[2, 5, 3, 0, 0, 7, 4]).unwrap();
        let event = calls::Event::Cs(voice::Event::Frame(end));
        apply(&mut work, &mut b, at + 2, event);
        assert_eq!(work.voice.current_call(&b, owner), Ok(None));
        assert!(b.object(id).unwrap().number.is_empty());
        assert!(work.announce.is_empty() && work.inventory.is_none());
    }
}

#[test]
fn anonymous_mt_tracks_the_current_group_object_across_leg_reuse() {
    use current_calls::needs_cs_cut;
    use group_fixture::{LegKey, LegState::*, Rig, A, B};
    const EPOCH: u64 = 79;
    for (owner, other) in [(LINES[0], LINES[1]), (LINES[1], LINES[0])] {
        let mut r = Rig::new(owner, true);
        r.epoch = Some(EPOCH);
        r.online();
        let draft = r.draft();
        r.b.drain().for_each(drop);
        let observe = |r: &mut Rig, event, expected| {
            let n = ims::Notice {
                binding: owner,
                serial: None,
                operation: None,
                kind: NoticeKind::Voice(event),
            };
            let target = match n.kind {
                NoticeKind::Voice(EventKind::Leg { .. } | EventKind::MultiDone) => {
                    r.s.group_target(owner, EPOCH, &n)
                }
                _ => r.s.incoming_target(owner, EPOCH, &n),
            };
            assert_eq!(target, Ok(expected));
            let mut u =
                r.s.observe_worker(&mut r.b, owner, r.now, EPOCH, expected, &n)
                    .unwrap();
            let added =
                r.s.take_worker_announcement(&r.b, owner, EPOCH, &mut u)
                    .unwrap();
            assert_eq!(
                r.s.take_worker_announcement(&r.b, owner, EPOCH, &mut u),
                Ok(None)
            );
            assert!(r.s.list(&r.b, other).unwrap().is_empty());
            added
        };
        let leg = |key, state| EventKind::Leg {
            key,
            state,
            detail: None,
        };
        let first = observe(&mut r, EventKind::Incoming(None), None).unwrap();
        incoming_properties(&r.b, first, "");
        assert_ne!(draft, first);
        assert_eq!(r.state(draft), CallState::Ended);
        assert_eq!(
            needs_cs_cut(&r.s, &r.b, owner, &Op::Start(draft), false),
            Err(Error::WrongState)
        );
        assert_eq!(observe(&mut r, EventKind::Active, Some(first)), None);
        assert_eq!(observe(&mut r, leg(A, Active), Some(first)), None);
        let second = observe(&mut r, leg(B, Waiting), None).unwrap();
        assert_eq!(r.state(second), CallState::Waiting);
        assert!(r.b.object(second).unwrap().number.is_empty());
        assert_eq!(r.s.current_call(&r.b, owner), Ok(Some(first)));
        assert_eq!(
            needs_cs_cut(&r.s, &r.b, owner, &Op::Answer(second), false),
            Ok(false)
        );
        assert_eq!(
            needs_cs_cut(&r.s, &r.b, owner, &Op::Answer(second), true),
            Err(Error::Unsupported)
        );
        r.b.drain().for_each(drop);
        assert_eq!(observe(&mut r, leg(B, Waiting), Some(second)), None);
        assert!(r.b.drain().next().is_none());
        assert_eq!(observe(&mut r, leg(A, Held), Some(first)), None);
        assert_eq!(r.s.current_call(&r.b, owner), Ok(Some(second)));
        assert_eq!(observe(&mut r, leg(B, Active), Some(second)), None);
        assert_eq!(observe(&mut r, leg(A, Ended), Some(first)), None);
        let key = LegKey {
            position: A.position,
            serial: B.serial + 1,
        };
        let third = observe(&mut r, leg(key, Waiting), None).unwrap();
        assert!(r.b.object(third).unwrap().number.is_empty());
        assert_eq!(
            r.s.list(&r.b, owner).unwrap(),
            [draft, first, second, third]
        );
        assert_eq!(r.s.current_call(&r.b, owner), Ok(Some(second)));
        let late = NoticeKind::Voice(leg(A, Ended));
        assert_eq!(r.worker(Some(first), late, None).err(), Some(Error::Stale));
        assert_eq!(r.state(third), CallState::Waiting);
        assert_eq!(observe(&mut r, leg(B, Held), Some(second)), None);
        assert_eq!(r.s.current_call(&r.b, owner), Ok(Some(third)));
        assert_eq!(observe(&mut r, leg(key, Ended), Some(third)), None);
        assert_eq!(r.s.current_call(&r.b, owner), Ok(Some(second)));
        assert_eq!(observe(&mut r, EventKind::MultiDone, Some(first)), None);
        assert_eq!(r.s.current_call(&r.b, owner), Ok(None));
        assert!(!r.s.owns_ims());
    }
}

// Reuse IMS dispatch's in-memory control templates and registration replies.
// No CP record or SIP datagram is emitted by the test.
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../../ims-dispatch/tests/support/mod.rs"]
mod synthetic;
use crate::transport::Configuration;
use calls::ims::{
    self,
    dispatch::{adapters, cp, Transmission},
};
use ims_adapter::{self as adapter, Route};
use ims_pump::{Consumers, Live};
use rt::{
    client, Config, Decision, Demand, EventKind as E, Input, NoticeKind as N, Observation, Output,
};
use std::collections::VecDeque;
use std::fs::{DirBuilder, File, Permissions};
use std::os::unix::{
    fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    net::UnixDatagram,
};
use std::path::PathBuf;

fn clock() -> u64 {
    rt::clock().unwrap().boot_ns
}

struct Sandbox(PathBuf);
impl Sandbox {
    fn new() -> Self {
        // A short relative address keeps both AF_UNIX endpoints private.
        let path = PathBuf::from(format!(".speech-test-{}-{}", std::process::id(), clock()));
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        DirBuilder::new()
            .mode(0o700)
            .create(path.join("worker"))
            .unwrap();
        Self(path)
    }
    fn transport(&self) -> (Transport, UnixDatagram) {
        let path = self.0.join("peer.sock");
        let peer = UnixDatagram::bind(&path).unwrap();
        std::fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        peer.set_nonblocking(true).unwrap();
        let uid = self.0.metadata().unwrap().uid();
        let io = Transport::attach(Configuration::Datagram(&self.0), uid, 1).unwrap();
        (io, peer)
    }
    fn config(&self) -> Config {
        let digest = std::env::var("A22X_TEST_DIGEST").unwrap();
        assert_eq!(digest.len(), 64);
        Config {
            worker: File::open(std::env::var_os("A22X_TEST_WORKER").unwrap()).unwrap(),
            marker_dir: File::open(self.0.join("worker")).unwrap(),
            wake: false,
            digest: std::array::from_fn(|i| {
                u8::from_str_radix(&digest[2 * i..2 * i + 2], 16).unwrap()
            }),
        }
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn cs_start_uses_one_bound_output_and_retains_its_marker_across_replacement() {
    for owner in LINES {
        for confirmed in [false, true] {
            let sandbox = Sandbox::new();
            let (io, peer) = sandbox.transport();
            let (mut work, mut b) = lines(Some(io));
            let cmd = |owner, action| Command { owner, action };
            let create = || Op::CreateCall("0008".into());
            assert!(matches!(
                work.perform(&mut b, cmd(owner, create()), false, true),
                Ok(Admission::Done(Response::Path(_)))
            ));
            let id = work.announce[0];
            let other = LINES.into_iter().find(|line| *line != owner).unwrap();
            assert_eq!(
                work.perform(&mut b, cmd(other, Op::Start(id)), true, true)
                    .err(),
                Some(Error::WrongState)
            );
            let Ok(Admission::Await(serial)) =
                work.perform(&mut b, cmd(owner, Op::Start(id)), confirmed, true)
            else {
                panic!()
            };
            let (attempt, ticket) = work.call.unwrap();
            assert_eq!(
                (attempt.owner, ticket.object(), ticket.owner()),
                (owner, id, owner)
            );
            assert!(attempt.matches_serial(serial));
            let path = sandbox.0.join(format!("pending.{:016x}", attempt.tag));
            let original = std::fs::read(&path).unwrap();
            let mut packet = [0; 64];
            let size = peer.recv(&mut packet).unwrap();
            assert_eq!(&packet[..8], b"A22TX001");
            assert_eq!(&packet[8..12], &[1, owner.slot.number(), 0, 0]);
            assert_eq!(&packet[12..20], &owner.generation.to_le_bytes());
            assert_eq!(&packet[20..28], &attempt.tag.to_le_bytes());
            assert_eq!(&packet[32..size], b"0008");
            assert_eq!(
                work.perform(&mut b, cmd(owner, Op::Start(id)), false, true)
                    .err(),
                Some(Error::InProgress)
            );
            if confirmed {
                work.event(
                    &mut b,
                    Event {
                        owner,
                        tag: attempt.tag,
                        kind: 1,
                        command: 0,
                        sec: None,
                        sequence: 0,
                        stamp_ms: 0,
                        data: Vec::new(),
                    },
                )
                .unwrap();
                assert!(matches!(
                    work.perform(&mut b, cmd(owner, Op::Start(id)), true, true),
                    Ok(Admission::Done(Response::Empty))
                ));
            }
            let replace = |old: Binding| Line {
                owner: Binding {
                    generation: old.generation + 1,
                    ..old
                },
                state: LineState::Home,
            };
            b.update_line(replace(other)).unwrap();
            work.check_outgoing_generation(&b).unwrap();
            work.io().unwrap().ready().unwrap();
            b.update_line(replace(owner)).unwrap();
            assert!(b.object(id).is_err());
            assert_eq!(
                work.perform(&mut b, cmd(replace(owner).owner, create()), false, true)
                    .err(),
                Some(Error::Aborted)
            );
            assert_eq!(work.io().unwrap().ready(), Err(Error::InProgress));
            assert_eq!(b.unresolved(), (!confirmed).then_some(ticket));
            assert_eq!(std::fs::read(path).unwrap(), original);
            assert_eq!(
                peer.recv(&mut packet).unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        }
    }
}

fn accept(invite: &str) -> String {
    use adapters::sip::header;
    let offer = invite.split_once("\r\n\r\n").unwrap().1;
    let peer = synthetic::PEER;
    let body = adapters::voice::answer_sdp(peer.parse().unwrap(), 10, offer).unwrap();
    format!("SIP/2.0 200 OK\r\nVia: {}\r\nFrom: {}\r\nTo: {};tag=remote\r\nCall-ID: {}\r\nCSeq: 1 INVITE\r\nContact: <sip:remote@[{peer}]:5081>\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{body}", header(invite,"Via"), header(invite,"From"), header(invite,"To"), header(invite,"Call-ID"), body.len())
}

fn incoming(method: &str) -> String {
    let (tag, content, body) = if method == "INVITE" {
        ("", "Content-Type: application/sdp\r\n",
         "v=0\r\no=- 100 1 IN IP6 2001:db8::8\r\ns=-\r\nc=IN IP6 2001:db8::8\r\nt=0 0\r\nm=audio 2304 RTP/AVP 96\r\na=rtpmap:96 AMR/8000\r\na=sendrecv\r\n")
    } else {
        (";tag=localtag", "", "")
    };
    format!("{method} sip:test@ims.invalid SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=z9hG4bK1\r\nFrom: <sip:456@example.invalid>;tag=peer\r\nTo: <sip:test@ims.invalid>{tag}\r\nContact: <sip:contact@example.invalid>\r\nCall-ID: mt@ims.invalid\r\nCSeq: 1 {method}\r\n{content}Content-Length: {}\r\n\r\n{body}",body.len())
}

struct Driver {
    owner: Binding,
    epoch: u64,
    work: Work,
    b: Backend,
    fake: synthetic::Fake,
    queue: VecDeque<adapter::Event>,
    issued: Vec<rt::Operation>,
    seq: u64,
    cseq: u32,
    online: bool,
    invites: usize,
    busy: bool,
    peer: UnixDatagram,
    dir: Sandbox,
}

impl Driver {
    fn start(owner: Binding) -> Self {
        let dir = Sandbox::new();
        let (io, peer) = dir.transport();
        let (mut work, b) = lines(Some(io));
        let demand = Demand {
            selected: true,
            switch_on: true,
            sim_ready: true,
            sim2_ready: true,
            ..Demand::default()
        };
        assert_eq!(work.ims.update(owner, demand), Ok(Decision::Start));
        let epoch = work.next_serial().unwrap();
        work.ims
            .attach(owner, epoch, dir.config(), |a| {
                assert_eq!(
                    (a.binding, a.kind, a.serial),
                    (owner, rt::Kind::Attach, epoch)
                );
                Ok(())
            })
            .unwrap();
        assert_eq!(work.ims.worker_epoch(owner), Some(epoch));
        let mut driver = Self {
            owner,
            epoch,
            work,
            b,
            fake: synthetic::Fake::new(owner),
            queue: VecDeque::new(),
            issued: vec![],
            seq: 1,
            cseq: 0,
            online: false,
            invites: 0,
            busy: false,
            peer,
            dir,
        };
        driver.until(|d| d.online && d.work.ims.readiness(owner).voice);
        driver
    }
    fn extend(&mut self, u: adapter::Update) {
        assert!(u.uncertain.is_empty());
        for v in u.completed {
            assert_eq!(v.worker_epoch, self.epoch);
            assert!(!matches!(
                v.result,
                adapter::ResultOf::Unknown | adapter::ResultOf::Failed(_)
            ));
        }
        self.queue.extend(u.events);
    }
    fn feed(&mut self, value: Input<'_>) {
        let u = self
            .work
            .ims
            .input(self.owner, value, &mut self.fake)
            .unwrap();
        self.extend(u)
    }
    fn execute(&mut self, e: adapter::Event) {
        let b = self.owner;
        let op = e.notice.operation.unwrap();
        assert!(!self.issued.contains(&op));
        self.issued.push(op);
        let n = self.work.ims.take_action(b, e).unwrap();
        match n.kind {
            N::Action(Output::Cp(intent)) => {
                let token = intent.token;
                assert_eq!(intent.binding, b);
                assert_eq!(
                    op,
                    rt::Operation::Cp {
                        key: ims::Key {
                            binding: b,
                            serial: token.serial
                        },
                        step: token.step
                    }
                );
                self.feed(Input::Cp(cp::Event::Sent {
                    token,
                    before_seq: self.seq,
                }));
                if matches!(intent.wait, cp::Wait::Verdict { .. }) {
                    self.seq += 1;
                    self.feed(Input::Cp(cp::Event::Record {
                        token,
                        line: &synthetic::record(&intent, self.seq, true),
                    }))
                }
            }
            N::Action(Output::Prepare {
                key,
                ticket,
                requested,
                ..
            }) => {
                let path = if ticket.kind == client::Kind::Initial {
                    1
                } else {
                    2
                };
                self.cseq += 1;
                self.feed(Input::Begin {
                    key,
                    paths: &[path],
                    metadata: &synthetic::metadata(self.cseq, requested),
                });
            }
            N::Action(Output::Protected { key, .. }) => {
                self.cseq += 1;
                self.feed(Input::Protected {
                    key,
                    path: 2,
                    metadata: &synthetic::metadata(self.cseq, 7200),
                });
            }
            N::Action(Output::Send {
                key, transmission, ..
            }) => {
                self.feed(Input::Delivery {
                    key,
                    outcome: Outcome::Confirmed,
                });
                match transmission {
                    Transmission::Registration {
                        ticket,
                        path,
                        attempt,
                    } => {
                        assert_eq!(attempt, 1);
                        let message = match (ticket.kind, path) {
                            (client::Kind::Initial, 1) => {
                                synthetic::register("SIP/2.0 401 Challenge", self.cseq, "")
                            }
                            (client::Kind::Initial, 2) => synthetic::final_packet(self.cseq, 600),
                            (client::Kind::Withdraw, 2) => synthetic::final_packet(self.cseq, 0),
                            _ => panic!("invalid registration"),
                        };
                        self.feed(synthetic::response(ticket, path, &message));
                    }
                    Transmission::Packet { epoch, text, .. } => {
                        if text.starts_with("INVITE ") {
                            self.invites += 1;
                            let response = if self.busy {
                                let ok = accept(&text);
                                let head = ok.split_once("Content-Type:").unwrap().0;
                                format!(
                                    "{}Content-Length: 0\r\n\r\n",
                                    head.replacen("200 OK", "486 Busy Here", 1)
                                )
                            } else {
                                accept(&text)
                            };
                            self.feed(Input::Packet {
                                epoch,
                                text: &response,
                            });
                        } else if text.starts_with("SIP/2.0 200 ")
                            && text.contains("CSeq: 1 INVITE")
                        {
                            self.feed(Input::Packet {
                                epoch,
                                text: &incoming("ACK"),
                            });
                        }
                    }
                }
            }
            _ => panic!("unexpected external action"),
        }
    }
    fn voice(&mut self, mut event: adapter::Event) {
        let owner = self.owner;
        let target = Live.voice_target(&self.work, &event).unwrap();
        assert_eq!(event.worker_epoch, self.epoch);
        assert_eq!(event.notice.binding, owner);
        if matches!(event.notice.kind, N::Voice(_)) {
            let before = self.markers();
            event.worker_epoch += 1;
            assert_eq!(
                self.work.ims_voice_event(&mut self.b, &event, target, true),
                Err(Error::Stale)
            );
            event.worker_epoch -= 1;
            if target.is_some() {
                assert_eq!(
                    self.work.ims_voice_event(&mut self.b, &event, None, true),
                    Err(Error::Stale)
                );
            }
            assert_eq!(self.markers(), before);
        }
        Live.voice_event(&mut self.work, &mut self.b, &event, target, true)
            .unwrap();
        if event.route == Route::Withdraw && owner.slot == Slot::One {
            Live.ussd_event(&mut self.work, &mut self.b, &event)
                .unwrap();
        }
        match event.notice.kind {
            N::Publish(E::Ready) => {
                let serial = self.work.next_serial().unwrap();
                let receipt = self
                    .work
                    .ims
                    .observe(
                        owner,
                        serial,
                        Observation::Network(client::Network {
                            lte: true,
                            session: Some(synthetic::session()),
                        }),
                        |a| {
                            assert_eq!(a.binding, owner);
                            Ok(())
                        },
                    )
                    .unwrap();
                assert_eq!(receipt.delivery, ims::Delivery::Written);
                let u = self.work.ims.local(owner, serial, receipt).unwrap();
                self.extend(u)
            }
            N::Publish(E::Registered) => self.online = true,
            N::Withdraw(_) => self.online = false,
            N::Voice(
                E::Ended(_)
                | E::Outgoing {
                    event: CallEvent::Ended(_),
                    ..
                },
            ) => {
                assert_eq!(self.markers(), Vec::<u64>::new());
                assert_eq!(
                    self.work.ims_voice_event(&mut self.b, &event, target, true),
                    Err(Error::Stale)
                );
            }
            _ => (),
        }
    }
    fn turn(&mut self) {
        if self.queue.is_empty() {
            let u = self.work.ims.step(&mut self.fake).unwrap();
            self.extend(u);
        }
        while let Some(e) = self.queue.pop_front() {
            match e.route {
                Route::Voice | Route::Withdraw => self.voice(e),
                Route::Execute => self.execute(e),
                Route::Ussi => {
                    assert_eq!(self.owner.slot, Slot::One);
                    Live.ussd_event(&mut self.work, &mut self.b, &e).unwrap();
                }
                Route::Owner => match e.notice.kind {
                    N::Failed { stage, error } => panic!("worker failed {stage:?} {error:?}"),
                    N::Receipt(r) => assert_eq!(r.delivery, ims::Delivery::Written),
                    N::Action(Output::ControlReceipt { report, .. }) => assert!(report.all_ok()),
                    N::Action(Output::InlineReceipt { outcome, .. }) => {
                        assert_eq!(outcome, Outcome::Confirmed)
                    }
                    _ => (),
                },
            }
        }
        if self.work.ims.readiness(self.owner).worker {
            worker_gate::Evidence::read(&self.work.ims, self.owner)
                .apply(&mut self.work.voice, self.owner, true)
                .unwrap();
            if self.owner.slot == Slot::One {
                Live.ussd_refresh(&mut self.work, &self.b, self.owner)
                    .unwrap();
            }
        }
    }
    fn until(&mut self, done: impl Fn(&Self) -> bool) {
        let limit = Instant::now() + Duration::from_secs(12);
        while !done(self) {
            assert!(Instant::now() < limit, "private worker did not progress");
            self.turn();
            std::thread::sleep(Duration::from_millis(3));
        }
    }
    fn close(&mut self) {
        self.work.ims.shutdown().unwrap();
        self.until(|d| d.work.ims.all_drained());
        assert!(self.work.ims.uncertain(self.owner.slot).is_none());
        self.no_cs();
    }
    fn no_cs(&self) {
        assert_eq!(
            self.peer.recv(&mut [0u8; 1]).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert!(self.work.call.is_none() && self.work.active.is_none());
    }
    fn markers(&self) -> Vec<u64> {
        let mut records = Vec::new();
        for file in self.dir.0.read_dir().unwrap() {
            let file = file.unwrap();
            if !file.file_name().as_encoded_bytes().starts_with(b"pending.") {
                continue;
            }
            let data = std::fs::read(file.path()).unwrap();
            assert_eq!(data.len(), crate::transport::MARKER_BYTES);
            assert_eq!(&data[0..6], b"MMIO02");
            assert_eq!(data[6], self.owner.slot.number());
            assert_eq!(data[8], crate::transport::OpKind::ImsVoice as u8);
            assert_eq!(&data[16..24], &self.owner.generation.to_le_bytes());
            records.push(u64::from_le_bytes(data[32..40].try_into().unwrap()));
        }
        records.sort();
        records
    }
    fn command(&mut self, action: Op) -> Result<Admission> {
        self.work.perform(
            &mut self.b,
            Command {
                owner: self.owner,
                action,
            },
            false,
            true,
        )
    }
    fn issue(&mut self, action: Op) -> u64 {
        assert!(self.work.completed.is_empty());
        let Admission::Await(serial) = self.command(action).unwrap() else {
            panic!("missing completion");
        };
        let replies = std::mem::take(&mut self.work.completed);
        assert_eq!(replies.len(), 1);
        let r = &replies[0];
        assert_eq!((r.owner, r.serial), (self.owner, serial));
        assert!(matches!(r.result, Ok(Response::Empty)));
        self.no_cs();
        serial
    }
    fn phase(&self, id: Id) -> CallState {
        self.work.voice.view(&self.b, self.owner, id).unwrap().state
    }
    fn added(&mut self, direction: Direction) -> Id {
        let ids = self.work.voice.list(&self.b, self.owner).unwrap();
        let id = *ids.last().unwrap();
        let added: Vec<_> = self
            .b
            .drain()
            .filter_map(|change| match change {
                Change::Added {
                    id,
                    owner,
                    direction,
                    ..
                } => Some((id, owner, direction)),
                _ => None,
            })
            .collect();
        assert_eq!(added, [(id, self.owner, direction)]);
        assert_eq!(std::mem::take(&mut self.work.announce), [id]);
        assert!(self.work.completed.is_empty());
        for line in LINES {
            if line != self.owner {
                assert!(self.work.voice.list(&self.b, line).unwrap().is_empty());
            }
        }
        id
    }
    fn draft(&mut self, number: &str) -> Id {
        let Admission::Done(Response::Path(path)) =
            self.command(Op::CreateCall(number.into())).unwrap()
        else {
            panic!("missing draft");
        };
        let id = self.added(Direction::Outgoing);
        assert_eq!(
            path,
            crate::api::child(id, self.b.object(id).unwrap().state)
        );
        assert_eq!(self.phase(id), CallState::Draft);
        id
    }
    fn incoming(&mut self) -> Id {
        let epoch = self.work.ims.registration_epoch(self.owner).unwrap();
        self.feed(Input::Packet {
            epoch,
            text: &incoming("INVITE"),
        });
        self.until(|d| !d.work.announce.is_empty());
        let id = self.added(Direction::Incoming);
        incoming_properties(&self.b, id, "456");
        id
    }
    fn released(&mut self) {
        self.until(|d| !d.work.ims_voice.holds(d.owner));
        assert!(self.markers().is_empty());
        assert!(self.work.completed.is_empty());
        assert!(self.work.announce.is_empty());
        self.no_cs();
        self.work.io().unwrap().ready().unwrap();
    }
}

#[test]
#[ignore = "requires an explicitly verified synthetic IMS worker and digest"]
fn ims_outgoing_guarded_until_terminal() {
    for owner in LINES {
        for mode in ["connected", "declined", "short"] {
            let mut d = Driver::start(owner);
            d.busy = mode == "declined";
            let id = d.draft(if mode == "short" {
                "+5555"
            } else {
                "+12025550123"
            });
            let dial = d.issue(Op::Start(id));
            assert_eq!(d.markers(), [dial]);
            assert_eq!(d.phase(id), CallState::Dialing);
            assert!(matches!(
                d.command(Op::Start(id)),
                Ok(Admission::Done(Response::Empty))
            ));
            assert_eq!(d.markers(), [dial]);
            if mode == "connected" {
                d.until(|d| d.phase(id) == CallState::Active);
                assert_eq!(d.markers(), [dial]);
                d.until(|d| d.work.voice.audio_rate(&d.b, id).is_some());
                let close = d.issue(Op::Hangup(id));
                assert_eq!(d.phase(id), CallState::Ended);
                assert_eq!(d.markers(), [dial, close]);
                assert!(matches!(
                    d.command(Op::Hangup(id)),
                    Ok(Admission::Done(Response::Empty))
                ));
                assert_eq!(
                    d.command(Op::CreateCall("+5555".into())).err(),
                    Some(Error::InProgress)
                );
                assert_eq!(d.markers(), [dial, close]);
            }
            d.released();
            assert_eq!(d.phase(id), CallState::Ended);
            assert_eq!(d.invites, usize::from(mode != "short"));
            let view = d.work.voice.view(&d.b, owner, id).unwrap();
            assert_eq!(
                view.reason,
                match mode {
                    "declined" => Reason::Declined,
                    "short" => Reason::Failed,
                    _ => Reason::Ended,
                }
            );
            d.close();
            println!("IMS|{:?}|out|{mode}|once|released|cs=0", owner.slot);
        }
    }
}

#[test]
#[ignore = "requires an explicitly verified synthetic IMS worker and digest"]
fn ims_incoming_draft_answer_delete_and_hangup() {
    for owner in LINES {
        for mode in ["reject", "connected", "supersede", "replace"] {
            let mut d = Driver::start(owner);
            let draft = (mode == "replace").then(|| d.draft("+12025550123"));
            let id = d.incoming();
            if let Some(old) = draft {
                assert_ne!(old, id);
                assert_eq!(d.phase(old), CallState::Ended);
                assert_eq!(
                    d.work.voice.view(&d.b, owner, old).unwrap().reason,
                    Reason::Failed
                );
                assert_eq!(d.command(Op::Start(old)).err(), Some(Error::WrongState));
            }
            assert!(d.markers().is_empty());
            let mut reservations = vec![];
            if mode != "reject" {
                reservations.push(d.issue(Op::Answer(id)));
                assert_eq!(d.phase(id), CallState::Incoming);
                assert_eq!(d.markers(), reservations);
                assert_eq!(d.command(Op::Answer(id)).err(), Some(Error::InProgress));
                if mode != "supersede" {
                    d.until(|d| d.phase(id) == CallState::Active);
                    assert_eq!(d.markers(), reservations);
                    d.until(|d| d.work.voice.audio_rate(&d.b, id).is_some());
                }
            }
            reservations.push(d.issue(if mode == "replace" {
                Op::DeleteCall(id)
            } else {
                Op::Hangup(id)
            }));
            assert_eq!(d.markers(), reservations);
            if mode == "replace" {
                assert!(d.b.object(id).is_err());
            } else {
                assert_eq!(d.phase(id), CallState::Ended);
            }
            d.released();
            assert_eq!(d.invites, 0);
            if mode != "replace" {
                assert!(matches!(
                    d.command(Op::DeleteCall(id)),
                    Ok(Admission::Done(Response::Empty))
                ));
                assert!(d.b.object(id).is_err());
            }
            d.close();
            println!("IMS|{:?}|in|{mode}|once|released|cs=0", owner.slot);
        }
    }
}

#[test]
#[ignore = "requires an explicitly verified synthetic IMS worker and digest"]
fn interrupted_ims_session_preserves_journal_and_blocks_a_new_write() {
    for owner in LINES {
        let mut d = Driver::start(owner);
        let id = d.incoming();
        let serial = d.issue(Op::Answer(id));
        d.until(|d| d.phase(id) == CallState::Active);
        assert_eq!(d.markers(), [serial]);
        let peer = LINES.into_iter().find(|line| *line != owner).unwrap();
        d.work.interrupt(&mut d.b, peer).unwrap();
        d.work.io().unwrap().ready().unwrap();
        assert_eq!(d.markers(), [serial]);
        d.work.interrupt(&mut d.b, owner).unwrap();
        assert_eq!(d.work.io().unwrap().ready(), Err(Error::InProgress));
        assert_eq!(d.command(Op::Hangup(id)).err(), Some(Error::InProgress));
        assert_eq!(d.markers(), [serial]);
        let next = Binding {
            generation: owner.generation + 10,
            ..owner
        };
        d.b.update_line(Line {
            owner: next,
            state: LineState::Home,
        })
        .unwrap();
        let cmd = Command {
            owner: next,
            action: Op::CreateCall("+5555".into()),
        };
        assert_eq!(
            d.work.perform(&mut d.b, cmd, false, true).err(),
            Some(Error::InProgress)
        );
        d.no_cs();
        assert_eq!(d.markers(), [serial]);
        println!("IMS|{:?}|withdraw|unsettled|blocked|cs=0", owner.slot);
    }
}
