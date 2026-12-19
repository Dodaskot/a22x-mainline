//! Synthetic public method results, delivery errors and DTMF across both legs.
use super::*;
use d18::{Args, Context, Interface, Path as Endpoint, Route};

fn invoke<'a>(
    r: &mut Rig,
    id: Option<Id>,
    method: &'a str,
    args: Args<'a>,
) -> Result<Update<'a>, Error> {
    let (path, iface) = if let Some(id) = id {
        (Endpoint::Call(Some(id)), Interface::Call)
    } else {
        (Endpoint::Modem(r.owner.slot), Interface::Voice)
    };
    let ctx = Context {
        per_sim: true,
        ..Default::default()
    };
    let Route::Voice(call) = d18::call(ctx, path, iface, method, args)? else {
        panic!()
    };
    r.serial += 1;
    r.s.voice_call(&mut r.b, r.owner, r.serial, r.now, call)
}

fn setup(line: Binding, stage: &str) -> Worker {
    let mut w = Worker::new(line);
    match stage {
        "empty" => return w,
        "draft" => {
            w.primary = Some(w.r.draft());
            return w;
        }
        "dial" => {
            w.setup("dial");
            return w;
        }
        _ => w.setup("active"),
    }
    if stage != "single" {
        let _ = w.line("multi 1-50 active");
    }
    if matches!(stage, "waiting" | "swapped") {
        let _ = w.line("multi 2-51 waiting +555");
    }
    if stage == "swapped" {
        let _ = w.line("multi 1-50 held");
        let _ = w.line("multi 2-51 active");
    }
    w
}

fn state(r: &Rig) -> String {
    let mut ids = r.s.list(&r.b, ONE).unwrap();
    ids.extend(r.s.list(&r.b, TWO).unwrap());
    ids.sort_unstable();
    let index = |id: Option<Id>| id.map_or(0, |id| ids.iter().position(|i| *i == id).unwrap() + 1);
    let current = [ONE, TWO]
        .into_iter()
        .filter_map(|line| r.s.current_call(&r.b, line).unwrap())
        .collect::<Vec<_>>();
    assert!(current.len() <= 1);
    let snapshot = r.s.audio_snapshot(&r.b).unwrap();
    let a = snapshot.calls();
    let phases = ids
        .iter()
        .map(|&id| {
            format!(
                "{}:{}:{}",
                r.state(id).mm(),
                u8::from(r.s.can_hold(&r.b, id)),
                u8::from(a.list.iter().any(|c| c.id == id && c.closing))
            )
        })
        .collect::<Vec<_>>()
        .join(";");
    format!(
        "{phases},{},{},{}",
        index(a.multi_pending),
        u8::from(a.multi_draining),
        index(current.first().copied())
    )
}

impl Tone {
    fn after_control(mut self, r: &mut Rig, u: &Update<'_>) -> String {
        if let Some(id) = u.cancel_tones {
            let step = self
                .state
                .observe(r.owner, r.now, audio::Event::CancelTones(id))
                .unwrap();
            self.drain(r, step);
        }
        if u.audio_changed {
            let step =
                r.s.audio_snapshot(&r.b)
                    .unwrap()
                    .apply(&mut self.state, r.owner, r.now)
                    .unwrap();
            self.drain(r, step);
        }
        let start = r.now;
        let mut playing = String::new();
        for ms in [0, 150, 250, 400] {
            r.now = start + ms * 1_000_000;
            let step = self
                .state
                .observe(r.owner, r.now, audio::Event::Tick)
                .unwrap();
            self.drain(r, step);
            playing.push(if self.state.tone_on() { '1' } else { '0' });
        }
        format!("{playing},{}", self.signals.join(";"))
    }
}

fn control(w: &mut Worker, op: &str, delivery: &str) -> [String; 4] {
    let r = &mut w.r;
    let ids = r.s.list(&r.b, r.owner).unwrap();
    let tone = Tone::start(r);
    let (id, method, args) = match op {
        "h1" => (Some(ids[0]), "A22xSetHeld", Args::Flag(true)),
        "h2" => (Some(ids[1]), "A22xSetHeld", Args::Flag(true)),
        "r1" => (Some(ids[0]), "A22xSetHeld", Args::Flag(false)),
        "a2" => (Some(ids[1]), "Accept", Args::Empty),
        "d1" => (Some(ids[0]), "Hangup", Args::Empty),
        "d2" => (Some(ids[1]), "Hangup", Args::Empty),
        "switch" => (None, "HoldAndAccept", Args::Empty),
        "replace" => (None, "HangupAndAccept", Args::Empty),
        "all" => (None, "HangupAll", Args::Empty),
        _ => panic!(),
    };
    let t = token(invoke(r, id, method, args).unwrap());
    let mut writes = Vec::new();
    let update =
        r.s.dispatch_ims(&mut r.b, t, r.now, |binding, serial, cmd| {
            if delivery == "absent" {
                return Err(Error::Rejected);
            }
            let key = ims::Key {
                binding,
                serial: serial + OFFSET,
            };
            let delivery = w.client.send(binding, key.serial, r.now, cmd, |bytes| {
                writes.push(
                    std::str::from_utf8(bytes)
                        .unwrap()
                        .trim_end()
                        .replace(' ', ":"),
                );
                match delivery {
                    "write" => Err(std::io::ErrorKind::BrokenPipe.into()),
                    "flush" => Err(std::io::ErrorKind::WriteZero.into()),
                    "written" => Ok(bytes.len()),
                    _ => panic!(),
                }
            })?;
            Ok(ims::Receipt {
                key,
                serial: Some(serial),
                delivery,
            })
        })
        .unwrap();
    assert_eq!(writes.len(), usize::from(delivery != "absent"));
    let status = update
        .reply
        .unwrap()
        .result
        .map_or_else(Error::mm, |()| "ok");
    let uncertain = matches!(delivery, "write" | "flush");
    assert_eq!(r.s.uncertain(), uncertain.then_some(t));
    if uncertain {
        assert_eq!(update.cancel_tones, Some(tone.target));
        for id in ids {
            assert!(r.s.action_pending(id));
        }
        assert!(r.s.take_ims(&r.b, t, r.now).is_err());
        assert!(r.req(R::HangupAll).is_err());
    }
    [
        status.into(),
        writes.join(";"),
        state(r),
        tone.after_control(r, &update),
    ]
}

fn modem(w: &mut Worker, target: Binding, op: &str) -> Result<(), Error> {
    let r = &mut w.r;
    r.owner = target;
    let (method, args) = match op {
        "list" => ("ListCalls", Args::Empty),
        "invalid" | "type" | "unsupported" | "create" => {
            let mut fields = vec![(
                "number",
                match op {
                    "type" => None,
                    "invalid" => Some("5x5"),
                    _ => Some("+555"),
                },
            )];
            if op == "unsupported" {
                fields.push(("extra", Some("x")));
            }
            let u = invoke(r, None, "CreateCall", Args::Fields(&fields))?;
            assert!(u.intent.is_none() && u.created.is_some());
            return Ok(());
        }
        "delete" => ("DeleteCall", Args::Target(w.primary)),
        "all" => ("HangupAll", Args::Empty),
        "switch" => ("HoldAndAccept", Args::Empty),
        "replace" => ("HangupAndAccept", Args::Empty),
        _ => panic!(),
    };
    let u = invoke(r, None, method, args)?;
    assert!(u.intent.is_none());
    if op == "list" {
        assert_eq!(u.calls.unwrap(), r.s.list(&r.b, target)?);
    }
    Ok(())
}

fn mixed(w: &mut Worker, present: bool, packet: &str) -> [String; 2] {
    w.r.s.set_gate(Gate { present, ..gate() });
    let bytes = (0..packet.len())
        .step_by(2)
        .map(|p| u8::from_str_radix(&packet[p..p + 2], 16).unwrap())
        .collect::<Vec<_>>();
    let refused = match w.r.frame(1, &bytes) {
        Ok(u) => {
            assert!(u.intent.is_none() && u.reply.is_none() && u.announce == [None; 2]);
            assert!(!u.audio_changed && u.cs_transitions == [None; 2]);
            u.tone_refused
        }
        Err(Error::WrongState) if !present => false,
        Err(e) => panic!("unexpected {packet} {e:?}"),
    };
    assert_eq!(w.r.s.cursor(w.r.owner), Ok(Some(1)));
    assert_eq!(w.r.frame(1, &bytes).err(), Some(Error::Stale));
    [state(&w.r), u8::from(refused).to_string()]
}

fn raw_pair(w: &mut Worker, source: Binding, packet: &str) -> [String; 4] {
    struct Sink(Binding, usize);
    impl PollSink for Sink {
        fn ussd_poll(&mut self) -> Result<(), Error> {
            Ok(())
        }
        fn radio_fault(&mut self) {
            panic!("unexpected reader fault");
        }
        fn sms_reply(&mut self, line: Binding, _: cs::wire::Frame<'_>) -> bool {
            assert_eq!(line, TWO);
            false
        }
        fn voice(&mut self, line: Binding, result: Result<Update<'static>, Error>) {
            assert_eq!(line, self.0);
            let u = result.unwrap();
            assert!(u.intent.is_none() && u.reply.is_none() && u.announce == [None; 2]);
            assert!(!u.audio_changed && u.cancel_tones.is_none() && u.cs_transitions == [None; 2]);
            self.1 += usize::from(u.tone_refused);
        }
    }
    let bytes = (0..packet.len())
        .step_by(2)
        .map(|p| u8::from_str_radix(&packet[p..p + 2], 16).unwrap())
        .collect::<Vec<_>>();
    let rows = [Row {
        sequence: 1,
        bytes: &bytes,
    }];
    let feed = |line| (line, Poll::Rows(if line == source { &rows } else { &[] }));
    let mut sink = Sink(source, 0);
    let r = &mut w.r;
    let initial = state(r);
    for count in [1, 0] {
        let n =
            r.s.poll_pair(&mut r.b, r.now, feed(ONE), feed(TWO), &mut sink)
                .unwrap();
        assert_eq!(n.into_iter().sum::<usize>(), count);
        assert_eq!(state(r), initial);
    }
    let cursor = |line| r.s.cursor(line).unwrap().unwrap().to_string();
    [state(r), sink.1.to_string(), cursor(ONE), cursor(TWO)]
}

#[test]
fn uncertain_rejection_on_other_line_cannot_cancel_active_queue() {
    for (owner, other) in [(ONE, TWO), (TWO, ONE)] {
        let mut w = setup(owner, "primary");
        let r = &mut w.r;
        let tone = Tone::start(r);
        r.owner = other;
        let _ = r.notice(N::Publish(E::Ready), None).unwrap();
        let u = r.send(E::Incoming(None));
        assert_eq!(u.automatic, Some(Automatic::Busy));
        let t = token(r.req(Request::Automatic(Automatic::Busy)).unwrap());
        assert!(matches!(r.start(t), ims::Command::Busy));
        let u = r.finish(t, Outcome::Unknown);
        assert!(u.cancel_tones.is_none() && !u.audio_changed);
        assert_eq!(r.s.uncertain(), Some(t));
        let refusal = r.frame(1, &[128, 1, 2, 2, 8, 3, 1, 0]).unwrap();
        assert!(!refusal.tone_refused);
        assert!(refusal.intent.is_none() && refusal.cancel_tones.is_none());
        r.owner = owner;
        assert_eq!(
            tone.after_control(r, &u),
            "1010,16040100050000;16040100060000"
        );
    }
}

#[test]
fn ambiguous_single_hangup_cancels_only_its_active_tones() {
    for owner in [ONE, TWO] {
        let mut w = setup(owner, "single");
        let r = &mut w.r;
        let tone = Tone::start(r);
        let t = token(r.req(R::Hangup(tone.target)).unwrap());
        assert!(matches!(r.start(t), ims::Command::Hangup));
        let u = r.finish(t, Outcome::Unknown);
        assert_eq!(u.cancel_tones, Some(tone.target));
        assert!(u.audio_changed && r.s.action_pending(tone.target));
        assert_eq!(r.s.uncertain(), Some(t));
        assert_eq!(tone.after_control(r, &u), "1000,16040100050000");
    }
}

#[test]
fn original_dispatch_failure_and_mixed_ims_cs_frames() {
    let output = Command::new("python3")
        .args(["-I", "-B", "tests/public_oracle.py"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let trace = std::env::var_os("A22X_VOICE_TRACE").is_some();
    let mut counts = [0; 4];
    let mut changes = [0; 4];
    for row in std::str::from_utf8(&output.stdout).unwrap().lines() {
        let f: Vec<_> = row.split('|').collect();
        let line = |v: &str| if v == "0" { ONE } else { TWO };
        let mut w = setup(line(f[1]), f[2]);
        let (kind, actual) = match f[0] {
            "F" => (0, control(&mut w, f[3], f[4]).to_vec()),
            "V" => {
                let result = modem(&mut w, line(f[3]), f[4]).map_or_else(Error::mm, |()| "ok");
                (1, vec![result.into(), state(&w.r)])
            }
            "M" => (2, mixed(&mut w, f[3] == "1", f[4]).to_vec()),
            "X" => (3, raw_pair(&mut w, line(f[3]), f[4]).to_vec()),
            _ => panic!(),
        };
        if trace {
            println!("VOICE|{row}|{}", actual.join("|"));
        }
        match (f[0], f[2], f[4]) {
            ("F", stage, "write" | "flush") => {
                assert_eq!(f[5], "Failed");
                assert_eq!(actual[0], "Timeout");
                assert_eq!(actual[1], f[6]);
                let expected = match stage {
                    "primary" => ("4:1:0,0,0,1", "4:0:0,0,0,1"),
                    "waiting" => ("4:0:0;6:0:0,0,0,1", "4:0:0;6:0:0,0,0,1"),
                    "swapped" => ("5:1:0;4:1:0,0,0,2", "5:0:0;4:0:0,0,0,2"),
                    _ => panic!(),
                };
                assert_eq!((f[7], actual[2].as_str()), expected);
                assert_eq!(f[8], "1010,16040100050000;16040100060000");
                assert_eq!(actual[3], "1000,16040100050000");
                changes[kind] += 1;
            }
            ("V", stage, "create") if stage != "empty" => {
                assert_eq!(f[5], "Failed");
                assert_eq!(f[5..], actual, "{row}");
            }
            _ => assert_eq!(f[5..], actual, "{row}"),
        }
        counts[kind] += 1;
    }
    assert_eq!(counts, [128, 108, 264, 100]);
    eprintln!("paired dispatch {counts:?} changes={changes:?}");
    assert_eq!(changes, [64, 0, 0, 0]);
}
