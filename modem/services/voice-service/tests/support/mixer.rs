//! Use the actual audio state machine. Only the helper and file ports are doubles.
use super::support::*;
use audio::{Command, Helper};

pub struct Mixer {
    state: audio::State,
    owner: Binding,
    now: u64,
    seq: u64,
    token: u64,
    control: Option<String>,
    ringing: bool,
}

impl Mixer {
    pub fn new(owner: Binding) -> Self {
        Self {
            state: audio::State::new(owner),
            owner,
            now: SECOND,
            seq: 0,
            token: 0,
            control: None,
            ringing: false,
        }
    }

    /// No helper, ringback, control file, tone, pending write or user route.
    #[allow(dead_code)]
    pub fn quiescent(&self) -> bool {
        self.state.quiescent() && self.control.is_none() && !self.ringing
    }

    pub fn step(&mut self, r: &Rig, event: &str) -> String {
        assert_eq!(self.owner, r.owner);
        self.now += 1_000_000;
        self.seq += 1;
        let reject = event.starts_with('!');
        let command = event.trim_start_matches('!');
        let mut u = match command {
            "m0" | "m1" | "s0" | "s1" | "b0" | "b1" => {
                let on = command.ends_with('1');
                let operation = match command.as_bytes()[0] {
                    b'm' => audio::Request::SetMute(on),
                    b's' => audio::Request::SetSpeaker(on),
                    _ => audio::Request::SetBluetooth {
                        on,
                        monotonic_ns: self.now,
                    },
                };
                self.state
                    .prepare(self.owner, self.seq, self.now, operation)
                    .unwrap()
            }
            "ack" | "clear" | "stale" | "blocked" | "probe" | "expire" | "edge" => {
                self.now += match command {
                    "expire" => 20_001_000_000,
                    "edge" => 19_999_000_000,
                    _ => 0,
                };
                let record = match command {
                    "ack" => format!("{} active", self.token),
                    "clear" => format!("{} reverted", self.token),
                    "stale" => "1 active".into(),
                    "blocked" => format!("{} blocked", self.token),
                    _ => String::new(),
                };
                let session = self.state.session(Helper::Voice).unwrap();
                self.state
                    .observe(
                        self.owner,
                        self.now,
                        audio::Event::BluetoothPoll {
                            session,
                            status: Some(&record),
                        },
                    )
                    .unwrap()
            }
            _ => {
                r.s.audio_roster(&r.b)
                    .unwrap()
                    .apply(&mut self.state, self.owner, self.now)
                    .unwrap()
            }
        };
        let mut reply = None;
        let mut log = vec![];
        let mut rejected = false;
        for _ in 0..12 {
            if let Some(result) = u.reply {
                assert_eq!((result.binding, result.serial), (self.owner, self.seq));
                assert!(reply.replace(result.accepted).is_none());
            }
            if let Some(fault) = u.fault {
                assert!(rejected && fault == Error::Rejected);
            }
            let Some(effect) = u.effect.take() else {
                break;
            };
            assert_eq!(effect.ticket.binding(), self.owner);
            let name = |h| if h == Helper::Voice { "v" } else { "w" };
            match effect.command {
                Command::Control(Some(value)) => {
                    let text = value.to_string().replace('\n', "/");
                    log.push(format!("{}{text}", if reject { "!" } else { "+" }));
                    if reject {
                        rejected = true
                    } else {
                        if let Some(token) = value.bt {
                            self.token = token;
                        }
                        self.control = Some(text);
                    }
                }
                Command::Control(None) => {
                    if self.control.is_some() {
                        if reject {
                            rejected = true;
                            log.push("!c".into())
                        } else {
                            self.control = None;
                            log.push("-c".into())
                        }
                    }
                }
                Command::PrepareReceive { .. } | Command::ActivateReceive(_) => {
                    panic!("no staged audio before a media start receipt")
                }
                Command::Start(session) => {
                    assert_eq!(session.start, effect.ticket);
                    log.push(format!("+{}", name(session.helper)));
                }
                Command::Stop { session, grace_ms } => {
                    assert_eq!(self.state.session(session.helper), Some(session));
                    log.push(format!("-{}{grace_ms}", name(session.helper)));
                }
                Command::Ringback(on) => {
                    if on || self.ringing {
                        log.push(if on { "+r".into() } else { "-r".into() });
                    }
                    self.ringing = on;
                }
                Command::Dtmf { .. } => panic!("unsolicited DTMF"),
            }
            let outcome = if rejected {
                Outcome::Rejected
            } else {
                Outcome::Confirmed
            };
            u = self
                .state
                .observe(
                    self.owner,
                    self.now,
                    audio::Event::Completed {
                        ticket: effect.ticket,
                        outcome,
                        status: None,
                    },
                )
                .unwrap();
        }
        assert!(u.effect.is_none());
        let properties = self.state.properties();
        let flags = [
            properties.speaker,
            properties.mute,
            properties.bluetooth_requested,
            properties.bluetooth_active,
            properties.bluetooth_blocked,
        ]
        .map(|v| if v { "1" } else { "0" })
        .join("");
        let helpers = [
            self.state.session(Helper::Voice).is_some(),
            self.state.session(Helper::Inhibit).is_some(),
            self.ringing,
        ]
        .map(|v| if v { "1" } else { "0" })
        .join("");
        let result = reply.map(|v| if v { "1" } else { "0" }).unwrap_or("-");
        format!(
            "{result},{flags},{helpers},{},{}",
            self.control.as_deref().unwrap_or("-"),
            log.join(";")
        )
    }
}
