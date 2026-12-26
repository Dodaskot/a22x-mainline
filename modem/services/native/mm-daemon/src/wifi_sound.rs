// SPDX-License-Identifier: GPL-2.0-or-later
//! The sound of calls over Wi-Fi, on the side of the service. A process in
//! the session of the user (wifi-voice) has the codecs, the microphone and
//! the loudspeaker. It connects here, and gets two datagram sockets into the
//! tunnel for each call. The service itself never looks into a packet.
//!
//! There is one process and one call at a time. The modem has no part in it.
use a22x_audio_core::Address;
use a22x_ims_access::Socket;
use a22x_ims_runtime::service::dispatch::cp::Sound;
use a22x_wifi_voice::service::{Link, Listener};
use std::{
    fmt::Write,
    fs::File,
    io::{self, Read},
    os::fd::RawFd,
    path::Path,
};

#[cfg_attr(test, allow(dead_code))]
pub(crate) const SOCKET: &str = "/run/a22x-wifi-voice";
/// Lines of one turn. A process which only talks does not stop the service.
const LINES: usize = 16;

/// Two UDP ports in the tunnel, for the media and for their reports.
pub(crate) type Ports = [Box<dyn Socket>; 2];

struct Peer {
    link: Link,
    ready: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    Asked,
    Plays,
}

/// How the present call goes, as its process has said it last. The numbers
/// count from its start, the seconds are without any sound of the peer.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Health {
    pub(crate) played: u32,
    pub(crate) lost: u32,
    pub(crate) late: u32,
    pub(crate) silence: u32,
    /// The same, and without reports.
    pub(crate) dead: u32,
    /// The sound server has gone.
    pub(crate) deaf: bool,
}

impl Health {
    fn parse(line: &str) -> Option<Self> {
        let mut words = line.split(' ');
        let mut next = |name: &str| {
            let word = words.next()?.strip_prefix(name)?;
            word.strip_prefix('=')?.parse().ok()
        };
        let mut out = Self {
            played: next("played")?,
            lost: next("lost")?,
            late: next("late")?,
            silence: next("silence")?,
            dead: next("dead")?,
            deaf: false,
        };
        next("bye")?;
        out.deaf = next("deaf")? != 0;
        Some(out)
    }
}

struct Playing {
    stage: Stage,
    health: Option<Health>,
    /// Closed with the call. The process has copies of its own.
    _ports: Ports,
}

pub(crate) struct Voice {
    listener: Listener,
    peer: Option<Peer>,
    playing: Option<Playing>,
    /// The end of the last start, until its owner has taken it.
    result: Option<bool>,
    rings: bool,
    muted: bool,
    /// The peer does not listen to the present call.
    held: bool,
    route: Route,
    /// What the process was told last.
    told: Route,
    /// The headset request which it still works on or has carried out.
    headset: Option<(u64, Option<&'static str>)>,
    /// The longest turn of the service since the last word about the health.
    /// Its packets had to wait for so long, whatever the network did.
    turn_ms: u64,
}

/// Where the audio controller wants the call.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Route {
    #[default]
    Rest,
    Quiet,
    Loud,
    /// The token of the controller, and the headset.
    Headset(u64, Address),
}

fn way(send: bool, receive: bool) -> &'static str {
    match (send, receive) {
        (true, true) => "sendrecv",
        (true, false) => "sendonly",
        (false, true) => "recvonly",
        (false, false) => "inactive",
    }
}

/// The order for a call. None: its codec is not known.
fn start(sound: &Sound, name: &str) -> Option<String> {
    let codec = sound.codec?;
    let (word, all, best) = match codec.rate {
        16000 => ("amrwb", 0x1ff, 8),
        8000 => ("amr", 0xff, 7),
        _ => return None,
    };
    let modes = codec.mode_mask & all;
    let limit = (0..=best).rev().find(|m| modes & 1 << m != 0)?;
    // All of them is the same as no restriction.
    let modes = if modes == all { 0 } else { modes };
    let key = codec.event.map_or("-".into(), |k| k.to_string());
    let mut out = format!("start codec={word} aligned={}", u8::from(sound.aligned));
    // The answer has the payload types of the offer, in both directions.
    let _ = write!(
        out,
        " modes={modes} send={0} hear={0} send-key={key} hear-key={key}",
        codec.payload
    );
    let _ = write!(
        out,
        " frames={} limit={limit} reports={} name={name} way={}",
        sound.frames,
        u8::from(sound.reports),
        way(sound.send, sound.receive)
    );
    Some(out)
}

impl Voice {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let listener = Listener::open(path)?;
        Ok(Self {
            listener,
            peer: None,
            playing: None,
            result: None,
            rings: false,
            muted: false,
            held: false,
            route: Route::Rest,
            told: Route::Rest,
            headset: None,
            turn_ms: 0,
        })
    }

    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn fds(&self) -> impl Iterator<Item = RawFd> + '_ {
        let peer = self.peer.iter().map(|p| p.link.fd());
        peer.chain([self.listener.fd()])
    }

    /// A call can be offered or answered: somebody has both codecs.
    pub(crate) fn ready(&self) -> bool {
        self.peer.as_ref().is_some_and(|p| p.ready)
    }

    /// None without a call, and in its first second.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn health(&self) -> Option<Health> {
        self.playing.as_ref()?.health
    }

    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn turned(&mut self, ns: u64) {
        self.turn_ms = self.turn_ms.max(ns / 1_000_000);
    }

    pub(crate) fn plays(&self) -> bool {
        self.playing.is_some()
    }

    /// Move what has come. allowed knows the users of this phone.
    pub(crate) fn poll(&mut self, allowed: impl Fn(u32) -> bool) {
        while let Some((link, user)) = self.listener.accept() {
            // A restarted process takes over. During a call the old one has
            // the microphone, and its end is seen first.
            if allowed(user) && (self.peer.is_none() || self.playing.is_none()) {
                self.peer = Some(Peer { link, ready: false });
            }
        }
        for _ in 0..LINES {
            let line = self.peer.as_ref().map(|p| p.link.receive());
            match line {
                None | Some(Ok(None)) => return,
                Some(Ok(Some(text))) => self.hear(&text),
                Some(Err(_)) => return self.lose(),
            }
        }
    }

    fn hear(&mut self, line: &str) {
        let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
        match word {
            "ready" => {
                let codecs = rest.strip_prefix("1 codecs=").unwrap_or_default();
                let has = |name: &str| codecs.split(',').any(|c| c == name);
                // Both are in every offer.
                let ready = has("amrwb") && has("amr");
                if let Some(peer) = &mut self.peer {
                    peer.ready = ready;
                }
                self.tell(if ready { "ready" } else { "lacks a codec" });
                // The last process took the tone of the ringing peer with it.
                if ready && self.rings && self.playing.is_none() {
                    self.follow();
                    self.say("ring 1", &[]);
                }
            }
            "started" => {
                if let Some(p) = self.playing.as_mut().filter(|p| p.stage == Stage::Asked) {
                    p.stage = Stage::Plays;
                    self.result = Some(true);
                    self.tell("started");
                }
            }
            // One of its own words, never a text from outside.
            "failed" => {
                let why = match rest {
                    "codec" | "sockets" | "sound-library" | "microphone" | "speaker" | "start"
                    | "key" => rest,
                    _ => "other",
                };
                self.tell(why);
                let asked = self.playing.as_ref().map(|p| p.stage) == Some(Stage::Asked);
                if asked && why != "key" {
                    self.playing = None;
                    self.result = Some(false);
                }
            }
            "route" => {
                let (token, word) = rest.split_once(' ').unwrap_or((rest, ""));
                let words = ["active", "reverted", "blocked"];
                let word = words.into_iter().find(|w| *w == word);
                if let (Some((current, last)), Some(word)) = (&mut self.headset, word) {
                    if token.parse() == Ok(*current) {
                        *last = Some(word);
                        self.tell(match word {
                            "active" => "on the headset",
                            "reverted" => "back on the phone",
                            _ => "lost its devices",
                        });
                    }
                }
            }
            "health" => {
                let health = Health::parse(rest);
                if let (Some(p), Some(_)) = (&mut self.playing, health) {
                    p.health = health;
                    let turn = std::mem::take(&mut self.turn_ms);
                    self.tell(&format!("{rest} turn={turn}"));
                }
            }
            _ => {}
        }
    }

    fn tell(&self, _what: &str) {
        #[cfg(not(test))]
        eprintln!("a22x-modemd: wifi sound {_what}");
    }

    /// The process is gone, and the call has no sound until the next one.
    fn lose(&mut self) {
        self.tell("process gone");
        (self.peer, self.told) = (None, Route::Rest);
        if let Some((_, word)) = &mut self.headset {
            *word = Some("reverted");
        }
        if self.playing.take().is_some_and(|p| p.stage == Stage::Asked) {
            self.result = Some(false);
        }
    }

    fn say(&mut self, text: &str, fds: &[RawFd]) -> bool {
        let sent = self.peer.as_ref().map(|p| p.link.send(text, fds));
        match sent {
            Some(Ok(())) => true,
            None => false,
            Some(Err(_)) => {
                self.lose();
                false
            }
        }
    }

    /// Begin a call. The former one, if any, ends first: two streams would
    /// ask for one microphone. result() has the answer of the process.
    pub(crate) fn start(&mut self, sound: &Sound, ports: Ports) -> bool {
        self.stop();
        self.result = None;
        let mut name = [0; 8];
        let random = File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut name));
        let name = u64::from_ne_bytes(name);
        // A name which belongs to this call only (RFC 7022).
        let order = start(sound, &format!("{name:016x}")).filter(|_| self.ready());
        let Some(order) = order.filter(|_| random.is_ok()) else {
            return false;
        };
        let fds = [ports[0].fd(), ports[1].fd()];
        if self.route == Route::Rest {
            self.route = Route::Quiet;
        }
        if !self.follow() || !self.say(&order, &fds) {
            return false;
        }
        self.playing = Some(Playing {
            stage: Stage::Asked,
            health: None,
            _ports: ports,
        });
        (self.rings, self.held) = (false, false);
        !self.muted || self.say("mute 1", &[])
    }

    /// The same call for a process which has just started.
    pub(crate) fn resume(&mut self, sound: &Sound, ports: Ports) -> bool {
        let held = self.held;
        let began = self.start(sound, ports);
        if began && held {
            self.hold(true);
        }
        began && self.plays()
    }

    /// Once a call has sound, before its first tone.
    fn follow(&mut self) -> bool {
        if self.told == self.route {
            return true;
        }
        self.told = self.route;
        let line = match self.route {
            Route::Rest => "route rest".into(),
            Route::Quiet => "route quiet".into(),
            Route::Loud => "route loud".into(),
            Route::Headset(token, address) => {
                self.headset = Some((token, None));
                format!("route headset {token} {address}")
            }
        };
        self.say(&line, &[])
    }

    pub(crate) fn stop(&mut self) {
        if self.playing.take().is_some() {
            self.result = None;
            self.say("stop", &[]);
        }
    }

    pub(crate) fn result(&mut self) -> Option<bool> {
        self.result.take()
    }

    /// The audio controller owns these, and resets them after a call.
    pub(crate) fn mute(&mut self, on: bool) {
        if std::mem::replace(&mut self.muted, on) != on && self.playing.is_some() {
            self.say(&format!("mute {}", u8::from(on)), &[]);
        }
    }

    pub(crate) fn route(&mut self, to: Route) {
        self.route = to;
        // Nothing moves for a number which is still being typed.
        if self.rings || self.plays() || to == Route::Rest || self.told != Route::Rest {
            self.follow();
        }
    }

    /// A headset request which names nobody. The call stays where it is.
    pub(crate) fn refuse(&mut self, token: u64) -> Route {
        self.headset = Some((token, Some("reverted")));
        match self.route {
            Route::Headset(..) => Route::Quiet,
            other => other,
        }
    }

    /// The call has let go of its devices.
    pub(crate) fn end_headset(&mut self) -> Option<String> {
        let (token, _) = self.headset.take()?;
        Some(format!("{token} reverted"))
    }

    /// The word about a headset request, as the helper of the modem's calls
    /// writes it. None: nothing is known yet.
    pub(crate) fn headset(&self) -> Option<String> {
        let (token, word) = self.headset?;
        Some(format!("{token} {}", word?))
    }

    /// The tone for a ringing peer, until its network sends sound or the
    /// call is over.
    pub(crate) fn ring(&mut self, on: bool) {
        if self.plays() || std::mem::replace(&mut self.rings, on) == on {
            return;
        }
        if on {
            if self.route == Route::Rest {
                self.route = Route::Quiet;
            }
            self.follow();
            self.say("ring 1", &[]);
        } else {
            self.say("stop", &[]);
        }
    }

    /// The peer does not listen, as it has agreed with us.
    pub(crate) fn hold(&mut self, held: bool) {
        self.held = held;
        if self.playing.is_some() {
            self.say(&format!("way {}", way(!held, true)), &[]);
        }
    }

    pub(crate) fn key(&mut self, key: u8) -> bool {
        self.playing.is_some() && key.is_ascii_graphic() && {
            let text = format!("key {}", char::from(key));
            self.say(&text, &[])
        }
    }
}

#[cfg(test)]
#[path = "wifi_sound_tests.rs"]
pub(crate) mod tests;
