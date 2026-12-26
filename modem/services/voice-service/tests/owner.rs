//! The MM 0.1.7 adapter itself with isolated private worker streams. No socket,
//! CP, radio, audio helper or bus exists in this test. All ports are in memory.
#[rustfmt::skip]
#[allow(dead_code)]
#[path = "../../native/mm-daemon/src/ims_adapter.rs"]
mod adapter;
#[rustfmt::skip]
#[allow(dead_code)]
#[path = "../../ims-dispatch/tests/support/mod.rs"]
mod synthetic;
#[path = "support/mixer.rs"]
mod mixer;
mod support;

use a22x_ims_runtime::{self as rt, client, Config, Decision, Demand, Input, Observation, Output};
use adapter::{Controller, Route};
use ims::dispatch::{adapters, cp, Transmission};
use std::collections::VecDeque;
use std::fs::{DirBuilder, File};
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use support::*;

type Result<T> = std::result::Result<T, Error>;

fn clock() -> u64 {
    rt::clock().unwrap().boot_ns
}

struct Marker(PathBuf);
impl Marker {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("voice-owner-{}-{}", std::process::id(), clock()));
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
    fn config(&self) -> Config {
        let digest = std::env::var("A22X_TEST_DIGEST").unwrap();
        assert_eq!(digest.len(), 64);
        Config {
            worker: File::open(std::env::var_os("A22X_TEST_WORKER").unwrap()).unwrap(),
            marker_dir: File::open(&self.0).unwrap(),
            wake: false,
            digest: std::array::from_fn(|i| {
                u8::from_str_radix(&digest[2 * i..2 * i + 2], 16).unwrap()
            }),
        }
    }
}
impl Drop for Marker {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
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

fn legacy(kind: &N) -> Option<String> {
    Some(match kind {
        N::Publish(E::Ready) => "ready".into(),
        N::Publish(E::Registered) => "registered".into(),
        N::Publish(E::MultiReady) => "multi ready".into(),
        N::Withdraw(E::Unregistered(reason)) => format!("unregistered {}", reason.as_str()),
        // The Python service does not know the codec in use.
        N::Withdraw(E::Exited { .. }) | N::Publish(E::Media(_)) => return None,
        N::Voice(E::Leg { key, state, detail }) => {
            let verb = format!("{state:?}").to_lowercase();
            let suffix = detail.as_ref().map(|d| format!(" {d}")).unwrap_or_default();
            format!("multi {}-{} {verb}{suffix}", key.position, key.serial)
        }
        N::Voice(E::MultiDone) => "multi done".into(),
        N::Voice(E::Incoming(number)) => {
            format!("incoming {}", number.as_deref().unwrap_or_default())
        }
        N::Voice(E::Active) => "active".into(),
        N::Voice(E::Ended(reason)) => format!("ended {reason}"),
        N::Voice(E::Outgoing { event, .. }) => format!(
            "out 1 {}",
            match event {
                CallEvent::Progress => "progress".into(),
                CallEvent::Ringing => "ringing".into(),
                CallEvent::Active => "active".into(),
                CallEvent::Ended(reason) => format!("ended {reason}"),
                CallEvent::Fallback(client::Fallback::NotFullNumber) =>
                    "fallback not-a-full-number".into(),
                _ => panic!(),
            }
        ),
        _ => panic!(),
    })
}

struct Owner {
    c: Controller,
    r: Rig,
    fake: synthetic::Fake,
    queue: VecDeque<adapter::Event>,
    epoch: u64,
    seq: u64,
    cseq: u32,
    ready: bool,
    registered: bool,
    early_invite: bool,
    queued_registration: Option<u64>,
    enabled: bool,
    done: bool,
    issued: Vec<rt::Operation>,
    operations: Vec<String>,
    primary: Option<Id>,
    announcements: Vec<Id>,
    legs: Vec<(LegKey, Id)>,
    trace: Vec<(String, String)>,
    mixer: mixer::Mixer,
    media: Vec<(String, String)>,
    fallback: bool,
    ended: bool,
    busy: bool,
    _marker: Marker,
}

impl Owner {
    fn new(b: Binding, multi: bool) -> Self {
        let mut r = Rig::new(b, multi);
        let mut c = Controller::new(0);
        let marker = Marker::new();
        let demand = Demand {
            selected: true,
            switch_on: true,
            sim_ready: true,
            sim2_ready: true,
            ..Demand::default()
        };
        assert_eq!(c.update(b, demand), Ok(Decision::Start));
        r.serial = 1;
        r.now = clock();
        c.attach(b, r.serial, marker.config(), |a| {
            assert_eq!(a.binding, b);
            assert_eq!(a.kind, rt::Kind::Attach);
            Ok(())
        })
        .unwrap();
        let epoch = c.worker_epoch(b).unwrap();
        assert_eq!(epoch, r.serial);
        Self {
            c,
            r,
            fake: synthetic::Fake::new(b),
            queue: VecDeque::new(),
            epoch,
            seq: 1,
            cseq: 0,
            ready: false,
            registered: false,
            early_invite: false,
            queued_registration: None,
            enabled: false,
            done: false,
            issued: vec![],
            operations: vec![],
            primary: None,
            announcements: vec![],
            legs: vec![],
            trace: vec![],
            mixer: mixer::Mixer::new(b),
            media: vec![],
            fallback: false,
            ended: false,
            busy: false,
            _marker: marker,
        }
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
        let u = self.c.input(self.r.owner, value, &mut self.fake).unwrap();
        self.extend(u)
    }
    fn execute(&mut self, e: adapter::Event) {
        let b = self.r.owner;
        let op = e.notice.operation.unwrap();
        assert!(!self.issued.contains(&op));
        self.issued.push(op);
        let n = self.c.take_action(b, e).unwrap();
        match n.kind {
            N::Action(Output::Cp(intent)) => {
                let already_queued = self.queue.len();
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
                // The CP exchange has produced its positive Confirm receipt,
                // before either registration edge can be read from the worker.
                let written = self.queue.iter().skip(already_queued).any(|event| {
                    matches!(&event.notice.kind,N::Receipt(r) if r.delivery == ims::Delivery::Written)
                });
                if self.early_invite && self.queued_registration.is_none() && written {
                    let epoch = self.c.registration_epoch(b).unwrap();
                    assert!(self.c.reader_available(b));
                    assert!(!self.registered && !self.c.readiness(b).registered);
                    assert!(!self.c.readiness(b).voice);
                    self.queued_registration = Some(epoch);
                    self.feed(Input::Packet {
                        epoch,
                        text: &incoming("INVITE"),
                    });
                    assert!(!self.c.reader_available(b));
                    assert!(self.primary.is_none() && self.announcements.is_empty());
                    assert!(self.r.s.list(&self.r.b, b).unwrap().is_empty());
                    assert!(!self.queue.iter().any(|e| matches!(
                        e.notice.kind,
                        N::Voice(_) | N::Action(Output::Send { .. })
                    )));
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

    fn invoke<'a>(
        &mut self,
        object: Option<Id>,
        method: &'a str,
        args: d18::Args<'a>,
    ) -> Update<'a> {
        let r = &mut self.r;
        let ctx = d18::Context {
            per_sim: true,
            ..Default::default()
        };
        let (path, iface) = if let Some(id) = object {
            (d18::Path::Call(Some(id)), d18::Interface::Call)
        } else {
            (d18::Path::Modem(r.owner.slot), d18::Interface::Voice)
        };
        let d18::Route::Voice(call) = d18::call(ctx, path, iface, method, args).unwrap() else {
            panic!()
        };
        r.serial += 1;
        r.s.voice_call(&mut r.b, r.owner, r.serial, r.now, call)
            .unwrap()
    }

    fn submit(&mut self, req: Request<'_>) {
        let label = match &req {
            Request::Voice(R::Start(_)) => Some("Start 1"),
            Request::Voice(R::Answer(_)) => Some("Accept 1"),
            Request::Voice(R::Hangup(id)) => Some(if Some(*id) == self.primary {
                "Hangup 1"
            } else {
                "Hangup 2"
            }),
            Request::Voice(R::HangupAll) => Some("HangupAll"),
            Request::Automatic(_) => None,
            _ => panic!(),
        };
        self.r.now = clock();
        let t = token(match req {
            Request::Voice(R::Start(id)) => self.invoke(Some(id), "Start", d18::Args::Empty),
            Request::Voice(R::Answer(id)) => self.invoke(Some(id), "Accept", d18::Args::Empty),
            Request::Voice(R::Hangup(id)) => self.invoke(Some(id), "Hangup", d18::Args::Empty),
            Request::Voice(R::HangupAll) => self.invoke(None, "HangupAll", d18::Args::Empty),
            Request::Automatic(_) => self.r.req(req).unwrap(),
            _ => panic!(),
        });
        let c = &mut self.c;
        let mut local = None;
        let r = &mut self.r;
        let u =
            r.s.dispatch_ims(&mut r.b, t, r.now, |b, serial, cmd| {
                let receipt = c.submit(b, serial, cmd, |a| {
                    assert_eq!((a.binding, a.serial), (b, serial));
                    self.operations.push(format!("{:?}", a.kind));
                    Ok(())
                })?;
                assert_eq!(receipt.delivery, ims::Delivery::Written);
                local = Some(c.local(b, serial, receipt)?);
                assert_eq!(c.local(b, serial, receipt).err(), Some(Error::Stale));
                Ok(receipt)
            })
            .unwrap();
        assert_eq!(u.reply.unwrap().result, Ok(()));
        self.extend(local.unwrap());
        if let Some(label) = label {
            self.record(label.into());
        }
    }
    fn record(&mut self, label: String) {
        let r = &self.r;
        let ids = r.s.list(&r.b, r.owner).unwrap();
        let path =
            |id: Option<Id>| id.map_or(0, |id| ids.iter().position(|v| *v == id).unwrap() + 1);
        let states = ids
            .iter()
            .map(|&id| {
                let v = r.s.view(&r.b, r.owner, id).unwrap();
                format!(
                    "{}:{}:{}:{}",
                    v.state.mm(),
                    v.reason as u32,
                    r.b.object(id).unwrap().number,
                    u8::from(r.s.can_hold(&r.b, id))
                )
            })
            .collect::<Vec<_>>()
            .join(";");
        let snap = r.s.audio_snapshot(&r.b).unwrap();
        let a = snap.calls();
        let state = format!(
            "{states},{},{},{},{},{},{},{},{},{}",
            path(a.multi_pending),
            u8::from(a.multi_closing),
            u8::from(a.multi_draining),
            path(a.volte_path),
            path(r.s.current_call(&r.b, r.owner).unwrap()),
            u8::from(r.s.owns_ims()),
            r.s.list(&r.b, ONE).unwrap().len(),
            r.s.list(&r.b, TWO).unwrap().len(),
            u8::from(self.registered)
        );
        self.mix(&label);
        self.trace.push((label, state));
    }

    fn mix(&mut self, label: &str) {
        let out = self.mixer.step(&self.r, label);
        self.media.push((label.into(), out));
    }

    fn active_controls(&mut self) {
        for op in [
            "s1", "m1", "b1", "stale", "ack", "!s1", "b0", "probe", "clear", "m0",
        ] {
            self.mix(op);
        }
    }

    fn compare(&self, scenario: &str, multi: bool) {
        let lane = (self.r.owner.slot as u8).to_string();
        for (marker, oracle, trace) in [
            ("O", "tests/owner_oracle.py", &self.trace),
            ("J", "tests/audio_oracle.py", &self.media),
        ] {
            let mut py = Command::new("python3")
                .args(["-I", "-B", oracle, &lane, &u8::from(multi).to_string()])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut stdin = py.stdin.take().unwrap();
            for (msg, _) in trace {
                writeln!(stdin, "{msg}").unwrap();
            }
            drop(stdin);
            let result = py.wait_with_output().unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            let output = std::str::from_utf8(&result.stdout).unwrap();
            assert_eq!(output.lines().count(), trace.len());
            for (i, ((label, actual), expected)) in trace.iter().zip(output.lines()).enumerate() {
                if std::env::var_os("A22X_VOICE_TRACE").is_some() {
                    println!("VOICE|{marker}|{lane}|{scenario}|{i}|{label}|{expected}|{actual}");
                }
                assert_eq!(expected, actual, "{scenario} {i} {label}");
            }
        }
    }

    fn dial(&mut self, number: &str) -> Id {
        let id = self
            .invoke(
                None,
                "CreateCall",
                d18::Args::Fields(&[("number", Some(number))]),
            )
            .created
            .unwrap();
        self.primary = Some(id);
        self.record(format!("create {number}"));
        self.submit(R::Start(id).into());
        let duplicate = self.invoke(Some(id), "Start", d18::Args::Empty);
        assert!(duplicate.intent.is_none() && duplicate.reply.unwrap().result.is_ok());
        self.record("Start 1".into());
        id
    }

    fn voice(&mut self, e: adapter::Event) {
        let b = self.r.owner;
        let n = &e.notice;
        let mut target = self.primary;
        let mut leg = None;
        match &n.kind {
            N::Publish(E::Ready) => self.ready = true,
            N::Publish(E::Registered) => self.registered = true,
            N::Publish(E::MultiReady) => self.enabled = true,
            // Only while the line is open: the service refuses it later.
            N::Publish(E::Media(_)) => assert!(self.ready),
            N::Withdraw(E::Unregistered(_)) => self.registered = false,
            N::Withdraw(E::Exited { planned: true, .. }) => self.ready = false,
            N::Voice(E::Leg { key, .. }) => {
                leg = Some(*key);
                target = self.legs.iter().find(|p| p.0 == *key).map(|p| p.1);
            }
            N::Voice(E::MultiDone) => self.done = true,
            N::Voice(E::Incoming(_) | E::Active | E::Ended(_)) => {
                if self.early_invite && matches!(n.kind, N::Voice(E::Incoming(_))) {
                    assert!(self.queued_registration.is_some());
                    assert_eq!(self.queued_registration, e.registration_epoch);
                    assert!(
                        self.registered
                            && self.c.readiness(b).registered
                            && self.c.readiness(b).voice
                    );
                }
                target = self.r.s.incoming_target(b, e.worker_epoch, n).unwrap();
            }
            N::Voice(_) => (),
            _ => panic!("unhandled worker notice"),
        }
        self.r.now = clock();
        let mut u = self
            .r
            .s
            .observe_worker(&mut self.r.b, b, self.r.now, e.worker_epoch, target, n)
            .unwrap();
        let announcement = self
            .r
            .s
            .take_worker_announcement(&self.r.b, b, e.worker_epoch, &mut u);
        let added = if self.ready {
            let id = announcement.unwrap();
            assert_eq!(
                self.r
                    .s
                    .take_worker_announcement(&self.r.b, b, e.worker_epoch, &mut u),
                Ok(None)
            );
            if let Some(id) = id {
                assert!(!self.announcements.contains(&id));
                self.announcements.push(id);
            }
            id
        } else {
            assert!(u.announce.iter().all(Option::is_none));
            None
        };
        if let Some(key) = leg {
            if target.is_none() {
                let id = added.or(self.primary).unwrap();
                self.legs.push((key, id));
            }
        } else if let Some(id) = added {
            self.primary = Some(id);
        }
        if let Some(automatic) = u.automatic {
            self.submit(Request::Automatic(automatic));
        }
        if let Some(candidate) = u.candidate {
            assert_eq!(candidate.reason, client::Fallback::NotFullNumber);
            assert_eq!(Some(candidate.id), self.primary);
            assert_eq!(candidate.binding, b);
            let deny = Request::Fallback {
                candidate,
                allowed: false,
            };
            assert!(self.r.req(deny).unwrap().intent.is_none());
            assert_eq!(
                self.r
                    .req(Request::Fallback {
                        candidate,
                        allowed: true
                    })
                    .err(),
                Some(Error::Stale)
            );
            self.fallback = true;
        }
        if let Some(message) = legacy(&n.kind) {
            self.ended |= message.starts_with("ended ") || message.starts_with("out 1 ended ");
            self.record(message);
        }
        if matches!(n.kind, N::Publish(E::Ready)) {
            self.r.serial += 1;
            let serial = self.r.serial;
            let receipt = self
                .c
                .observe(
                    b,
                    serial,
                    Observation::Network(client::Network {
                        lte: true,
                        session: Some(synthetic::session()),
                    }),
                    |a| {
                        assert_eq!(a.binding, b);
                        Ok(())
                    },
                )
                .unwrap();
            assert_eq!(receipt.delivery, ims::Delivery::Written);
            let u = self.c.local(b, serial, receipt).unwrap();
            self.extend(u)
        }
    }
    fn turn(&mut self) {
        let b = self.r.owner;
        if self.queue.is_empty() {
            let u = self.c.step(&mut self.fake).unwrap();
            self.extend(u);
        }
        while let Some(e) = self.queue.pop_front() {
            assert_eq!(e.worker_epoch, self.epoch);
            assert_eq!(e.notice.binding, b);
            match e.route {
                Route::Voice | Route::Withdraw => self.voice(e),
                Route::Execute => self.execute(e),
                Route::Owner | Route::Ussi => match e.notice.kind {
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
        if self.ready {
            let ready = self.c.readiness(b);
            self.r
                .s
                .refresh_worker(b, self.epoch, true, ready.registered, ready.voice)
                .unwrap();
        }
    }
    fn until(&mut self, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(12);
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "private worker did not progress {:?}",
                self.operations
            );
            self.turn();
            std::thread::sleep(Duration::from_millis(3));
        }
    }
    fn online(&mut self, multi: bool) {
        self.until(|s| s.registered && s.c.readiness(s.r.owner).voice && (!multi || s.enabled));
    }
    fn close(&mut self) {
        self.c.shutdown().unwrap();
        self.until(|s| s.c.all_drained());
        assert!(!self.c.readiness(self.r.owner).voice);
        assert!(self.c.uncertain(self.r.owner.slot).is_none());
    }
}

#[test]
fn private_readiness_is_not_an_authority_to_dial() {
    for (line, peer) in [(ONE, TWO), (TWO, ONE)] {
        for stage in ["private", "published", "confirmed", "withdrawn"] {
            let mut r = Rig::new(line, false);
            r.epoch = Some(8);
            let refresh = |r: &mut Rig, line, epoch, ready, usable| {
                r.s.refresh_worker(line, epoch, true, ready, usable)
            };
            assert_eq!(refresh(&mut r, line, 8, true, true), Err(Error::Stale));
            let _ = r.notice(N::Publish(E::Ready), None).unwrap();
            if stage != "private" {
                let _ = r.notice(N::Publish(E::Registered), None).unwrap();
            }
            if stage == "withdrawn" {
                let _ = r
                    .notice(N::Withdraw(E::Unregistered(client::Reason::Expired)), None)
                    .unwrap();
            }
            refresh(&mut r, line, 8, stage != "published", stage != "published").unwrap();
            assert_eq!(refresh(&mut r, peer, 8, true, true), Err(Error::Stale));
            assert_eq!(refresh(&mut r, line, 7, false, false), Err(Error::Stale));
            assert_eq!(
                refresh(&mut r, line, 8, false, true),
                Err(Error::InvalidArgs)
            );
            let id = r.draft();
            let u = r.req(R::Start(id)).unwrap();
            assert_eq!(
                matches!(u.intent, Some(Intent::Ims(_))),
                stage == "confirmed"
            );
            let _ = r.s.interrupt(line);
            assert_eq!(refresh(&mut r, line, 8, true, true), Err(Error::Stale));
        }
    }
}

#[test]
#[ignore = "explicit verified host or ARM worker and private marker"]
fn mm7_real_worker_call() {
    for b in [ONE, TWO] {
        for scenario in ["all", "drop", "single", "short"] {
            let multi = matches!(scenario, "all" | "drop");
            let mut o = Owner::new(b, multi);
            o.online(multi);
            let number = if scenario == "short" {
                "+5555"
            } else {
                "+12025550123"
            };
            let id = o.dial(number);
            if scenario == "short" {
                o.until(|o| o.fallback);
                assert_eq!(o.r.state(id), Phase::Ended);
                assert_eq!(o.r.why(id), Reason::Failed);
                assert_eq!(o.operations, ["Dial"]);
            } else {
                o.until(|o| o.r.state(id) == Phase::Active && (!multi || !o.legs.is_empty()));
                assert_eq!(o.r.s.can_hold(&o.r.b, id), multi);
                o.active_controls();
                o.submit(
                    if scenario == "all" {
                        R::HangupAll
                    } else {
                        R::Hangup(id)
                    }
                    .into(),
                );
                o.until(|o| (o.done || o.ended) && o.r.state(id) == Phase::Ended);
            }
            o.close();
            o.compare(scenario, multi);
        }
    }
}

#[test]
#[ignore = "explicit verified host or ARM worker and private marker"]
fn mm7_real_worker_second_leg_and_busy() {
    for b in [ONE, TWO] {
        for scenario in ["waiting", "busy"] {
            let multi = scenario == "waiting";
            let mut o = Owner::new(b, multi);
            o.busy = !multi;
            o.online(multi);
            let id = o.dial("+12025550123");
            if multi {
                o.until(|o| o.r.state(id) == Phase::Active && o.legs.len() == 1);
                let epoch = o.c.registration_epoch(b).unwrap();
                o.feed(Input::Packet {
                    epoch,
                    text: &incoming("INVITE"),
                });
                o.until(|o| o.legs.len() == 2);
                let second = o.legs[1].1;
                assert_ne!(id, second);
                assert_eq!(o.r.state(second), Phase::Waiting);
                o.mix("b1");
                o.submit(R::Hangup(second).into());
                o.until(|o| o.r.state(second) == Phase::Ended);
                assert_eq!(o.r.state(id), Phase::Active);
                o.active_controls();
                o.submit(R::HangupAll.into());
                o.until(|o| o.done && o.r.state(id) == Phase::Ended);
            } else {
                o.until(|o| o.ended);
                let view = o.r.s.view(&o.r.b, b, id).unwrap();
                assert_eq!(view.state, Phase::Ended);
                assert_eq!(view.reason, Reason::Declined);
                assert_eq!(view.mm_finish.unwrap().finish, client::mm::Finish::Declined);
            }
            o.close();
            o.compare(scenario, multi);
        }
    }
}

#[test]
#[ignore = "explicit verified host or ARM worker and private marker"]
fn incoming_worker_supersedes_an_unattempted_draft_on_its_line() {
    for line in [ONE, TWO] {
        let mut o = Owner::new(line, false);
        o.online(false);
        let draft = o
            .invoke(
                None,
                "CreateCall",
                d18::Args::Fields(&[("number", Some("+5555"))]),
            )
            .created
            .unwrap();
        let epoch = o.c.registration_epoch(line).unwrap();
        let pre = o.operations.len();
        o.feed(Input::Packet {
            epoch,
            text: &incoming("INVITE"),
        });
        o.until(|o| o.primary.is_some());
        let id = o.primary.unwrap();
        assert_ne!(draft, id);
        assert_eq!(o.announcements, [id]);
        assert_eq!(o.r.state(draft), Phase::Ended);
        assert_eq!(o.r.why(draft), Reason::Failed);
        assert_eq!(o.r.state(id), Phase::Incoming);
        assert_eq!(o.operations.len(), pre);
        assert_eq!(o.r.req(R::Start(draft)).err(), Some(Error::WrongState));
        o.submit(R::Answer(id).into());
        o.until(|o| o.r.state(id) == Phase::Active);
        o.submit(R::Hangup(id).into());
        o.until(|o| o.ended && o.r.state(id) == Phase::Ended);
        for old in [draft, id] {
            let u = o.invoke(None, "DeleteCall", d18::Args::Target(Some(old)));
            assert!(u.intent.is_none() && u.reply.unwrap().result.is_ok());
        }
        assert_eq!(o.operations.len() - pre, 2);
        assert!(o.r.s.shared_calls(&o.r.b).is_empty());
        o.close();
        println!(
            "MTDRAFT|{:?}|Failed|CallAdded=1|Active|Ended|Removed=2|writes=2",
            line.slot
        );
    }
}

#[test]
#[ignore = "explicit verified host or ARM worker and private marker"]
fn incoming_worker_publication_answer_hangup_delete() {
    exercise_incoming(false);
}

#[test]
#[ignore = "explicit verified host or ARM worker and private marker"]
fn incoming_worker_early_invite_waits_for_both_registration_edges() {
    exercise_incoming(true);
}

fn exercise_incoming(early: bool) {
    use a22x_telephony::backend::{Change, Direction};
    for (line, peer) in [(ONE, TWO), (TWO, ONE)] {
        for scenario in ["reject", "answer", "supersede", "group"] {
            let multi = scenario == "group";
            let mut o = Owner::new(line, multi);
            o.early_invite = early;
            if !early {
                o.online(multi);
                let epoch = o.c.registration_epoch(line).unwrap();
                o.r.b.drain().for_each(drop);
                o.feed(Input::Packet {
                    epoch,
                    text: &incoming("INVITE"),
                });
            }
            o.until(|o| o.primary.is_some());
            if early {
                assert_eq!(o.queued_registration, o.c.registration_epoch(line));
                let before = o
                    .trace
                    .iter()
                    .position(|(op, _)| op == "registered")
                    .unwrap();
                let after = o
                    .trace
                    .iter()
                    .position(|(op, _)| op == "incoming 456")
                    .unwrap();
                assert!(before < after);
                assert_eq!(
                    o.trace
                        .iter()
                        .filter(|(op, _)| op.starts_with("incoming "))
                        .count(),
                    1
                );
                assert!(o.c.reader_available(line));
                println!(
                    "EARLY|{:?}|{scenario}|Confirmed|Queued|Registered|Incoming",
                    line.slot
                );
            }
            let id = o.primary.unwrap();
            let added = o.r.b.drain().collect::<Vec<_>>();
            assert_eq!(
                added,
                [Change::Added {
                    id,
                    owner: line,
                    direction: Direction::Incoming,
                    state: State::Call(Phase::Incoming, Reason::Incoming)
                }]
            );
            assert_eq!(o.announcements, [id]);
            assert_eq!(o.r.b.object(id).unwrap().number, "456");
            assert_eq!(o.r.s.list(&o.r.b, line).unwrap(), [id]);
            assert!(o.r.s.list(&o.r.b, peer).unwrap().is_empty());
            let pre = o.operations.len();
            if scenario != "reject" {
                o.submit(R::Answer(id).into());
                assert_eq!(o.r.state(id), Phase::Incoming);
                assert!(o.r.s.action_pending(id));
                assert!(o.r.req(R::Answer(id)).is_err());
                if scenario != "supersede" {
                    o.until(|o| o.r.state(id) == Phase::Active && (!multi || !o.legs.is_empty()));
                    assert_eq!(o.r.why(id), Reason::Accepted);
                    assert!(!o.r.s.action_pending(id));
                    if !multi {
                        o.until(|o| o.r.s.audio_rate(&o.r.b, id).is_some());
                    }
                }
            }
            o.submit(R::Hangup(id).into());
            o.until(|o| (o.done || o.ended) && o.r.state(id) == Phase::Ended);
            assert_eq!(
                o.operations.len() - pre,
                if scenario == "reject" { 1 } else { 2 }
            );
            assert_eq!(o.announcements, [id]);
            assert_eq!(o.r.why(id), Reason::Ended);
            assert_eq!(o.r.s.list(&o.r.b, line).unwrap(), [id]);
            let transitions =
                o.r.b
                    .drain()
                    .map(|change| match change {
                        Change::State {
                            id: actual,
                            owner,
                            new: State::Call(p, _),
                            ..
                        } => {
                            assert_eq!((actual, owner), (id, line));
                            p
                        }
                        _ => panic!("unexpected callback {change:?}"),
                    })
                    .collect::<Vec<_>>();
            if matches!(scenario, "answer" | "group") {
                assert_eq!(transitions, [Phase::Active, Phase::Ended]);
            } else {
                assert_eq!(transitions, [Phase::Ended]);
            }
            for _ in 0..2 {
                let u = o.invoke(None, "DeleteCall", d18::Args::Target(Some(id)));
                assert!(u.intent.is_none() && u.reply.unwrap().result.is_ok());
            }
            assert_eq!(
                o.r.b.drain().collect::<Vec<_>>(),
                [Change::Removed {
                    id,
                    owner: line,
                    state: State::Call(Phase::Ended, Reason::Ended)
                }]
            );
            assert_eq!(o.r.s.view(&o.r.b, line, id), Err(Error::NotFound));
            assert!(o.r.s.shared_calls(&o.r.b).is_empty());
            assert!(o.r.b.unresolved().is_none());
            assert!(o.r.s.uncertain().is_none());
            o.close();
            assert_eq!(o.announcements, [id]);
            println!(
                "MT|{:?}|{scenario}|CallAdded=1|{transitions:?}|CallDeleted=1|writes={}",
                line.slot,
                o.operations.len() - pre
            );
        }
    }
}

#[test]
#[ignore = "explicit verified host or ARM worker and private marker"]
fn mm7_real_worker_incoming() {
    for b in [ONE, TWO] {
        for scenario in ["reject", "answer", "supersede", "mt-group"] {
            let multi = scenario == "mt-group";
            let mut o = Owner::new(b, multi);
            o.online(multi);
            let epoch = o.c.registration_epoch(b).unwrap();
            o.feed(Input::Packet {
                epoch,
                text: &incoming("INVITE"),
            });
            o.until(|o| o.primary.is_some());
            let id = o.primary.unwrap();
            assert_eq!(o.r.state(id), Phase::Incoming);
            if scenario != "reject" {
                o.submit(R::Answer(id).into());
                assert!(o.r.s.action_pending(id));
                if scenario != "supersede" {
                    o.until(|o| o.r.state(id) == Phase::Active && (!multi || !o.legs.is_empty()));
                    assert!(!o.r.s.action_pending(id));
                    o.active_controls();
                }
            }
            o.submit(R::Hangup(id).into());
            o.until(|o| (o.done || o.ended) && o.r.state(id) == Phase::Ended);
            o.close();
            o.compare(scenario, multi);
        }
    }
}
