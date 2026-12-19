//! Replay complete per-SIM dispatch, receipt, timer and CALLS sequences.
//! Paths are numbered by creation order in each implementation.
mod support;
use a22x_telephony::backend::{Action, Change, Direction};
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use support::*;

struct Session {
    r: Rig,
    ids: Vec<Id>,
    seq: u64,
    gate: Gate,
    media: audio::State,
    media_started: bool,
    fail_read: bool,
    commands: Vec<String>,
    added: Vec<Id>,
    stages: Vec<String>,
}
impl Session {
    fn new(line: Binding, multi: bool) -> Self {
        Self {
            r: Rig::with_groups(line, multi, false),
            ids: vec![],
            seq: 0,
            gate: gate(),
            media: audio::State::new(line),
            media_started: false,
            fail_read: false,
            commands: vec![],
            added: vec![],
            stages: vec![],
        }
    }
    fn path(&self, id: Id) -> usize {
        self.ids.iter().position(|x| *x == id).unwrap() + 1
    }
    fn apply_audio(&mut self, mut update: audio::Update) {
        for _ in 0..12 {
            let Some(effect) = update.effect.take() else {
                break;
            };
            if let audio::Command::Dtmf { signal, .. } = effect.command {
                use std::fmt::Write;
                let mut cmd = String::from("raw ");
                for v in signal.encode(&mut [0; 7]) {
                    write!(cmd, "{v:02x}").unwrap()
                }
                self.commands.push(cmd);
            }
            update = self
                .media
                .observe(
                    self.r.owner,
                    self.r.now,
                    audio::Event::Completed {
                        ticket: effect.ticket,
                        outcome: Outcome::Confirmed,
                        status: None,
                    },
                )
                .unwrap();
        }
        assert!(update.effect.is_none());
        self.gate.tone_on = self.media.tone_on();
        self.r.s.set_gate(self.gate);
    }

    fn sync_audio(&mut self) {
        let snap = self.r.s.audio_snapshot(&self.r.b).unwrap();
        let u = snap
            .apply(&mut self.media, self.r.owner, self.r.now)
            .unwrap();
        self.apply_audio(u);
    }

    fn tones(&mut self, tones: &str) -> Result<(), Error> {
        self.media_started = true;
        self.sync_audio();
        let call = self.ids[0];
        let intent = self
            .r
            .req(Request::SendDtmf { call, tones })?
            .intent
            .unwrap();
        let u = self
            .r
            .s
            .send_tone(&self.r.b, &mut self.media, self.r.now, intent)?;
        self.apply_audio(u);
        Ok(())
    }
    fn write(&mut self, mut u: Update<'_>) {
        if u.tone_refused {
            self.stages.push("tone-refused".to_owned());
        }
        self.added.extend(u.announce.into_iter().flatten());
        let Some(intent) = u.intent.take() else {
            return;
        };
        let Intent::Cs(intent) = intent else {
            panic!("unexpected bearer")
        };
        let r = &mut self.r;
        r.s.check_cs(&r.b, r.now, &intent).unwrap();
        let reply = match intent {
            cs::Intent::Read(read) => {
                self.commands.push("raw 020602".into());
                if !std::mem::take(&mut self.fail_read) {
                    return;
                }
                r.event(Event::Cs(cs::Event::ReadFailed { token: read.token }))
                    .unwrap()
            }
            cs::Intent::Submit {
                binding,
                serial,
                ticket,
            } => {
                let cmd = match ticket.action() {
                    Action::Start => format!(
                        "dial{} {}",
                        if binding == ONE { "" } else { "1" },
                        r.b.object(ticket.object()).unwrap().number
                    ),
                    Action::Answer => "answer".into(),
                    Action::Hangup => "hangup".into(),
                    _ => panic!(),
                };
                self.commands.push(cmd);
                let u = r.cs_write(ticket);
                if let Some(reply) = u.reply {
                    assert_eq!(
                        (reply.serial, reply.binding, reply.result),
                        (serial, binding, Ok(()))
                    );
                }
                u
            }
            cs::Intent::Manage(c) => {
                use std::fmt::Write;
                let mut cmd = String::from("raw 0c0703");
                for v in c.operation.body() {
                    write!(cmd, "{v:02x}").unwrap()
                }
                self.commands.push(cmd);
                let u = r
                    .event(Event::Cs(cs::Event::Management {
                        serial: c.serial,
                        outcome: Outcome::Confirmed,
                    }))
                    .unwrap();
                assert_eq!(
                    u.reply,
                    Some(cs::Reply {
                        binding: c.binding,
                        serial: c.serial,
                        result: Ok(())
                    })
                );
                u
            }
            _ => panic!(),
        };
        assert!(reply.intent.is_none());
        self.added.extend(reply.announce.into_iter().flatten());
    }

    fn step(&mut self, op: &str, packet: &str) -> String {
        self.commands.clear();
        self.added.clear();
        self.stages.clear();
        let owner = self.r.owner;
        let mut result = String::from("ok");
        if !packet.is_empty() {
            self.seq += 1;
            let data: Vec<_> = (0..packet.len())
                .step_by(2)
                .map(|p| u8::from_str_radix(&packet[p..p + 2], 16).unwrap())
                .collect();
            let frame = cs::wire::Frame::new(self.seq, &data).unwrap();
            let outcome = self.r.s.observe_with_roster(
                &mut self.r.b,
                owner,
                self.r.now,
                Event::Cs(cs::Event::Frame(frame)),
                &mut |event| match event {
                    cs::RosterEvent::Audio(batch) => {
                        let snap = AudioSnapshot::from_cs(batch).unwrap();
                        let calls = snap.calls();
                        let phases = calls
                            .list
                            .iter()
                            .map(|c| (c.phase as i32).to_string())
                            .collect::<String>();
                        self.stages.push(format!(
                            "audio:{phases}:{}:{}",
                            u8::from(calls.cs_action),
                            u8::from(calls.cs_closing)
                        ));
                    }
                    cs::RosterEvent::Changed {
                        binding,
                        switching,
                        closing,
                    } => {
                        assert_eq!(binding, owner);
                        self.stages.push(format!(
                            "changed:{}:{}",
                            u8::from(switching),
                            u8::from(closing)
                        ));
                    }
                },
            );
            match outcome {
                Ok(u) => self.write(u),
                Err(Error::Protocol | Error::Stale) if matches!(op, "bad" | "truncated") => (),
                Err(Error::WrongState) if op == "pair" => (),
                Err(e) => panic!("unexpected error {op} {e:?}"),
            }
        } else if op == "single" {
            assert!(self.ids.is_empty());
        } else if let Some(ms) = op.strip_prefix("wait") {
            self.r.now += ms.parse::<u64>().unwrap() * 1_000_000;
            let u = self.r.event(Event::Tick).unwrap();
            self.write(u);
            if self.media_started {
                let step = self
                    .media
                    .observe(owner, self.r.now, audio::Event::Tick)
                    .unwrap();
                self.apply_audio(step);
            }
        } else if let Some(keys) = op.strip_prefix("key") {
            if self.tones(keys).is_err() {
                result = "error".into();
            }
        } else if matches!(op, "noaudio" | "blocked") {
            self.gate.local_audio_ready &= op != "noaudio";
            self.gate.blocked |= op == "blocked";
            self.r.s.set_gate(self.gate);
        } else if op == "fail" {
            self.fail_read = true;
        } else if op == "offline" {
            self.r.s.registration(owner, false, false, false).unwrap();
        } else {
            let op = if let Some(other) = op.strip_prefix("other") {
                self.r.owner = if owner == ONE { TWO } else { ONE };
                other
            } else {
                op
            };
            let get = |i: usize| self.ids[i - 1];
            let request = if op == "list" {
                Request::ListCalls
            } else {
                match op {
                    "create" => R::Create("+55 55"),
                    "query" => R::CallWaitingQuery,
                    "all" => R::HangupAll,
                    "switch" => R::HoldAndAccept,
                    "replace" => R::HangupAndAccept,
                    "del1" => R::Delete(get(1)),
                    "del2" => R::Delete(get(2)),
                    _ => {
                        let id = get(op[1..].parse().unwrap());
                        match op.as_bytes()[0] {
                            b's' => R::Start(id),
                            b'a' => R::Answer(id),
                            b'd' => R::Hangup(id),
                            b'h' => R::SetHeld(id, true),
                            b'r' => R::SetHeld(id, false),
                            _ => panic!("unknown operation {op}"),
                        }
                    }
                }
                .into()
            };
            match self.r.req(request) {
                Ok(u) => {
                    if let Some(ids) = &u.calls {
                        result = format!(
                            "list:{}",
                            ids.iter()
                                .map(|id| self.path(*id).to_string())
                                .collect::<Vec<_>>()
                                .join(",")
                        );
                    }
                    if u.created.is_some() {
                        result = format!("created:{}", self.ids.len() + 1);
                    }
                    self.write(u);
                }
                Err(_) => result = "error".into(),
            }
            self.r.owner = owner;
        }
        if self.media_started {
            self.sync_audio();
        }
        let mut changes = Vec::new();
        let mut notifications = Vec::new();
        for change in self.r.b.drain().collect::<Vec<_>>() {
            match change {
                Change::Added {
                    id,
                    owner: line,
                    state: State::Call(state, why),
                    ..
                } => {
                    assert_eq!(line, owner);
                    self.ids.push(id);
                    if state == Phase::Waiting {
                        changes.push(format!("{}:0:6:{}", self.path(id), why as u32));
                    }
                }
                Change::State {
                    id,
                    owner: line,
                    old: State::Call(old, _),
                    new: State::Call(state, why),
                } => {
                    assert_eq!(line, owner);
                    changes.push(format!(
                        "{}:{}:{}:{}",
                        self.path(id),
                        old.mm(),
                        state.mm(),
                        why as u32
                    ));
                }
                Change::Removed {
                    id, owner: line, ..
                } => {
                    notifications.push(format!("CallDeleted:{}:{}", line.slot as u8, self.path(id)))
                }
                Change::Number { .. } => (),
                _ => panic!("unexpected change"),
            }
        }
        for id in &self.added {
            notifications.push(format!("CallAdded:{}:{}", owner.slot as u8, self.path(*id)));
        }
        let mut calls = Vec::new();
        for line in [ONE, TWO] {
            for id in self.r.s.list(&self.r.b, line).unwrap() {
                let o = self.r.b.object(id).unwrap();
                calls.push(format!(
                    "{}:{}:{}:{}:{}:{}:{}:{}:{}",
                    self.path(id),
                    line.slot as u8,
                    if o.direction == Direction::Incoming {
                        1
                    } else {
                        2
                    },
                    self.r.state(id).mm(),
                    self.r.why(id) as u32,
                    o.number,
                    u8::from(self.r.s.can_hold(&self.r.b, id)),
                    u8::from(self.r.s.pending(id)),
                    u8::from(self.r.s.action_pending(id))
                ));
            }
        }
        [
            result,
            self.commands.join(";"),
            changes.join(";"),
            notifications.join(";"),
            calls.join(";"),
        ]
        .join("/")
    }
}

#[test]
fn paired_cs_calls() {
    let mut child = Command::new("python3")
        .args(["-I", "-B", "tests/cs_oracle.py"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut scenario = None;
    let trace = std::env::var_os("A22X_VOICE_TRACE").is_some();
    let mut count = 0;
    let mut differences = 0;
    let mut first_switch = String::new();
    for row in BufReader::new(child.stdout.take().unwrap()).lines() {
        let line = row.unwrap();
        let f: Vec<_> = line.split('|').collect();
        if f[3] == "0" {
            scenario = Some(Session::new(
                if f[1] == "0" { ONE } else { TWO },
                f[4] != "single",
            ));
        }
        let session = scenario.as_mut().unwrap();
        let actual = session.step(f[4], f[5]);
        let stages = session.stages.join(";");
        assert_eq!(stages, f[7], "{line}");
        if trace {
            println!("VOICE|{line}|{actual}|{stages}");
        }
        // The D18 timer releases its action flag at 3000 ms. After the last
        // read expires at 3200 ms it permits the same switch to be submitted
        // again. Keep both Rust legs fenced until the new roster arrives.
        match (f[2], f[3], f[4]) {
            ("28", "8", "wait1000") | ("28", "9", "wait200") => {
                let expected = |busy| {
                    format!(
                        "ok////1:{0}:2:4:3:+5555:0:1:{busy};2:{0}:1:6:2:555:0:0:{busy}",
                        f[1]
                    )
                };
                assert_eq!(f[6], expected(0));
                assert_eq!(actual, expected(1));
                differences += 1;
            }
            ("28", "10", "switch") => {
                assert_eq!(f[6], first_switch);
                assert_eq!(
                    actual,
                    format!("error////{}", first_switch.rsplit('/').next().unwrap())
                );
                differences += 1;
            }
            _ => {
                assert_eq!(actual, f[6], "{line}");
                if f[2] == "28" && f[3] == "5" {
                    assert!(actual.starts_with("ok/raw 0c070304ff"));
                    first_switch = actual;
                }
            }
        }
        count += 1;
    }
    assert!(child.wait().unwrap().success());
    eprintln!("paired CS steps={count} differences={differences}");
    assert_eq!(count, 1094);
    assert_eq!(differences, 6);
}
