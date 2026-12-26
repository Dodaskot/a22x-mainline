// SPDX-License-Identifier: GPL-2.0-or-later
//! Where the sound of a call goes. The service has decided it, and here it
//! only becomes devices.
//!
//! The outputs of the phone can be ports of one device, or profiles of one
//! card which exclude each other. The sound of a headset does not pass the
//! sound server at all: a helper has it, see headset.rs. The call leaves the
//! devices which it has only after the new ones are there.
use crate::headset::{Bridge, Link};
use std::{
    process::{Command, Stdio},
    sync::{
        mpsc::{Receiver, RecvTimeoutError, TryRecvError},
        Arc,
    },
    time::{Duration, Instant},
};

const TOOL: &str = "/usr/bin/pactl";
const LOUD: &str = "Speaker";
const QUIET: &str = "Earpiece";
const WIRED: &str = "Headphones";

/// For the streams of a call.
#[derive(Clone, Debug)]
pub enum Place {
    /// Names of the sound server. None is the default of the session.
    Local {
        speaker: Option<String>,
        microphone: Option<String>,
    },
    Headset(Arc<Bridge>),
}

impl Default for Place {
    fn default() -> Self {
        Self::Local {
            speaker: None,
            microphone: None,
        }
    }
}

impl PartialEq for Place {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Headset(a), Self::Headset(b)) => Arc::ptr_eq(a, b),
            (
                Self::Local {
                    speaker: a,
                    microphone: b,
                },
                Self::Local {
                    speaker: c,
                    microphone: d,
                },
            ) => (a, b) == (c, d),
            _ => false,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Target {
    /// Not loud: the earpiece, or what is plugged in.
    Quiet,
    Loud,
    /// A number of the service, and the address with its colons.
    Headset(u64, String),
    /// No call any more.
    Rest,
}

/// What this module asks of the session.
pub trait Tools: Send {
    /// The output of the control tool of the sound server. None: it failed.
    fn ask(&mut self, words: &[&str]) -> Option<String>;
    /// The helper for this headset.
    fn link(&mut self, address: &str) -> Option<Link>;
}

pub struct Session;

impl Tools for Session {
    fn ask(&mut self, words: &[&str]) -> Option<String> {
        let mut tool = Command::new(TOOL);
        // Its lists are read below, so they have to be the untranslated ones.
        tool.env("LC_ALL", "C").args(words);
        tool.stdin(Stdio::null()).stderr(Stdio::null());
        let out = tool.output().ok().filter(|o| o.status.success())?;
        String::from_utf8(out.stdout).ok()
    }
    fn link(&mut self, address: &str) -> Option<Link> {
        Link::start(&crate::headset::program()?, address).ok()
    }
}

/// The streams of a call follow this.
pub trait Streams: Send + Sync {
    fn use_place(&self, place: Place);
    /// Both streams have opened the last place, or there is no call.
    fn settled(&self) -> bool;
}

/// How long the parts of a change may take.
#[derive(Clone, Copy)]
pub struct Pace {
    pub step: Duration,
    /// Until another profile of the phone has its output.
    pub local: Duration,
    /// Until the streams have moved.
    pub streams: Duration,
    /// Until the headset is connected, gives sound, and moves ours.
    pub headset: [Duration; 3],
    /// A headset which has gone is noticed after this.
    pub watch: Duration,
}

pub const PACE: Pace = Pace {
    step: Duration::from_millis(50),
    local: Duration::from_secs(1),
    streams: Duration::from_millis(1500),
    headset: [
        Duration::from_millis(12500),
        Duration::from_millis(4500),
        Duration::from_millis(1700),
    ],
    watch: Duration::from_millis(200),
};

/// One block of `pactl list cards` or `list sinks`.
#[derive(Default, Debug)]
struct Item {
    name: String,
    /// Profiles of a card or ports of an output, and whether usable.
    choices: Vec<(String, bool)>,
    active: String,
}

fn items(text: &str, list: &str) -> Vec<Item> {
    let mut out: Vec<Item> = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        let depth = line.bytes().take_while(|b| *b == b'\t').count();
        let words = line.trim();
        if depth == 0 && !words.is_empty() {
            out.push(Item::default());
            inside = false;
        }
        let Some(item) = out.last_mut() else { continue };
        if depth == 1 {
            inside = words == list;
            if let Some(name) = words.strip_prefix("Name: ") {
                item.name = name.into();
            }
            for active in ["Active Profile: ", "Active Port: "] {
                if let Some(name) = words.strip_prefix(active) {
                    item.active = name.into();
                }
            }
        } else if depth == 2 && inside {
            // The name can have a colon, but never one with a blank.
            if let Some((name, rest)) = words.split_once(": ") {
                let gone = rest.contains("not available") || rest.contains("available: no");
                item.choices.push((name.into(), !gone));
            }
        }
    }
    out
}

/// The devices in the brackets of "HiFi (Earpiece, Mic)".
fn has(profile: &str, device: &str) -> bool {
    let list = profile.split_once('(').and_then(|(_, l)| l.split_once(')'));
    list.is_some_and(|(l, _)| l.split(',').any(|d| d.trim() == device))
}

fn port(device: &str) -> String {
    format!("[Out] {device}")
}

pub struct Router<T, F> {
    tools: T,
    streams: Arc<dyn Streams>,
    say: F,
    pace: Pace,
    /// Cards whose profile was changed here, and the one from before.
    before: Vec<(String, String)>,
    headset: Option<(u64, Link)>,
}

impl<T: Tools, F: FnMut(u64, &'static str)> Router<T, F> {
    /// say: the number of a headset request and how it stands.
    pub fn new(tools: T, streams: Arc<dyn Streams>, say: F, pace: Pace) -> Self {
        Self {
            tools,
            streams,
            say,
            pace,
            before: Vec::new(),
            headset: None,
        }
    }

    /// Until the other end is gone.
    pub fn run(mut self, orders: &Receiver<Target>) {
        let mut next = None;
        loop {
            let target = match next.take() {
                Some(target) => target,
                None if self.headset.is_some() => match orders.recv_timeout(self.pace.watch) {
                    Ok(target) => target,
                    Err(RecvTimeoutError::Timeout) => {
                        self.watch();
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                },
                None => match orders.recv() {
                    Ok(target) => target,
                    Err(_) => break,
                },
            };
            next = self.turn(target, orders);
        }
        self.rest();
    }

    /// The newer order which has interrupted this one.
    fn turn(&mut self, target: Target, orders: &Receiver<Target>) -> Option<Target> {
        match target {
            Target::Quiet => self.leave(false),
            Target::Loud => self.leave(true),
            Target::Rest => self.rest(),
            Target::Headset(number, address) => {
                if self.headset.as_ref().is_some_and(|(n, _)| *n == number) {
                    return None;
                }
                if self.headset.is_some() {
                    self.leave(false);
                }
                match self.take(&address, orders) {
                    Ok(link) => {
                        self.headset = Some((number, link));
                        (self.say)(number, "active");
                    }
                    Err(newer) => {
                        // Perhaps the call had already left the phone.
                        let there = self.local(false);
                        (self.say)(number, if there { "reverted" } else { "blocked" });
                        return newer;
                    }
                }
            }
        }
        None
    }

    fn leave(&mut self, loud: bool) {
        let there = self.local(loud);
        // Only now: until then the streams still had it.
        if let Some((number, _link)) = self.headset.take() {
            (self.say)(number, if there { "reverted" } else { "blocked" });
        }
    }

    fn cards(&mut self) -> Vec<Item> {
        let text = self.tools.ask(&["list", "cards"]).unwrap_or_default();
        items(&text, "Profiles:")
    }

    fn profile(&mut self, card: &Item, profile: &str) -> bool {
        if card.active == profile {
            return true;
        }
        let words = ["set-card-profile", &card.name, profile];
        let done = self.tools.ask(&words).is_some();
        if done && !self.before.iter().any(|(name, _)| *name == card.name) {
            let old = (card.name.clone(), card.active.clone());
            self.before.push(old);
        }
        done
    }

    fn sinks(&mut self) -> Vec<Item> {
        let text = self.tools.ask(&["list", "sinks"]).unwrap_or_default();
        let mut sinks = items(&text, "Ports:");
        sinks.retain(|s| s.name.starts_with("alsa_output."));
        sinks
    }

    /// Never the one of a headset: that would be its music connection.
    fn microphone(&mut self) -> Option<String> {
        let list = self.tools.ask(&["list", "short", "sources"])?;
        let names = list.lines().filter_map(|l| l.split('\t').nth(1));
        let own = |n: &&str| n.starts_with("alsa_input.") && !n.ends_with(".monitor");
        names.filter(own).map(Into::into).next()
    }

    /// The output of the phone which has this device, made active.
    fn output(&mut self, device: &str) -> Option<String> {
        let part = format!("__{device}__");
        let wanted = port(device);
        for sink in self.sinks() {
            if sink.choices.iter().any(|(p, ok)| *p == wanted && *ok) {
                if sink.active != wanted {
                    self.tools.ask(&["set-sink-port", &sink.name, &wanted])?;
                }
                return Some(sink.name);
            }
            // A single device without ports.
            if sink.choices.is_empty() && sink.name.contains(&part) {
                return Some(sink.name);
            }
        }
        None
    }

    fn plugged(&mut self) -> bool {
        let wired = port(WIRED);
        let mut sinks = self.sinks().into_iter();
        sinks.any(|s| s.choices.iter().any(|(p, ok)| *p == wired && *ok))
            || self.cards().iter().any(|c| {
                let mut all = c.choices.iter();
                c.name.starts_with("alsa_card.") && all.any(|(p, ok)| *ok && has(p, WIRED))
            })
    }

    /// To the phone itself. False: it has such devices, but not this one.
    fn local(&mut self, loud: bool) -> bool {
        let device = match loud {
            true => LOUD,
            false if self.plugged() => WIRED,
            false => QUIET,
        };
        let mut speaker = self.output(device);
        let mut known = speaker.is_some();
        if speaker.is_none() {
            let cards = self.cards();
            let own = || cards.iter().filter(|c| c.name.starts_with("alsa_card."));
            let every = [LOUD, QUIET, WIRED];
            known = own().any(|c| {
                let mut all = c.choices.iter();
                all.any(|(p, _)| every.iter().any(|d| has(p, d)))
            });
            let found = own().find_map(|c| {
                let fits = |(p, ok): &&(String, bool)| *ok && has(p, device);
                // The first has the highest priority, but a call also needs
                // a microphone.
                let speaks = |(p, _): &&(String, bool)| has(p, "Mic") || has(p, "Headset");
                let all = || c.choices.iter().filter(fits);
                let best = all().find(speaks).or_else(|| all().next());
                best.map(|(p, _)| (c, p))
            });
            if found.is_some_and(|(card, profile)| self.profile(card, profile)) {
                let end = Instant::now() + self.pace.local;
                while speaker.is_none() && Instant::now() < end {
                    std::thread::sleep(self.pace.step);
                    speaker = self.output(device);
                }
            }
        }
        let there = speaker.is_some() || !known;
        let microphone = self.microphone();
        self.streams.use_place(Place::Local {
            speaker,
            microphone,
        });
        self.moved();
        there
    }

    fn moved(&self) -> bool {
        let end = Instant::now() + self.pace.streams;
        while !self.streams.settled() {
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(self.pace.step);
        }
        true
    }

    /// Err: it has failed, or a newer order has come.
    fn take(&mut self, address: &str, orders: &Receiver<Target>) -> Result<Link, Option<Target>> {
        let mut link = self.tools.link(address).ok_or(None)?;
        let step = self.pace.step;
        let heard = |link: &mut Link, word: u8, limit: Duration| {
            let end = Instant::now() + limit;
            loop {
                match link.heard() {
                    Ok(Some(b)) if b == word => return Ok(()),
                    Ok(Some(_)) | Err(_) => return Err(None),
                    Ok(None) if Instant::now() >= end => return Err(None),
                    Ok(None) => {}
                }
                match orders.try_recv() {
                    Ok(newer) => return Err(Some(newer)),
                    Err(TryRecvError::Disconnected) => return Err(None),
                    Err(TryRecvError::Empty) => std::thread::sleep(step),
                }
            }
        };
        let [connected, sounding, moving] = self.pace.headset;
        heard(&mut link, b'L', connected)?;
        link.say(b'w').map_err(|_| None)?;
        heard(&mut link, b'B', sounding)?;
        // Until here the call was on the phone, and nobody has missed a word.
        self.streams.use_place(Place::Headset(link.bridge()));
        if !self.moved() {
            return Err(None);
        }
        link.say(b'o').map_err(|_| None)?;
        heard(&mut link, b'P', moving)?;
        link.say(b'u').map_err(|_| None)?;
        heard(&mut link, b'U', moving)?;
        Ok(link)
    }

    fn watch(&mut self) {
        let gone = |(_, link): &mut (u64, Link)| !matches!(link.heard(), Ok(None));
        if self.headset.as_mut().is_some_and(gone) {
            // Never to the loudspeaker: somebody was talking in private.
            self.leave(false);
        }
    }

    /// Music and alarms get back what they had.
    fn rest(&mut self) {
        self.streams.use_place(Place::default());
        if let Some((number, _link)) = self.headset.take() {
            (self.say)(number, "reverted");
        }
        for (card, profile) in std::mem::take(&mut self.before) {
            self.tools.ask(&["set-card-profile", &card, &profile]);
        }
    }
}
