// SPDX-License-Identifier: GPL-2.0-or-later
use crate::controls::{Jack, Local, Request, Route, Row, MIC, OFF, OUT_OFF};
use crate::protocol::{
    self as wire, CallEvent, ACK, DL_GAIN, DL_MUTE, RATE, ROUTING, SPEECH_OFF, SPEECH_ON, UL_GAIN,
    UL_MUTE,
};
use crate::switch::Switch;
use crate::{invalid, Result};
use std::io::ErrorKind;

pub const NS_MS: u64 = 1_000_000;
pub const NS_SEC: u64 = 1000 * NS_MS;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Node {
    Audio,
    Enable,
    Direct,
    Calls,
    Controls,
    Tone,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    Active,
    Reverted,
    Blocked,
}

/// Exactly one driver owns all session resources. The unit test driver
/// implements the same operations with a virtual clock and no device paths.
pub trait Driver {
    fn now(&self) -> u64;
    fn sleep(&mut self, ms: u64);
    fn stopping(&self) -> bool;
    fn read(&mut self, node: Node) -> Result<String>;
    fn write(&mut self, node: Node, data: &[u8]) -> Result<()>;
    fn mixer(&mut self, rows: &[Row], strict: bool) -> Result<()>;
    fn jack(&mut self) -> Jack;
    fn streams(&mut self) -> Result<()>;
    fn tone(&mut self, wanted: bool) -> Result<()>;
    fn close_streams(&mut self) -> Result<()>;
    fn screen_start(&mut self);
    fn screen_signal(&mut self, on: bool);
    fn screen_end(&mut self);
    fn status(&mut self, generation: &str, state: Status);
    fn backend(&mut self) -> Result<()>;
    fn frontends(&mut self, owned: bool) -> Result<()>;
    fn verify_mixer(&mut self, expected: &[&str], subset: bool) -> Result<()>;
    fn spawn_graph(&mut self) -> Result<()>;
    fn graph_write(&mut self, cmd: u8) -> Result<()>;
    fn graph_read(&mut self, ms: u64) -> Result<Option<u8>>;
    fn graph_alive(&mut self) -> Result<()>;
    fn same_desktop(&mut self) -> Result<()>;
    fn stop_graph(&mut self) -> Result<()>;
}

pub struct Engine<D> {
    pub io: D,
    pub switch: Switch,
    pub current: Route,
    pub muted: bool,
    entry: u64,
    seen: u64,
    call_seen: u64,
    jack: Jack,
    jack_at: Option<u64>,
    closing: bool,
    shutdown_error: Option<ErrorKind>,
    started: bool,
    default: Local,
}

impl<D: Driver> Engine<D> {
    pub fn new(io: D, default: Local) -> Self {
        let entry = io.now();
        Self {
            io,
            switch: Switch::default(),
            current: Route::new(default, false),
            muted: false,
            entry,
            seen: 0,
            call_seen: 0,
            jack: Jack::default(),
            jack_at: None,
            closing: false,
            shutdown_error: None,
            started: false,
            default,
        }
    }

    pub fn check_running(&self) -> Result<()> {
        if self.io.stopping() && !self.closing {
            Err(std::io::Error::from(ErrorKind::Interrupted))
        } else {
            Ok(())
        }
    }

    fn send(&mut self, packet: &[u8]) -> Result<()> {
        for _ in 0..50 {
            self.check_running()?;
            match self.io.write(Node::Audio, packet) {
                // The driver explicitly declined this message. Never
                // resubmit after a short write or an uncertain result.
                Err(e) if e.kind() == ErrorKind::WouldBlock => self.io.sleep(10),
                result => return result,
            }
        }
        Err(invalid("audio mailbox busy"))
    }

    pub fn mailbox(&mut self, id: u16, value: i16) -> Result<()> {
        self.send(&wire::mailbox(id, value, 0))
    }

    pub fn receive(&mut self) -> Result<Vec<u16>> {
        let text = self.io.read(Node::Audio)?;
        let (_, body) = text.split_once('\n').unwrap_or(("", ""));
        let ids = wire::rows(body, &mut self.seen, wire::audio_id)?;
        for id in ids.iter().filter_map(|&id| wire::reply(id)) {
            self.mailbox(id, 0)?;
        }
        Ok(ids)
    }

    fn wait(&mut self, id: u16, ms: u64, strict: bool) -> Result<()> {
        let deadline = self.io.now().saturating_add(ms * NS_MS);
        while self.io.now() < deadline {
            self.check_running()?;
            if self.receive()?.contains(&(id | ACK)) {
                return Ok(());
            }
            self.io.sleep(20);
        }
        if strict {
            return Err(invalid("missing speech acknowledgement"));
        }
        eprintln!("a22x-voice: no answer {:04x}", id | ACK);
        Ok(())
    }

    pub fn mute(&mut self, id: u16, on: bool, strict: bool) -> Result<()> {
        self.mailbox(id, i16::from(on))?;
        self.wait(id, if strict { 400 } else { 500 }, strict)
    }

    pub fn notify(&mut self, strict: bool) -> Result<()> {
        self.send(&wire::info(ROUTING, RATE, 3)?)?;
        self.wait(ROUTING, if strict { 650 } else { 1000 }, strict)
    }

    pub fn request(&mut self) -> Result<Request> {
        let txt = self.io.read(Node::Controls)?;
        Request::parse(txt.as_bytes(), self.entry, self.io.now())
    }

    pub fn start(&mut self) -> Result<()> {
        if self.closing {
            return Err(invalid("session closed"));
        }
        self.started = true;
        self.io.write(Node::Enable, b"Y")?;
        self.io.sleep(100);
        self.receive()?;
        self.check_running()?;
        for rows in [OFF, MIC, self.default.rows()] {
            self.io.mixer(rows, false)?
        }
        self.io.streams()?;
        self.io.sleep(300);
        self.check_running()?;
        self.io.streams()?;
        self.io.write(Node::Direct, b"1")?;
        self.send(&wire::info(SPEECH_ON, RATE, 0)?)?;
        self.wait(SPEECH_ON, 1000, false)?;
        self.mailbox(DL_GAIN, -10)?;
        self.mailbox(UL_GAIN, 92)?;
        self.mute(UL_MUTE, false, false)
    }

    pub fn shutdown(&mut self) -> Result<()> {
        if self.closing {
            return match self.shutdown_error {
                Some(kind) => Err(kind.into()),
                None => Ok(()),
            };
        }
        self.closing = true;
        self.io.screen_end();
        let graph = self.shutdown_switch();
        let speech = self
            .mailbox(SPEECH_OFF, 0)
            .and_then(|_| self.wait(SPEECH_OFF, 1000, false));
        let detach = self.io.write(Node::Direct, b"0");
        let streams = self.io.close_streams();
        let idle = self.io.mixer(OFF, false);
        // Left on, the module drops every lookup of a home network and every
        // setting of a SIM, without a word, until the next start.
        let disable = self.io.write(Node::Enable, b"N");
        self.started = false;
        let result = graph
            .and(speech)
            .and(detach)
            .and(streams)
            .and(idle)
            .and(disable);
        self.shutdown_error = result.as_ref().err().map(std::io::Error::kind);
        result
    }

    pub fn local_mixer(&mut self, route: Route, strict: bool) -> Result<()> {
        for rows in [OUT_OFF, route.output.rows(), route.mic()] {
            self.io.mixer(rows, strict)?;
        }
        Ok(())
    }

    pub fn controls(&mut self) -> Result<()> {
        let now = self.io.now();
        if self
            .jack_at
            .map_or(true, |at| now.saturating_sub(at) >= 500 * NS_MS)
        {
            self.jack_at = Some(now);
            self.jack = self.io.jack();
        }
        // A jack probe can span the release of a call's HFP token.
        let want = self.request()?;
        let route = want.local(self.jack, self.default);
        // Revoke the panel lease before a potentially slow handover.
        if want.bluetooth || !self.jack.clear || route.output != Local::Earpiece {
            self.io.screen_signal(false);
        }
        if self.switch_step(&want, want.fallback(self.jack)) {
            self.io.screen_signal(false);
            return Ok(());
        }
        if self.current != route {
            self.mute(DL_MUTE, true, false)?;
            self.mute(UL_MUTE, true, false)?;
            self.local_mixer(route, false)?;
            self.notify(false)?;
            self.mute(DL_MUTE, false, false)?;
            self.mute(UL_MUTE, want.muted, false)?;
            self.current = route;
            self.muted = want.muted;
        } else if self.muted != want.muted {
            self.mute(UL_MUTE, want.muted, false)?;
            self.muted = want.muted;
        }
        if let Some(token) = want.release() {
            if !self.switch.exclusive() && self.switch.token.as_deref() != Some(token) {
                self.switch.token = Some(token.into());
                self.publish(Status::Reverted);
            }
        }
        if route.output == Local::Earpiece
            && self.jack.clear
            && !want.bluetooth
            && self
                .jack_at
                .is_some_and(|t| (t..=t.saturating_add(800 * NS_MS)).contains(&self.io.now()))
        {
            self.io.screen_signal(true);
        }
        Ok(())
    }

    pub fn tick(&mut self, n: u64) -> Result<()> {
        self.receive()?;
        if !self.switch.exclusive() {
            let tone = self.io.read(Node::Tone)?;
            self.io.tone(tone.trim() == "ringback")?;
        }
        self.controls()?;
        if n % 10 == 0 {
            self.io.streams()?
        }
        if matches!(n, 20 | 60 | 120) && !self.switch.exclusive() {
            self.io.mixer(MIC, false)?;
            self.io.mixer(self.current.output.rows(), false)?;
            if self.current.headset_mic {
                self.io.mixer(self.current.mic(), false)?
            }
            self.io.write(Node::Direct, b"1")?;
        }
        Ok(())
    }

    fn run(&mut self) -> Result<()> {
        self.start()?;
        if self.default == Local::Earpiece {
            self.io.screen_start();
        }
        let mut n = 0u64;
        while !self.io.stopping() {
            n = n.wrapping_add(1);
            self.tick(n)?;
            self.io.sleep(50);
        }
        Ok(())
    }

    fn calls(&mut self) -> Result<Vec<CallEvent>> {
        let rows = self.io.read(Node::Calls)?;
        wire::rows(&rows, &mut self.call_seen, wire::call_event)
    }

    /// The diagnostic CLI only. Discard history and consume the answer
    /// opportunity exactly once, even if an incoming event is repeated.
    fn answer(&mut self) -> Result<()> {
        self.io.write(Node::Enable, b"Y")?;
        self.calls()?;
        self.receive()?;
        let deadline = self.io.now().saturating_add(600 * NS_SEC);
        let mut scheduled = None;
        let mut consumed = false;
        while !self.io.stopping() && (self.io.now() < deadline || self.started) {
            self.receive()?;
            let events = self.calls()?;
            // A release can be in the same ring snapshot or arrive during
            // the two-second diagnostic delay. It supersedes any answer.
            if events.contains(&CallEvent::Released) {
                return Ok(());
            }
            if !self.started && events.contains(&CallEvent::Connected) {
                scheduled = None;
                self.start()?;
            } else if !self.started && !consumed && events.contains(&CallEvent::Incoming) {
                consumed = true;
                scheduled = Some(self.io.now().saturating_add(2 * NS_SEC));
            }
            if scheduled.is_some_and(|t| self.io.now() >= t) {
                scheduled = None;
                self.check_running()?;
                self.io.write(Node::Calls, b"answer")?;
            }
            self.io.sleep(50);
        }
        Ok(())
    }

    pub fn execute(&mut self, mode: crate::Mode) -> Result<()> {
        let result = match mode {
            crate::Mode::Run => self.run(),
            crate::Mode::Answer => self.answer(),
            crate::Mode::Off => return self.shutdown(),
        };
        let result = match result {
            Err(e) if e.kind() == ErrorKind::Interrupted && self.io.stopping() => Ok(()),
            other => other,
        };
        if self.started {
            let shutdown = self.shutdown();
            result.and(shutdown)
        } else {
            result
        }
    }
}
