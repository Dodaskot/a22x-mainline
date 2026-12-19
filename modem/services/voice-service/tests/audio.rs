#[path = "support/mixer.rs"]
mod mixer;
mod support;
use std::process::{Command, Stdio};
use support::*;

struct Fixture {
    r: Rig,
    mixer: mixer::Mixer,
    id: Option<Id>,
    dial: u64,
}

impl Fixture {
    fn new(line: Binding) -> Self {
        let mut r = Rig::new(line, true);
        r.online();
        Self {
            r,
            mixer: mixer::Mixer::new(line),
            id: None,
            dial: 0,
        }
    }
    fn step(&mut self, op: &str) -> String {
        let r = &mut self.r;
        match op {
            "draft" => self.id = Some(r.draft()),
            "mt" => self.id = Some(r.incoming()),
            "start" | "answer" | "bye" | "all" | "switch" => {
                let id = self.id.unwrap();
                let req = match op {
                    "start" => R::Start(id),
                    "answer" => R::Answer(id),
                    "bye" => R::Hangup(id),
                    "all" => R::HangupAll,
                    _ => R::HoldAndAccept,
                };
                let t = token(r.req(req).unwrap());
                if op == "start" {
                    self.dial = t.serial;
                }
                let _ = r.write(t);
            }
            "ring" | "live" | "end" | "busy" => {
                let event = match op {
                    "ring" => CallEvent::Ringing,
                    "live" => CallEvent::Active,
                    "end" => CallEvent::Ended("remote".into()),
                    _ => CallEvent::Ended("busy".into()),
                };
                let _ = r.out(self.dial, event);
            }
            "talk" => {
                let _ = r.send(E::Active);
            }
            "group" => {
                let _ = r.leg(A, LegState::Active, None);
            }
            "wait" => {
                r.waiting();
            }
            "held" => {
                let _ = r.leg(A, LegState::Held, None);
            }
            "other" => {
                let _ = r.leg(B, LegState::Active, None);
            }
            "one" | "two" => {
                let _ = r.leg(
                    if op == "one" { A } else { B },
                    LegState::Ended,
                    Some("local"),
                );
            }
            "fail" => {
                let _ = r.leg(B, LegState::Failed, None);
            }
            "done" => {
                let _ = r.send(E::MultiDone);
            }
            _ => (),
        }
        self.mixer.step(r, op)
    }
}

#[test]
fn actual_call_batches_and_media_transactions_follow_d18() {
    let output = Command::new("python3")
        .args(["-I", "-B", "tests/audio_oracle.py"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut case = None;
    let mut count = 0;
    let mut changes = 0;
    for line in std::str::from_utf8(&output.stdout).unwrap().lines() {
        let f = line.split('|').collect::<Vec<_>>();
        assert_eq!(f.len(), 6);
        if f[3] == "0" {
            case = Some(Fixture::new(if f[1] == "0" { ONE } else { TWO }));
        }
        let actual = case.as_mut().unwrap().step(f[4]);
        if std::env::var_os("A22X_VOICE_TRACE").is_some() {
            println!("VOICE|{line}|{actual}");
        }
        // A blocked or expired HFP release is terminal in audio-core.
        // The helper is stopped immediately. D18 defers it to Hangup.
        let terminal = match (f[2], f[3], f[4]) {
            ("16", "6", "blocked") | ("17", "8", "expire") => {
                Some(("-,00001,110,-,-c", "-,00001,010,-,-c;-v7500"))
            }
            ("16", "7", "b1") | ("17", "9", "b1") => Some(("0,00001,110,-,", "0,00001,010,-,")),
            ("16", "8", "bye") | ("17", "10", "bye") => {
                Some(("-,00000,000,-,-v7500;-w500", "-,00000,000,-,-w500"))
            }
            _ => None,
        };
        if let Some((before, after)) = terminal {
            assert_eq!((f[5], actual.as_str()), (before, after), "{line}");
            changes += 1;
        } else {
            assert_eq!(f[5], actual, "{line}");
        }
        count += 1;
    }
    assert_eq!(count, 740);
    assert_eq!(changes, 12);
}
