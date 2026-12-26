//! Two calls of one line through the dispatcher whose plans and packets finish
//! later, as in the daemon. Synthetic CP verdicts and SIP answers only.
#[allow(dead_code)]
mod support;
use a22x_ims_dispatch::*;
use adapters::sip::header;
use client::{Event, EventKind, LegState, MediaFlow, Slot, Voice};
use std::collections::VecDeque;
use support::*;

struct Line {
    t: Test,
    invites: Vec<String>,
    reports: Vec<String>,
    /// One audio channel, by the CP media commands.
    playing: bool,
    /// What the dispatcher said about that channel, and how often it started.
    sound: MediaFlow,
    starts: u32,
    /// Status for the next initial INVITE.
    status: u16,
    dialog: u64,
    /// Until then the owner cannot write the end of a channel, and how often
    /// it had to say so.
    stuck: u64,
    unsent: u32,
}

fn answer(invite: &str, status: u16, version: u64) -> String {
    let mut body = String::new();
    if status == 200 {
        let offer = invite.split_once("\r\n\r\n").unwrap().1;
        let mode = if offer.contains("a=sendonly") {
            "recvonly"
        } else {
            "sendrecv"
        };
        body = adapters::voice::answer_sdp(
            PEER.parse().unwrap(),
            10,
            &offer.replace("a=sendonly", "a=sendrecv"),
        )
        .unwrap()
        .replace(" 1 IN IP6", &format!(" {version} IN IP6"))
        .replace("a=sendrecv", &format!("a={mode}"));
    }
    let to = header(invite, "To");
    let tag = if to.contains("tag=") {
        ""
    } else {
        ";tag=remote"
    };
    format!("SIP/2.0 {status} Test\r\nVia: {}\r\nFrom: {}\r\nTo: {to}{tag}\r\nCall-ID: {}\r\nCSeq: {}\r\nContact: <sip:remote@[{PEER}]:5081>\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{body}",
        header(invite, "Via"), header(invite, "From"), header(invite, "Call-ID"), header(invite, "CSeq"), body.len())
}

impl Line {
    fn new(slot: Slot) -> Self {
        let binding = Binding {
            slot,
            generation: 7,
        };
        let mut t = Test::new(binding);
        t.port.queued = Some(profile(binding));
        t.online();
        Self {
            t,
            invites: vec![],
            reports: vec![],
            playing: false,
            sound: MediaFlow::Stopped,
            starts: 0,
            status: 200,
            stuck: 0,
            dialog: 1,
            unsent: 0,
        }
    }

    /// Run every effect, answering each INVITE like a cooperative network.
    fn run(&mut self, first: Vec<Output>, until: &str) {
        let mut work: VecDeque<Output> = first.into();
        for _ in 0..400 {
            let Some(output) = work.pop_front() else {
                if self.reports.iter().any(|r| r == until) {
                    return;
                }
                let due = self.t.d.deadline_ns().expect("progress");
                self.t.now = self.t.now.max(due);
                work.extend(self.t.take(Input::Tick));
                continue;
            };
            match output {
                Output::Cp(i) if i.closes && self.t.now < self.stuck => {
                    self.unsent += 1;
                    let token = i.token;
                    work.extend(self.t.take(Input::Cp(cp::Event::SendFailed(token))));
                }
                Output::Cp(i) => {
                    if i.closes && i.command == cp::Command::Channel {
                        assert!(!self.playing, "deleted under a session");
                    }
                    if i.command == cp::Command::CallInfo {
                        assert!(!self.t.d.owed(), "begun on the rest of another call");
                    }
                    if i.command == cp::Command::Media {
                        assert_ne!(self.playing, i.data[0] == 1, "one channel");
                        self.playing = i.data[0] == 1;
                    }
                    work.extend(self.t.accept(i));
                }
                Output::Send {
                    key,
                    transmission: Transmission::Packet { text, .. },
                    ..
                } => {
                    work.extend(self.t.take(Input::Delivery {
                        key,
                        outcome: Outcome::Confirmed,
                    }));
                    if text.starts_with("INVITE ") && !self.invites.contains(&text) {
                        let initial = !header(&text, "To").contains("tag=");
                        let status = if initial { self.status } else { 200 };
                        let reply = answer(&text, status, 1 + self.invites.len() as u64);
                        self.invites.push(text);
                        work.extend(self.t.take(Input::Packet {
                            epoch: 1,
                            text: &reply,
                        }));
                    }
                }
                Output::Observe {
                    value: Feedback::Inviting { dialog },
                    ..
                } => work.extend(self.t.worker(EventKind::Permit { dialog })),
                Output::Observe {
                    value: Feedback::Voice { report, .. },
                    ..
                } => match report {
                    VoiceReport::Leg { key, state, .. } => {
                        self.reports
                            .push(format!("{}-{} {state:?}", key.position, key.serial));
                        let live = matches!(state, LegState::Active);
                        assert!(!live || self.playing);
                    }
                    VoiceReport::MultiDone => {
                        let given_up = self.stuck > self.t.now;
                        assert!(
                            !self.playing || given_up,
                            "reported before the channel was free"
                        );
                        self.reports.push("done".into());
                    }
                    VoiceReport::MultiRefused(why) => self.reports.push(format!("refused {why}")),
                    _ => {}
                },
                Output::ControlReceipt { report, .. } => {
                    assert!(report.all_ok() || report.failure.is_some() && self.unsent > 0)
                }
                Output::SdpVersion { .. } => {}
                // Each call of the group gets the channel for itself, and the
                // sound is never described before the modem has it.
                Output::Publish(Event {
                    kind: EventKind::Media(flow),
                    ..
                }) => {
                    assert_ne!(self.sound, flow, "once per change");
                    self.sound = flow;
                    match flow {
                        MediaFlow::Running(rate) => {
                            assert!(self.playing && rate.is_some());
                            self.starts += 1;
                        }
                        MediaFlow::Stopped => {
                            assert!(!self.playing || self.stuck > self.t.now)
                        }
                        MediaFlow::Changing => {}
                    }
                }
                // The call has let go of the sound which it could not close.
                Output::Declined(f) if self.stuck > self.t.now => assert!(!f.uncertain),
                Output::Declined(f) => panic!("failed {f:?}"),
                _ => panic!("unexpected output"),
            }
        }
        panic!("no {until}: {:?}", self.reports);
    }

    fn command(&mut self, text: &str, until: &str) {
        self.reports.clear();
        let out = self.t.worker(EventKind::Voice {
            dialog: self.dialog,
            action: Voice::Multi(text.into()),
        });
        self.run(out, until);
    }

    fn call(&mut self, dialog: u64, until: &str) {
        self.dialog = dialog;
        self.reports.clear();
        let out = self.t.worker(EventKind::Voice {
            dialog,
            action: Voice::Dial {
                number: "+12025550123".into(),
                multi: true,
            },
        });
        self.run(out, until);
    }
}

#[test]
fn a_second_call_hold_swap_and_release_run_through_the_queue() {
    for slot in Slot::ALL {
        let mut l = Line::new(slot);
        l.call(1, "1-1 Active");
        assert!(l.playing);
        l.command("dial +12025550199", "2-2 Active");
        assert_eq!(l.reports, ["2-2 Dialing", "1-1 Held", "2-2 Active"]);
        assert_eq!(l.invites.len(), 3, "call, hold, second call");
        assert!(header(&l.invites[1], "Via").contains("]:5082;"));
        assert_ne!(
            header(&l.invites[0], "Call-ID"),
            header(&l.invites[2], "Call-ID")
        );
        l.command("accept 1-1", "1-1 Active");
        assert_eq!(l.reports, ["2-2 Held", "1-1 Active"]);
        l.command("drop 1-1", "2-2 Active");
        assert_eq!(l.reports, ["1-1 Ended", "2-2 Active"]);
        l.command("drop-all", "done");
        assert_eq!(l.reports, ["2-2 Ended", "done"]);
        assert!(!l.playing);
        // The line is free for the next dialog and the leg serial goes on.
        l.call(2, "1-3 Active");
        assert!(l.playing && matches!(l.sound, MediaFlow::Running(Some(_))));
        assert_eq!(l.starts, 5, "one start for each call that took the audio");
    }
}

/// The disk was slow at the end of a call on 24.12.2026. Two hundred calls,
/// one behind the other, each with an end which waits up to a second.
#[test]
fn two_hundred_ends_which_wait_leave_nothing_to_the_next_call() {
    for slot in Slot::ALL {
        let mut l = Line::new(slot);
        let mut waited = 0;
        for n in 0..200u64 {
            // The registration of a line lives for ten minutes here.
            let own = n % 20;
            if own == 0 {
                l = Line::new(slot);
            }
            l.call(own + 1, &format!("1-{} Active", own + 1));
            assert!(l.playing);
            let ms = (n * 73) % 1001;
            let from = l.t.now;
            l.stuck = from + ms * 1_000_000;
            let before = l.unsent;
            l.command("drop-all", "done");
            assert!(!l.playing && !l.t.d.owed(), "{n}");
            assert!(l.t.now >= l.stuck, "{n}");
            // Tried again at once, and never far behind the first chance.
            assert!(l.t.now - l.stuck <= 700_000_000, "{n}");
            assert_eq!(l.unsent > before, ms > 0, "{n}");
            waited += u32::from(ms > 0);
        }
        assert!(waited > 190);
        assert_eq!(l.starts, 20);
    }
}

/// The owner cannot write for nine seconds. The call ends soon all the same,
/// so that nobody has to wait for it, and the end of its sound still comes.
#[test]
fn a_call_does_not_wait_for_ever_but_its_sound_is_closed() {
    for slot in Slot::ALL {
        let mut l = Line::new(slot);
        l.call(1, "1-1 Active");
        let from = l.t.now;
        l.stuck = from + 9_000_000_000;
        l.command("drop-all", "done");
        let waited = l.t.now - from;
        assert!((1_200_000_000..1_500_000_000).contains(&waited), "{waited}");
        assert!(l.playing && l.t.d.owed() && l.t.d.online());
        while l.t.d.owed() {
            assert!(l.t.now < l.stuck + 1_000_000_000);
            let due = l.t.d.deadline_ns().expect("it is tried again");
            l.t.now = l.t.now.max(due);
            let out = l.t.take(Input::Tick);
            l.reports.push("tick".into());
            l.run(out, "tick");
        }
        assert!(!l.playing && l.t.now >= l.stuck);
        // The same line goes on with the next call.
        l.call(2, "1-2 Active");
        assert!(l.playing);
    }
}

/// Nothing waits while the modem gets every command. The time of a step is
/// that of the model, so every pause of the dispatcher would show here.
#[test]
fn an_ordinary_change_between_two_calls_has_no_pause() {
    for slot in Slot::ALL {
        let mut l = Line::new(slot);
        l.call(1, "1-1 Active");
        for (command, until) in [
            ("dial +12025550199", "2-2 Active"),
            ("accept 1-1", "1-1 Active"),
            ("accept 2-2", "2-2 Active"),
            ("drop 2-2", "1-1 Active"),
            ("drop-all", "done"),
        ] {
            let from = l.t.now;
            l.command(command, until);
            println!("{slot:?} {command}: {} ms", (l.t.now - from) / 1_000_000);
        }
        assert_eq!(l.unsent, 0);
    }
}

/// The client before this one could not close the channel. The first thing
/// this one says to the modem is its end, and the registration comes behind.
#[test]
fn a_new_client_first_closes_what_the_last_one_left() {
    for slot in Slot::ALL {
        for refused in [0, 1, 30] {
            let binding = Binding {
                slot,
                generation: 7,
            };
            let mut t = Test::new(binding);
            t.d.inherit(cp::State::new(binding).channel().started());
            assert!(t.d.owed());
            let mut work: VecDeque<_> = t.worker(EventKind::Ready).into();
            work.extend(t.action(client::Action::ApplicationStart));
            let (mut left, mut sent) = (refused, vec![]);
            for _ in 0..400 {
                let Some(next) = work.pop_front() else {
                    let Some(at) = t.d.deadline_ns() else { break };
                    t.now = t.now.max(at);
                    work.extend(t.take(Input::Tick));
                    continue;
                };
                match next {
                    Output::Cp(i) if left > 0 => {
                        assert!(i.closes);
                        left -= 1;
                        work.extend(t.take(Input::Cp(cp::Event::SendFailed(i.token))));
                    }
                    Output::Cp(i) => {
                        sent.push((i.command, i.closes));
                        work.extend(t.accept(i));
                    }
                    _ => (),
                }
            }
            use cp::Command::{Activity, Media, Registration};
            assert_eq!(
                sent,
                [(Media, true), (Activity, true), (Registration, false)],
                "{refused}"
            );
            assert!(!t.d.owed());
        }
    }
}

#[test]
fn a_refused_second_call_returns_through_the_queue() {
    for slot in Slot::ALL {
        let mut l = Line::new(slot);
        l.call(1, "1-1 Active");
        l.status = 486;
        l.command("dial +12025550199", "1-1 Active");
        assert_eq!(
            l.reports,
            ["2-2 Dialing", "1-1 Held", "2-2 Ended", "1-1 Active"]
        );
        assert!(l.playing);
        // Not a number for this network: nothing else happens to the call.
        let sent = l.invites.len();
        l.command("dial 0", "refused unavailable");
        assert!(l.playing && l.invites.len() == sent);
    }
}

/// The dispatcher is cut off, whatever the reason. Each call has one last word.
#[test]
fn an_interrupted_dispatcher_still_says_goodbye_to_every_call() {
    for slot in Slot::ALL {
        for calls in 0..=2 {
            let mut l = Line::new(slot);
            if calls > 0 {
                l.call(1, "1-1 Active");
            }
            if calls > 1 {
                l.command("dial +12025550199", "2-2 Active");
            }
            assert!(l.t.d.farewell().is_empty(), "nothing before its time");
            let owner = l.t.binding;
            l.t.d.interrupt(owner).unwrap();
            let words = l.t.d.farewell();
            assert_eq!(words.len(), calls);
            assert!(words.iter().all(|w| w.starts_with("BYE ")));
            // To the dialogs of these calls, and only once.
            let mut ids: Vec<_> = words.iter().map(|w| header(w, "Call-ID")).collect();
            ids.dedup();
            assert_eq!(ids.len(), calls);
            assert!(ids
                .iter()
                .all(|id| l.invites.iter().any(|i| header(i, "Call-ID") == *id)));
            assert!(l.t.d.farewell().is_empty());
        }
    }
}
