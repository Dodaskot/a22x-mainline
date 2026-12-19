//! Real private action and legacy parsers. Every sink is an in-memory closure.
#[path = "support/public.rs"]
mod public;
mod support;
use ims::client as c;
use std::process::{Command, Stdio};
use support::*;

// Keep MM serials distinct from private writes even with this one-client fixture.
const OFFSET: u64 = 100;
struct Worker {
    r: Rig,
    client: c::State,
    primary: Option<Id>,
    legs: Vec<(LegKey, Id)>,
    rejected: bool,
}

fn memory(bytes: &[u8]) -> std::io::Result<usize> {
    Ok(bytes.len())
}

impl Worker {
    fn new(line: Binding) -> Self {
        let mut r = Rig::new(line, true);
        r.epoch = Some(8);
        let mut client = c::State::new(line, 0).unwrap();
        let prefix = format!("{} {}", line.slot.number(), line.generation);
        let event = client
            .action(line, 1, &format!("{prefix} ready 1"))
            .unwrap()
            .unwrap();
        let automatic = r
            .notice(N::Publish(event.kind), None)
            .unwrap()
            .automatic
            .unwrap();
        let exchange =
            format!("{prefix} exchange 1 initial 7200 9000000000 2001:db8::1 2001:db8::2 -");
        client.action(line, 1, &exchange).unwrap();
        let grant = c::Grant {
            lifetime: 60,
            peer: "2001:db8::2".parse().unwrap(),
            sole_aor: true,
            subscribe: true,
        };
        for (serial, kind, result) in [
            (1, c::Kind::Initial, c::ResultOf::Granted(grant)),
            (2, c::Kind::Confirm, c::ResultOf::Confirmed),
        ] {
            if serial == 2 {
                client
                    .action(line, 1, &format!("{prefix} subscribe 1"))
                    .unwrap();
                client
                    .action(line, 1, &format!("{prefix} confirm 2 8000000000"))
                    .unwrap();
            }
            let ticket = c::Ticket {
                owner: line,
                serial,
                kind,
            };
            client
                .observe(
                    line,
                    serial,
                    1,
                    c::Observation::Complete { ticket, result },
                    memory,
                )
                .unwrap();
        }
        client
            .action(line, 1, &format!("{prefix} registered 1"))
            .unwrap();
        let registered = client.legacy(line, 1, "registered").unwrap().unwrap();
        let _ = r.notice(N::Publish(registered.kind), None).unwrap();
        r.s.registration(line, true, client.registered(), true)
            .unwrap();
        let mut w = Self {
            r,
            client,
            primary: None,
            legs: Vec::new(),
            rejected: false,
        };
        w.submit(Request::Automatic(automatic));
        let ready = w.client.legacy(line, 1, "multi ready").unwrap().unwrap();
        let _ =
            w.r.notice(N::Publish(ready.kind), ready.serial.map(|v| v - OFFSET))
                .unwrap();
        w
    }

    fn submit(&mut self, req: Request<'_>) {
        let r = &mut self.r;
        let t = token(r.req(req).unwrap());
        let u =
            r.s.dispatch_ims(&mut r.b, t, r.now, |binding, serial, cmd| {
                let key = ims::Key {
                    binding,
                    serial: serial + OFFSET,
                };
                let delivery = self.client.send(binding, key.serial, r.now, cmd, memory)?;
                Ok(ims::Receipt {
                    key,
                    serial: Some(serial),
                    delivery,
                })
            })
            .unwrap();
        assert_eq!(u.reply.unwrap().result, Ok(()));
    }

    fn setup(&mut self, start: &str) {
        if matches!(start, "incoming" | "answer" | "live") {
            let _ = self.line("incoming +555");
            if start != "incoming" {
                self.submit(R::Answer(self.primary.unwrap()).into());
            }
            if start == "live" {
                let _ = self.line("active");
            }
        } else {
            let id = self.r.draft();
            self.primary = Some(id);
            self.submit(R::Start(id).into());
            assert_eq!(self.r.serial, 3);
            match start {
                "active" => {
                    let _ = self.line("out 1 active");
                }
                "ring" => {
                    let _ = self.line("out 1 ringing");
                }
                "dial" => (),
                _ => panic!(),
            }
        }
    }

    fn line(&mut self, value: &str) -> Update<'static> {
        // The Python fixture uses dial key 1, corresponding to MM start 3.
        let text = value.replacen("out 1 ", "out 103 ", 1);
        let e = match self.client.legacy(self.r.owner, self.r.now, &text) {
            Ok(Some(e)) => e,
            Ok(None) => return Update::default(),
            Err(Error::Protocol) => {
                self.rejected = true;
                return Update::default();
            }
            Err(e) => panic!("{text} {e:?}"),
        };
        let mut target = None;
        let mut new_key = None;
        let mut kind = e.kind;
        match &mut kind {
            E::Outgoing { dial, event } => {
                *dial -= OFFSET;
                if matches!(event, CallEvent::Ended(_)) {
                    target = self.primary;
                }
            }
            E::Ended(_) => target = self.primary,
            E::Leg { key, state, .. } => {
                if *state == LegState::Ended {
                    target = self.legs.iter().find(|(k, _)| k == key).map(|p| p.1);
                } else if !self.legs.iter().any(|(k, _)| k == key) {
                    new_key = Some(*key);
                }
            }
            _ => (),
        }
        let prior = target.map(|id| self.r.state(id));
        let serial = e.serial.map(|v| v - OFFSET);
        // Active also belongs to the original incoming object. It never
        // produces a terminal cause, so keep that assertion separate.
        let callback = if matches!(kind, E::Active) {
            let notice = ims::Notice {
                binding: self.r.owner,
                serial,
                operation: None,
                kind: N::Voice(E::Active),
            };
            let id = self
                .r
                .s
                .incoming_target(self.r.owner, self.r.epoch.unwrap(), &notice)
                .unwrap();
            assert_eq!(id, Some(self.primary.unwrap()));
            id
        } else {
            target
        };
        let u = self.r.worker(callback, N::Voice(kind), serial).unwrap();
        if let Some(key) = new_key {
            self.legs
                .push((key, u.announce[0].or(self.primary).unwrap()));
        } else if self.primary.is_none() {
            self.primary = u.announce[0];
        }
        if let Some(id) = target {
            let proof = u.mm_finish.unwrap();
            assert_eq!(proof.id, id);
            assert_eq!(proof.binding, self.r.owner);
            assert_eq!(proof.worker_epoch, 8);
            let view = self.r.s.view(&self.r.b, self.r.owner, id).unwrap();
            assert_eq!(view.mm_finish, Some(proof));
            assert_eq!(view.reason as u32, proof.finish.reason());
            if proof.finish == c::mm::Finish::Declined {
                assert_eq!(
                    self.r.why(id),
                    if matches!(prior, Some(Phase::Dialing | Phase::Alerting)) {
                        Reason::Declined
                    } else {
                        Reason::Ended
                    }
                );
            }
        }
        u
    }

    fn snap(&self, u: &Update<'_>) -> String {
        let r = &self.r;
        let ids = r.s.list(&r.b, r.owner).unwrap();
        let path =
            |id: Option<Id>| id.map_or(0, |id| ids.iter().position(|i| *i == id).unwrap() + 1);
        let states = ids
            .iter()
            .map(|&id| {
                let view = r.s.view(&r.b, r.owner, id).unwrap();
                format!(
                    "{}:{}:{}:{}",
                    view.state.mm(),
                    view.reason as u32,
                    r.b.object(id).unwrap().number,
                    u8::from(r.s.can_hold(&r.b, id))
                )
            })
            .collect::<Vec<_>>()
            .join(";");
        let audio = r.s.audio_snapshot(&r.b).unwrap();
        let a = audio.calls();
        format!(
            "{states},{},{},{},{},{},{},{}",
            path(a.multi_pending),
            u8::from(a.multi_closing),
            u8::from(a.multi_draining),
            path(a.volte_path),
            path(r.s.current_call(&r.b, r.owner).unwrap()),
            u8::from(r.s.owns_ims()),
            path(u.announce[0])
        )
    }
}

struct Tone {
    state: audio::State,
    target: Id,
    signals: Vec<String>,
}

impl Tone {
    fn drain(&mut self, r: &Rig, mut step: audio::Update) {
        for _ in 0..10 {
            let Some(e) = step.effect.take() else { return };
            if let audio::Command::Dtmf { call, signal } = e.command {
                assert_eq!(call, self.target);
                let mut bytes = [0; 7];
                self.signals.push(
                    signal
                        .encode(&mut bytes)
                        .iter()
                        .map(|v| format!("{v:02x}"))
                        .collect(),
                );
            }
            step = self
                .state
                .observe(
                    r.owner,
                    r.now,
                    audio::Event::Completed {
                        ticket: e.ticket,
                        outcome: Outcome::Confirmed,
                        status: None,
                    },
                )
                .unwrap();
        }
        panic!("audio did not settle");
    }
    fn start(r: &mut Rig) -> Self {
        let target = r.s.active(&r.b).unwrap().1;
        let mut t = Self {
            state: audio::State::new(r.owner),
            target,
            signals: Vec::new(),
        };
        let step =
            r.s.audio_snapshot(&r.b)
                .unwrap()
                .apply(&mut t.state, r.owner, r.now)
                .unwrap();
        t.drain(r, step);
        let intent = r
            .req(Request::SendDtmf {
                call: target,
                tones: "56",
            })
            .unwrap()
            .intent
            .unwrap();
        let step = r.s.send_tone(&r.b, &mut t.state, r.now, intent).unwrap();
        t.drain(r, step);
        assert!(t.state.tone_on());
        t
    }
    fn finish(mut self, r: &mut Rig, u: &Update<'_>) -> String {
        assert_eq!(u.cancel_tones, Some(self.target));
        let step = self
            .state
            .observe(r.owner, r.now, audio::Event::CancelTones(self.target))
            .unwrap();
        self.drain(r, step);
        assert!(u.audio_changed);
        let step =
            r.s.audio_snapshot(&r.b)
                .unwrap()
                .apply(&mut self.state, r.owner, r.now)
                .unwrap();
        self.drain(r, step);
        let on = self.state.tone_on();
        let now = r.now;
        for ms in [149, 150, 250, 500] {
            r.now = now + ms * 1_000_000;
            let step = self
                .state
                .observe(r.owner, r.now, audio::Event::Tick)
                .unwrap();
            self.drain(r, step);
            assert_eq!(self.state.tone_on(), ms < 150);
        }
        format!(
            ",{},{},{},{}",
            u8::from(u.audio_changed),
            u8::from(on),
            u8::from(self.state.tone_on()),
            self.signals.join(";")
        )
    }
}

#[test]
fn original_multi_and_ims_callbacks_through_worker_and_public_view() {
    let output = Command::new("python3")
        .args(["-I", "-B", "tests/python_oracle.py", "worker"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let trace = std::env::var_os("A22X_VOICE_TRACE").is_some();
    let mut total = 0;
    let mut malformed = 0;
    let mut tones = 0;
    for row in std::str::from_utf8(&output.stdout).unwrap().lines() {
        let f: Vec<_> = row.split('|').collect();
        assert_eq!(f.len(), 6);
        let mut w = Worker::new(if f[1] == "0" { ONE } else { TWO });
        w.setup(f[2]);
        let mut lines = f[3].split('/').peekable();
        while let Some(line) = lines.next() {
            let last = lines.peek().is_none();
            let tone = (last && f[4] == "1").then(|| Tone::start(&mut w.r));
            let u = w.line(line);
            if !last {
                continue;
            }
            let mut actual = w.snap(&u);
            if let Some(t) = tone {
                actual.push_str(&t.finish(&mut w.r, &u));
                tones += 1;
            }
            if trace {
                println!("VOICE|{row}|{actual}|{}", u8::from(w.rejected));
            }
            assert_eq!(actual, f[5], "{row}");
            // An invalid caller number is anonymous. A broken leg key or
            // extra fields still invalidate the frame before publication.
            assert_eq!(
                w.rejected,
                matches!(
                    line,
                    "multi 0-1 active" | "multi 1-0 active" | "multi 1-50 active extra words"
                ),
                "{row}"
            );
            if line == "multi 2-51 waiting invalid"
                || line == format!("multi 2-51 waiting {}", "5".repeat(33))
            {
                assert_eq!(actual, "4:3:+5555:0;6:2::0,0,0,0,1,1,1,2");
                let [Some(waiting), None] = u.announce else {
                    panic!("expected exactly one anonymous waiting call: {row}");
                };
                let primary = w.primary.unwrap();
                assert_ne!(primary, waiting);
                assert_eq!(w.legs, [(A, primary), (B, waiting)]);
                assert_eq!(w.r.b.object(waiting).unwrap().owner, w.r.owner);
                malformed += 1;
            }
            total += 1;
        }
    }
    assert_eq!((total, malformed, tones), (542, 4, 6));
    eprintln!("paired worker steps={total} malformed_waiting={malformed} active_tone={tones}");
}
