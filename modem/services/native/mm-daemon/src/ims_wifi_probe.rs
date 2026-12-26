// SPDX-License-Identifier: GPL-2.0-or-later
//! One registration through a Wi-Fi path, and its withdrawal right after the
//! answer. It proves the path to the operator's registrar.
//!
//! It is not a service: without a media path a call which the network sends
//! here could not be answered, so the binding must not stay.
use super::Binding;
use a22x_ims_access::{Agent, Ask, Clock, Config, Entropy, Kind, Modem, Net};
use a22x_ims_line_native::{Line, Session};
use std::{
    io::ErrorKind,
    os::{
        fd::{AsRawFd, RawFd},
        unix::net::UnixDatagram,
    },
};

const SECOND: u64 = 1_000_000_000;
const EXPIRES: u32 = 3600;
/// The dispatcher's three attempts, 4 seconds apart.
const TRIES: u8 = 3;
const TRY_NS: u64 = 4 * SECOND;
/// IMSI, equipment and both exchanges, with a slow SIM.
const LIMIT_NS: u64 = 40 * SECOND;
const LEAVE_NS: u64 = 50 * SECOND;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Outcome {
    /// The registrar has granted it.
    Granted,
    Refused(u16),
    Silent,
    /// The SIM or the client itself did not get this far.
    Unprepared,
    /// Nobody was left who could carry the sound of a call.
    Soundless,
}

struct Leg {
    route: u64,
    socket: Option<UnixDatagram>,
    tries: u8,
    next_ns: u64,
}

pub(super) struct Probe {
    agent: Agent,
    session: Session,
    client: u16,
    leg: Option<Leg>,
    outcome: Option<Outcome>,
    until_ns: u64,
}

impl Probe {
    pub(super) fn new(
        owner: Binding,
        home: &str,
        session: Session,
        node: [u8; 6],
        net: Box<dyn Net>,
        entropy: Box<dyn Entropy>,
        now: u64,
    ) -> Option<Self> {
        let line = Line::new(owner, home, None).ok()?;
        let config = Config {
            home: home.into(),
            domain: line.domain().into(),
            policy: line.policy(),
        };
        let client = config.policy.client;
        let mut agent = Agent::new(config, net, entropy, now);
        agent.on_wlan(node);
        Some(Self {
            agent,
            session,
            client,
            leg: None,
            outcome: None,
            until_ns: now + LIMIT_NS,
        })
    }

    pub(super) fn fds(&self) -> Vec<RawFd> {
        let leg = self.leg.iter().filter_map(|l| l.socket.as_ref());
        let mut fds = self.agent.fds();
        fds.extend(leg.map(AsRawFd::as_raw_fd));
        fds
    }

    pub(super) fn deadline(&self) -> u64 {
        let leg = self.leg.as_ref().map(|l| l.next_ns);
        let own = self.agent.deadline_ns();
        own.into_iter().chain(leg).fold(self.until_ns, u64::min)
    }

    /// Some once the binding is gone again, or never was there.
    pub(super) fn poll(&mut self, clock: Clock, modem: &mut dyn Modem) -> Option<Outcome> {
        let now = clock.boot_ns;
        self.agent.poll(clock, Some(false), modem);
        while self.agent.note().is_some() {}
        if self.outcome.is_none() {
            self.outcome = self.advance(now);
            if self.outcome.is_none() && now >= self.until_ns {
                let begun = self.leg.is_some();
                self.outcome = Some(if begun {
                    Outcome::Silent
                } else {
                    Outcome::Unprepared
                });
            }
            if self.outcome.is_none() {
                // Requests of this turn leave now.
                self.agent.poll(clock, Some(false), modem);
                return None;
            }
            self.leg = None;
            self.until_ns = now + LEAVE_NS;
        }
        if self.agent.withdraw() && now < self.until_ns {
            self.agent.poll(clock, Some(false), modem);
            return None;
        }
        self.agent.revoke();
        self.outcome
    }

    fn advance(&mut self, now: u64) -> Option<Outcome> {
        let Some(leg) = &mut self.leg else {
            if self.agent.ready() {
                let ask = Ask {
                    kind: Kind::Initial,
                    expires: EXPIRES,
                    local: self.session.local(),
                    primary: self.session.primary(),
                    backup: None,
                };
                let offer = self.agent.begin(&ask).ok().and_then(|b| b.offer);
                let Some(offer) = offer else {
                    return Some(Outcome::Unprepared);
                };
                return self.start(offer.primary, now);
            }
            return None;
        };
        let mut data = [0; 8192];
        if let Some(socket) = &leg.socket {
            match socket.recv(&mut data) {
                Ok(size) => {
                    let status = status(&data[..size]);
                    match status {
                        0..200 => {}
                        200 => return Some(Outcome::Granted),
                        401 => {
                            let peer = self.session.primary();
                            let next = self.agent.protected(peer, self.client);
                            let Ok(next) = next else {
                                return Some(Outcome::Refused(401));
                            };
                            return self.start(next.route, now);
                        }
                        other => return Some(Outcome::Refused(other)),
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(_) => return Some(Outcome::Silent),
            }
        }
        (now >= leg.next_ns).then(|| self.send(now)).flatten()
    }

    fn start(&mut self, route: u64, now: u64) -> Option<Outcome> {
        self.leg = Some(Leg {
            route,
            socket: None,
            tries: 0,
            next_ns: now,
        });
        self.send(now)
    }

    fn send(&mut self, now: u64) -> Option<Outcome> {
        let leg = self.leg.as_mut()?;
        if leg.tries == TRIES {
            return Some(Outcome::Silent);
        }
        leg.tries += 1;
        leg.next_ns = now + TRY_NS;
        let Ok(record) = self.agent.datagram(leg.route, leg.tries) else {
            return Some(Outcome::Silent);
        };
        if let Some(channel) = record.channel {
            let socket = UnixDatagram::from(channel);
            if socket.set_nonblocking(true).is_err() {
                return Some(Outcome::Unprepared);
            }
            leg.socket = Some(socket);
        }
        let sent = leg.socket.as_ref().map(|s| s.send(&record.bytes));
        (!matches!(sent, Some(Ok(_)))).then_some(Outcome::Silent)
    }
}

/// The status of a response, 0 for everything else.
fn status(data: &[u8]) -> u16 {
    let text = data.strip_prefix(b"SIP/2.0 ").and_then(|t| t.get(..3));
    text.and_then(|t| std::str::from_utf8(t).ok())
        .and_then(|t| t.parse().ok())
        .unwrap_or(0)
}
