// SPDX-License-Identifier: GPL-2.0-or-later
//! Virtual driver state. No filesystem, audio, modem, child or bus.
use super::hex;
use crate::controls::{Jack, Local, Route, Row, CROSS, DIRECT, MIC, OFF};
use crate::engine::{Driver, Engine, Node, Status, NS_MS, NS_SEC};
use crate::protocol::{
    audio_id, info, info_with, mailbox, ACK, DL_GAIN, DL_MUTE, RATE, ROUTING, SPEECH_OFF,
    SPEECH_ON, UL_GAIN, UL_MUTE,
};
use crate::speech::{Given, Levels, Trial};
use crate::{invalid, Mode, Result};
use std::collections::{BTreeSet, VecDeque};
use std::io::ErrorKind;

#[derive(Default)]
struct Fixture {
    at: u64,
    active_ms: Option<u64>,
    cancel_ms: Option<u64>,
    stop_ms: Option<u64>,
    sequence: u64,
    attempts: usize,
    busy: usize,
    /// The driver holds a message of the previous call until then.
    held_ms: Option<u64>,
    /// The last message of this session leaves the driver only after so many
    /// looks at it.
    behind: usize,
    ready: Vec<u64>,
    packets: Vec<(u16, i16)>,
    audio: String,
    omit: Option<u16>,
    /// So many answers to this message get lost.
    lose: Option<(u16, i16, u8)>,
    /// The answer to SPEECH_ON comes only at this time.
    speech_at: Option<u64>,
    uncertain: Option<u16>,
    controls: String,
    call_log: VecDeque<String>,
    answers: u8,
    jack: Jack,
    reads: usize,
    playback: bool,
    tone: bool,
    /// The peer answers at this time.
    tone_until: Option<u64>,
    tones: Vec<bool>,
    leases: Vec<bool>,
    started: bool,
    ended: bool,
    local: bool,
    cross: BTreeSet<&'static str>,
    mix: Vec<Row>,
    strict: usize,
    sent: Vec<u8>,
    replies: VecDeque<u8>,
    /// The headset leaves its music only at this time.
    headset_at: Option<u64>,
    graph: bool,
    opens: u8,
    stops: u8,
    reports: Vec<(String, Status)>,
    fault: &'static str,
    replace_at: Option<usize>,
    replace_on: Option<(&'static str, String)>,
    events: Vec<String>,
    trial: Trial,
    refuse: bool,
    /// Killed at this step, counted from the first one.
    dies_at: Option<usize>,
    steps: usize,
    handed: Vec<Route>,
    wire: Vec<Vec<u8>>,
}
impl Fixture {
    fn with_time() -> Self {
        Self {
            at: NS_SEC,
            ..Self::default()
        }
    }
    /// SIGKILL: no code of the helper runs any more.
    fn step(&mut self) {
        self.steps += 1;
        if self.dies_at == Some(self.steps) {
            std::panic::resume_unwind(Box::new("killed"));
        }
    }
    fn event(&mut self, tag: &str) -> Result<()> {
        self.step();
        self.events.push(tag.to_owned());
        self.replace_controls(tag);
        if self.fault == tag {
            return Err(invalid("injected fixture failure"));
        }
        Ok(())
    }
    fn replace_controls(&mut self, tag: &str) {
        if self.replace_on.as_ref().is_some_and(|(at, _)| *at == tag) {
            self.controls = self.replace_on.take().unwrap().1;
        }
    }
    fn enqueue(&mut self, id: u16) {
        self.sequence += 1;
        self.audio += &format!("{} 16 {}\n", self.sequence, hex(&mailbox(id, 0, 0)));
    }
    fn request_bt(&mut self, muted: bool) {
        self.controls = format!(
            "route=bluetooth\nbt={}\nmute={}\n",
            self.at,
            u8::from(muted)
        );
    }
    fn status_last(&self) -> Option<Status> {
        self.reports.last().map(|(_, status)| *status)
    }
}

impl Driver for Fixture {
    fn now(&self) -> u64 {
        self.at
    }
    fn sleep(&mut self, ms: u64) {
        self.at += ms * NS_MS
    }
    fn stopping(&self) -> bool {
        self.stop_ms.is_some_and(|t| self.at >= t * NS_MS)
    }
    fn ready(&mut self) {
        self.ready.push(self.at / NS_MS)
    }
    fn activation(&mut self) -> Result<bool> {
        if !self.events.iter().any(|e| e == "ims-active") {
            assert!(!self.local && !self.playback && !self.graph);
            assert!(self.mix.iter().all(|(name, _)| CROSS.contains(name)));
        }
        if self.cancel_ms.is_some_and(|t| self.at >= t * NS_MS) {
            return Err(invalid("IMS pipe closed"));
        }
        let ready = self.active_ms.is_some_and(|t| self.at >= t * NS_MS);
        if ready {
            self.active_ms = None;
            self.event("ims-active")?;
        }
        Ok(ready)
    }
    fn read(&mut self, node: Node) -> Result<String> {
        Ok(match node {
            Node::Audio => {
                if self.speech_at.take_if(|at| *at <= self.at).is_some() {
                    self.enqueue(SPEECH_ON | ACK);
                }
                let held = self.held_ms.is_some_and(|t| self.at < t * NS_MS) || self.behind > 0;
                self.behind = self.behind.saturating_sub(1);
                format!(
                    "state=1 on=1 rx=7 tx=9 pending={} q0=8/8,16/16\n{}",
                    if held { 16 } else { 0 },
                    std::mem::take(&mut self.audio)
                )
            }
            Node::Direct => u8::from(self.local).to_string(),
            Node::Controls => {
                self.reads += 1;
                if self.replace_at == Some(self.reads) {
                    self.controls = "route=speaker\nmute=1\n".into();
                }
                self.controls.clone()
            }
            Node::Calls => self.call_log.pop_front().unwrap_or_default(),
            Node::Tone => {
                if self.tone_until.is_some_and(|t| self.at >= t) {
                    self.tone = false;
                }
                if self.tone {
                    "ringback".to_owned()
                } else {
                    String::new()
                }
            }
            Node::Enable => {
                self.event("read-enable")?;
                if self
                    .events
                    .iter()
                    .rev()
                    .find(|e| matches!(e.as_str(), "enable" | "disable"))
                    .map(String::as_str)
                    == Some("disable")
                    && self.fault != "still-enabled"
                {
                    "N\n".into()
                } else {
                    "Y\n".into()
                }
            }
        })
    }
    fn write(&mut self, node: Node, data: &[u8]) -> Result<()> {
        match node {
            Node::Audio => {
                self.step();
                self.attempts += 1;
                if self.held_ms.is_some_and(|t| self.at < t * NS_MS) {
                    return Err(ErrorKind::WouldBlock.into());
                }
                if self.busy > 0 {
                    self.busy -= 1;
                    return Err(ErrorKind::WouldBlock.into());
                }
                let id = audio_id(data).unwrap();
                let value = if data.len() == 16 {
                    i16::from_le_bytes([data[4], data[5]])
                } else {
                    assert_eq!(data.len(), 150);
                    0
                };
                self.packets.push((id, value));
                self.wire.push(data.to_vec());
                if self.uncertain == Some(id) {
                    return Err(ErrorKind::WriteZero.into());
                }
                if id == SPEECH_ON && self.speech_at.is_some() {
                    return Ok(());
                }
                if let Some((lost, at, n)) = &mut self.lose {
                    if (*lost, *at) == (id, value) && *n > 0 {
                        *n -= 1;
                        return Ok(());
                    }
                }
                if self.omit != Some(id)
                    && matches!(id, SPEECH_ON | SPEECH_OFF | UL_MUTE | DL_MUTE | ROUTING)
                {
                    self.enqueue(id | ACK)
                }
            }
            Node::Direct => {
                self.local = data == b"1";
                if self.local {
                    assert!(
                        self.cross.is_empty() && !self.graph,
                        "local and graph overlap"
                    );
                    self.event("direct-on")?
                } else {
                    self.event("direct-off")?
                }
            }
            Node::Enable => self.event(match data {
                b"Y" => "enable",
                b"N" => "disable",
                _ => return Err(invalid("unexpected switch")),
            })?,
            Node::Calls => {
                assert_eq!(data, b"answer");
                self.answers += 1;
                self.event("answer")?
            }
            _ => return Err(invalid("unexpected write")),
        }
        Ok(())
    }
    fn mixer(&mut self, rows: &[Row], strict: bool) -> Result<()> {
        for &(name, val) in rows {
            self.mix.push((name, val));
            if let Some(i) = CROSS.iter().position(|k| *k == name) {
                assert!(strict && !self.local);
                if val == "on" {
                    self.cross.insert(name);
                } else {
                    self.cross.remove(name);
                }
                self.event(&format!("cross-{i}-{val}"))?
            } else if strict {
                self.strict += 1;
                self.event("strict-mixer")?
            }
        }
        Ok(())
    }
    fn trial(&mut self) -> Trial {
        self.trial
    }
    fn parameters(&mut self, route: Route) -> Option<Given> {
        if self.refuse {
            return None;
        }
        self.handed.push(route);
        Some(Given {
            index: 0xc000 * ((self.handed.len() as u32 - 1) % 3),
            common: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 0x1234],
            debug: [0x55; 16],
        })
    }
    fn levels(&mut self, route: Route) -> Option<Levels> {
        let speaker = route.output == Local::Speaker;
        Some(Levels {
            pga: if speaker { 2 } else { 1 },
            uplink: if speaker { 40 } else { 36 },
            sound: speaker.then_some((9, -16)),
        })
    }
    fn jack(&mut self) -> Jack {
        self.replace_controls("jack");
        self.jack
    }
    fn streams(&mut self) -> Result<()> {
        self.playback = true;
        self.event("keep")
    }
    fn tone(&mut self, want: bool) -> Result<()> {
        self.tones.push(want);
        Ok(())
    }
    fn close_streams(&mut self) -> Result<()> {
        self.event("close-streams")?;
        self.playback = false;
        Ok(())
    }
    fn screen_start(&mut self) {
        self.started = true;
    }
    fn screen_signal(&mut self, on: bool) {
        self.leases.push(on);
    }
    fn screen_end(&mut self) {
        self.ended = true;
    }
    fn status(&mut self, token: &str, state: Status) {
        self.reports.push((token.into(), state));
    }
    fn backend(&mut self) -> Result<()> {
        self.event("backend")
    }
    fn frontends(&mut self, owned: bool) -> Result<()> {
        if owned {
            assert!(self.graph && self.cross.len() == 4);
        }
        self.event(if owned { "owned" } else { "closed" })
    }
    fn verify_mixer(&mut self, expected: &[&str], subset: bool) -> Result<()> {
        if subset {
            assert_eq!(expected, DIRECT);
            assert!(self.local);
            self.event("direct-verify")
        } else if expected.is_empty() && !self.cross.is_empty() {
            Err(invalid("a crosspoint is still there"))
        } else {
            assert_eq!(
                expected.iter().copied().collect::<BTreeSet<_>>(),
                self.cross
            );
            self.event(if expected.is_empty() {
                "blank"
            } else {
                "active"
            })
        }
    }
    fn spawn_graph(&mut self) -> Result<()> {
        self.event("spawn")?;
        assert!(!self.graph);
        self.graph = true;
        self.opens += 1;
        match self.fault {
            "timeout" => (),
            _ if self.headset_at.is_some() => (),
            "bad-ready" => self.replies.push_back(b'?'),
            _ => self.replies.push_back(b'L'),
        }
        Ok(())
    }
    fn graph_write(&mut self, cmd: u8) -> Result<()> {
        // Only the headset warm-up runs while the call is still on the handset.
        assert!(self.graph && (cmd == b'w' || !self.local));
        self.sent.push(cmd);
        if self.fault == "missing-graph-ack" {
            return Ok(());
        }
        self.replies.push_back(match cmd {
            b'o' => b'P',
            // The headset link is checked before anything is detached.
            b'w' if self.fault == "warm-fail" => b'F',
            b'w' => b'B',
            _ => cmd.to_ascii_uppercase(),
        });
        self.event(&format!("cmd-{}", cmd as char))
    }
    fn graph_read(&mut self, ms: u64) -> Result<Option<u8>> {
        let reply = self.replies.pop_front();
        if reply.is_none() {
            self.sleep(ms);
            self.replace_controls("waiting");
            if self.headset_at.take_if(|at| *at <= self.at).is_some() {
                self.replies.push_back(b'L');
            }
        }
        Ok(reply)
    }
    fn graph_alive(&mut self) -> Result<()> {
        self.event("alive")
    }
    fn same_desktop(&mut self) -> Result<()> {
        self.event("desktop")
    }
    fn stop_graph(&mut self) -> Result<()> {
        assert!(self.graph);
        self.stops += 1;
        self.event("stop")?;
        self.graph = false;
        self.replies.clear();
        Ok(())
    }
}

fn running() -> Engine<Fixture> {
    let mut engine = Engine::new(Fixture::with_time(), Local::Earpiece);
    engine.start().unwrap();
    engine
}
fn active() -> Engine<Fixture> {
    let mut e = running();
    e.io.request_bt(false);
    e.controls().unwrap();
    assert!(e.switch.active);
    e
}

#[test]
fn ims_speech_is_prepared_once_and_connected_only_after_the_private_grant() {
    for grant in [1000, 1150, 2000] {
        for mute in [false, true] {
            let mut io = Fixture::with_time();
            io.active_ms = Some(grant);
            io.controls = format!("route=earpiece\nmute={}\n", u8::from(mute));
            io.stop_ms = Some(grant + 800);
            let mut e = Engine::new(io, Local::Earpiece);
            e.execute(Mode::ImsReceive).unwrap();
            let ix = |s: &str| e.io.events.iter().position(|v| v == s).unwrap();
            assert!(ix("ims-active") < ix("direct-on"));
            assert!(ix("direct-on") < ix("direct-off"));
            let mut expected = vec![(SPEECH_ON, 0), (UL_MUTE, 1), (DL_GAIN, -10), (UL_GAIN, 92)];
            if !mute {
                expected.push((UL_MUTE, 0));
            }
            expected.push((SPEECH_OFF, 0));
            assert_eq!(e.io.packets, expected);
            assert!(!e.io.local && !e.io.playback);
        }
    }
}

/// An incoming call right after one on the other SIM: the modem answers late,
/// and the grant of the service comes long after the pickup. The call must not
/// lose its voice for one answer.
#[test]
fn ims_speech_survives_a_late_or_lost_answer() {
    for (late, lose) in [
        (Some(1100 + 926), None),
        (Some(1100 + 1900), None),
        (None, Some((UL_MUTE, 1, 2))),
        (None, Some((UL_MUTE, 0, 1))),
        (Some(1100 + 926), Some((UL_MUTE, 1, 1))),
    ] {
        for grant in [1000, 1450] {
            let mut io = Fixture::with_time();
            io.active_ms = Some(grant);
            io.speech_at = late.map(|ms| ms * NS_MS);
            io.lose = lose;
            io.stop_ms = Some(6000);
            let mut e = Engine::new(io, Local::Earpiece);
            e.execute(Mode::ImsReceive).unwrap();
            let ix = |s: &str| e.io.events.iter().position(|v| v == s).unwrap();
            assert!(ix("ims-active") < ix("direct-on"));
            assert_eq!(e.io.events.iter().filter(|v| *v == "direct-off").count(), 1);
            let on =
                e.io.packets
                    .iter()
                    .rposition(|p| *p == (UL_MUTE, 0))
                    .unwrap();
            let off =
                e.io.packets
                    .iter()
                    .rposition(|p| *p == (UL_MUTE, 1))
                    .unwrap();
            assert!(off < on, "the microphone is open in the end");
            assert_eq!(e.io.packets.iter().filter(|p| p.0 == SPEECH_ON).count(), 1);
        }
    }
}

#[test]
fn ims_cancel_timeout_lost_parent_and_missing_speech_ack_never_connect_a_microphone() {
    for (grant, cancel, omit) in [
        (None, None, None),
        (None, Some(1270), None),
        (Some(1000), Some(1100), None),
        (Some(1200), Some(1350), None),
        (Some(1000), None, Some(SPEECH_ON)),
        (Some(1100), None, Some(UL_MUTE)),
    ] {
        let mut io = Fixture::with_time();
        io.active_ms = grant;
        io.cancel_ms = cancel;
        io.omit = omit;
        io.stop_ms = Some(5000);
        let mut e = Engine::new(io, Local::Earpiece);
        assert!(e.execute(Mode::ImsReceive).is_err());
        assert!(!e.io.events.iter().any(|s| s == "direct-on"));
        assert!(!e.io.packets.contains(&(UL_MUTE, 0)));
        assert_eq!(e.io.packets.last(), Some(&(SPEECH_OFF, 0)));
        assert!(!e.io.local && !e.io.playback);
        // The sensor may already be watched, but no lease was ever given.
        assert!(!e.io.leases.contains(&true) && e.io.ended);
    }
    let mut io = Fixture::with_time();
    io.local = true;
    let mut e = Engine::new(io, Local::Earpiece);
    assert!(e.execute(Mode::ImsReceive).is_err());
    assert!(e.io.packets.is_empty());
}

#[test]
fn startup_and_stop_are_ordered_once() {
    let mut e = running();
    assert_eq!(
        e.io.packets,
        [(SPEECH_ON, 0), (DL_GAIN, -10), (UL_GAIN, 92), (UL_MUTE, 0)]
    );
    assert_eq!(e.io.mix, [OFF, MIC, Local::Earpiece.rows()].concat());
    assert!(e.io.local && e.io.playback);
    e.shutdown().unwrap();
    e.shutdown().unwrap();
    assert_eq!(e.io.packets[4..], [(SPEECH_OFF, 0)]);
    assert!(!e.io.playback && !e.io.local);
    assert!(e.io.mix.ends_with(OFF));
}

#[test]
fn unconfirmed_stream_exit_is_reported_once_and_never_restarts() {
    let mut e = running();
    e.io.fault = "close-streams";
    let error = e.shutdown().unwrap_err().kind();
    assert_eq!(error, ErrorKind::InvalidData);
    assert!(!e.io.local && e.io.playback && e.io.mix.ends_with(OFF));
    let before = e.io.events.clone();
    e.io.fault = "";
    assert_eq!(e.shutdown().unwrap_err().kind(), error);
    assert!(e.start().is_err());
    assert_eq!(e.io.events, before);
    assert_eq!(e.io.packets[4..], [(SPEECH_OFF, 0)]);
}

#[test]
fn failed_graph_stop_remains_exclusive_across_leave_and_shutdown() {
    let mut e = active();
    e.io.fault = "stop";
    e.io.controls = "route=speaker".into();
    e.controls().unwrap();
    assert_eq!(e.io.stops, 1);
    assert!(e.io.graph && e.switch.blocked && !e.io.local);
    e.io.fault = "";
    assert!(e.shutdown().is_err());
    assert!(e.shutdown().is_err());
    assert_eq!(e.io.stops, 1);
    assert_eq!(e.io.opens, 1);
    assert!(e.io.graph && !e.io.local && !e.io.playback);
    assert_eq!(e.io.status_last(), Some(Status::Blocked));
}

#[test]
fn stopped_session_releases_resources() {
    for device in [Local::Earpiece, Local::Speaker, Local::Headset] {
        let mut io = Fixture::with_time();
        io.stop_ms = Some(1710);
        let mut e = Engine::new(io, device);
        e.execute(Mode::Run).unwrap();
        assert_eq!(e.io.started, device == Local::Earpiece);
        assert!(e.io.ended && !e.io.playback && !e.io.local);
        assert_eq!(e.io.packets.last(), Some(&(SPEECH_OFF, 0)));
    }
}

/// Log of 25.12.2026: a call right after another one. The driver still held a
/// message, the helper gave up after half a second, twice, and the call was
/// answered without a voice.
#[test]
fn a_call_right_after_another_waits_for_the_way_to_the_modem() {
    // The clock starts at 1 s. The first message is due after 0.1 or 0.4 s.
    for held in [1_000, 1_200, 1_500, 2_000, 3_000, 4_000, 6_000] {
        for receive in [false, true] {
            let mut io = Fixture::with_time();
            io.held_ms = Some(held);
            if receive {
                io.active_ms = Some(held + 1_000);
            }
            let mut e = Engine::new(io, Local::Earpiece);
            if receive {
                e.start_receive().unwrap();
            } else {
                e.start().unwrap();
            }
            assert_eq!(e.io.packets[0].0, SPEECH_ON);
            let first = held.max(if receive { 1_100 } else { 1_400 });
            assert_eq!(e.io.ready.len(), 1, "told once");
            assert!((first..=first + 40).contains(&e.io.ready[0]), "{held}");
        }
    }
}

/// The call can be active while the way is still shut. The grant waits.
#[test]
fn a_grant_which_comes_first_is_not_lost() {
    let mut io = Fixture::with_time();
    io.held_ms = Some(3_000);
    io.active_ms = Some(1_050);
    let mut e = Engine::new(io, Local::Earpiece);
    e.start_receive().unwrap();
    assert!(e.io.local && !e.muted && e.io.ready.len() == 1);
    assert!(e.io.at < 3_600 * NS_MS);
}

#[test]
fn a_way_which_stays_shut_ends_the_helper_with_its_reason() {
    let mut io = Fixture::with_time();
    io.held_ms = Some(60_000);
    let mut e = Engine::new(io, Local::Earpiece);
    let error = e.execute(Mode::Run).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::WouldBlock);
    assert_eq!(
        crate::reason(&error),
        "the driver still holds an earlier message to the modem"
    );
    assert!(e.io.packets.is_empty() && e.io.ready.is_empty() && !e.io.local);
    // The end of the call does not wait for the modem.
    let mut io = Fixture::with_time();
    io.held_ms = Some(60_000);
    io.stop_ms = Some(2_000);
    let mut e = Engine::new(io, Local::Earpiece);
    assert!(e.execute(Mode::Run).is_err());
    assert!(e.io.at < 2_600 * NS_MS);
}

#[test]
fn only_the_answer_of_the_modem_makes_a_helper_ready() {
    let mut io = Fixture::with_time();
    // An answer from the previous call is still in the list.
    io.enqueue(SPEECH_ON | ACK);
    io.speech_at = Some(3_000 * NS_MS);
    let mut e = Engine::new(io, Local::Earpiece);
    e.start().unwrap();
    assert!(e.io.ready.is_empty());
    while e.io.at < 3_100 * NS_MS {
        e.receive().unwrap();
        e.io.sleep(50);
    }
    assert_eq!(e.io.ready.len(), 1);
}

#[test]
fn nothing_stays_behind_for_the_next_call() {
    for (looks, ms) in [(0, 0), (5, 50), (500, 300)] {
        let mut e = running();
        e.io.behind = looks;
        let at = e.io.at;
        e.io.behind += usize::from(looks > 0);
        e.shutdown().unwrap();
        assert!((e.io.at - at) / NS_MS <= ms + 20, "{looks}");
        assert_eq!(e.io.events.last().unwrap(), "disable");
        assert_eq!(e.io.behind > 0, looks == 500);
    }
}

/// A mailbox that takes nothing must not cost the conversation. The file
/// still asks for silence, so the next tick writes it.
#[test]
fn a_busy_mailbox_delays_the_mute_and_keeps_the_call() {
    for on in [true, false] {
        let mut e = running();
        if !on {
            e.io.controls = "route=earpiece\nmute=1\n".into();
            e.controls().unwrap();
        }
        let sent = e.io.packets.len();
        e.io.controls = format!("route=earpiece\nmute={}\n", u8::from(on));
        e.io.busy = 55;
        e.controls().unwrap();
        assert_eq!((e.muted, e.io.packets.len()), (!on, sent));
        assert!(e.io.local, "the audio path stays");
        e.controls().unwrap();
        assert_eq!(e.io.packets[sent..], [(UL_MUTE, i16::from(on))]);
        assert_eq!(e.muted, on);
        e.controls().unwrap();
        assert_eq!(e.io.packets.len(), sent + 1);
    }
}

#[test]
fn local_priority_mute_and_panel_lease() {
    let mut e = running();
    e.io.jack.clear = true;
    e.controls().unwrap();
    assert_eq!(e.io.leases, [true]);
    e.io.jack = Jack {
        headphones: true,
        microphone: true,
        clear: false,
    };
    e.io.controls = "mute=1".into();
    e.controls().unwrap();
    assert_eq!(e.current.output, Local::Earpiece);
    assert_eq!(e.io.packets.last(), Some(&(UL_MUTE, 1)));
    e.io.sleep(500);
    e.controls().unwrap();
    assert_eq!(e.current, Route::new(Local::Headset, true));
    assert_eq!(e.io.leases.last(), Some(&false));
    assert!(e.io.packets.ends_with(&[
        (DL_MUTE, 1),
        (UL_MUTE, 1),
        (ROUTING, 0),
        (DL_MUTE, 0),
        (UL_MUTE, 1)
    ]));
    e.io.controls = "route=speaker\nmute=0".into();
    e.controls().unwrap();
    assert_eq!(e.current, Route::new(Local::Speaker, false));
    assert!(!e.muted);
    e.io.tone = true;
    e.tick(20).unwrap();
    assert_eq!(e.io.tones, [true]);
    assert!(e.io.mix.ends_with(Local::Speaker.rows()));
    e.io.tone = false;
    e.tick(21).unwrap();
    assert_eq!(e.io.tones, [true, false]);
}

#[test]
fn stale_jack_sample_cannot_extend_lease() {
    let mut e = running();
    e.io.jack.clear = true;
    e.io.controls = "route=speaker".into();
    e.controls().unwrap();
    e.io.omit = Some(ROUTING);
    e.io.controls = "route=earpiece".into();
    e.controls().unwrap();
    assert!(!e.io.leases.contains(&true));
}

#[test]
fn acknowledge_only_known_packets_once() {
    let mut e = running();
    for id in [0xafa0, 0xaf78, 0xaf90, 0xafb5, 0xaf77] {
        e.io.enqueue(id)
    }
    e.receive().unwrap();
    e.receive().unwrap();
    assert_eq!(
        e.io.packets[4..],
        [(0x2fa0, 0), (0x2f78, 0), (0x2f90, 0), (0x2fb5, 0)]
    );
}

#[test]
fn no_replay_after_uncertain_write() {
    let mut e = running();
    e.io.busy = 2;
    e.io.uncertain = Some(UL_MUTE);
    let at = e.io.now();
    assert!(e.mute(UL_MUTE, true, false).is_err());
    assert_eq!(e.io.now() - at, 20 * NS_MS);
    assert_eq!(e.io.packets[4..], [(UL_MUTE, 1)]);
    e.io.busy = 55;
    assert!(e.mailbox(UL_MUTE, 1).is_err());
    assert_eq!(e.io.busy, 5);
    assert_eq!(e.io.packets.len(), 5);
}

#[test]
fn startup_fault_still_cleans_once() {
    for fault in ["keep", "direct-on"] {
        let mut io = Fixture::with_time();
        io.fault = fault;
        let mut e = Engine::new(io, Local::Earpiece);
        assert!(e.execute(Mode::Run).is_err());
        assert_eq!(e.io.packets, [(SPEECH_OFF, 0)]);
        assert!(!e.io.local && !e.io.playback);
    }
}

#[test]
fn diagnostic_consumes_only_new_rings_once() {
    let mut io = Fixture::with_time();
    io.call_log = ["1 3 020200", "1 3 020200\n2 3 020200\n3 3 020200"]
        .map(String::from)
        .into();
    io.call_log.extend((0..40).map(|_| String::new()));
    io.call_log
        .extend(["4 7 02050000000003", "5 7 02050000000004"].map(String::from));
    let mut e = Engine::new(io, Local::Earpiece);
    e.execute(Mode::Answer).unwrap();
    assert_eq!(e.io.answers, 1);
    assert_eq!(e.io.packets.first(), Some(&(SPEECH_ON, 0)));
    assert_eq!(e.io.packets.last(), Some(&(SPEECH_OFF, 0)));
}
#[test]
fn failed_diagnostic_answer_is_never_repeated() {
    let mut io = Fixture::with_time();
    io.fault = "answer";
    io.call_log = ["", "1 3 020200\n2 3 020200"].map(String::from).into();
    let mut e = Engine::new(io, Local::Speaker);
    assert!(e.execute(Mode::Answer).is_err());
    assert_eq!(e.io.answers, 1);
    assert!(e.io.packets.is_empty());
}

#[test]
fn bluetooth_mute_switch_and_local_release() {
    let mut e = active();
    assert!(e.switch.exclusive() && !e.io.local && e.io.graph);
    assert_eq!(e.io.status_last(), Some(Status::Active));
    assert_eq!(e.io.sent, b"wou");
    let before = e.io.mix.len();
    e.io.controls = e.io.controls.replace("mute=0", "mute=1");
    e.tick(20).unwrap();
    assert!(e.muted);
    assert_eq!(e.io.sent, b"woum");
    assert_eq!(e.io.mix.len(), before);
    assert!(e.io.tones.is_empty());
    let token = e.switch.token.clone().unwrap();
    e.io.controls = format!("route=speaker\nmute=1\nbt_release={token}");
    e.controls().unwrap();
    assert!(e.io.local && !e.switch.exclusive() && !e.io.graph && e.io.cross.is_empty());
    assert_eq!(e.io.reports.last(), Some(&(token, Status::Reverted)));
    assert!(e.current.output == Local::Speaker && e.muted);
}

/// The peer still rings: its tone goes on in the headset, and the answer
/// only ends it. No way, mixer or mute changes with the first word.
#[test]
fn the_tone_of_a_ringing_peer_moves_to_the_headset() {
    let mut e = running();
    e.io.tone = true;
    e.tick(1).unwrap();
    assert_eq!(e.io.tones, [true]);
    e.io.request_bt(false);
    e.tick(2).unwrap();
    assert!(e.switch.active);
    e.tick(3).unwrap();
    assert_eq!(e.io.sent, b"wout");
    assert_eq!(e.io.tones, [true, true, false]);
    let (packets, mix) = (e.io.packets.len(), e.io.mix.len());
    e.io.tone = false;
    e.tick(4).unwrap();
    e.tick(5).unwrap();
    assert_eq!(e.io.sent, b"woutn");
    assert_eq!((e.io.packets.len(), e.io.mix.len()), (packets, mix));
    assert_eq!(e.io.tones.len(), 3);
    assert_eq!(e.io.status_last(), Some(Status::Active));
}

#[test]
fn an_answer_on_the_way_to_the_headset_ends_the_tone_of_the_phone() {
    let mut e = running();
    e.io.tone = true;
    e.tick(1).unwrap();
    e.io.request_bt(false);
    let answer = e.io.at + NS_SEC;
    e.io.tone_until = Some(answer);
    e.io.headset_at = Some(answer + 5 * NS_SEC);
    e.tick(2).unwrap();
    assert!(e.switch.active);
    // Long before the headset was there.
    assert_eq!(e.io.tones, [true, true, false]);
    e.tick(3).unwrap();
    assert_eq!(e.io.sent, b"wou");
}

/// A headset which goes while it rings: the tone is at the phone again.
#[test]
fn a_ringing_peer_is_heard_at_the_phone_without_the_headset() {
    for fault in ["alive", "cmd-t"] {
        let mut e = running();
        e.io.tone = true;
        e.io.request_bt(false);
        e.tick(1).unwrap();
        assert!(e.switch.active);
        e.io.fault = fault;
        e.tick(2).unwrap();
        e.io.fault = "";
        e.tick(3).unwrap();
        assert!(
            e.io.local && !e.io.graph && !e.switch.exclusive(),
            "{fault}"
        );
        assert_eq!(e.io.status_last(), Some(Status::Reverted));
        assert_eq!(e.io.tones.last(), Some(&true));
    }
}

/// The kernel ends its children and closes their streams. The mixer and the
/// speech engine of the modem stay as they are.
fn killed(e: Engine<Fixture>) -> Fixture {
    let mut io = e.io;
    (io.graph, io.playback, io.dies_at) = (false, false, None);
    (io.tone, io.active_ms, io.stop_ms) = (false, None, None);
    io.replies.clear();
    io.mix.clear();
    // The service has taken the request back.
    io.controls.clear();
    io
}

fn last(io: &Fixture, id: u16) -> Option<i16> {
    io.packets.iter().rfind(|p| p.0 == id).map(|p| p.1)
}

/// Killed at every single step on the way to a headset, on it, and on the way
/// back: the next helper has both directions at the phone within a second, and
/// the headset can have the call again.
#[test]
fn whatever_kills_the_helper_the_next_one_has_the_voice() {
    for (rings, back) in [(false, false), (true, false), (false, true)] {
        let mut points = 0;
        for step in 1.. {
            let mut e = running();
            e.io.tone = rings;
            let token = e.io.at.to_string();
            e.io.request_bt(false);
            if back {
                e.controls().unwrap();
                e.io.controls = format!("route=earpiece\nmute=0\nbt_release={token}");
            }
            e.io.dies_at = Some(e.io.steps + step);
            let run = std::panic::AssertUnwindSafe(|| (1..4).try_for_each(|n| e.tick(n)));
            if std::panic::catch_unwind(run).is_ok() {
                break;
            }
            points += 1;
            let case = (rings, back, step);
            let io = killed(e);
            let start = io.at;
            let mut e = Engine::new(io, Local::Earpiece);
            e.left = Some(token.clone());
            e.start().unwrap();
            assert!(e.io.at - start < 800 * NS_MS, "{case:?}");
            assert!(
                e.io.local && e.io.playback && e.io.cross.is_empty(),
                "{case:?}"
            );
            assert_eq!(last(&e.io, UL_MUTE), Some(0), "{case:?}");
            assert_eq!(last(&e.io, DL_MUTE), Some(0), "{case:?}");
            assert_eq!(e.io.reports.last(), Some(&(token, Status::Reverted)));
            e.io.sleep(1000);
            e.io.request_bt(false);
            e.tick(1).unwrap();
            assert!(e.switch.active, "{case:?}");
        }
        assert!(points > if back { 15 } else { 30 }, "{points}");
    }
}

/// The call has ended with the helper on the headset. The next one comes in.
#[test]
fn an_incoming_call_has_its_voice_after_a_killed_helper() {
    for on_headset in [false, true] {
        let e = if on_headset { active() } else { running() };
        let mut io = killed(e);
        let start = io.at / NS_MS;
        io.active_ms = Some(start + 400);
        io.stop_ms = Some(start + 2000);
        let mut e = Engine::new(io, Local::Earpiece);
        e.left = Some(if on_headset { "7" } else { "0" }.into());
        let before = e.io.reports.len();
        e.execute(Mode::ImsReceive).unwrap();
        let told = &e.io.reports[before..];
        let word = [("7".to_owned(), Status::Reverted)];
        assert_eq!(told, if on_headset { &word[..] } else { &[] });
        let on = e.io.events.iter().rposition(|v| v == "direct-on").unwrap();
        let grant = e.io.events.iter().rposition(|v| v == "ims-active").unwrap();
        assert!(grant < on);
        assert!(!e.io.local && e.io.cross.is_empty());
    }
}

/// The call ends before the new helper is ready, or cannot undo it: the word
/// is given only when it is true.
#[test]
fn only_what_is_undone_is_reported() {
    let mut io = killed(active());
    io.stop_ms = Some(io.at / NS_MS + 150);
    let mut e = Engine::new(io, Local::Earpiece);
    e.left = Some("7".into());
    e.execute(Mode::Run).unwrap();
    assert_eq!(e.io.reports.last(), Some(&("7".into(), Status::Reverted)));
    assert!(e.io.cross.is_empty() && !e.io.local);

    // No call any more: nothing is connected, it only cleans up.
    for back in [false, true] {
        let mut io = killed(if back { running() } else { active() });
        let (at, events) = (io.at, io.events.len());
        io.playback = false;
        let mut e = Engine::new(io, Local::Earpiece);
        e.left = Some("8".into());
        e.execute(Mode::Off).unwrap();
        assert_eq!(e.io.reports.last(), Some(&("8".into(), Status::Reverted)));
        assert!(e.io.cross.is_empty() && !e.io.local && !e.io.playback);
        assert!(!e.io.events[events..].iter().any(|v| v == "direct-on"));
        assert_eq!(e.io.events.last().unwrap(), "disable");
        assert!(e.io.at - at < NS_SEC);
    }

    for fault in ["closed", "cross-1-off"] {
        let mut io = killed(active());
        io.fault = fault;
        let before = io.reports.len();
        let mut e = Engine::new(io, Local::Earpiece);
        e.left = Some("7".into());
        // The voice goes to the phone all the same, but no headset gets it.
        let done = e.sweep();
        e.swept(done).unwrap();
        assert!(!done && e.left.is_none(), "{fault}");
        assert_eq!(last(&e.io, DL_MUTE), Some(0));
        assert_eq!(e.io.reports.len(), before, "{fault}");
    }
}

#[test]
fn a_slow_headset_gets_the_call_and_the_mute_button_works_meanwhile() {
    let mut e = running();
    e.io.request_bt(false);
    e.io.headset_at = Some(e.io.at + 11 * NS_SEC);
    e.io.replace_on = Some(("waiting", e.io.controls.replace("mute=0", "mute=1")));
    let before = e.io.packets.len();
    e.controls().unwrap();
    assert!(e.switch.active && e.muted && !e.io.local);
    assert_eq!(e.io.sent, b"wom");
    let after = &e.io.packets[before..];
    // At the phone first, and the way to the headset never opens it again.
    assert_eq!(after.first(), Some(&(UL_MUTE, 1)));
    assert!(!after.contains(&(UL_MUTE, 0)));

    let mut e = running();
    e.io.request_bt(false);
    e.io.headset_at = Some(e.io.at + 14 * NS_SEC);
    let start = e.io.at;
    e.controls().unwrap();
    assert!((12 * NS_SEC..14 * NS_SEC).contains(&(e.io.at - start)));
    assert!(e.io.local && !e.io.graph && !e.muted && !e.switch.exclusive());
    assert_eq!(e.io.status_last(), Some(Status::Reverted));
}

#[test]
fn disconnected_graph_needs_fresh_explicit_request() {
    let mut e = active();
    e.io.fault = "alive";
    e.controls().unwrap();
    e.io.fault = "";
    assert_eq!(e.io.status_last(), Some(Status::Reverted));
    e.io.sleep(1000);
    e.controls().unwrap();
    assert!(e.io.local && !e.io.graph);
    assert_eq!(e.io.opens, 1);
    e.io.request_bt(true);
    e.controls().unwrap();
    assert!(e.switch.active && e.muted);
    assert_eq!(e.io.opens, 2);
    assert_eq!(e.io.sent, b"wouwom");
    e.shutdown().unwrap();
    assert_eq!(e.io.stops, 2);
    assert!(!e.io.graph && !e.io.local);
}

#[test]
fn preflight_refusal_never_detaches() {
    for fault in [
        "backend",
        "closed",
        "direct-verify",
        "spawn",
        "bad-ready",
        "timeout",
        "desktop",
        "warm-fail",
    ] {
        let mut e = running();
        e.io.fault = fault;
        e.io.request_bt(true);
        e.controls().unwrap();
        assert!(
            e.io.local && !e.io.graph && !e.switch.exclusive(),
            "{fault}"
        );
        assert_eq!(e.io.status_last(), Some(Status::Reverted), "{fault}");
        assert!(!e.io.events.iter().any(|s| s == "direct-off"));
        assert!(!e.io.packets.contains(&(DL_MUTE, 1)));
    }
}

#[test]
fn partial_graph_faults_reverse_owned_controls() {
    for fault in [
        "strict-mixer",
        "cross-0-on",
        "cross-1-on",
        "cross-2-on",
        "cross-3-on",
        "active",
        "cmd-o",
        "owned",
        "cmd-u",
        "alive",
        "missing-graph-ack",
    ] {
        let mut e = running();
        e.io.fault = fault;
        e.io.request_bt(false);
        e.controls().unwrap();
        assert!(
            !e.io.graph && e.io.cross.is_empty() && !e.switch.active,
            "{fault}"
        );
        if fault == "strict-mixer" {
            assert!(e.switch.blocked && !e.io.local);
            assert_eq!(e.io.status_last(), Some(Status::Blocked));
        } else {
            assert!(e.io.local && !e.switch.blocked, "{fault}");
            assert_eq!(e.io.status_last(), Some(Status::Reverted));
        }
    }
}

#[test]
fn failed_cleanup_blocks_subsequent_graphs_and_local_mixer() {
    for fault in [
        "stop",
        "cross-2-off",
        "closed",
        "blank",
        "strict-mixer",
        "direct-on",
    ] {
        let mut e = active();
        e.io.fault = fault;
        e.io.controls = "route=speaker".into();
        e.controls().unwrap();
        assert!(e.switch.blocked && e.switch.exclusive(), "{fault}");
        assert_eq!(e.io.status_last(), Some(Status::Blocked));
        let before = e.io.mix.len();
        e.io.sleep(1200);
        e.io.request_bt(false);
        e.tick(60).unwrap();
        assert_eq!(e.io.mix.len(), before);
        assert_eq!(e.io.opens, 1);
        assert_eq!(e.io.packets.last(), Some(&(DL_MUTE, 1)));
    }
}

#[test]
fn changed_controls_during_handover_abort_to_one_owner() {
    for nth in 2..=7 {
        let mut e = running();
        e.io.request_bt(false);
        e.io.replace_at = Some(nth);
        e.controls().unwrap();
        assert!(e.io.local && !e.io.graph && e.io.cross.is_empty() && !e.switch.active);
        assert_eq!(e.io.status_last(), Some(Status::Reverted));
        assert_eq!(e.io.reports.len(), 1);
        e.controls().unwrap();
        assert_eq!(e.current.output, Local::Speaker);
        assert!(e.muted);
    }
}

#[test]
fn release_during_preflight_cannot_open_pcm_or_unmute_local_audio() {
    for at in ["jack", "direct-verify", "desktop"] {
        let mut e = running();
        e.io.controls = "route=earpiece\nmute=1".into();
        e.controls().unwrap();
        e.io.sleep(500);
        let before = e.io.packets.len();
        e.io.request_bt(false);
        let token = e.io.at.to_string();
        e.io.replace_on = Some((at, format!("route=earpiece\nmute=1\nbt_release={token}")));
        e.controls().unwrap();
        assert!(e.io.replace_on.is_none());
        assert_eq!(e.io.opens, u8::from(at == "desktop"));
        assert_eq!(e.io.stops, e.io.opens);
        assert!(e.io.sent.is_empty() && e.io.local && !e.switch.exclusive());
        assert!(e.muted && !e.io.packets[before..].contains(&(UL_MUTE, 0)));
        assert_eq!(e.io.reports, [(token, Status::Reverted)]);
    }
}

#[test]
fn newer_mute_on_same_hfp_token_wins_during_graph_ack() {
    let mut e = running();
    e.io.request_bt(true);
    e.controls().unwrap();
    let before = e.io.packets.len();
    e.io.replace_on = Some(("cmd-u", e.io.controls.clone()));
    e.io.controls = e.io.controls.replace("mute=1", "mute=0");
    e.controls().unwrap();
    assert_eq!(e.io.sent, b"womu");
    assert!(e.muted && !e.io.packets[before..].contains(&(UL_MUTE, 0)));
    assert!(e.io.local && !e.io.graph && !e.switch.exclusive());
    assert_eq!(e.io.status_last(), Some(Status::Reverted));
}

#[test]
fn wake_release_during_active_checks_never_unmutes_old_call() {
    for (at, delay) in [
        ("jack", 500),
        ("desktop", 120_000),
        ("active", 120_000),
        ("cmd-u", 1),
    ] {
        let mut e = running();
        e.io.request_bt(true);
        e.controls().unwrap();
        let token = e.switch.token.clone().unwrap();
        let before = e.io.packets.len();
        e.io.sleep(delay);
        e.io.controls = e.io.controls.replace("mute=1", "mute=0");
        e.io.replace_on = Some((at, format!("route=earpiece\nmute=1\nbt_release={token}")));
        e.controls().unwrap();
        assert!(e.io.replace_on.is_none(), "{at}");
        assert!(e.io.local && !e.io.graph && e.io.cross.is_empty() && !e.switch.exclusive());
        assert!(e.muted && !e.io.packets[before..].contains(&(UL_MUTE, 0)));
        assert_eq!(e.io.sent.contains(&b'u'), at == "cmd-u");
        assert_eq!(
            e.io.reports,
            [
                (token.clone(), Status::Active),
                (token.clone(), Status::Reverted)
            ]
        );
        e.io.controls = format!("route=bluetooth\nmute=1\nbt={token}");
        e.controls().unwrap();
        assert_eq!((e.io.opens, e.io.stops), (1, 1));
        e.io.request_bt(true);
        e.controls().unwrap();
        assert!(e.switch.active && !e.io.local && e.muted);
        assert_eq!((e.io.opens, e.io.stops), (2, 1));
    }
}

#[test]
fn desktop_replacement_or_foreign_stream_revokes_graph() {
    for fault in ["desktop", "owned", "active"] {
        let mut e = active();
        e.io.sleep(1001);
        e.io.fault = fault;
        e.controls().unwrap();
        assert_eq!(e.io.status_last(), Some(Status::Reverted));
        assert!(e.io.local && !e.io.graph && !e.switch.active);
    }
}

#[test]
fn missing_ack_on_restore_leaves_handover_blocked() {
    let mut e = active();
    e.io.omit = Some(UL_MUTE);
    e.io.controls = "route=earpiece".into();
    e.controls().unwrap();
    assert!(e.switch.blocked && !e.io.local && !e.io.graph);
    assert_eq!(e.io.status_last(), Some(Status::Blocked));
}

#[test]
fn a_failed_return_during_the_call_can_be_confirmed_only_after_clean_shutdown() {
    for fault in [
        "",
        "missing-off",
        "still-enabled",
        "blank",
        "closed",
        "direct-off",
        "disable",
        "read-enable",
        "off-ambiguous",
    ] {
        let mut e = active();
        let token = e.switch.token.clone().unwrap();
        e.io.omit = Some(UL_MUTE);
        e.io.controls = "route=earpiece".into();
        e.controls().unwrap();
        assert!(e.switch.blocked && !e.io.graph);
        assert_eq!(e.io.status_last(), Some(Status::Blocked));
        assert!(e.confirm_idle_return().is_err());
        e.io.omit = (fault == "missing-off").then_some(SPEECH_OFF);
        e.io.uncertain = (fault == "off-ambiguous").then_some(SPEECH_OFF);
        e.io.fault = fault;
        let expected = fault.is_empty();
        assert_eq!(e.shutdown().is_ok(), expected, "{fault}");
        let status = if expected {
            Status::Reverted
        } else {
            Status::Blocked
        };
        assert_eq!(e.io.reports.last(), Some(&(token, status)), "{fault}");
        assert_eq!(e.switch.blocked, !expected);
        assert!(!e.io.local && !e.io.graph && !e.io.playback);
        let count = e.io.reports.len();
        assert_eq!(e.shutdown().is_ok(), expected, "{fault}");
        assert_eq!(e.io.reports.len(), count);
        assert_eq!(
            e.io.packets
                .iter()
                .filter(|(id, _)| *id == SPEECH_OFF)
                .count(),
            1
        );
    }
}

#[test]
fn diagnostic_stale_release_cancels_pending_answer() {
    for events in [
        vec!["", "1 3 020200\n2 7 02050000000004"],
        vec!["", "1 3 020200", "", "2 7 02050000000004"],
        vec!["", "1 3 020200", "2 7 02050000000003", "3 7 02050000000004"],
    ] {
        let mut io = Fixture::with_time();
        io.call_log = events.into_iter().map(String::from).collect();
        let mut e = Engine::new(io, Local::Earpiece);
        e.execute(Mode::Answer).unwrap();
        assert_eq!(e.io.answers, 0);
    }
}

fn with_trial(text: &str) -> Engine<Fixture> {
    let mut io = Fixture::with_time();
    io.trial = Trial::parse(text);
    let mut e = Engine::new(io, Local::Earpiece);
    e.start().unwrap();
    e
}
fn route(e: &mut Engine<Fixture>, name: &str) -> Vec<Vec<u8>> {
    let sent = e.io.wire.len();
    e.io.controls = format!("route={name}\nmute=0\n");
    e.controls().unwrap();
    e.io.wire[sent..].to_vec()
}
fn block(id: u16, mute: u8, n: usize) -> Vec<u8> {
    let given = Given {
        index: 0xc000 * (n as u32 % 3),
        common: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 0x1234],
        debug: [0x55; 16],
    };
    info_with(id, RATE, mute, Some(&given)).unwrap().to_vec()
}
fn plain(id: u16, mute: u8) -> Vec<u8> {
    info(id, RATE, mute).unwrap().to_vec()
}
fn mail(id: u16, value: i16) -> Vec<u8> {
    mailbox(id, value, 0).to_vec()
}

/// Without the trial file every output gets the bytes of today.
#[test]
fn speech_parameters_are_off_without_the_trial() {
    for text in ["", "0", "off", "Speaker", "speaker x", "all gains x"] {
        let mut e = with_trial(text);
        assert_eq!(e.io.wire[0], plain(SPEECH_ON, 0));
        for name in ["speaker", "earpiece", "headset", "speaker"] {
            assert_eq!(
                route(&mut e, name),
                [
                    mail(DL_MUTE, 1),
                    mail(UL_MUTE, 1),
                    plain(ROUTING, 3),
                    mail(DL_MUTE, 0),
                    mail(UL_MUTE, 0)
                ],
                "{text} {name}"
            );
        }
        e.shutdown().unwrap();
        assert!(e.io.handed.is_empty());
        assert!(!e.io.mix.contains(&("Lineout Volume", "9,9")));
    }
}

#[test]
fn speaker_trial_names_a_block_only_on_the_speaker() {
    let mut e = with_trial("speaker\n");
    assert_eq!(e.io.wire[0], plain(SPEECH_ON, 0));
    for n in 0..4 {
        let sent = route(&mut e, "speaker");
        assert_eq!(
            sent,
            [
                mail(DL_MUTE, 1),
                mail(UL_MUTE, 1),
                block(ROUTING, 3, n),
                mail(DL_MUTE, 0),
                mail(UL_MUTE, 0)
            ]
        );
        assert_eq!(route(&mut e, "earpiece")[2], plain(ROUTING, 3));
    }
    assert_eq!(e.io.handed, [Route::new(Local::Speaker, false); 4]);
    // A Bluetooth headset and the way back from it name no block either.
    e.io.request_bt(false);
    let sent = e.io.wire.len();
    e.controls().unwrap();
    assert!(e.switch.active);
    assert!(e.io.wire[sent..].contains(&plain(ROUTING, 3)));
    assert_eq!(e.io.handed.len(), 4);
    let sent = route(&mut e, "speaker");
    assert!(sent.contains(&block(ROUTING, 3, 4)));
}

#[test]
fn full_trial_names_a_block_on_every_local_output() {
    let mut e = with_trial("all");
    assert_eq!(e.io.wire[0], block(SPEECH_ON, 0, 0));
    assert_eq!(route(&mut e, "speaker")[2], block(ROUTING, 3, 1));
    e.io.jack = Jack {
        headphones: true,
        microphone: true,
        clear: false,
    };
    e.io.sleep(500);
    assert_eq!(route(&mut e, "earpiece")[2], block(ROUTING, 3, 2));
    assert_eq!(
        e.io.handed,
        [
            Route::new(Local::Earpiece, false),
            Route::new(Local::Speaker, false),
            Route::new(Local::Headset, true)
        ]
    );
}

/// No values, an old driver, a refused write: the call goes on as today.
#[test]
fn missing_parameters_never_cost_the_call() {
    let mut io = Fixture::with_time();
    io.trial = Trial::parse("all gains");
    io.refuse = true;
    let mut e = Engine::new(io, Local::Earpiece);
    e.start().unwrap();
    assert_eq!(e.io.wire[0], plain(SPEECH_ON, 0));
    assert_eq!(e.io.wire[1..3], [mail(DL_GAIN, -10), mail(UL_GAIN, 92)]);
    let sent = route(&mut e, "speaker");
    assert_eq!((sent.len(), &sent[2]), (5, &plain(ROUTING, 3)));
    assert_eq!(e.current.output, Local::Speaker);
    assert!(!e.io.mix.contains(&("Lineout Volume", "9,9")));

    // Lost in the middle of a call: the levels go back together with it.
    let mut e = with_trial("all gains");
    e.io.refuse = true;
    let sent = route(&mut e, "speaker");
    assert_eq!(
        sent[2..5],
        [mail(DL_GAIN, -10), mail(UL_GAIN, 92), plain(ROUTING, 3)]
    );
    assert!(!e.io.mix.contains(&("Lineout Volume", "9,9")));
}

#[test]
fn speaker_levels_come_with_the_block_and_leave_with_it() {
    let mut e = with_trial("speaker gains");
    let sent = route(&mut e, "speaker");
    assert_eq!(
        sent[2..5],
        [mail(DL_GAIN, -16), mail(UL_GAIN, 40), block(ROUTING, 3, 0)]
    );
    let ours = [
        ("Lineout Volume", "9,9"),
        ("PGA1 Volume", "2"),
        ("PGA2 Volume", "2"),
    ];
    let usual = [
        ("Lineout Volume", "0,0"),
        ("PGA1 Volume", "3"),
        ("PGA2 Volume", "3"),
    ];
    assert!(e.io.mix.ends_with(&ours));
    // The repeated codec rows of the first seconds must not undo them.
    e.tick(20).unwrap();
    assert!(e.io.mix.ends_with(&ours));
    let sent = route(&mut e, "earpiece");
    assert_eq!(
        sent[2..5],
        [mail(DL_GAIN, -10), mail(UL_GAIN, 92), plain(ROUTING, 3)]
    );
    assert!(e.io.mix.ends_with(&usual));
    route(&mut e, "speaker");
    e.shutdown().unwrap();
    assert!(e.io.mix.ends_with(&[&usual[..], OFF].concat()));
}

/// At the ear only the microphone follows the block; the sound stays.
#[test]
fn full_trial_with_levels_starts_with_the_microphone_of_the_ear() {
    let mut e = with_trial("all gains");
    assert_eq!(
        e.io.wire,
        [
            block(SPEECH_ON, 0, 0),
            mail(DL_GAIN, -10),
            mail(UL_GAIN, 36),
            mail(UL_MUTE, 0)
        ]
    );
    let ear = [
        ("Lineout Volume", "0,0"),
        ("PGA1 Volume", "1"),
        ("PGA2 Volume", "1"),
    ];
    assert!(e.io.mix.ends_with(&ear));
    let sent = route(&mut e, "speaker");
    assert_eq!(sent[2..4], [mail(DL_GAIN, -16), mail(UL_GAIN, 40)]);
    let sent = route(&mut e, "earpiece");
    assert_eq!(sent[2..4], [mail(DL_GAIN, -10), mail(UL_GAIN, 36)]);
    assert!(e.io.mix.ends_with(&ear));
}
