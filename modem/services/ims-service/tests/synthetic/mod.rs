//! Two independent synthetic owners sharing only an event loop. Reuse the
//! dispatcher's own reserved-address, non-routable test templates.
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../../ims-dispatch/tests/support/mod.rs"]
mod fixture;
use a22x_ims_service::*;
use client::{Kind, Network, SECOND};
use dispatch::{adapters, cp, group, mo, mt, multi, reg_event, ussi, Source, Transmission};
use fixture::*;
use std::collections::VecDeque;
use std::fs::{DirBuilder, File};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub fn boot() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: local initialized writable timespec, checked return value.
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) },
        0
    );
    ts.tv_sec as u64 * SECOND + ts.tv_nsec as u64
}
struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
            ".private-{}-{}",
            std::process::id(),
            boot()
        ));
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
    fn config(&self) -> client::Config {
        client::Config {
            worker: File::open(std::env::var_os("A22X_TEST_WORKER").unwrap()).unwrap(),
            marker_dir: File::open(&self.0).unwrap(),
            wake: false,
        }
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap()
    }
}
fn accepted_invite(invite: &str) -> String {
    use adapters::sip::header;
    let offer = invite.split_once("\r\n\r\n").unwrap().1;
    let body = adapters::voice::answer_sdp(PEER.parse().unwrap(), 10, offer).unwrap();
    format!("SIP/2.0 200 OK\r\nVia: {}\r\nFrom: {}\r\nTo: {};tag=remote\r\nCall-ID: {}\r\nCSeq: 1 INVITE\r\nContact: <sip:remote@[{PEER}]:5081>\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{body}",header(invite,"Via"),header(invite,"From"),header(invite,"To"),header(invite,"Call-ID"),body.len())
}
fn mt_packet(method: &str) -> String {
    let sdp = if method == "INVITE" {
        "v=0\r\no=- 100 1 IN IP6 2001:db8::8\r\ns=-\r\nc=IN IP6 2001:db8::8\r\nt=0 0\r\nm=audio 2304 RTP/AVP 96\r\na=rtpmap:96 AMR/8000\r\na=sendrecv\r\n"
    } else {
        ""
    };
    let content = if sdp.is_empty() {
        ""
    } else {
        "Content-Type: application/sdp\r\n"
    };
    format!("{method} sip:test@ims.invalid SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=z9hG4bK1\r\nFrom: <sip:456@example.invalid>;tag=peer\r\nTo: <sip:test@ims.invalid>\r\nContact: <sip:contact@example.invalid>\r\nCall-ID: mt@ims.invalid\r\nCSeq: 1 {method}\r\n{content}Content-Length: {}\r\n\r\n{sdp}",sdp.len())
}

struct PortsTable([Fake; 2]);
impl PortsTable {
    fn get(&mut self, owner: Binding) -> &mut Fake {
        &mut self.0[owner.slot as usize]
    }
}
impl Ports for PortsTable {
    fn endpoint(&self, b: Binding, epoch: u64) -> Option<reg_event::Endpoint<'_>> {
        self.0[b.slot as usize].endpoint(b, epoch)
    }
    fn registration(&self, b: Binding, epoch: u64) -> Option<ussi::Registration<'_>> {
        self.0[b.slot as usize].registration(b, epoch)
    }
    fn entropy(&mut self, b: Binding, dest: &mut [u8]) -> Result<(), Error> {
        self.get(b).entropy(b, dest)
    }
    fn ussi_policy(&mut self, b: Binding, epoch: u64) -> Option<(u64, ussi::wire::Mode)> {
        self.get(b).ussi_policy(b, epoch)
    }
    fn inline(&mut self, key: Key, source: Source, answer: bool, packet: &str) -> Outcome {
        self.get(key.binding).inline(key, source, answer, packet)
    }
    fn outgoing(
        &mut self,
        b: Binding,
        e: u64,
        d: u64,
        n: &str,
        m: bool,
    ) -> Result<mo::Config, Error> {
        self.get(b).outgoing(b, e, d, n, m)
    }
    fn incoming(
        &mut self,
        b: Binding,
        e: u64,
        d: u64,
        i: String,
        m: bool,
    ) -> Result<mt::Config, Error> {
        self.get(b).incoming(b, e, d, i, m)
    }
    fn group_config(&mut self, b: Binding, e: u64, d: u64, s: u64) -> Result<group::Config, Error> {
        self.get(b).group_config(b, e, d, s)
    }
    fn group(&mut self, b: Binding, e: u64, d: u64) -> Option<&mut dyn multi::Control> {
        self.get(b).group(b, e, d)
    }
}

#[derive(Default)]
pub struct Track {
    pub lines: Vec<String>,
    mm: u64,
    seq: u64,
    last_pipe: u64,
    cseq: u32,
    pub life: u32,
    pub exit: bool,
    pub uncertain: bool,
    pub unknown_cp: bool,
    pub unknown_send: bool,
    pub defer_send: bool,
    pub rejected: bool,
    pub keys: Vec<Operation>,
}
impl Track {
    fn new() -> Self {
        Self {
            mm: 100,
            seq: 1,
            life: 600,
            ..Self::default()
        }
    }
    fn external(&mut self) -> u64 {
        self.mm += 7;
        self.mm
    }
    fn mark(&mut self, s: &str) {
        self.lines.push(s.to_string())
    }
    pub fn confirm_written(&self) -> bool {
        self.last_pipe >= 3
    }
    pub fn has(&self, s: &str) -> bool {
        self.lines.iter().any(|e| e == s)
    }
}

pub struct Pair {
    pub service: Service,
    pub owners: [Binding; 2],
    pub t: [Track; 2],
    ports: PortsTable,
    queue: VecDeque<Notice>,
    dir: Directory,
}

impl Pair {
    pub fn new() -> Self {
        let dir = Directory::new();
        let owners = Slot::ALL.map(|slot| Binding {
            slot,
            generation: 7,
        });
        let mut service = Service::new();
        for b in owners {
            service.attach(b, dir.config(), boot()).unwrap();
        }
        let fds = service.poll_fds();
        assert!(fds.iter().all(|fd| *fd >= 3));
        for (i, fd) in fds.iter().enumerate() {
            assert!(!fds[..i].contains(fd));
        }
        Self {
            service,
            owners,
            t: std::array::from_fn(|_| Track::new()),
            ports: PortsTable(owners.map(Fake::new)),
            queue: VecDeque::new(),
            dir,
        }
    }
    pub fn reopen(&mut self, i: usize) -> Result<(), Error> {
        let b = self.owners[i];
        self.service.attach(b, self.dir.config(), boot())?;
        self.t[i] = Track::new();
        self.ports.0[i] = Fake::new(b);
        Ok(())
    }
    pub fn reattach(&mut self, i: usize) -> Result<(), Error> {
        let old = self.owners[i];
        let b = Binding {
            slot: old.slot,
            generation: old.generation + 1,
        };
        self.service.attach(b, self.dir.config(), boot())?;
        self.owners[i] = b;
        self.t[i] = Track::new();
        self.ports.0[i] = Fake::new(b);
        assert!(matches!(
            self.service.submit(old, 1, boot(), Command::EnableMulti),
            Err(Error::Stale)
        ));
        Ok(())
    }
    pub fn observe(&mut self, i: usize, o: Observation<'_>) {
        let mm = self.t[i].external();
        let r = self.service.observe(self.owners[i], mm, boot(), o).unwrap();
        assert_eq!(r.delivery, Delivery::Written);
        assert_eq!(r.serial, Some(mm));
    }
    pub fn radio(&mut self, i: usize, lte: bool, same: bool) {
        let old = session();
        let changed =
            client::Session::new("2001:db8::44".parse().unwrap(), old.primary(), None).unwrap();
        self.observe(
            i,
            Observation::Network(Network {
                lte,
                session: Some(if same { old } else { changed }),
            }),
        );
    }
    pub fn send(&mut self, i: usize, c: Command<'_>) -> u64 {
        let mm = self.t[i].external();
        let r = self.service.submit(self.owners[i], mm, boot(), c).unwrap();
        assert_eq!(r.delivery, Delivery::Written);
        assert_eq!(r.serial, Some(mm));
        assert!(r.key.serial < mm);
        mm
    }
    pub fn feed(&mut self, i: usize, input: Input<'_>) -> Result<(), Error> {
        let v = self
            .service
            .input(self.owners[i], boot(), 5000, input, &mut self.ports)?;
        self.queue.extend(v);
        Ok(())
    }
    pub fn packet(&mut self, i: usize, method: &str) -> Result<(), Error> {
        let epoch = self.service.epoch(self.owners[i]).unwrap();
        self.feed(
            i,
            Input::Packet {
                epoch,
                text: &mt_packet(method),
            },
        )
    }
    pub fn stop(&mut self, i: usize) {
        self.service.stop(self.owners[i], boot()).unwrap();
    }
    fn handle(&mut self, n: Notice) {
        let i = n.binding.slot as usize;
        assert_eq!(self.owners[i], n.binding);
        let t = &mut self.t[i];
        use NoticeKind::*;
        match n.kind {
            Publish(EventKind::Ready) => {
                t.mark("ready");
                self.radio(i, true, true);
            }
            Publish(EventKind::Registered) => t.mark("registered"),
            Publish(EventKind::MultiReady) => {
                t.mark("multi");
                t.mark(&format!("enabled-{}", n.serial.unwrap()));
            }
            // The sound of a call belongs to a line which is still open.
            Publish(EventKind::Media(_)) => {
                assert!(n.serial.is_none() && n.operation.is_none());
                assert!(!t.exit, "the sound of a closed line");
            }
            Ussi(client::UssiEvent::Ready { cookie: 9, .. }) => t.mark("ussi"),
            Ussi(client::UssiEvent::Error {
                token,
                reason: client::UssiReason::Lost,
            }) => {
                assert!(n.operation.is_none());
                t.mark(&format!("ussi-{token}-Lost-{}", n.serial.unwrap()));
            }
            Ussi(_) => {
                t.mark(&format!("ussi-{}", n.serial.unwrap()));
            }
            Withdraw(EventKind::Unregistered(reason)) => t.mark(reason.as_str()),
            Withdraw(EventKind::Exited {
                planned: true,
                code: Some(0),
                ..
            }) => {
                t.mark("exit");
                t.exit = true;
            }
            Voice(EventKind::Outgoing { dial, event }) => {
                t.mark(&format!("out-{dial}-{}", n.serial.unwrap()));
                match event {
                    client::CallEvent::Active => t.mark("active"),
                    client::CallEvent::Ended(_) => t.mark("end"),
                    client::CallEvent::Fallback(client::Fallback::NotRegistered) => {
                        t.mark("fallback")
                    }
                    client::CallEvent::Fallback(client::Fallback::NotFullNumber) => t.mark("short"),
                    client::CallEvent::Fallback(client::Fallback::IncomingCollision) => {
                        t.mark("collision")
                    }
                    client::CallEvent::Progress | client::CallEvent::Ringing => t.mark("progress"),
                }
            }
            Voice(EventKind::Leg {
                state: client::LegState::Active,
                ..
            }) => t.mark("group"),
            Voice(EventKind::MultiDone) => t.mark("done"),
            Voice(EventKind::Incoming(_)) => t.mark("incoming"),
            Voice(EventKind::Ended(_)) => t.mark("ended"),
            Voice(EventKind::Leg { .. }) => {}
            Receipt(r) => {
                assert_eq!(r.delivery, Delivery::Written);
                assert_eq!(n.operation, Some(Operation::Pipe(r.key)));
                assert!(r.key.serial > t.last_pipe);
                t.last_pipe = r.key.serial;
            }
            Action(action) => self.action(i, n.operation, action),
            Failed { stage, error } => panic!("slot {i}: {stage:?} {error:?} {:?}", t.lines),
            _ => panic!("unexpected notice slot {i} {:?}", t.lines),
        }
    }
    fn action(&mut self, i: usize, op: Option<Operation>, a: Output) {
        let t = &mut self.t[i];
        if matches!(
            a,
            Output::Cp(_) | Output::Send { .. } | Output::Prepare { .. } | Output::Protected { .. }
        ) {
            let op = op.unwrap();
            assert!(!t.keys.contains(&op), "duplicate dispatch {op:?}");
            t.keys.push(op);
        }
        match a {
            Output::Prepare {
                key,
                ticket,
                requested,
                ..
            } => {
                let path = if ticket.kind == Kind::Initial { 1 } else { 2 };
                match ticket.kind {
                    Kind::Initial => t.mark("initial"),
                    Kind::Refresh => t.mark("refresh"),
                    Kind::Withdraw => t.mark("withdraw"),
                    Kind::Confirm => unreachable!(),
                }
                t.cseq += 1;
                let seq = t.cseq;
                self.feed(
                    i,
                    Input::Begin {
                        key,
                        paths: &[path],
                        metadata: &metadata(seq, requested),
                    },
                )
                .unwrap();
            }
            Output::Protected { key, .. } => {
                t.cseq += 1;
                let seq = t.cseq;
                self.feed(
                    i,
                    Input::Protected {
                        key,
                        path: 2,
                        metadata: &metadata(seq, 7200),
                    },
                )
                .unwrap();
            }
            Output::Send {
                key, transmission, ..
            } => {
                let life = t.life;
                let seq = t.cseq;
                if t.defer_send {
                    t.mark("deferred");
                    return;
                }
                if t.unknown_send {
                    t.mark("unknown-send");
                    self.feed(
                        i,
                        Input::Delivery {
                            key,
                            outcome: Outcome::Unknown,
                        },
                    )
                    .unwrap();
                    return;
                }
                self.feed(
                    i,
                    Input::Delivery {
                        key,
                        outcome: Outcome::Confirmed,
                    },
                )
                .unwrap();
                match transmission {
                    Transmission::Registration {
                        ticket,
                        path,
                        attempt,
                    } => {
                        assert_eq!(attempt, 1);
                        let packet = match (ticket.kind, path) {
                            (Kind::Initial, 1) => register("SIP/2.0 401 Challenge", seq, ""),
                            (Kind::Initial | Kind::Refresh, 2) => final_packet(seq, life),
                            (Kind::Withdraw, 2) => final_packet(seq, 0),
                            _ => panic!("invalid registration"),
                        };
                        self.feed(i, response(ticket, path, &packet)).unwrap();
                    }
                    Transmission::Packet { epoch, text, .. } => {
                        if text.starts_with("INVITE ") {
                            self.t[i].mark("invite");
                            self.feed(
                                i,
                                Input::Packet {
                                    epoch,
                                    text: &accepted_invite(&text),
                                },
                            )
                            .unwrap();
                        } else if let Some(code) = text.strip_prefix("SIP/2.0 ") {
                            self.t[i].mark(&code[..3])
                        }
                    }
                }
            }
            Output::Cp(intent) => {
                assert_eq!(intent.binding, self.owners[i]);
                let token = intent.token;
                assert_eq!(
                    op,
                    Some(Operation::Cp {
                        key: Key {
                            binding: intent.binding,
                            serial: token.serial
                        },
                        step: token.step
                    })
                );
                if t.unknown_cp {
                    t.mark("unknown-cp");
                    self.feed(i, Input::Cp(cp::Event::SendUnknown(token)))
                        .unwrap();
                    return;
                }
                let before_seq = t.seq;
                let accept = !t.rejected;
                self.feed(i, Input::Cp(cp::Event::Sent { token, before_seq }))
                    .unwrap();
                if matches!(intent.wait, cp::Wait::Verdict { .. }) {
                    self.t[i].seq += 1;
                    self.feed(
                        i,
                        Input::Cp(cp::Event::Record {
                            token,
                            line: &record(&intent, before_seq + 1, accept),
                        }),
                    )
                    .unwrap();
                }
            }
            Output::ControlReceipt { report, .. } => assert!(report.all_ok() || t.rejected),
            Output::InlineReceipt { outcome, .. } => assert_eq!(outcome, Outcome::Confirmed),
            Output::Lease { lease, .. } => match lease {
                client::Lease::Radio => t.mark("radio"),
                client::Lease::Exchange => t.mark("exchange"),
                client::Lease::Release => t.mark("release"),
            },
            Output::Declined(f) if f.uncertain => {
                t.uncertain = true;
                t.mark("uncertain");
            }
            Output::Declined(_) if t.rejected => t.mark("rejected"),
            Output::Declined(f) => panic!("unexpected rejection {f:?}"),
            Output::Cancel { .. } => t.mark("cancel"),
            Output::SdpVersion { .. } => {}
            _ => panic!("unrouted feedback"),
        }
    }
    pub fn turn(&mut self) {
        self.queue
            .extend(self.service.step(boot(), 5000, &mut self.ports));
        self.flush();
    }
    fn flush(&mut self) {
        for _ in 0..256 {
            if let Some(n) = self.queue.pop_front() {
                self.handle(n)
            } else {
                return;
            }
        }
        panic!("unbounded cascade");
    }
    pub fn until(&mut self, ready: impl Fn(&Self) -> bool) {
        let until = Instant::now() + Duration::from_secs(8);
        self.flush();
        while !ready(self) {
            assert!(
                Instant::now() < until,
                "timed out: {:?} {:?}",
                self.t[0].lines,
                self.t[1].lines
            );
            self.turn();
            if ready(self) {
                break;
            }
            let mut fds = self.service.poll_fds().map(|fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
            let ms = self
                .service
                .deadline_ns()
                .unwrap_or(u64::MAX)
                .saturating_sub(boot())
                .div_ceil(1_000_000)
                .min(100);
            // SAFETY: exactly four owned entries for the duration of this call.
            assert!(unsafe { libc::poll(fds.as_mut_ptr(), 4, ms as i32) } >= 0);
        }
    }
    pub fn online(&mut self) {
        self.until(|p| {
            p.t.iter().all(|t| t.has("ussi")) && p.owners.iter().all(|&b| p.service.usable(b))
        });
    }
    pub fn finish(&mut self) {
        for i in [0, 1] {
            if !self.t[i].exit {
                self.stop(i);
            }
        }
        self.until(|p| p.owners.iter().all(|&b| p.service.drained(b)));
        assert_eq!(self.service.poll_fds(), [-1; 4]);
        assert_eq!(self.service.deadline_ns(), None);
        for t in &self.t {
            assert!(t.exit);
        }
    }
}

impl Pair {
    pub fn ussi_invites(&self, slot: usize) -> usize {
        self.ports.0[slot]
            .inline
            .iter()
            .filter(|(_, source, answer, packet)| {
                matches!(source, Source::Ussi) && !answer && packet.starts_with("INVITE ")
            })
            .count()
    }
    pub fn subscribe_requests(&self, slot: usize) -> usize {
        self.ports.0[slot]
            .inline
            .iter()
            .filter(|(_, source, answer, packet)| {
                matches!(source, Source::Subscription)
                    && !answer
                    && packet.starts_with("SUBSCRIBE ")
            })
            .count()
    }
}
