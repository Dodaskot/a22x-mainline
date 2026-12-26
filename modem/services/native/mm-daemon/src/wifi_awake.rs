// SPDX-License-Identifier: GPL-2.0-or-later
//! A line over Wi-Fi while the phone sleeps. Its tunnel ends in this process,
//! so three things have to reach it although nothing runs:
//!
//! - The rest of the system keeps the Wi-Fi connected in sleep as long as the
//!   file wifi-calling-line is there: exactly while a line is registered over Wi-Fi.
//! - The way through the home router stays open. The chip can send the packet
//!   for it; without it an alarm wakes the phone in time.
//! - The next duty of the tunnel, such as new keys or the question whether
//!   the gateway is still there, wakes the phone by an alarm.
//!
//! Whatever arrives through a tunnel holds the phone awake for a moment. The
//! broker by itself lets it sleep again after 2 to 3 s, in the middle of an
//! INVITE. The IMS worker has a hold of its own for its calls and renewals.
pub(crate) use a22x_wifi_line::keepalive::Mapping;
use a22x_wifi_line::keepalive::Offload;
use std::{fs, io, path::Path};

const SECOND: u64 = 1_000_000_000;
const HOLD_SECONDS: u64 = 10;
/// Asked again when less than this is left, not for each packet.
const HOLD_LEFT_NS: u64 = 5 * SECOND;
/// A home router forgets a mapping after two minutes at the earliest which
/// are usual (RFC 4787 §4.3). Each of these wakes the phone.
const RARE_NS: u64 = 110 * SECOND;

/// One tunnel which stands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Line {
    pub(crate) registered: bool,
    /// None: no router in between which could forget anything.
    pub(crate) mapping: Option<Mapping>,
    pub(crate) sent_ns: u64,
    /// The last packet which was authentic.
    pub(crate) heard_ns: u64,
    /// When the tunnel itself has something to do.
    pub(crate) duty_ns: Option<u64>,
}

pub(crate) trait Ports {
    fn flag(&mut self, on: bool) -> bool;
    /// Absolute, CLOCK_BOOTTIME.
    fn alarm(&mut self, at: Option<u64>);
    fn hold(&mut self) -> bool;
    fn chip(&mut self, slot: usize, index: u32, mapping: Option<Mapping>);
    fn offload(&self, slot: usize) -> Offload;
}

#[derive(Default)]
pub(crate) struct Awake {
    flag: Option<bool>,
    heard: [u64; 2],
    held_ns: u64,
    alarm: Option<u64>,
    chip: [Option<Mapping>; 2],
}

impl Awake {
    pub(crate) fn turn(&mut self, now: u64, lines: [Option<Line>; 2], ports: &mut impl Ports) {
        let registered = lines.iter().flatten().any(|l| l.registered);
        if self.flag != Some(registered) && ports.flag(registered) {
            self.flag = Some(registered);
        }
        let mut news = self.alarm.is_some_and(|at| now >= at);
        for (slot, line) in lines.iter().enumerate() {
            let heard = line.map_or(0, |l| l.heard_ns);
            news |= heard > self.heard[slot];
            self.heard[slot] = heard;
            // Only a line which can be called has to be found in sleep.
            let wanted = line.filter(|l| l.registered).and_then(|l| l.mapping);
            if self.chip[slot] != wanted {
                let index = wanted.or(self.chip[slot]).map_or(0, |m| m.index);
                ports.chip(slot, index, wanted);
                self.chip[slot] = wanted;
            }
        }
        if news && now.saturating_add(HOLD_LEFT_NS) >= self.held_ns && ports.hold() {
            self.held_ns = now.saturating_add(HOLD_SECONDS * SECOND);
        }
        let due = lines.iter().enumerate().filter_map(|(slot, line)| {
            let line = line.filter(|l| l.registered)?;
            let own = line.mapping.is_some() && ports.offload(slot) != Offload::Accepted;
            let rare = own.then(|| line.sent_ns.saturating_add(RARE_NS));
            rare.into_iter().chain(line.duty_ns).min()
        });
        // One which is over is a matter of this turn, and rings no more.
        let due = due.filter(|at| *at > now).min();
        if self.alarm != due {
            ports.alarm(due);
            self.alarm = due;
        }
    }
}

/// The real ones.
#[cfg(not(test))]
pub(crate) use real::Linux;

#[cfg_attr(test, allow(dead_code))]
fn mark(path: &Path, on: bool) -> bool {
    let done = if on {
        fs::write(path, "")
    } else {
        fs::remove_file(path)
    };
    match done {
        Err(e) if e.kind() == io::ErrorKind::NotFound && !on => true,
        done => done.is_ok(),
    }
}

#[cfg(not(test))]
mod real {
    use super::*;
    use crate::power_hold::Broker;
    use a22x_ims_worker::wake::Outcome;
    use a22x_wifi_line::{alarm::Alarm, keepalive::Chip};
    use std::os::fd::{AsRawFd, RawFd};

    /// Read by a22x-system before each sleep.
    const FLAG: &str = "/run/a22x/wifi-calling-line";

    #[derive(Default)]
    pub(crate) struct Linux {
        alarm: Option<Alarm>,
        name: Option<u64>,
        chips: [Chip; 2],
    }

    impl Linux {
        /// Readable once the alarm has rung, which ends a wait of the service.
        pub(crate) fn fd(&self) -> Option<RawFd> {
            self.alarm.as_ref().map(AsRawFd::as_raw_fd)
        }
    }

    impl Ports for Linux {
        fn flag(&mut self, on: bool) -> bool {
            mark(Path::new(FLAG), on)
        }

        fn alarm(&mut self, at: Option<u64>) {
            if self.alarm.is_none() && at.is_some() {
                self.alarm = Alarm::open().ok();
            }
            if self.alarm.as_ref().is_none_or(|a| a.set(at).is_err()) && at.is_some() {
                crate::note("no alarm for the line over wifi in sleep");
            }
        }

        fn hold(&mut self) -> bool {
            let mut broker = crate::power_hold::Local;
            if !broker.present() {
                return false;
            }
            let Some(name) = self.name.or_else(|| broker.name()) else {
                return false;
            };
            self.name = Some(name);
            let line = format!("block a22x-wifi-{name:016x} {HOLD_SECONDS} network\n");
            broker.request(&line) != Outcome::Refused
        }

        fn chip(&mut self, slot: usize, index: u32, mapping: Option<Mapping>) {
            self.chips[slot].set(slot as u8 + 1, index, mapping);
        }

        fn offload(&self, slot: usize) -> Offload {
            self.chips[slot].state()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Lab {
        flags: Vec<bool>,
        alarms: Vec<Option<u64>>,
        holds: usize,
        chips: Vec<(usize, u32, bool)>,
        accepted: bool,
        /// Neither a broker nor the directory of the flag is there.
        bare: bool,
    }

    impl Ports for Lab {
        fn flag(&mut self, on: bool) -> bool {
            self.flags.push(on);
            !self.bare
        }
        fn alarm(&mut self, at: Option<u64>) {
            self.alarms.push(at);
        }
        fn hold(&mut self) -> bool {
            self.holds += 1;
            !self.bare
        }
        fn chip(&mut self, slot: usize, index: u32, mapping: Option<Mapping>) {
            self.chips.push((slot, index, mapping.is_some()));
        }
        fn offload(&self, _: usize) -> Offload {
            if self.accepted {
                Offload::Accepted
            } else {
                Offload::Refused
            }
        }
    }

    fn line(at: u64) -> Line {
        Line {
            registered: true,
            mapping: Some(Mapping {
                index: 4,
                own: "192.168.2.117:49152".parse().unwrap(),
                gateway: "198.51.100.7:4500".parse().unwrap(),
            }),
            sent_ns: at * SECOND,
            heard_ns: at * SECOND,
            duty_ns: Some((at + 900) * SECOND),
        }
    }

    #[test]
    fn the_flag_is_there_exactly_while_a_line_is_registered_over_wifi() {
        let (mut a, mut p) = (Awake::default(), Lab::default());
        // What a former run has left behind goes first.
        a.turn(SECOND, [None; 2], &mut p);
        let mut tunnel = Line {
            registered: false,
            ..line(1)
        };
        a.turn(2 * SECOND, [None, Some(tunnel)], &mut p);
        assert_eq!(p.flags, [false]);
        assert!(p.chips.is_empty());
        tunnel.registered = true;
        a.turn(3 * SECOND, [None, Some(tunnel)], &mut p);
        a.turn(4 * SECOND, [Some(tunnel), Some(tunnel)], &mut p);
        a.turn(5 * SECOND, [Some(tunnel), None], &mut p);
        assert_eq!(p.flags, [false, true]);
        a.turn(6 * SECOND, [None; 2], &mut p);
        assert_eq!(p.flags, [false, true, false]);
        assert_eq!(p.alarms.last(), Some(&None));
        // Not written: asked again, and nobody believes that it is there.
        let (mut a, mut p) = (Awake::default(), Lab::default());
        p.bare = true;
        a.turn(SECOND, [Some(line(1)), None], &mut p);
        a.turn(2 * SECOND, [Some(line(1)), None], &mut p);
        assert_eq!(p.flags, [true, true]);
    }

    #[test]
    fn a_packet_after_silence_holds_the_phone_and_a_stream_asks_seldom() {
        let (mut a, mut p) = (Awake::default(), Lab::default());
        a.turn(100 * SECOND, [Some(line(100)), None], &mut p);
        assert_eq!(p.holds, 1);
        // Nothing new.
        a.turn(130 * SECOND, [Some(line(100)), None], &mut p);
        assert_eq!(p.holds, 1);
        // 50 packets in each second, for a minute.
        for n in 0..3000 {
            let at = 200 * SECOND + n * SECOND / 50;
            let mut l = line(200);
            l.heard_ns = at;
            a.turn(at, [Some(l), None], &mut p);
        }
        assert!((12..=14).contains(&p.holds), "{}", p.holds);
    }

    #[test]
    fn the_phone_wakes_for_the_router_or_only_for_the_tunnel() {
        let (mut a, mut p) = (Awake::default(), Lab::default());
        a.turn(100 * SECOND, [Some(line(100)), Some(line(90))], &mut p);
        assert_eq!(p.chips, [(0, 4, true), (1, 4, true)]);
        assert_eq!(p.alarms, [Some(200 * SECOND)]);
        // The chip does it.
        p.accepted = true;
        a.turn(101 * SECOND, [Some(line(100)), Some(line(90))], &mut p);
        assert_eq!(p.alarms.last(), Some(&Some(990 * SECOND)));
        // The alarm holds the phone for what follows, and rings once.
        let held = p.holds;
        a.turn(990 * SECOND, [Some(line(100)), Some(line(90))], &mut p);
        assert_eq!(p.holds, held + 1);
        assert_eq!(p.alarms.last(), Some(&Some(1000 * SECOND)));
        // Another Wi-Fi: a new mapping. Its end stops the chip.
        let mut moved = line(1000);
        moved.mapping.as_mut().unwrap().index = 5;
        a.turn(1001 * SECOND, [Some(moved), None], &mut p);
        a.turn(1002 * SECOND, [None, None], &mut p);
        assert_eq!(p.chips[2..], [(0, 5, true), (1, 4, false), (0, 5, false)]);
        assert_eq!(p.alarms.last(), Some(&None));
    }

    #[test]
    fn a_flag_can_be_missing_already_but_not_its_directory() {
        let dir = std::env::temp_dir().join(format!("a22x-awake-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let flag = dir.join("line");
        assert!(mark(&flag, false) && mark(&flag, true) && mark(&flag, true));
        assert!(flag.exists() && mark(&flag, false) && !flag.exists());
        fs::remove_dir(&dir).unwrap();
        assert!(!mark(&flag, true));
    }
}
