// SPDX-License-Identifier: GPL-2.0-or-later
use crate::controls::{Jack, Local, Request, Route, Row, CROSS, MIC, OFF, OUT_OFF};
use crate::protocol::{
    self as wire, CallEvent, ACK, DL_GAIN, DL_MUTE, RATE, ROUTING, SPEECH_OFF, SPEECH_ON, UL_GAIN,
    UL_MUTE,
};
use crate::speech::{Given, Levels, Trial};
use crate::switch::Switch;
use crate::{invalid, Result};
use std::io::ErrorKind;

pub const NS_MS: u64 = 1_000_000;
pub const NS_SEC: u64 = 1000 * NS_MS;
/// How long the driver may take to pass on the message before this one.
const BUSY_MS: u64 = 500;
/// The same at the start of a call, right after another one. The other side
/// is still being called, and a helper which gives up helps nobody.
pub const START_BUSY_MS: u64 = 5_000;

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
    /// The modem has confirmed the speech channel. Told once, to the service.
    fn ready(&mut self);
    /// One-way, per-child activation pipe. EOF is never a grant.
    fn activation(&mut self) -> Result<bool>;
    fn read(&mut self, node: Node) -> Result<String>;
    fn write(&mut self, node: Node, data: &[u8]) -> Result<()>;
    fn mixer(&mut self, rows: &[Row], strict: bool) -> Result<()>;
    /// Which outputs get speech parameters. Read once per session.
    fn trial(&mut self) -> Trial;
    /// Put the parameters of this output into the shared memory. None after
    /// any failure: the modem then keeps its built-in defaults.
    fn parameters(&mut self, route: Route) -> Option<Given>;
    /// None after any failure, like the parameters.
    fn levels(&mut self, route: Route) -> Option<Levels>;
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
    /// The tone of the ringing peer comes from the phone.
    pub local_ring: bool,
    /// What a helper before this one has left behind, see `sweep`.
    pub left: Option<String>,
    /// SPEECH_ON was sent, and its answer was seen.
    asked: bool,
    ready: bool,
    default: Local,
    trial: Trial,
    levels: Option<Levels>,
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
            local_ring: false,
            left: None,
            asked: false,
            ready: false,
            default,
            trial: Trial::default(),
            levels: None,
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
        self.send_within(packet, BUSY_MS)
    }

    fn send_within(&mut self, packet: &[u8], ms: u64) -> Result<()> {
        for n in 0..ms / 10 {
            self.check_running()?;
            match self.io.write(Node::Audio, packet) {
                // The driver explicitly declined this message. Never
                // resubmit after a short write or an uncertain result.
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    if n + 1 == BUSY_MS / 10 {
                        let state = self.mailbox_state();
                        crate::note(&format!("the way to the modem is busy ({state})"));
                    }
                    self.io.sleep(10);
                }
                result => {
                    if result.is_ok() && n >= BUSY_MS / 10 {
                        crate::note(&format!("the way to the modem was busy for {} ms", n * 10));
                    }
                    return result;
                }
            }
        }
        // Nothing was written, so a later attempt is no repetition.
        Err(crate::own(
            ErrorKind::WouldBlock,
            "the driver still holds an earlier message to the modem",
        ))
    }

    /// The counters of the driver, for the journal. No message contents.
    fn mailbox_state(&mut self) -> String {
        let text = self.io.read(Node::Audio).unwrap_or_default();
        wire::mailbox_state(text.lines().next().unwrap_or_default())
    }

    /// Switched off with a message on its way, the driver would keep it for
    /// the next call and accept nothing else from it.
    fn settle(&mut self) {
        for _ in 0..30 {
            match self.io.read(Node::Audio) {
                Ok(text) if wire::undelivered(text.lines().next().unwrap_or_default()) => {
                    self.io.sleep(10);
                }
                _ => return,
            }
        }
        let state = self.mailbox_state();
        crate::note(&format!("a message to the modem stays behind ({state})"));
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
        if self.asked && !self.ready && ids.contains(&(SPEECH_ON | ACK)) {
            self.ready = true;
            self.io.ready();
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
        crate::note(&format!("no answer {:04x}", id | ACK));
        if strict {
            return Err(invalid("missing speech acknowledgement"));
        }
        Ok(())
    }

    pub fn mute(&mut self, id: u16, on: bool, strict: bool) -> Result<()> {
        self.mailbox(id, i16::from(on))?;
        self.wait(id, if strict { 400 } else { 500 }, strict)
    }

    /// The parameters for this output, if the trial covers it. A Bluetooth
    /// headset (None) keeps the defaults: it cancels its own echo.
    fn given(&mut self, route: Option<Route>) -> Option<Given> {
        let route = route.filter(|r| self.trial.wants(r.output))?;
        self.io.parameters(route)
    }

    /// The levels belong to the block. Without one, today's stay or return.
    fn set_levels(&mut self, route: Option<Route>, given: bool) -> Result<()> {
        let wanted = self.wanted_levels(route, given);
        if wanted == self.levels {
            return Ok(());
        }
        self.levels = wanted;
        self.modem_levels()?;
        self.level_rows()
    }

    fn wanted_levels(&mut self, route: Option<Route>, given: bool) -> Option<Levels> {
        let route = route.filter(|_| given && self.trial.gains)?;
        self.io.levels(route)
    }

    fn modem_levels(&mut self) -> Result<()> {
        let sound = self.levels.and_then(|l| l.sound);
        self.mailbox(DL_GAIN, sound.map_or(-10, |(_, modem)| modem))?;
        self.mailbox(UL_GAIN, self.levels.map_or(92, |l| l.uplink))
    }

    /// The codec rows of these levels, or the usual ones. The line
    /// output is also the music's, so it never stays changed after a call.
    fn level_rows(&mut self) -> Result<()> {
        const LINEOUT: [&str; 19] = [
            "0,0", "1,1", "2,2", "3,3", "4,4", "5,5", "6,6", "7,7", "8,8", "9,9", "10,10", "11,11",
            "12,12", "13,13", "14,14", "15,15", "16,16", "17,17", "18,18",
        ];
        const PGA: [&str; 4] = ["0", "1", "2", "3"];
        let (lineout, pga) = match self.levels {
            Some(l) => (
                LINEOUT.get(l.sound.map_or(0, |(step, _)| step)),
                PGA.get(l.pga),
            ),
            None => (LINEOUT.first(), PGA.get(3)),
        };
        if let Some(value) = lineout {
            self.io.mixer(&[("Lineout Volume", value)], false)?;
        }
        if let Some(value) = pga {
            self.io
                .mixer(&[("PGA1 Volume", value), ("PGA2 Volume", value)], false)?;
        }
        Ok(())
    }

    pub fn notify(&mut self, strict: bool, route: Option<Route>) -> Result<()> {
        let given = self.given(route);
        self.set_levels(route, given.is_some())?;
        self.send(&wire::info_with(ROUTING, RATE, 3, given.as_ref())?)?;
        self.wait(ROUTING, if strict { 650 } else { 1000 }, strict)
    }

    pub fn request(&mut self) -> Result<Request> {
        let txt = self.io.read(Node::Controls)?;
        Request::parse(txt.as_bytes(), self.entry, self.io.now())
    }

    /// The first message of a session, with the parameters of its output.
    fn speech_on(&mut self, strict: bool) -> Result<Option<Levels>> {
        self.trial = self.io.trial();
        let route = Some(Route::new(self.default, false));
        let given = self.given(route);
        let levels = self.wanted_levels(route, given.is_some());
        let packet = wire::info_with(SPEECH_ON, RATE, 0, given.as_ref())?;
        self.send_within(&packet, START_BUSY_MS)?;
        self.asked = true;
        // Right after a call on the other SIM the modem took up to 0.93 s.
        self.wait(SPEECH_ON, if strict { 2000 } else { 1000 }, strict)?;
        Ok(levels)
    }

    /// Once the codec rows of the output are in place.
    fn first_levels(&mut self, levels: Option<Levels>) -> Result<()> {
        self.levels = levels;
        self.modem_levels()?;
        if levels.is_some() {
            self.level_rows()?;
        }
        Ok(())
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
        let swept = self.sweep();
        for rows in [OFF, MIC, self.default.rows()] {
            self.io.mixer(rows, false)?
        }
        self.io.streams()?;
        self.io.sleep(300);
        self.check_running()?;
        self.io.streams()?;
        self.io.write(Node::Direct, b"1")?;
        let levels = self.speech_on(false)?;
        self.first_levels(levels)?;
        self.swept(swept)?;
        self.mute(UL_MUTE, false, false)
    }

    /// After local pickup an IMS modem can require SPEECH_ON before it
    /// reports first RTP. Keep both PCM paths disconnected, all streams
    /// closed and the uplink muted until MM confirms this exact call.
    pub fn start_receive(&mut self) -> Result<()> {
        if self.closing || self.started {
            return Err(invalid("speech route not idle"));
        }
        let swept = self.sweep();
        if self.io.read(Node::Direct)?.trim() != "0" {
            return Err(invalid("speech route not idle"));
        }
        self.check_running()?;
        let mut active = self.io.activation()?;
        self.started = true;
        self.io.write(Node::Enable, b"Y")?;
        self.io.sleep(100);
        self.receive()?;
        self.check_running()?;
        let levels = self.speech_on(true)?;
        self.silence()?;
        self.muted = true;

        // MM normally resolves the CP operation within 1.5 s. A dead
        // parent closes the pipe. Also bound a live but unresponsive one.
        let until = self.io.now().saturating_add(2 * NS_SEC);
        while !active {
            self.check_running()?;
            if self.io.now() >= until {
                return Err(invalid("IMS activation timeout"));
            }
            self.receive()?;
            active = self.io.activation()?;
            if !active {
                self.io.sleep(10);
            }
        }
        self.check_running()?;
        if self.io.activation()? || self.io.read(Node::Direct)?.trim() != "0" {
            return Err(invalid("speech route changed"));
        }
        for rows in [OFF, MIC, self.default.rows()] {
            self.io.mixer(rows, false)?;
        }
        self.io.streams()?;
        self.io.sleep(300);
        self.check_running()?;
        if self.io.activation()? {
            return Err(invalid("duplicate IMS activation"));
        }
        self.io.streams()?;
        self.io.write(Node::Direct, b"1")?;
        self.first_levels(levels)?;
        self.swept(swept)?;
        self.check_running()?;
        let muted = self.request()?.muted;
        if !muted {
            if self.io.activation()? {
                return Err(invalid("duplicate IMS activation"));
            }
            // Everything is confirmed and connected. The end of this helper
            // would silence both directions, so controls() asks again.
            match self.mute(UL_MUTE, false, true) {
                Ok(()) => self.muted = false,
                Err(e) if e.kind() == ErrorKind::Interrupted => return Err(e),
                Err(_) => crate::note("microphone not confirmed, trying again"),
            }
        }
        Ok(())
    }

    /// A helper which was killed on the way to a headset can leave the modem
    /// connected to the streams of the bridge, and both directions muted. Its
    /// programs have ended with it. Whether this is known to be undone.
    pub(super) fn sweep(&mut self) -> bool {
        self.left.is_some() && self.try_sweep().is_ok()
    }

    fn try_sweep(&mut self) -> Result<()> {
        self.io.write(Node::Direct, b"0")?;
        let until = self.io.now().saturating_add(400 * NS_MS);
        while let Err(e) = self.io.frontends(false) {
            if self.io.now() >= until {
                return Err(e);
            }
            self.io.sleep(20);
        }
        if self.io.verify_mixer(&[], false).is_err() {
            self.io.mixer(&CROSS.map(|name| (name, "off")), true)?;
            self.io.verify_mixer(&[], false)?;
        }
        Ok(())
    }

    /// The voice is at the phone. Only now the request of the last helper is
    /// closed, and a headset can have the call again.
    pub(super) fn swept(&mut self, done: bool) -> Result<()> {
        if self.left.is_some() {
            self.mute(DL_MUTE, false, false)?;
            self.answer_left(done);
        }
        Ok(())
    }

    fn answer_left(&mut self, done: bool) {
        let Some(token) = self.left.take() else {
            return;
        };
        if !done {
            crate::note("what the last helper left could not be undone");
        } else if token != "0" {
            self.io.status(&token, Status::Reverted);
        }
    }

    /// The microphone must be known to be off before the call is active. The
    /// request can be repeated without harm, and one answer is enough.
    fn silence(&mut self) -> Result<()> {
        for _ in 0..2 {
            match self.mute(UL_MUTE, true, true) {
                Err(e) if e.kind() == ErrorKind::InvalidData => (),
                result => return result,
            }
        }
        self.mute(UL_MUTE, true, true)
    }

    pub(super) fn stopping_after_detach(&self) -> bool {
        self.closing && !self.started && self.shutdown_error.is_none()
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
        // A failed return to local audio during the call is sticky. A
        // completed shutdown can independently prove an idle mixer, but
        // only with the acknowledgement of this speech-off request.
        let blocked = self.switch.blocked && self.switch.token.is_some();
        let speech = self
            .mailbox(SPEECH_OFF, 0)
            .and_then(|_| self.wait(SPEECH_OFF, 1000, blocked));
        if speech.is_ok() {
            self.settle();
        }
        let detach = self.io.write(Node::Direct, b"0");
        let streams = self.io.close_streams();
        if self.levels.take().is_some() && self.level_rows().is_err() {
            crate::note("usual levels not restored");
        }
        let idle = self.io.mixer(OFF, false);
        // The call has ended before this helper was ready.
        if self.left.is_some() {
            let swept = self.sweep();
            self.answer_left(swept);
        }
        // Left on, the module drops every lookup of a home network and every
        // setting of a SIM, without a word, until the next start.
        let disable = self.io.write(Node::Enable, b"N");
        self.started = false;
        let result = graph
            .and(speech)
            .and(detach)
            .and(streams)
            .and(idle)
            .and(disable)
            .and_then(|()| {
                if blocked {
                    self.confirm_idle_return()?;
                }
                Ok(())
            });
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
            self.notify(false, Some(route))?;
            self.mute(DL_MUTE, false, false)?;
            self.mute(UL_MUTE, want.muted, false)?;
            self.current = route;
            self.muted = want.muted;
        } else if self.muted != want.muted {
            // The conversation is worth more than the button. Try again with
            // the next tick, as the file still asks for it.
            match self.mute(UL_MUTE, want.muted, false) {
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    crate::note("microphone switch not accepted, trying again");
                }
                result => {
                    result?;
                    self.muted = want.muted;
                }
            }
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

    pub fn ringing(&mut self) -> Result<bool> {
        Ok(self.io.read(Node::Tone)?.trim() == "ringback")
    }

    pub fn tick(&mut self, n: u64) -> Result<()> {
        self.receive()?;
        if !self.switch.exclusive() {
            self.local_ring = self.ringing()?;
            self.io.tone(self.local_ring)?;
        }
        self.controls()?;
        if n % 10 == 0 {
            self.io.streams()?
        }
        if matches!(n, 20 | 60 | 120) && !self.switch.exclusive() {
            self.io.mixer(MIC, false)?;
            self.io.mixer(self.current.output.rows(), false)?;
            if self.levels.is_some() {
                self.level_rows()?
            }
            if self.current.headset_mic {
                self.io.mixer(self.current.mic(), false)?
            }
            self.io.write(Node::Direct, b"1")?;
        }
        Ok(())
    }

    fn run(&mut self, receive: bool) -> Result<()> {
        // Before the audio path, which takes a second or more: the sensor
        // must be seen far while the hand is still on its way to the ear.
        // Nothing is darkened without the lease from controls().
        if self.default == Local::Earpiece {
            self.io.screen_start();
        }
        if receive {
            self.start_receive()?;
        } else {
            self.start()?;
        }
        let mut n = 0u64;
        while !self.io.stopping() {
            if receive && self.io.activation()? {
                return Err(invalid("duplicate IMS activation"));
            }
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
            crate::Mode::Run => self.run(false),
            crate::Mode::ImsReceive => self.run(true),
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
