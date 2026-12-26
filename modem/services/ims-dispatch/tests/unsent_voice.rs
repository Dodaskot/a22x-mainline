//! A call during which the owner refuses to write one of the modem commands,
//! at each position, for both cards. Live 22.12 on r3: such a refusal of the
//! call list ended an outgoing call at its ringing tone and withdrew the
//! registration, and one of the media start ended a call the peer had just
//! answered.
#[allow(dead_code)]
mod support;
use a22x_ims_dispatch::*;
use adapters::{sip::header, worker::wire::Control};
use client::{Event, EventKind, Slot, Voice, SECOND};
use std::collections::VecDeque;
use support::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Refuse {
    Unsent,
    Unknown,
    Silent,
}
struct Call {
    t: Test,
    /// Every command the modem has, in order.
    sent: Vec<(cp::Command, Vec<u8>)>,
    /// Refuse the command behind this many others, this often.
    at: usize,
    left: usize,
    how: Refuse,
    /// The user hangs up while the refused command waits.
    hangup: bool,
    /// So many copies of the INVITE never leave the phone.
    unsent: usize,
    packets: Vec<String>,
    reports: Vec<String>,
    told: usize,
    /// Plans of which the owner has steps and no report.
    open: Vec<u64>,
    lost: bool,
}

fn worker(binding: Binding, action: Voice) -> Event {
    Event {
        binding,
        serial: Some(10),
        kind: EventKind::Voice { dialog: 1, action },
    }
}

impl Call {
    fn new(slot: Slot, at: usize, left: usize, how: Refuse) -> Self {
        let mut t = Test::new(Binding {
            slot,
            generation: 7,
        });
        t.online();
        Self {
            t,
            sent: vec![],
            at,
            left,
            how,
            hangup: false,
            unsent: 0,
            packets: vec![],
            reports: vec![],
            told: 0,
            open: vec![],
            lost: false,
        }
    }
    fn alive(&self) -> bool {
        self.t.d.uncertain().is_none()
    }
    /// Run until nothing of this moment is due any more.
    fn settle(&mut self, outputs: Vec<Output>) {
        let mut queue: VecDeque<_> = outputs.into();
        let mut waits = false;
        for _ in 0..400 {
            let Some(next) = queue.pop_front() else {
                if !self.alive() {
                    return;
                }
                match self.t.d.deadline_ns() {
                    Some(at) if at <= self.t.now || (waits && at <= self.t.now + SECOND) => {
                        self.t.now = self.t.now.max(at);
                        queue.extend(self.t.take(Input::Tick));
                        continue;
                    }
                    _ => return,
                }
            };
            if let Output::Cp(i) = &next {
                self.open.push(i.token.serial);
            }
            match next {
                Output::Cp(i) if self.sent.len() == self.at && self.left > 0 => {
                    self.left -= 1;
                    waits = true;
                    let token = i.token;
                    match self.how {
                        Refuse::Unsent => {
                            queue.extend(self.t.take(Input::Cp(cp::Event::SendFailed(token))));
                            if std::mem::take(&mut self.hangup) && !self.ended() {
                                let end = Voice::Control(Control::Hangup);
                                let end = worker(self.t.binding, end);
                                queue.extend(self.t.take(Input::Worker(end)));
                            }
                        }
                        Refuse::Unknown => {
                            queue.extend(self.t.take(Input::Cp(cp::Event::SendUnknown(token))))
                        }
                        Refuse::Silent => {
                            queue.extend(self.t.take(Input::Cp(cp::Event::Sent {
                                token,
                                before_seq: 10_000,
                            })));
                            // Longer than any answer is waited for.
                            self.t.now += 6 * SECOND;
                            queue.extend(self.t.take(Input::Tick));
                        }
                    }
                }
                Output::Cp(i) => {
                    waits = false;
                    self.sent.push((i.command, i.data.clone()));
                    queue.extend(self.t.accept(i));
                }
                Output::Send {
                    key, transmission, ..
                } => {
                    let Transmission::Packet { text, .. } = transmission else {
                        panic!("a registration packet during a call")
                    };
                    let line = text.lines().next().unwrap();
                    let method = line.split(' ').next().unwrap();
                    self.packets.push(if method == "SIP/2.0" {
                        format!("{} {}", &line[8..11], header(&text, "CSeq"))
                    } else {
                        method.to_owned()
                    });
                    let refused = method == "INVITE" && self.unsent > 0;
                    if method == "INVITE" {
                        self.packets.push(text);
                    }
                    self.unsent -= usize::from(refused);
                    queue.extend(self.t.take(Input::Delivery {
                        key,
                        outcome: if refused {
                            Outcome::Rejected
                        } else {
                            Outcome::Confirmed
                        },
                    }));
                }
                Output::Observe { value, .. } => match value {
                    Feedback::Voice { report, .. } => self.reports.push(
                        match report {
                            VoiceReport::Incoming(_) => "incoming",
                            VoiceReport::Progress => "progress",
                            VoiceReport::Ringing => "ringing",
                            VoiceReport::Active => "active",
                            VoiceReport::Ended(_) => "ended",
                            _ => "other",
                        }
                        .to_owned(),
                    ),
                    Feedback::Failure { .. } => self.lost = true,
                    // Ended before it was announced.
                    Feedback::Unannounced { .. } => self.reports.push("ended".into()),
                    Feedback::Inviting { dialog } => {
                        queue.extend(self.t.worker(EventKind::Permit { dialog }))
                    }
                    _ => (),
                },
                Output::Declined(f) => {
                    self.told += usize::from(!f.uncertain);
                    let early = !f.uncertain && self.open.contains(&f.key.serial);
                    assert!(!early, "refused before its report");
                }
                Output::ControlReceipt { key, .. } => self.open.retain(|n| *n != key.serial),
                _ => (),
            }
        }
        panic!("no end")
    }
    fn ended(&self) -> bool {
        self.lost || self.reports.last().is_some_and(|r| r == "ended")
    }
    fn control(&mut self, action: Voice) {
        if self.alive() && !self.ended() {
            let out = self.t.take(Input::Worker(worker(self.t.binding, action)));
            self.settle(out)
        }
    }
    fn packet(&mut self, text: &str) {
        if !self.alive() {
            return;
        }
        let Test {
            d,
            binding,
            now,
            port,
            ..
        } = &mut self.t;
        match d.step(*binding, *now, 5000, Input::Packet { epoch: 1, text }, port) {
            Ok(out) => self.settle(out),
            // The peer goes on for a moment after the user has hung up.
            Err(Error::Stale) if self.ended() => (),
            Err(e) => panic!("{e:?}"),
        }
    }
    fn wait(&mut self, ns: u64) {
        self.t.now += ns;
        if self.alive() {
            let out = self.t.take(Input::Tick);
            self.settle(out)
        }
    }
}

fn sdp(version: u32, direction: &str) -> String {
    format!("v=0\r\no=- 100 {version} IN IP6 {PEER}\r\ns=-\r\nc=IN IP6 {PEER}\r\nt=0 0\r\nm=audio 2304 RTP/AVP 96\r\na=rtpmap:96 AMR/8000\r\na={direction}\r\n")
}
fn reply(invite: &str, status: u16, extra: &str, body: &str) -> String {
    let [via, from, to, id] = ["Via", "From", "To", "Call-ID"].map(|name| header(invite, name));
    let content = if body.is_empty() {
        ""
    } else {
        "Content-Type: application/sdp\r\n"
    };
    format!("SIP/2.0 {status} Example\r\nVia: {via}\r\nFrom: {from}\r\nTo: {to};tag=peer\r\nCall-ID: {id}\r\nCSeq: 1 INVITE\r\nContact: <sip:remote@[{PEER}]:5081>\r\n{extra}{content}Content-Length: {}\r\n\r\n{body}",body.len())
}

/// Ringing with a reliable 180, an answer, the peer's hold and its return,
/// and the end by the user.
fn outgoing(mut c: Call) -> Call {
    let dial = Voice::Dial {
        number: "+12025550123".into(),
        multi: false,
    };
    c.control(dial);
    c.wait(700_000_000);
    let Some(invite) = c.packets.iter().find(|p| p.len() > 20).cloned() else {
        return c;
    };
    c.packets.retain(|p| p.len() < 20);
    c.packet(&reply(&invite, 180, "Require: 100rel\r\nRSeq: 11\r\n", ""));
    let offer = invite.split_once("\r\n\r\n").unwrap().1;
    let body = adapters::voice::answer_sdp(PEER.parse().unwrap(), 10, offer).unwrap();
    c.packet(&reply(&invite, 200, "", &body));
    for (cseq, direction) in [(1, "sendonly"), (2, "sendrecv")] {
        let [from, to, id] = ["From", "To", "Call-ID"].map(|name| header(&invite, name));
        let body = sdp(cseq + 10, direction);
        c.packet(&format!("INVITE sip:test@ims.invalid SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=z9hG4bKp{cseq}\r\nFrom: {to};tag=peer\r\nTo: {from}\r\nContact: <sip:remote@[{PEER}]:5081>\r\nCall-ID: {id}\r\nCSeq: {cseq} INVITE\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{body}", body.len()));
    }
    c.control(Voice::Control(Control::Hangup));
    c.wait(2 * SECOND);
    c
}

/// Ringing, an answer by the user, the peer's hold, and the end by the peer.
fn incoming(mut c: Call) -> Call {
    let request = |method: &str, cseq: u32, tag: &str, sdp: &str| {
        let content = if sdp.is_empty() {
            ""
        } else {
            "Content-Type: application/sdp\r\n"
        };
        format!("{method} sip:test@ims.invalid SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=z9hG4bK{cseq}\r\nFrom: <sip:456@example.invalid>;tag=peer\r\nTo: <sip:test@ims.invalid>{tag}\r\nContact: <sip:contact@example.invalid>\r\nCall-ID: mt@ims.invalid\r\nCSeq: {cseq} {method}\r\n{content}Content-Length: {}\r\n\r\n{sdp}",sdp.len())
    };
    c.packet(&request("INVITE", 1, "", &sdp(1, "sendrecv")));
    c.control(Voice::Incoming { multi: false });
    c.control(Voice::Control(Control::Answer));
    let tag = ";tag=localtag";
    c.packet(&request("ACK", 1, tag, ""));
    c.packet(&request("INVITE", 2, tag, &sdp(2, "sendonly")));
    c.packet(&request("ACK", 2, tag, ""));
    c.packet(&request("BYE", 3, tag, ""));
    c.wait(2 * SECOND);
    c
}

type Scenario = fn(Call) -> Call;
const CALLS: [Scenario; 2] = [outgoing, incoming];
fn clean(run: Scenario, slot: Slot) -> Call {
    run(Call::new(slot, usize::MAX, 0, Refuse::Unsent))
}

#[test]
fn a_command_which_was_not_sent_changes_nothing_in_a_call() {
    for run in CALLS {
        for slot in Slot::ALL {
            let clean = clean(run, slot);
            assert!(clean.t.d.online() && !clean.lost);
            assert!(clean.sent.len() >= 14, "{}", clean.sent.len());
            assert!(clean.reports.contains(&"active".into()));
            assert_eq!(clean.reports.last().map(String::as_str), Some("ended"));
            for at in 0..clean.sent.len() {
                for times in 1..=4 {
                    let c = run(Call::new(slot, at, times, Refuse::Unsent));
                    let (command, _) = clean.sent[at];
                    let case = format!("{slot:?} {command:?} at {at}, {times} times");
                    assert_eq!(c.left, 0, "{case}");
                    // Each command exactly once and in the same order.
                    assert_eq!(c.sent, clean.sent, "{case}");
                    assert_eq!(c.reports, clean.reports, "{case}");
                    assert!(c.t.d.online() && !c.lost && c.told == 0, "{case}");
                }
            }
        }
    }
}

/// SIM1, 24.12.2026, 23:44:28. Other commands of a call are given up after a
/// while. The end of its channel belongs to the modem and is not.
#[test]
fn the_end_of_a_channel_is_sent_however_often_it_was_refused() {
    for run in CALLS {
        for slot in Slot::ALL {
            let clean = clean(run, slot);
            let stop = clean
                .sent
                .iter()
                .rposition(|(c, d)| *c == cp::Command::Media && d[0] == 2)
                .unwrap();
            // The session, its channel and the voice activity.
            assert_eq!(clean.sent[stop + 1].0, cp::Command::Channel);
            for at in stop..=stop + 2 {
                for times in [1, 5, 9, 40] {
                    let c = run(Call::new(slot, at, times, Refuse::Unsent));
                    let case = format!("{slot:?} at {at}, {times} times");
                    assert_eq!(c.left, 0, "{case}");
                    let names =
                        |c: &Call| -> Vec<_> { c.sent.iter().map(|(c, d)| (*c, d[0])).collect() };
                    assert_eq!(names(&c), names(&clean), "{case}");
                    assert_eq!(c.sent, clean.sent, "{case}");
                    assert!(c.ended() && c.alive() && c.t.d.online(), "{case}");
                    assert!(!c.t.d.owed(), "{case}");
                }
            }
        }
    }
}

/// SIM1, 2229.71 s: "CallList step 0 not sent Timeout" at the ringing tone.
/// SIM1, 2166.14 s: "Media step 6 not sent Rejected" after the peer's 200.
#[test]
fn the_two_calls_of_22_december_go_on() {
    let clean = clean(outgoing, Slot::One);
    let nth = |command, n| {
        clean
            .sent
            .iter()
            .enumerate()
            .filter(|(_, (c, _))| *c == command)
            .nth(n)
            .unwrap()
            .0
    };
    for at in [nth(cp::Command::CallList, 1), nth(cp::Command::Media, 0)] {
        let c = outgoing(Call::new(Slot::One, at, 1, Refuse::Unsent));
        assert!(!c.lost, "the registration is withdrawn");
        assert!(c.reports.contains(&"active".into()), "{:?}", c.reports);
        assert_eq!(c.packets, clean.packets);
        assert!(c.t.d.online());
    }
}

#[test]
fn a_state_the_modem_never_hears_of_ends_neither_call_nor_registration() {
    for run in CALLS {
        for slot in Slot::ALL {
            let clean = clean(run, slot);
            for at in 0..clean.sent.len() {
                let (command, data) = &clean.sent[at];
                // The end of the channel belongs to the media.
                let describes = *command == cp::Command::CallList
                    || *command == cp::Command::Status && data == &[2];
                if !describes {
                    continue;
                }
                let c = run(Call::new(slot, at, 5, Refuse::Unsent));
                let mut without = clean.sent.clone();
                without.remove(at);
                assert_eq!(c.left, 0);
                assert_eq!(c.sent, without, "{slot:?} {command:?} at {at}");
                assert_eq!(c.reports, clean.reports, "{slot:?} {command:?} at {at}");
                assert!(c.t.d.online() && !c.lost);
                // The difference is on record.
                assert_eq!(c.told, 1);
            }
        }
    }
}

#[test]
fn a_command_in_doubt_is_never_sent_again() {
    for run in CALLS {
        for slot in Slot::ALL {
            let clean = clean(run, slot);
            for at in 0..clean.sent.len() {
                for how in [Refuse::Unknown, Refuse::Silent] {
                    let queued = matches!(
                        clean.sent[at].0,
                        cp::Command::CallList | cp::Command::Status
                    );
                    if queued && how == Refuse::Silent {
                        // These have no answer which could be missing.
                        continue;
                    }
                    let c = run(Call::new(slot, at, 1, how));
                    assert!(!c.alive(), "{slot:?} {:?} at {at}", clean.sent[at].0);
                    assert_eq!(c.sent, clean.sent[..at]);
                    assert_eq!(c.t.d.deadline_ns(), None);
                }
            }
        }
    }
}

#[test]
fn without_an_audio_path_a_call_ends_and_the_registration_stays() {
    for slot in Slot::ALL {
        let clean = clean(outgoing, slot);
        let first = clean
            .sent
            .iter()
            .position(|(c, d)| *c == cp::Command::Media && d[0] == 1)
            .unwrap();
        // Its helper is late, and the call has its sound after all.
        for late in [5, 20, 50] {
            let c = outgoing(Call::new(slot, first, late, Refuse::Unsent));
            assert_eq!((c.left, &c.sent), (0, &clean.sent), "{late}");
            assert!(c.reports.contains(&"active".into()) && c.t.d.online());
        }
        let c = outgoing(Call::new(slot, first, 51, Refuse::Unsent));
        assert!(c.ended() && !c.reports.contains(&"active".into()));
        assert!(c.packets.iter().any(|p| p == "BYE"));
        assert!(c
            .sent
            .iter()
            .any(|(c, d)| *c == cp::Command::Media && d[0] == 2));
        assert!(c.alive() && c.t.d.online() && !c.lost);
    }
}

#[test]
fn a_hangup_during_the_wait_ends_the_call_and_closes_what_was_opened() {
    use cp::Command::{CallList, Media};
    for run in CALLS {
        for slot in Slot::ALL {
            let clean = clean(run, slot);
            for (at, (command, _)) in clean.sent.iter().enumerate() {
                let mut c = Call::new(slot, at, 1, Refuse::Unsent);
                c.hangup = true;
                let c = run(c);
                let case = format!(
                    "{slot:?} {command:?} at {at}: {:?} {:?} {:?}",
                    c.sent, c.reports, c.packets
                );
                assert!(!c.hangup && c.alive(), "{case}");
                assert!(c.t.d.online() && !c.lost, "{case}");
                assert!(c.ended(), "{case}");
                let last = |command| c.sent.iter().rev().find(|(c, _)| *c == command);
                assert!(last(Media).is_none_or(|(_, d)| d[0] == 2), "{case}");
                // The modem's last word on the call is that there is none.
                assert!(last(CallList).is_none_or(|(_, d)| d == &[0]), "{case}");
            }
        }
    }
}

/// The line had no room for the INVITE. The call ends with an error, and the
/// registration, of which nothing is known to be wrong, stays.
#[test]
fn an_invite_which_never_left_leaves_the_registration_alone() {
    for slot in Slot::ALL {
        let mut c = Call::new(slot, usize::MAX, 0, Refuse::Unsent);
        c.unsent = 1;
        let c = outgoing(c);
        assert_eq!(c.unsent, 0);
        assert!(
            !c.lost && c.alive() && c.t.d.online(),
            "{slot:?} {:?}",
            c.reports
        );
        assert!(!c.reports.contains(&"active".into()));
        // What the preparation told the modem is taken back.
        assert_eq!(c.sent.last().unwrap(), &(cp::Command::CallList, vec![0]));
        assert!(!c.t.d.owed());
    }
}

/// Nobody waits for the voice of a call which is over. Its sound gets one
/// last chance and does not begin behind the end.
#[test]
fn a_hangup_does_not_wait_for_the_voice_helper() {
    for run in CALLS {
        for slot in Slot::ALL {
            let clean = clean(run, slot);
            let start = |(c, d): &(cp::Command, Vec<u8>)| *c == cp::Command::Media && d[0] == 1;
            let at = clean.sent.iter().position(start).unwrap();
            let mut c = Call::new(slot, at, 2, Refuse::Unsent);
            c.hangup = true;
            let c = run(c);
            assert_eq!(c.left, 0, "{slot:?}");
            assert!(!c.sent.iter().any(start), "{slot:?} {:?}", c.sent);
            assert!(c.ended() && c.alive() && c.t.d.online(), "{slot:?}");
            assert!(!c.t.d.owed(), "{slot:?}");
        }
    }
}

/// The user hears of the call at once. An answer given meanwhile is kept,
/// and its audio commands still follow the call list.
#[test]
fn a_caller_is_shown_while_the_call_list_waits() {
    for slot in Slot::ALL {
        let clean = clean(incoming, slot);
        let list = clean
            .sent
            .iter()
            .position(|(c, d)| *c == cp::Command::CallList && d[0] == 1)
            .unwrap();
        for times in [1, 4, 5] {
            let mut t = Test::new(Binding {
                slot,
                generation: 7,
            });
            t.online();
            let packet = |t: &mut Test, method: &str, tag: &str, sdp: &str| {
                let content = if sdp.is_empty() {
                    ""
                } else {
                    "Content-Type: application/sdp\r\n"
                };
                t.take(Input::Packet { epoch: 1, text: &format!("{method} sip:test@ims.invalid SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=z9hG4bK1\r\nFrom: <sip:456@example.invalid>;tag=peer\r\nTo: <sip:test@ims.invalid>{tag}\r\nContact: <sip:contact@example.invalid>\r\nCall-ID: mt@ims.invalid\r\nCSeq: 1 {method}\r\n{content}Content-Length: {}\r\n\r\n{sdp}",sdp.len()) })
            };
            packet(&mut t, "INVITE", "", &sdp(1, "sendrecv"));
            let binding = t.binding;
            let command = |action| Input::Worker(worker(binding, action));
            let mut queue: VecDeque<_> = t.take(command(Voice::Incoming { multi: false })).into();
            let mut sent = Vec::new();
            let (mut left, mut first, mut shown, mut answered) = (times, None, None, None);
            let mut told = 0;
            for _ in 0..200 {
                let Some(next) = queue.pop_front() else {
                    if shown.is_some() && first.is_some() && answered.is_none() {
                        // The user is quick.
                        t.now += 30_000_000;
                        answered = Some(t.now);
                        queue.extend(t.take(command(Voice::Control(Control::Answer))));
                        continue;
                    }
                    match t.d.deadline_ns() {
                        Some(at) if at <= t.now + SECOND && sent.len() < list + 7 => {
                            t.now = t.now.max(at)
                        }
                        _ => break,
                    }
                    queue.extend(t.take(Input::Tick));
                    continue;
                };
                match next {
                    Output::Cp(i) if i.command == cp::Command::CallList && left > 0 => {
                        assert_eq!(sent.len(), list);
                        first.get_or_insert(t.now);
                        left -= 1;
                        queue.extend(t.take(Input::Cp(cp::Event::SendFailed(i.token))));
                    }
                    Output::Cp(i) => {
                        // Neither audio nor anything else in front of it.
                        if sent.len() >= list {
                            assert_eq!(left, 0);
                        } else {
                            assert!(first.is_none());
                        }
                        sent.push((i.command, i.data.clone()));
                        queue.extend(t.accept(i));
                    }
                    Output::Send { key, .. } => queue.extend(t.take(Input::Delivery {
                        key,
                        outcome: Outcome::Confirmed,
                    })),
                    Output::Observe {
                        value:
                            Feedback::Voice {
                                report: VoiceReport::Incoming(_),
                                ..
                            },
                        ..
                    } => {
                        assert_eq!(shown.replace(t.now), None);
                    }
                    Output::Declined(f) => {
                        assert!(!f.uncertain);
                        told += 1;
                    }
                    _ => (),
                }
            }
            // In the very moment of the first refusal.
            assert!(shown.is_some() && shown == first, "{slot:?} {times}");
            assert_eq!(told, usize::from(times == 5));
            let mut expected = clean.sent.clone();
            if times == 5 {
                expected.remove(list);
            }
            expected.truncate(sent.len());
            assert!(sent.len() > list + 5, "{}", sent.len());
            assert_eq!(sent, expected, "{slot:?} {times}");
        }
    }
}

/// A caller who still hears the ringing gets an answer, too.
#[test]
fn an_interrupted_dispatcher_refuses_a_waiting_caller() {
    for slot in Slot::ALL {
        let mut c = Call::new(slot, usize::MAX, 0, Refuse::Unsent);
        let body = sdp(1, "sendrecv");
        c.packet(&format!("INVITE sip:test@ims.invalid SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=z9hG4bK1\r\nFrom: <sip:456@example.invalid>;tag=peer\r\nTo: <sip:test@ims.invalid>\r\nContact: <sip:contact@example.invalid>\r\nCall-ID: mt@ims.invalid\r\nCSeq: 1 INVITE\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{body}", body.len()));
        c.control(Voice::Incoming { multi: false });
        let owner = c.t.binding;
        c.t.d.interrupt(owner).unwrap();
        let words = c.t.d.farewell();
        assert_eq!(words.len(), 1);
        assert!(words[0].starts_with("SIP/2.0 603 ") || words[0].starts_with("SIP/2.0 480 "));
        assert_eq!(header(&words[0], "Call-ID"), "mt@ims.invalid");
    }
}
