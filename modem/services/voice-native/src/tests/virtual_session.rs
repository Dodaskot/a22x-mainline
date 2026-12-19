// SPDX-License-Identifier: GPL-2.0-or-later
//! Virtual driver state. No filesystem, audio, modem, child or bus.
use super::hex;
use crate::controls::{Jack, Local, Route, Row, CROSS, DIRECT, MIC, OFF};
use crate::engine::{Driver, Engine, Node, Status, NS_MS, NS_SEC};
use crate::protocol::{
    audio_id, mailbox, ACK, DL_GAIN, DL_MUTE, ROUTING, SPEECH_OFF, SPEECH_ON, UL_GAIN, UL_MUTE,
};
use crate::{invalid, Mode, Result};
use std::collections::{BTreeSet, VecDeque};
use std::io::ErrorKind;

#[derive(Default)]
struct Fixture {
    at: u64,
    stop_ms: Option<u64>,
    sequence: u64,
    attempts: usize,
    busy: usize,
    packets: Vec<(u16, i16)>,
    audio: String,
    omit: Option<u16>,
    uncertain: Option<u16>,
    controls: String,
    call_log: VecDeque<String>,
    answers: u8,
    jack: Jack,
    reads: usize,
    playback: bool,
    tone: bool,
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
    graph: bool,
    opens: u8,
    stops: u8,
    reports: Vec<(String, Status)>,
    fault: &'static str,
    replace_at: Option<usize>,
    replace_on: Option<(&'static str, String)>,
    events: Vec<String>,
}
impl Fixture {
    fn with_time() -> Self {
        Self {
            at: NS_SEC,
            ..Self::default()
        }
    }
    fn event(&mut self, tag: &str) -> Result<()> {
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
    fn read(&mut self, node: Node) -> Result<String> {
        Ok(match node {
            Node::Audio => format!("header\n{}", std::mem::take(&mut self.audio)),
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
                if self.tone {
                    "ringback".to_owned()
                } else {
                    String::new()
                }
            }
            Node::Enable => return Err(invalid("unexpected read")),
        })
    }
    fn write(&mut self, node: Node, data: &[u8]) -> Result<()> {
        match node {
            Node::Audio => {
                self.attempts += 1;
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
                if self.uncertain == Some(id) {
                    return Err(ErrorKind::WriteZero.into());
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
            "bad-ready" => self.replies.push_back(b'?'),
            _ => self.replies.push_back(b'L'),
        }
        Ok(())
    }
    fn graph_write(&mut self, cmd: u8) -> Result<()> {
        assert!(self.graph && !self.local);
        self.sent.push(cmd);
        if self.fault == "missing-graph-ack" {
            return Ok(());
        }
        self.replies.push_back(if cmd == b'o' {
            b'P'
        } else {
            cmd.to_ascii_uppercase()
        });
        self.event(&format!("cmd-{}", cmd as char))
    }
    fn graph_read(&mut self, ms: u64) -> Result<Option<u8>> {
        let reply = self.replies.pop_front();
        if reply.is_none() {
            self.sleep(ms)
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
    assert_eq!(e.io.sent, b"ou");
    let before = e.io.mix.len();
    e.io.controls = e.io.controls.replace("mute=0", "mute=1");
    e.tick(20).unwrap();
    assert!(e.muted);
    assert_eq!(e.io.sent, b"oum");
    assert_eq!(e.io.mix.len(), before);
    assert!(e.io.tones.is_empty());
    let token = e.switch.token.clone().unwrap();
    e.io.controls = format!("route=speaker\nmute=1\nbt_release={token}");
    e.controls().unwrap();
    assert!(e.io.local && !e.switch.exclusive() && !e.io.graph && e.io.cross.is_empty());
    assert_eq!(e.io.reports.last(), Some(&(token, Status::Reverted)));
    assert!(e.current.output == Local::Speaker && e.muted);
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
    assert_eq!(e.io.sent, b"ouom");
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
    assert_eq!(e.io.sent, b"omu");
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
