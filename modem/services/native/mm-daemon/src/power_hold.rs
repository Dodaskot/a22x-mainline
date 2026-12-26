// SPDX-License-Identifier: GPL-2.0-or-later
//! While a write to the modem waits for its result, the phone must not
//! suspend in between: the result would only be read after the wake, past
//! its deadline, and a write whose result is unknown ends the service.
//!
//! One short timed hold of the local power broker (t2-powerd, the same
//! socket protocol as the IMS worker's leases) covers a burst of writes:
//! asked when the first write of the burst is out, refreshed at most once a
//! second while new writes follow, released when every journaled write has
//! its result, and ended by the broker itself after two seconds in any
//! case. A settled phone asks nothing, and nothing here sets a timer. A
//! system without the broker's socket is left alone.
use a22x_ims_worker::wake::Outcome;

/// The broker drops the hold after this long even if MM never returns.
pub(crate) const HOLD_SECONDS: u64 = 2;
const SECOND: u64 = 1_000_000_000;
/// A hold this close to its end is renewed for a new write.
const REFRESH_NS: u64 = SECOND;

/// What the turn saw of the modem writes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Activity {
    /// A journaled write still waits for its result, or a control flow
    /// (a PIN, the network modes) waits for the modem.
    pub(crate) open: bool,
    /// Journaled writes so far, settled when their result is in.
    pub(crate) writes: u64,
    /// Writes without a journal entry, whose result only an event shows.
    pub(crate) untracked: u64,
}

/// The local broker. Requests are complete lines with their receipt.
pub(crate) trait Broker {
    fn present(&mut self) -> bool;
    fn name(&mut self) -> Option<u64>;
    fn request(&mut self, line: &str) -> Outcome;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    /// Asked, until `until` (BOOTTIME). `lapse`: an untracked write is
    /// covered, so the hold ends by itself instead of an early release.
    Held {
        until: u64,
        lapse: bool,
    },
    /// Open work outlived its hold, or the broker is absent or refused.
    /// Only a new write asks again.
    Spent,
}

pub(crate) struct Hold {
    name: Option<u64>,
    state: State,
    seen: Activity,
}

impl Default for Hold {
    fn default() -> Self {
        Self {
            name: None,
            state: State::Idle,
            seen: Activity::default(),
        }
    }
}

impl Hold {
    /// Once at the end of every complete turn.
    pub(crate) fn turn(&mut self, now: u64, a: Activity, broker: &mut impl Broker) {
        let new_write = a.writes != self.seen.writes || a.untracked != self.seen.untracked;
        let untracked = a.untracked != self.seen.untracked;
        self.seen = a;
        let state = match self.state {
            State::Held { until, .. } if now >= until => State::Spent,
            other => other,
        };
        self.state = match state {
            State::Held { until, lapse } => {
                let lapse = lapse || untracked;
                if new_write && until.saturating_sub(now) < REFRESH_NS {
                    self.ask(now, lapse, broker)
                } else if !a.open && !lapse {
                    self.release(broker);
                    State::Idle
                } else {
                    State::Held { until, lapse }
                }
            }
            State::Idle if new_write || a.open => self.ask(now, untracked, broker),
            State::Spent if new_write => self.ask(now, untracked, broker),
            State::Idle | State::Spent if !a.open => State::Idle,
            other => other,
        };
    }

    fn ask(&mut self, now: u64, lapse: bool, broker: &mut impl Broker) -> State {
        if !broker.present() {
            return State::Spent;
        }
        let Some(id) = self.name.or_else(|| broker.name()) else {
            return State::Spent;
        };
        self.name = Some(id);
        match broker.request(&format!("block a22x-mm-{id:016x} {HOLD_SECONDS} modem\n")) {
            Outcome::Refused => State::Spent,
            // An unknown answer may still be a hold. It ends by itself.
            Outcome::Accepted | Outcome::Unknown => State::Held {
                until: now.saturating_add(HOLD_SECONDS * SECOND),
                lapse,
            },
        }
    }

    fn release(&mut self, broker: &mut impl Broker) {
        if let Some(id) = self.name {
            // The broker ends the hold soon in any case.
            let _ = broker.request(&format!("unblock a22x-mm-{id:016x}\n"));
        }
    }
}

/// The broker's real socket, through the IMS worker's client.
pub(crate) struct Local;

impl Broker for Local {
    fn present(&mut self) -> bool {
        crate::power_socket::Linux::present()
    }
    fn name(&mut self) -> Option<u64> {
        crate::power_socket::Linux::name()
    }
    fn request(&mut self, line: &str) -> Outcome {
        let mut port = crate::power_socket::Linux::default();
        let outcome = a22x_ims_worker::wake::request(&mut port, line);
        port.finish();
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    #[derive(Default)]
    struct Fake {
        absent: bool,
        answer: Option<Outcome>,
        lines: Vec<String>,
    }

    impl Broker for Fake {
        fn present(&mut self) -> bool {
            !self.absent
        }
        fn name(&mut self) -> Option<u64> {
            Some(0x1234)
        }
        fn request(&mut self, line: &str) -> Outcome {
            self.lines.push(line.to_owned());
            self.answer.unwrap_or(Outcome::Accepted)
        }
    }

    fn act(open: bool, writes: u64, untracked: u64) -> Activity {
        Activity {
            open,
            writes,
            untracked,
        }
    }

    const BLOCK: &str = "block a22x-mm-0000000000001234 2 modem\n";
    const UNBLOCK: &str = "unblock a22x-mm-0000000000001234\n";

    #[test]
    fn a_settled_phone_asks_nothing() {
        let (mut hold, mut broker) = (Hold::default(), Fake::default());
        for turn in 0..600 {
            hold.turn(turn * 10 * SECOND, act(false, 0, 0), &mut broker);
        }
        assert!(broker.lines.is_empty());
    }

    #[test]
    fn one_hold_per_burst_released_when_every_result_is_in() {
        let (mut hold, mut broker) = (Hold::default(), Fake::default());
        hold.turn(0, act(false, 0, 0), &mut broker);
        // Three writes in three turns, results pending.
        hold.turn(10 * MS, act(true, 1, 0), &mut broker);
        hold.turn(160 * MS, act(true, 2, 0), &mut broker);
        hold.turn(310 * MS, act(true, 3, 0), &mut broker);
        assert_eq!(broker.lines, [BLOCK]);
        // All settled.
        hold.turn(460 * MS, act(false, 3, 0), &mut broker);
        assert_eq!(broker.lines, [BLOCK, UNBLOCK]);
        hold.turn(610 * MS, act(false, 3, 0), &mut broker);
        assert_eq!(broker.lines.len(), 2);
        // A write and its result within one turn still had its window.
        hold.turn(800 * MS, act(false, 4, 0), &mut broker);
        hold.turn(950 * MS, act(false, 4, 0), &mut broker);
        assert_eq!(broker.lines, [BLOCK, UNBLOCK, BLOCK, UNBLOCK]);
    }

    #[test]
    fn a_long_burst_is_renewed_once_a_second_and_never_past_its_writes() {
        let (mut hold, mut broker) = (Hold::default(), Fake::default());
        // A write every 150 ms for 5 s, results always pending.
        let mut writes = 0;
        for turn in 0..34 {
            writes += 1;
            hold.turn(turn * 150 * MS, act(true, writes, 0), &mut broker);
        }
        let blocks = broker.lines.iter().filter(|l| *l == BLOCK).count();
        assert!((4..=6).contains(&blocks), "{blocks} holds in 5 s");
        // Open work without new writes: the hold ends by itself.
        let before = broker.lines.len();
        for turn in 34..100 {
            hold.turn(turn * 150 * MS, act(true, writes, 0), &mut broker);
        }
        assert_eq!(broker.lines.len(), before);
        // Its end is not released early: nothing to release.
        hold.turn(100 * 150 * MS, act(false, writes, 0), &mut broker);
        assert_eq!(broker.lines.len(), before);
    }

    #[test]
    fn an_untracked_write_keeps_its_hold_to_the_end() {
        let (mut hold, mut broker) = (Hold::default(), Fake::default());
        hold.turn(0, act(false, 0, 1), &mut broker);
        hold.turn(150 * MS, act(false, 0, 1), &mut broker);
        hold.turn(1_900 * MS, act(false, 0, 1), &mut broker);
        assert_eq!(broker.lines, [BLOCK]);
        hold.turn(2_100 * MS, act(false, 0, 1), &mut broker);
        assert_eq!(broker.lines, [BLOCK]);
    }

    #[test]
    fn without_the_broker_or_with_a_refusal_nothing_more_is_asked() {
        let (mut hold, mut broker) = (
            Hold::default(),
            Fake {
                absent: true,
                ..Fake::default()
            },
        );
        for turn in 0..20 {
            hold.turn(turn * 150 * MS, act(true, 1, 0), &mut broker);
        }
        hold.turn(20 * 150 * MS, act(false, 1, 0), &mut broker);
        assert!(broker.lines.is_empty());
        let (mut hold, mut broker) = (
            Hold::default(),
            Fake {
                answer: Some(Outcome::Refused),
                ..Fake::default()
            },
        );
        hold.turn(0, act(true, 1, 0), &mut broker);
        hold.turn(150 * MS, act(true, 1, 0), &mut broker);
        hold.turn(300 * MS, act(false, 1, 0), &mut broker);
        assert_eq!(broker.lines, [BLOCK]);
        // An unknown answer is a hold: it is released.
        let (mut hold, mut broker) = (
            Hold::default(),
            Fake {
                answer: Some(Outcome::Unknown),
                ..Fake::default()
            },
        );
        hold.turn(0, act(true, 1, 0), &mut broker);
        hold.turn(150 * MS, act(false, 1, 0), &mut broker);
        assert_eq!(broker.lines, [BLOCK, UNBLOCK]);
    }

    /// The shared request on a private socket: one connection per line
    /// and the broker's three-byte receipt. No system broker is touched.
    #[test]
    fn the_request_speaks_the_brokers_protocol() {
        use a22x_ims_worker::wake::{PowerPort, SubmitError};
        use std::io::{Read, Write};
        use std::os::unix::net::{UnixListener, UnixStream};
        struct Private(String, Option<UnixStream>);
        impl PowerPort for Private {
            fn now_ns(&self) -> u64 {
                a22x_n084_io::clock().map_or(u64::MAX, |c| c.boot_ns)
            }
            fn submit(&mut self, command: &[u8], _: u64) -> Result<(), SubmitError> {
                let mut s = UnixStream::connect(&self.0).map_err(|_| SubmitError::Refused)?;
                s.write_all(command).map_err(|_| SubmitError::Unknown)?;
                self.1 = Some(s);
                Ok(())
            }
            fn receive(&mut self, bytes: &mut [u8], _: u64) -> std::io::Result<usize> {
                let s = self.1.as_mut().ok_or(std::io::ErrorKind::NotConnected)?;
                s.set_read_timeout(Some(std::time::Duration::from_millis(20)))?;
                s.read(bytes)
            }
        }
        let dir = std::env::temp_dir().join(format!("a22x-hold-{}", std::process::id()));
        let _ = std::fs::create_dir(&dir);
        let path = dir.join("broker.sock");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for reply in [&b"ok\n"[..], b"err"] {
                let (mut c, _) = listener.accept().unwrap();
                let mut line = [0u8; 64];
                let n = c.read(&mut line).unwrap();
                seen.push(String::from_utf8_lossy(&line[..n]).into_owned());
                c.write_all(reply).unwrap();
            }
            seen
        });
        let mut port = Private(path.to_string_lossy().into_owned(), None);
        assert_eq!(
            a22x_ims_worker::wake::request(&mut port, BLOCK),
            Outcome::Accepted
        );
        port.1 = None;
        assert_eq!(
            a22x_ims_worker::wake::request(&mut port, UNBLOCK),
            Outcome::Refused
        );
        assert_eq!(server.join().unwrap(), [BLOCK, UNBLOCK]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
