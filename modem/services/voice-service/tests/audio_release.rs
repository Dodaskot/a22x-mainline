// SPDX-License-Identifier: GPL-2.0-or-later
//! Every way a conversation can end returns the shared audio path, on both
//! lines and bearers, with and without a caller hidden on the other line.
#[path = "support/mixer.rs"]
mod mixer;
mod support;
use support::*;

const EPOCH: u64 = 17;
const RING: &[u8] = &[2, 2, 3];
const ACTIVE: &[u8] = &[2, 5, 3, 0, 0, 7, 3];
const DOWN: &[u8] = &[2, 5, 3, 0, 0, 7, 4];
const DIALLED: &[u8] = &[2, 6, 2, 1, 0, 0, 7, 1, 1, 0, 0, 0];
const OFFERED: &[u8] = &[2, 6, 2, 1, 0, 0, 7, 2, 5, 0, 0, 0];
const TAKEN: &[u8] = &[2, 6, 2, 1, 0, 0, 7, 2, 1, 0, 0, 0];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Remote,
    Local,
    /// Before an answer: the peer is busy, or the caller gives up.
    Early,
    /// Before an answer: the user cancels or refuses.
    Refused,
    WorkerLost,
}

struct Case {
    r: Rig,
    audio: mixer::Mixer,
    peer: Binding,
    seq: u64,
    dial: u64,
}

impl Case {
    fn new(owner: Binding, peer: Binding) -> Self {
        let mut r = Rig::new(peer, false);
        r.epoch = Some(EPOCH);
        r.online();
        r.owner = owner;
        Self {
            r,
            audio: mixer::Mixer::new(owner),
            peer,
            seq: 0,
            dial: 0,
        }
    }
    fn frame(&mut self, bytes: &[u8]) -> Update<'static> {
        self.seq += 1;
        self.r.frame(self.seq, bytes).unwrap()
    }
    fn end(&mut self, id: Id, serial: Option<u64>) {
        let kind = if self.dial != 0 {
            E::Outgoing {
                dial: self.dial,
                event: CallEvent::Ended("remote".into()),
            }
        } else {
            E::Ended("remote".into())
        };
        let _ = self
            .r
            .worker(
                Some(id),
                N::Voice(kind),
                serial.or(Some(self.dial)).filter(|&s| s != 0),
            )
            .unwrap();
    }
    fn audio(&mut self, step: &str) -> String {
        self.audio.step(&self.r, step)
    }
    /// Another caller comes and goes on the other line.
    fn hidden(&mut self) {
        let owner = std::mem::replace(&mut self.r.owner, self.peer);
        let _ = self.r.send(E::Incoming(None));
        let t = token(self.r.req(Request::Automatic(Automatic::Busy)).unwrap());
        let _ = self.r.start(t);
        assert!(self.r.finish(t, Outcome::Confirmed).missed.is_some());
        let _ = self
            .r
            .worker(None, N::Voice(E::Ended("busy".into())), Some(t.serial))
            .unwrap();
        self.r.owner = owner;
    }
}

fn open(c: &mut Case, ims: bool, incoming: bool) -> Id {
    c.dial = 0;
    match (ims, incoming) {
        (true, true) => c.r.incoming(),
        (true, false) => {
            let (id, serial) = c.r.dial();
            c.dial = serial;
            let _ = c.r.out(serial, CallEvent::Ringing);
            id
        }
        (false, true) => {
            let _ = c.frame(RING);
            c.frame(OFFERED).announce[0].unwrap()
        }
        (false, false) => {
            let id = c.r.draft();
            let t = ticket(c.r.req(R::Start(id)).unwrap());
            let _ = c.r.cs_write(t);
            id
        }
    }
}

fn answer(c: &mut Case, id: Id, ims: bool, incoming: bool) {
    match (ims, incoming) {
        (true, true) => {
            let t = token(c.r.req(R::Answer(id)).unwrap());
            let _ = c.r.write(t);
            let _ =
                c.r.worker(Some(id), N::Voice(E::Active), Some(t.serial))
                    .unwrap();
        }
        (true, false) => {
            let _ = c.r.out(c.dial, CallEvent::Active);
        }
        (false, true) => {
            let t = ticket(c.r.req(R::Answer(id)).unwrap());
            let _ = c.r.cs_write(t);
            let _ = c.frame(ACTIVE);
            let _ = c.frame(TAKEN);
        }
        (false, false) => {
            let _ = c.frame(DIALLED);
        }
    }
    assert_eq!(c.r.state(id), Phase::Active);
}

fn close(c: &mut Case, id: Id, ims: bool, end: End) {
    match end {
        End::Local | End::Refused if ims => {
            let t = token(c.r.req(R::Hangup(id)).unwrap());
            let _ = c.r.write(t);
            assert_eq!(c.r.state(id), Phase::Ended);
            c.end(id, Some(t.serial));
        }
        End::Local | End::Refused => {
            let t = ticket(c.r.req(R::Hangup(id)).unwrap());
            let _ = c.r.cs_write(t);
            let _ = c.frame(DOWN);
        }
        End::Remote | End::Early if ims => c.end(id, None),
        End::Remote | End::Early => {
            let _ = c.frame(DOWN);
        }
        End::WorkerLost => {
            let _ =
                c.r.notice(
                    N::Withdraw(E::Exited {
                        code: Some(1),
                        signal: None,
                        planned: false,
                    }),
                    None,
                )
                .unwrap();
        }
    }
    assert_eq!(c.r.state(id), Phase::Ended);
}

#[test]
fn each_end_returns_audio_and_the_next_call_can_use_it() {
    let mut cases = 0;
    for (owner, peer) in [(ONE, TWO), (TWO, ONE)] {
        for ims in [false, true] {
            for incoming in [false, true] {
                for hidden in [false, true] {
                    for end in [
                        End::Remote,
                        End::Local,
                        End::Early,
                        End::Refused,
                        End::WorkerLost,
                    ] {
                        if end == End::WorkerLost && !ims {
                            continue;
                        }
                        let mut c = Case::new(owner, peer);
                        if ims {
                            c.r.online();
                        }
                        assert!(c.audio.quiescent());
                        let id = open(&mut c, ims, incoming);
                        c.audio("open");
                        if !matches!(end, End::Early | End::Refused) {
                            answer(&mut c, id, ims, incoming);
                            c.audio("active");
                            assert!(!c.audio.quiescent(), "talk needs audio");
                            c.audio("s1");
                            c.audio("m1");
                        }
                        // An unanswered outgoing call hides nobody: it gives
                        // way to the caller (dial_yields.rs).
                        let unanswered = matches!(end, End::Early | End::Refused);
                        if hidden && (incoming || !unanswered) {
                            let before = c.audio("same");
                            c.hidden();
                            assert_eq!(c.audio("same"), before);
                        }
                        close(&mut c, id, ims, end);
                        c.audio("closed");
                        let case = format!("{owner:?} ims={ims} in={incoming} {end:?} {hidden}");
                        assert!(c.audio.quiescent(), "{case}");
                        assert_eq!(c.r.s.active(&c.r.b), None, "{case}");
                        assert!(!c.r.s.closing() && c.r.b.unresolved().is_none(), "{case}");
                        if end != End::WorkerLost {
                            let id = open(&mut c, ims, incoming);
                            answer(&mut c, id, ims, incoming);
                            c.audio("again");
                            assert!(!c.audio.quiescent(), "{case}");
                            close(&mut c, id, ims, End::Remote);
                            c.audio("closed");
                            assert!(c.audio.quiescent(), "{case}");
                        }
                        cases += 1;
                    }
                }
            }
        }
    }
    assert_eq!(cases, 72);
}
