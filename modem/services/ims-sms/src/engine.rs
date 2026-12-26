//! SMS of one line over its registration (TS 24.341 5.3, TS 24.011). One per
//! line, so nothing of one SIM can reach the other. No clock, no log.
//!
//! Received: 200 for the MESSAGE, then the frame to the owner. RP-ACK leaves
//! only after the owner has said that it is stored. Without that word nothing
//! is said to the network, which then keeps the message and sends it again.
//!
//! Sent: one SIP transaction for one part. A repetition inside of it has the
//! same branch and is no second message. `submit` decides about the rest.
use crate::{
    message::{self, Built, Registration, RANDOM},
    rp::{self, Kind},
    submit::{path, Act, Event as Fact, Line, Path, State, Submission},
};
use std::collections::VecDeque;

const SECOND: u64 = 1_000_000_000;
const T1: u64 = SECOND / 2;
const T2: u64 = 4 * SECOND;
/// Timer F of RFC 3261: no answer to our request.
const TRANSACTION: u64 = 64 * T1;
/// TR1M of TS 24.011 10: the wait for RP-ACK after the request was taken.
const REPORT: u64 = 45 * SECOND;
/// After this the network has given up waiting for our RP-ACK.
const DELIVERY: u64 = 60 * SECOND;
/// Another try for a report which the transport did not take at all.
const AGAIN: u64 = SECOND;
const WAITING: usize = 8;
const ANSWERS: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    /// Handed over. It may leave the device.
    Written,
    /// Proven: not a single octet has left.
    NotWritten,
    Unknown,
}

pub trait Transport {
    /// None without a registration which can take a request now.
    fn registration(&self) -> Option<Registration<'_>>;
    fn random(&mut self, bytes: &mut [u8]) -> bool;
    fn send(&mut self, request: &str) -> Outcome;
    fn answer(&mut self, response: &str) -> Outcome;
}

/// For the owner. Deliberately no Debug: a frame is private.
#[derive(PartialEq, Eq)]
pub enum Event {
    /// Store this inbox frame, then call `stored` with the same token.
    Arrived { token: u64, frame: Vec<u8> },
    /// The end of the part with this serial, once.
    Settled {
        serial: u64,
        act: Act,
        reference: u8,
    },
}

/// One request of ours until its final answer.
struct Client {
    call_id: String,
    branch: String,
    text: String,
    /// Next repetition and its distance. None on a stream.
    again: Option<(u64, u64)>,
    until: u64,
}

impl Client {
    fn new(built: Built, now: u64) -> Self {
        Self {
            call_id: built.call_id,
            branch: built.branch,
            text: built.text,
            again: built.datagram.then_some((now + T1, T1)),
            until: now + TRANSACTION,
        }
    }

    fn owns(&self, call: &str, branch: &str) -> bool {
        self.call_id == call && self.branch == branch
    }

    fn repeat(&mut self, now: u64, io: &mut impl Transport) {
        if let Some((at, distance)) = self.again.filter(|(at, _)| now >= *at) {
            // A refusal of the transport changes nothing: the first copy has
            // left, and only its own deadline ends the wait.
            let _ = io.send(&self.text);
            let distance = (2 * distance).min(T2);
            self.again = Some((at.max(now) + distance, distance));
        }
    }

    fn deadline(&self) -> u64 {
        self.again.map_or(self.until, |(at, _)| at.min(self.until))
    }
}

struct Report {
    token: u64,
    reference: u8,
    gateway: String,
    call_id: String,
    until: u64,
    /// The word of the owner, and when to try to send the report.
    stored: Option<u64>,
    client: Option<Client>,
}

struct Part {
    serial: u64,
    reference: u8,
    client: Client,
    state: Submission,
    until: u64,
}

#[derive(Default)]
pub struct Engine {
    line: Line,
    /// The network knows that messages can come here.
    declared: bool,
    token: u64,
    reference: Option<u8>,
    reports: VecDeque<Report>,
    part: Option<Part>,
    answers: VecDeque<(String, String)>,
}

fn build(
    io: &mut impl Transport,
    target: &str,
    reply_to: Option<&str>,
    body: &[u8],
) -> Option<Built> {
    let mut random = [0; RANDOM];
    if !io.random(&mut random) {
        return None;
    }
    message::build(&io.registration()?, target, reply_to, body, &random)
}

impl Engine {
    /// What the registration owner has told the network and what it kept.
    pub fn set_line(&mut self, declared: bool, line: Line) {
        self.declared = declared;
        self.line = line;
    }

    /// The way of the next message, asked right before it is sent.
    pub fn path(&self) -> Path {
        if self.declared {
            path(self.line)
        } else {
            Path::Nas
        }
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        let reports = self.reports.iter().map(|r| match (&r.client, r.stored) {
            (Some(client), _) => client.deadline().min(r.until),
            (None, Some(at)) => at.min(r.until),
            (None, None) => r.until,
        });
        reports
            .chain(self.part.as_ref().map(|p| match p.state.state() {
                State::Sent => p.client.deadline(),
                _ => p.until,
            }))
            .min()
    }

    /// The registration is over. A report which was not sent is asked for
    /// again by the network. What was submitted has an unknown end.
    pub fn close(&mut self, out: &mut Vec<Event>) {
        self.reports.clear();
        self.answers.clear();
        self.declared = false;
        self.line = Line::default();
        self.fact(Fact::Lost, out);
        self.part = None;
    }

    fn fact(&mut self, fact: Fact, out: &mut Vec<Event>) {
        let Some(part) = &mut self.part else { return };
        let act = part.state.event(fact);
        if act != Act::Wait {
            out.push(Event::Settled {
                serial: part.serial,
                act,
                reference: part.reference,
            });
            self.part = None;
        }
    }

    /// One part of one message. `centre` is TOA and digits, `tpdu` a complete
    /// SMS-SUBMIT whose TP-MR is chosen here. Exactly one Settled follows.
    pub fn submit(
        &mut self,
        now: u64,
        serial: u64,
        centre: &[u8],
        tpdu: &[u8],
        io: &mut impl Transport,
        out: &mut Vec<Event>,
    ) {
        let mut unsent = |reference| {
            out.push(Event::Settled {
                serial,
                act: Submission::default().event(Fact::NotWritten),
                reference,
            })
        };
        // TP-MTI of SMS-SUBMIT. Anything else is no message of a user.
        if self.path() != Path::Ims || self.part.is_some() || tpdu.first().map(|b| b & 3) != Some(1)
        {
            return unsent(0);
        }
        let reference = match self.reference {
            Some(last) => last.wrapping_add(1),
            None => {
                let mut first = [0];
                if !io.random(&mut first) {
                    return unsent(0);
                }
                first[0]
            }
        };
        let mut tpdu = tpdu.to_vec();
        match tpdu.get_mut(1) {
            Some(own) => *own = reference,
            None => return unsent(0),
        }
        let target = io
            .registration()
            .and_then(|reg| message::centre(centre, reg.domain));
        let body = rp::submit(reference, centre, &tpdu).ok();
        let built = target
            .zip(body)
            .and_then(|(target, body)| build(io, &target, None, &body));
        let Some(built) = built else {
            return unsent(reference);
        };
        self.reference = Some(reference);
        let outcome = io.send(&built.text);
        if outcome == Outcome::NotWritten {
            return unsent(reference);
        }
        let client = Client::new(built, now);
        self.part = Some(Part {
            serial,
            reference,
            until: client.until,
            client,
            state: Submission::default(),
        });
        self.fact(Fact::Written, out);
        if outcome == Outcome::Unknown {
            self.fact(Fact::Lost, out);
        }
    }

    /// `saved` only after the message is on the disk. Otherwise the report
    /// is dropped and the network keeps the message.
    pub fn stored(&mut self, now: u64, token: u64, saved: bool, io: &mut impl Transport) {
        let Some(at) = self.reports.iter().position(|r| r.token == token) else {
            return;
        };
        if !saved {
            self.reports.remove(at);
            return;
        }
        let report = &mut self.reports[at];
        if report.stored.is_none() {
            report.stored = Some(now);
            Self::acknowledge(report, now, io);
        }
    }

    fn acknowledge(report: &mut Report, now: u64, io: &mut impl Transport) {
        if report.client.is_some() || report.stored.is_none_or(|at| now < at) {
            return;
        }
        let body = rp::ack(report.reference);
        report.stored = Some(now + AGAIN);
        if let Some(built) = build(io, &report.gateway, Some(&report.call_id), &body) {
            if io.send(&built.text) != Outcome::NotWritten {
                report.client = Some(Client::new(built, now));
            }
        }
    }

    pub fn tick(&mut self, now: u64, io: &mut impl Transport, out: &mut Vec<Event>) {
        self.reports.retain_mut(|report| {
            if now >= report.until || report.client.as_ref().is_some_and(|c| now >= c.until) {
                return false;
            }
            match &mut report.client {
                Some(client) => client.repeat(now, io),
                None => Self::acknowledge(report, now, io),
            }
            true
        });
        if let Some(part) = &mut self.part {
            if now >= part.until {
                self.fact(Fact::Lost, out);
            } else if part.state.state() == State::Sent {
                part.client.repeat(now, io);
            }
        }
    }

    /// True if this packet was ours. Everything else goes on unchanged.
    pub fn packet(
        &mut self,
        now: u64,
        packet: &str,
        io: &mut impl Transport,
        out: &mut Vec<Event>,
    ) -> bool {
        if let Some((status, call, branch)) = message::answered(packet) {
            self.response(now, status, call, branch, out);
            return true;
        }
        if !self.declared {
            return false;
        }
        let Some(request) = message::received(packet) else {
            return false;
        };
        let transaction = message::transaction(packet);
        if let Some((_, known)) = self.answers.iter().find(|(t, _)| *t == transaction) {
            let _ = io.answer(known);
            return true;
        }
        let mut tag = [0; 8];
        if !io.random(&mut tag) {
            return true;
        }
        let tag = a22x_ims_core::body::hex(&tag);
        let rp = request.rp.as_deref().and_then(|b| rp::parse(b).ok());
        let rp = rp.filter(|m| m.from_network);
        let full = self.reports.len() >= WAITING;
        let (code, reason) = match &rp {
            None => (400, "Bad Request"),
            // Refused before anything was taken: the network keeps it.
            Some(m) if m.kind == Kind::Data && full => (480, "Temporarily Unavailable"),
            // Without a sender there is nobody to report to.
            Some(m) if m.kind == Kind::Data && request.gateway.is_none() => (400, "Bad Request"),
            Some(_) => (200, "OK"),
        };
        let Some(answer) = message::answer(packet, code, reason, &tag) else {
            return true;
        };
        // Not answered means not taken. The network sends the request again.
        if io.answer(&answer) == Outcome::NotWritten {
            return true;
        }
        if self.answers.len() == ANSWERS {
            self.answers.pop_front();
        }
        self.answers.push_back((transaction, answer));
        let (Some(rp), 200) = (rp, code) else {
            return true;
        };
        match rp.kind {
            Kind::Data => self.arrived(now, &request, &rp, out),
            Kind::Ack | Kind::Error => {
                let ours = self.part.as_ref().is_some_and(|p| {
                    p.reference == rp.reference
                        && request.reply_to.is_none_or(|id| id == p.client.call_id)
                });
                if ours {
                    let fact = match rp.kind {
                        Kind::Ack => Fact::RpAck,
                        _ => Fact::RpError,
                    };
                    self.fact(fact, out);
                }
            }
        }
        true
    }

    fn arrived(
        &mut self,
        now: u64,
        request: &message::Received<'_>,
        rp: &rp::Message,
        out: &mut Vec<Event>,
    ) {
        let (Ok(frame), Some(gateway)) = (rp::inbox_frame(rp), request.gateway) else {
            return;
        };
        // The network asks again for the same one: the owner looks whether it
        // is there already. The report belongs to the newest request.
        self.token += 1;
        self.reports.push_back(Report {
            token: self.token,
            reference: rp.reference,
            gateway: gateway.into(),
            call_id: request.call_id.into(),
            until: now + DELIVERY,
            stored: None,
            client: None,
        });
        out.push(Event::Arrived {
            token: self.token,
            frame,
        });
    }

    fn response(&mut self, now: u64, status: u16, call: &str, branch: &str, out: &mut Vec<Event>) {
        let own = |c: &Client| c.owns(call, branch);
        if let Some(part) = self.part.as_mut().filter(|p| own(&p.client)) {
            if part.state.state() != State::Sent {
                return;
            }
            if status < 200 {
                // RFC 3261 17.1.2.2: a provisional answer slows it down.
                part.client.again = part.client.again.map(|_| (now + T2, T2));
            } else {
                part.until = now + REPORT;
            }
            self.fact(Fact::Response(status), out);
            return;
        }
        if status >= 200 {
            // Whatever it says about our report, there is nothing to repeat.
            self.reports.retain(|r| !r.client.as_ref().is_some_and(own));
        }
    }
}
