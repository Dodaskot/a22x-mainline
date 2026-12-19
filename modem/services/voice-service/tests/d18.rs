//! Exercise D18 through the public object store and the actual CS, IMS and
//! keyed-tone handoff APIs. The sink only acknowledges in-memory commands.
mod support;
use a22x_telephony::backend::{Action, Change};
use d18::{Args, Context, Interface, Path, Route};
use std::fmt::Write;
use std::process::Command;
use support::*;

fn delegate(f: &[&str]) -> Result<Vec<String>, Error> {
    use d18::{Bearer, Fault, Mixer, Port};
    let flags: u32 = f[1].parse().unwrap();
    let ctx = Context {
        claiming: flags & 1 != 0,
        data2: flags & 2 != 0,
        authority: flags & 4 != 0,
        per_sim: flags & 8 != 0,
        mms_active: flags & 16 != 0,
        mms_reserved: flags & 32 != 0,
        connected: flags & 64 != 0,
    };
    let path = match f[2] {
        "m0" => Path::Modem(Slot::One),
        "m1" => Path::Modem(Slot::Two),
        "sim1" => Path::Sim(Slot::One),
        "sim2" => Path::Sim(Slot::Two),
        "root" => Path::Root,
        "other" => Path::SecondaryBearer,
        _ => Path::Other,
    };
    let iface = match f[3] {
        "test.Sim" => Interface::Sim,
        "test.Sms" => Interface::Sms,
        "test.Modem.Messaging" => Interface::Messaging,
        "test.Modem.Modem3gpp.Ussd" => Interface::Ussd,
        "test.Bearer" => Interface::Bearer,
        "audio" => Interface::Audio,
        "authority" => Interface::Authority,
        _ => Interface::Other,
    };
    let args = match f[5] {
        "1" | "0" => Args::Flag(f[5] == "1"),
        "default" => Args::Bearer(Bearer::Default),
        "/" => Args::Bearer(Bearer::All),
        "foreign" => Args::Bearer(Bearer::Foreign),
        "mms" => Args::Bearer(Bearer::Mms),
        "-" => Args::Delegated,
        s => {
            let (allowed, preferred) = s.split_once(',').unwrap();
            Args::Modes(allowed.parse().unwrap(), preferred.parse().unwrap())
        }
    };
    let Route::Delegate(port) = d18::call(ctx, path, iface, f[4], args)? else {
        panic!()
    };
    port.dispatch(|p| {
        let reply = if matches!(
            p,
            Port::Data2 | Port::Authority | Port::Sim | Port::Ussd | Port::PendingSend
        ) {
            "deferred"
        } else {
            "ok"
        };
        let trace = match p {
            Port::Data2 => "data2".to_owned(),
            Port::Authority => "authority".to_owned(),
            Port::Audio(mixer) => match (mixer, mixer.request(43)) {
                (Mixer::Speaker(v), audio::Request::SetSpeaker(on)) if v == on => {
                    format!("SetSpeaker{}", u8::from(on))
                }
                (Mixer::Mute(v), audio::Request::SetMute(on)) if v == on => {
                    format!("SetMute{}", u8::from(on))
                }
                (
                    Mixer::Bluetooth(v),
                    audio::Request::SetBluetooth {
                        on,
                        monotonic_ns: 43,
                    },
                ) if v == on => format!("SetBluetooth{}", u8::from(on)),
                _ => panic!(),
            },
            Port::Sim => "sim".to_owned(),
            Port::Ussd => "ussd".to_owned(),
            Port::CreateMessage => "types,message".to_owned(),
            Port::PendingSend => "send".to_owned(),
            Port::Message => "message".to_owned(),
            Port::ManagedObjects => "managed".to_owned(),
            Port::Enable(v) => match flags {
                128 => return Err(Fault::DataPolicy),
                256 => return Err(Fault::Core(Error::Aborted)),
                512 => return Err(Fault::Failed),
                _ => format!("enable{}", u8::from(v)),
            },
            Port::ListBearers => "check,paths".to_owned(),
            Port::Status => "status".to_owned(),
            Port::SimpleConnect => "simple".to_owned(),
            Port::BearerConnect => "bearer".to_owned(),
            Port::Disconnect {
                clear_reconnect: true,
            } => "note,clear-close".to_owned(),
            Port::Disconnect {
                clear_reconnect: false,
            } => "note,close".to_owned(),
            Port::Modes(m) => format!("modes{m}"),
        };
        Ok(vec![reply.to_owned(), trace])
    })
}

fn setup(line: Binding, setup: &str) -> Rig {
    let (route, stage) = setup.split_once('-').unwrap();
    let mut r = Rig::new(line, true);
    let ims = route == "i";
    if ims {
        r.online();
    }
    if stage == "empty" {
        return r;
    }
    if matches!(stage, "incoming" | "answer") {
        let id = if ims {
            r.incoming()
        } else {
            let _ = r.frame(1, &[2, 2, 3]).unwrap();
            r.s.list(&r.b, line).unwrap()[0]
        };
        if stage == "answer" {
            let u = r.req(R::Answer(id)).unwrap();
            if ims {
                let _ = r.write(token(u));
            } else {
                let _ = r.cs_write(ticket(u));
            }
        }
        return r;
    }
    let id = r.draft();
    if stage == "draft" {
        return r;
    }
    let u = r.req(R::Start(id)).unwrap();
    if ims {
        let t = token(u);
        let _ = r.write(t);
        if stage == "dial" {
            return r;
        }
        let _ = r.out(
            t.serial,
            match stage {
                "alert" => CallEvent::Ringing,
                "ended" => CallEvent::Ended("busy".to_owned()),
                _ => CallEvent::Active,
            },
        );
        if matches!(stage, "alert" | "ended" | "active") {
            return r;
        }
        let _ = r.leg(A, LegState::Active, None);
        if stage == "group" {
            return r;
        }
        if stage == "held" {
            let _ = r.leg(A, LegState::Held, Some("manual"));
            return r;
        }
        r.waiting();
        match stage {
            "swapped" => {
                let _ = r.leg(A, LegState::Held, None);
                let _ = r.leg(B, LegState::Active, None);
            }
            "switch" | "draining" => {
                let t = token(
                    r.req(if stage == "switch" {
                        R::HoldAndAccept
                    } else {
                        R::HangupAll
                    })
                    .unwrap(),
                );
                let _ = r.write(t);
            }
            "pair" => {}
            _ => panic!("{stage}"),
        }
    } else {
        let _ = r.cs_write(ticket(u));
        if stage == "dial" {
            return r;
        }
        if matches!(stage, "alert" | "ended") {
            let _ = r
                .frame(1, &[2, 5, 3, 0, 0, 1, if stage == "alert" { 1 } else { 4 }])
                .unwrap();
            return r;
        }
        let _ = r.frame(1, &[2, 6, 2, 1, 0, 0, 1, 1, 1, 0, 0, 0]).unwrap();
        if matches!(stage, "pair" | "swapped") {
            let _ = r.frame(2, &[2, 2, 3]).unwrap();
            let mut rows = [
                2, 6, 2, 2, 0, 0, 1, 1, 1, 0, 0, 0, 0, 0, 2, 0, 6, 0, 3, 0, b'5', b'5', b'5',
            ];
            let _ = r.frame(3, &rows).unwrap();
            if stage == "swapped" {
                rows[8] = 2;
                rows[16] = 1;
                let _ = r.frame(4, &rows).unwrap();
            }
        } else if stage == "held" {
            let _ = r.frame(2, &[2, 6, 2, 1, 0, 0, 1, 1, 2, 0, 0, 0]).unwrap();
        } else {
            assert_eq!(stage, "active");
        }
    }
    r
}

fn raw(mut text: String, bytes: &[u8]) -> String {
    for b in bytes {
        write!(text, "{b:02x}").unwrap();
    }
    text
}

fn apply_audio(r: &Rig, media: &mut audio::State, mut u: audio::Update, output: &mut Vec<String>) {
    for _ in 0..12 {
        let Some(effect) = u.effect.take() else {
            return;
        };
        if let audio::Command::Dtmf { signal, .. } = effect.command {
            output.push(raw("raw ".to_owned(), signal.encode(&mut [0; 7])));
        }
        u = media
            .observe(
                r.owner,
                r.now,
                audio::Event::Completed {
                    ticket: effect.ticket,
                    outcome: Outcome::Confirmed,
                    status: None,
                },
            )
            .unwrap();
    }
    panic!("audio effects did not settle")
}

fn complete(
    r: &mut Rig,
    intent: Intent<'_>,
    output: &mut Vec<String>,
) -> Result<Update<'static>, Error> {
    match intent {
        Intent::Cs(intent) => {
            r.s.check_cs(&r.b, r.now, &intent)?;
            match intent {
                cs::Intent::Submit {
                    ticket, binding, ..
                } => {
                    output.push(match ticket.action() {
                        Action::Start => format!(
                            "dial{} {}",
                            if binding == ONE { "" } else { "1" },
                            r.b.object(ticket.object()).unwrap().number
                        ),
                        Action::Answer => "answer".into(),
                        Action::Hangup => "hangup".into(),
                        _ => panic!(),
                    });
                    let u = r.cs_write(ticket);
                    assert!(r.s.check_cs(&r.b, r.now, &intent).is_err());
                    Ok(u)
                }
                cs::Intent::Manage(ref c) => {
                    output.push(raw("raw 0c0703".into(), &c.operation.body()));
                    let u = r.event(Event::Cs(cs::Event::Management {
                        serial: c.serial,
                        outcome: Outcome::Confirmed,
                    }))?;
                    assert!(r.s.check_cs(&r.b, r.now, &intent).is_err());
                    Ok(u)
                }
                _ => panic!(),
            }
        }
        Intent::Ims(t) => {
            let u =
                r.s.dispatch_ims(&mut r.b, t, r.now, |binding, serial, cmd| {
                    output.push(match cmd {
                        ims::Command::Dial(number) => format!("ims call @1 {number}"),
                        ims::Command::Answer => "ims answer".into(),
                        ims::Command::Hangup => "ims hangup".into(),
                        ims::Command::DropAll => "ims multi drop-all".into(),
                        ims::Command::Multi { action, key } => {
                            format!("ims multi {action:?} {}-{}", key.position, key.serial)
                                .to_lowercase()
                        }
                        _ => panic!(),
                    });
                    Ok(ims::Receipt {
                        key: ims::Key {
                            binding,
                            serial: 100 + serial,
                        },
                        serial: Some(serial),
                        delivery: ims::Delivery::Written,
                    })
                })?;
            assert!(r.s.take_ims(&r.b, t, r.now).is_err());
            Ok(u)
        }
        Intent::Tone { .. } => {
            let mut media = audio::State::new(r.owner);
            let u =
                r.s.audio_snapshot(&r.b)?
                    .apply(&mut media, r.owner, r.now)?;
            apply_audio(r, &mut media, u, output);
            let u = r.s.send_tone(&r.b, &mut media, r.now, intent)?;
            apply_audio(r, &mut media, u, output);
            Ok(Update::default())
        }
        Intent::CsFallback(_) => panic!("no implicit fallback"),
    }
}

fn object(ids: &[Id], text: &str) -> Option<Id> {
    ids.get(text.parse::<usize>().unwrap() - 1).copied()
}

fn voice<'a>(
    ids: &[Id],
    shared: Option<Binding>,
    target: &str,
    method: &'a str,
    value: &'a str,
) -> Result<d18::Voice<'a>, Error> {
    let (path, iface) = match target {
        "m0" => (
            shared.map_or(Path::Modem(Slot::One), Path::SharedVoice),
            Interface::Voice,
        ),
        "m1" => (Path::Modem(Slot::Two), Interface::Voice),
        _ => (Path::Call(object(ids, target)), Interface::Call),
    };
    let args = match method {
        "CreateCall" => Args::Fields(match value {
            "valid" => &[("number", Some("+55 55"))],
            "typed" => &[("number", None)],
            "extra" => &[("extra", Some("text"))],
            "empty" => &[],
            "bad" => &[("number", Some("5x"))],
            "dup" => &[("number", Some("555")), ("number", Some("777"))],
            "dupx" => &[("extra", Some("a")), ("extra", Some("b"))],
            _ => panic!(),
        }),
        "DeleteCall" => Args::Target(object(ids, value)),
        "SendDtmf" => Args::Text(value),
        "A22xSetHeld" => Args::Flag(value == "1"),
        _ => Args::Empty,
    };
    let ctx = Context {
        per_sim: shared.is_none(),
        ..Default::default()
    };
    let Route::Voice(request) = d18::call(ctx, path, iface, method, args)? else {
        panic!()
    };
    Ok(request)
}

fn operation(f: &[&str]) -> Vec<String> {
    let line = if f[1] == "0" { ONE } else { TWO };
    let mut r = setup(line, f[2]);
    let shared = f[0] == "L";
    let owner = match f[3] {
        "m0" if !shared => ONE,
        "m1" => TWO,
        _ => line,
    };
    let mut ids = r.s.list(&r.b, line).unwrap();
    r.b.drain().for_each(drop);
    let next = || voice(&ids, shared.then_some(line), f[3], f[4], f[5]);
    r.serial += 1;
    let result = next().and_then(|call| {
        let first = r.s.voice_call(&mut r.b, owner, r.serial, r.now, call);
        assert_eq!(
            r.s.voice_call(&mut r.b, owner, r.serial, r.now, next().unwrap())
                .err(),
            Some(Error::Stale)
        );
        first
    });
    let mut output = vec![];
    let mut hidden = None;
    let mut status = "ok".to_owned();
    match result {
        Err(e) => status = e.mm().to_owned(),
        Ok(mut u) => {
            if let Some(id) = u.created {
                ids.push(id);
                status = format!("created:{}", ids.len());
            }
            if let Some(intent) = u.intent.take() {
                match complete(&mut r, intent, &mut output) {
                    Ok(done) => {
                        assert!(done.intent.is_none());
                        hidden = done.hidden;
                        if let Some(reply) = done.reply {
                            assert_eq!((reply.binding, reply.serial), (owner, r.serial));
                            if let Err(e) = reply.result {
                                status = e.mm().to_owned();
                            }
                        }
                    }
                    Err(e) => status = e.mm().to_owned(),
                }
            } else if let Some(reply) = u.reply {
                assert_eq!((reply.binding, reply.serial), (owner, r.serial));
                if let Err(e) = reply.result {
                    status = e.mm().to_owned();
                }
            }
            hidden = hidden.or(u.hidden);
            if let Some(list) = u.calls {
                status = format!("list:{}", paths(&ids, &list));
            }
        }
    }
    assert!(output.len() <= 1);
    let path = |id: Id| ids.iter().position(|v| *v == id).unwrap() + 1;
    let mut notifications = vec![];
    for change in r.b.drain() {
        let (op, id, binding) = match change {
            Change::Added { id, owner, .. } => ("CallAdded", id, owner),
            Change::Removed { id, owner, .. } => ("CallDeleted", id, owner),
            _ => continue,
        };
        notifications.push(format!(
            "{op}:{}:{}",
            u8::from(!shared && binding == TWO),
            path(id)
        ));
    }
    if let Some(id) = hidden {
        notifications.push(format!(
            "CallDeleted:{}:{}",
            u8::from(!shared && line == TWO),
            path(id)
        ));
    }
    let states = ids
        .iter()
        .filter_map(|&id| {
            let obj = r.b.object(id).ok()?;
            let view = r.s.view(&r.b, obj.owner, id).ok()?;
            Some(format!(
                "{}:{}:{}:{}",
                path(id),
                view.state.mm(),
                view.reason as u32,
                obj.number
            ))
        })
        .collect::<Vec<_>>()
        .join(";");
    let calls = |line| paths(&ids, &r.s.list(&r.b, line).unwrap());
    vec![
        status,
        output.join(";"),
        states,
        if shared {
            format!("{}/", paths(&ids, &r.s.shared_calls(&r.b)))
        } else {
            format!("{}/{}", calls(ONE), calls(TWO))
        },
        notifications.join(";"),
    ]
}

fn paths(ids: &[Id], visible: &[Id]) -> String {
    visible
        .iter()
        .map(|id| (ids.iter().position(|v| v == id).unwrap() + 1).to_string())
        .collect::<Vec<_>>()
        .join(",")
}

#[test]
fn original_dispatch_and_voice_methods() {
    let result = Command::new("python3")
        .args(["-I", "-B", "tests/d18_oracle.py"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let text = String::from_utf8(result.stdout).unwrap();
    let trace = std::env::var_os("A22X_VOICE_TRACE").is_some();
    let mut compared = [0; 3];
    let mut different = 0;
    for line in text.lines() {
        let f = line.split('|').collect::<Vec<_>>();
        let got = match f[0] {
            "R" => {
                compared[0] += 1;
                delegate(&f).unwrap_or_else(|e| vec![e.mm().to_owned(), String::new()])
            }
            "V" | "L" => {
                compared[if f[0] == "V" { 1 } else { 2 }] += 1;
                operation(&f)
            }
            _ => panic!("{line}"),
        };
        if trace {
            println!("VOICE|{line}|{}", got.join("|"));
        }
        if f[6..] != got {
            if different < 5 {
                eprintln!("mismatch {line} versus {got:?}");
            }
            different += 1;
        }
    }
    assert_eq!(compared, [765, 3100, 3100]);
    assert_eq!(different, 0);
}

fn invoke(
    r: &mut Rig,
    owner: Binding,
    method: &'static str,
    target: &str,
    value: &'static str,
) -> Result<Update<'static>, Error> {
    let ids = r.s.list(&r.b, r.owner)?;
    r.serial += 1;
    let call = voice(&ids, None, target, method, value)?;
    r.s.voice_call(&mut r.b, owner, r.serial, r.now, call)
}

#[test]
fn unknown_dispatch_does_not_authorize_another_start_or_a_fallback() {
    for line in [ONE, TWO] {
        for route in ["c-draft", "i-draft"] {
            let mut r = setup(line, route);
            let id = r.s.list(&r.b, line).unwrap()[0];
            let u = invoke(&mut r, line, "Start", "1", "-").unwrap();
            let done = match u.intent.unwrap() {
                Intent::Cs(intent) => {
                    r.s.check_cs(&r.b, r.now, &intent).unwrap();
                    let cs::Intent::Submit { ticket, .. } = intent else {
                        panic!()
                    };
                    let done = r
                        .event(Event::Cs(cs::Event::Receipt {
                            ticket,
                            outcome: Outcome::Unknown,
                        }))
                        .unwrap();
                    assert!(r.s.check_cs(&r.b, r.now, &intent).is_err());
                    assert_eq!(r.s.cs().uncertain(), Some(ticket));
                    done
                }
                Intent::Ims(t) => {
                    let mut writes = 0;
                    let done =
                        r.s.dispatch_ims(&mut r.b, t, r.now, |binding, serial, cmd| {
                            assert!(matches!(cmd, ims::Command::Dial("+5555")));
                            writes += 1;
                            Ok(ims::Receipt {
                                key: ims::Key {
                                    binding,
                                    serial: serial + 20,
                                },
                                serial: Some(serial),
                                delivery: ims::Delivery::Unknown,
                            })
                        })
                        .unwrap();
                    assert_eq!(writes, 1);
                    assert_eq!(r.s.uncertain(), Some(t));
                    assert_eq!(
                        r.s.dispatch_ims(&mut r.b, t, r.now, |_, _, _| panic!("repeated command"))
                            .err(),
                        Some(Error::Stale)
                    );
                    done
                }
                _ => panic!(),
            };
            assert_eq!(done.reply.unwrap().result, Err(Error::Timeout));
            assert!(done.candidate.is_none() && done.intent.is_none());
            assert!(r.s.action_pending(id));
            for method in ["Start", "Hangup"] {
                if let Ok(u) = invoke(&mut r, line, method, "1", "-") {
                    assert!(u.intent.is_none() && u.candidate.is_none());
                }
            }
            assert!(r.s.action_pending(id));
            assert!(r.s.visible(&r.b, line, id));
        }
    }
}

#[test]
fn a_withdrawn_or_foreign_generation_cannot_take_a_shared_route() {
    for (owner, other) in [(ONE, TWO), (TWO, ONE)] {
        let mut r = setup(owner, "i-draft");
        let ids = r.s.list(&r.b, owner).unwrap();
        let stale = Binding {
            generation: owner.generation + 1,
            ..owner
        };
        for binding in [other, stale] {
            let call = voice(&ids, Some(binding), "m0", "DeleteCall", "1").unwrap();
            r.serial += 1;
            assert_eq!(
                r.s.voice_call(&mut r.b, owner, r.serial, r.now, call).err(),
                Some(Error::Stale)
            );
            assert_eq!(
                invoke(&mut r, binding, "Start", "1", "-").err(),
                Some(Error::Stale)
            );
        }
        let ctx = Context {
            per_sim: true,
            ..Default::default()
        };
        assert_eq!(
            d18::call(
                ctx,
                Path::SharedVoice(owner),
                Interface::Voice,
                "ListCalls",
                Args::Empty
            )
            .err(),
            Some(Error::InvalidArgs)
        );
        assert_eq!(
            d18::call(
                Context::default(),
                Path::SharedVoice(owner),
                Interface::Sim,
                "ListCalls",
                Args::Empty
            )
            .err(),
            Some(Error::InvalidArgs)
        );
        assert_eq!(r.s.shared_calls(&r.b), ids);
        let t = token(invoke(&mut r, owner, "Start", "1", "-").unwrap());
        assert_eq!(r.s.interrupt(owner).unwrap().result, Err(Error::Aborted));
        assert!(r.s.shared_calls(&r.b).is_empty());
        assert!(r
            .s
            .dispatch_ims(&mut r.b, t, r.now, |_, _, _| panic!("retired generation"))
            .is_err());
    }
}

#[test]
fn grouped_delete_requires_matching_delivery_and_does_not_hide_the_other_leg() {
    for (owner, peer) in [(ONE, TWO), (TWO, ONE)] {
        let mut r = setup(owner, "i-pair");
        let ids = r.s.list(&r.b, owner).unwrap();
        let target = if owner == ONE { "m0" } else { "m1" };
        let t = token(invoke(&mut r, owner, "DeleteCall", target, "2").unwrap());
        assert!(matches!(r.start(t), ims::Command::Multi { key: B, .. }));
        for (binding, serial) in [(peer, t.serial), (owner, t.serial + 1)] {
            let receipt = ims::Receipt {
                key: ims::Key {
                    binding,
                    serial: 55,
                },
                serial: Some(serial),
                delivery: ims::Delivery::Written,
            };
            assert_eq!(
                r.s.delivered(&mut r.b, t, r.now, receipt).err(),
                Some(Error::Stale)
            );
            assert_eq!(r.s.shared_calls(&r.b), ids);
            assert!(r.s.action_pending(ids[0]) && r.s.action_pending(ids[1]));
        }
        let u = r.finish(t, Outcome::Confirmed);
        assert_eq!(u.hidden, Some(ids[1]));
        assert_eq!(r.s.shared_calls(&r.b), vec![ids[0]]);
        let call = voice(&ids, None, target, "DeleteCall", "2").unwrap();
        r.serial += 1;
        let absent =
            r.s.voice_call(&mut r.b, owner, r.serial, r.now, call)
                .unwrap();
        assert!(absent.intent.is_none() && absent.hidden.is_none());
        assert_eq!(absent.reply.unwrap().result, Ok(()));
        assert!(r.s.take_ims(&r.b, t, r.now).is_err());
    }
}
