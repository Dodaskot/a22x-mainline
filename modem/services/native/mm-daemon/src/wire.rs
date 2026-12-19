//! The n084 endpoint. Stable cursors belong to this MM owner alone.
//! A lookup never consumes voice events in the same passive CALLS ring.
use crate::{
    nodes::{Node, Nodes},
    source::{Source, Witness},
    transport::{Attempt, Event, Output, SecFrame, VoiceCut},
};
use a22x_mm_core::events::{self, Kind, Row};
use a22x_n084_io::{clock, Binding, Command, Delivery, Error, Io, Slot};
use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

type Result<T> = std::result::Result<T, Error>;

#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "wire_access.rs"]
mod access;
#[cfg(all(test, not(feature = "guest")))]
#[path = "apn_control_tests.rs"]
mod apn_control_tests;
#[path = "ims_cp_receipt.rs"]
pub(crate) mod ims_cp_receipt;
#[cfg(test)]
#[path = "wire_initial_tests.rs"]
mod initial_tests;
#[cfg(test)]
#[path = "wire_passive_tests.rs"]
mod passive_tests;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "wire_pdn.rs"]
mod pdn;
#[path = "per_sim_card.rs"]
mod per_sim_card;
#[cfg(test)]
#[path = "wire_route_tests.rs"]
mod route_tests;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "wire_cp.rs"]
mod wire_cp;

struct Ring {
    input: Vec<u8>,
    rows: [Row; events::MAX_ROWS],
    count: usize,
}

impl Ring {
    fn read(nodes: &Nodes, node: Node) -> Result<Self> {
        Self::parse(
            nodes.read(node)?,
            if node == Node::Sec {
                Kind::Sec
            } else {
                Kind::Calls
            },
        )
    }

    // Only an already bound passive reader may wait for a complete snapshot.
    // Keep its cursor and all deadlines. Never use a partial row as a receipt
    // or a write boundary. A gap reported by since() is not an I/O failure.
    fn passive(data: Result<Vec<u8>>, kind: Kind, seen: u32) -> Result<Option<Self>> {
        let mut input = match data {
            Err(Error::InProgress | Error::Aborted) => return Ok(None),
            other => other?,
        };
        if input.len() > events::MAX_BYTES {
            return Err(Error::TooMany);
        }
        if input.last().is_some_and(|&b| b != b'\n') {
            // A short read can end before the previous cursor. Check any
            // complete prefix for corruption, but credit none of its rows.
            if let Some(end) = input.iter().rposition(|&b| b == b'\n') {
                input.truncate(end + 1);
                let prefix = Self::parse(input, kind)?;
                if prefix.head() >= seen {
                    prefix.since(seen)?;
                }
            }
            return Ok(None);
        }
        Self::parse(input, kind).map(Some)
    }

    fn parse(input: Vec<u8>, kind: Kind) -> Result<Self> {
        let mut rows = [Row::default(); events::MAX_ROWS];
        let count =
            events::select(&input, 0, kind, true, &mut rows).map_err(|_| Error::Protocol)?;
        // A trailing duplicate is the only permitted non-selected row.
        let mut start = 0;
        for row in &rows[..count] {
            if row.start as usize != start {
                return Err(Error::Protocol);
            }
            start += row.size as usize + 1;
        }
        if input[start..].iter().filter(|&&b| b == b'\n').count() > 1 {
            return Err(Error::Protocol);
        }
        Ok(Self { input, rows, count })
    }
    fn head(&self) -> u32 {
        self.rows[..self.count].last().map_or(0, |r| r.sequence)
    }
    fn since(&self, seen: u32) -> Result<&[Row]> {
        if self.head() < seen || self.head() == u32::MAX {
            return Err(Error::Stale);
        }
        let rows = &self.rows[..self.count];
        let new = &rows[rows.partition_point(|r| r.sequence <= seen)..];
        if new.first().is_some_and(|r| r.sequence != seen + 1)
            || new.windows(2).any(|p| p[1].sequence != p[0].sequence + 1)
        {
            return Err(Error::Aborted);
        }
        Ok(new)
    }
    fn fields(&self, row: &Row) -> impl Iterator<Item = &[u8]> {
        let start = row.start as usize;
        self.input[start..start + row.size as usize]
            .split(u8::is_ascii_whitespace)
            .filter(|s| !s.is_empty())
            .skip(2)
    }
}

fn decode(data: &[u8]) -> Result<Vec<u8>> {
    fn digit(b: u8) -> Result<u8> {
        match b {
            b'0'..=b'9' => Ok(b - b'0'),
            b'a'..=b'f' => Ok(b - b'a' + 10),
            b'A'..=b'F' => Ok(b - b'A' + 10),
            _ => Err(Error::Protocol),
        }
    }
    let (pairs, rest) = data.as_chunks::<2>();
    if !rest.is_empty() {
        return Err(Error::Protocol);
    }
    pairs
        .iter()
        .map(|p| Ok(digit(p[0])? * 16 + digit(p[1])?))
        .collect()
}

#[derive(Clone, Copy)]
struct Line {
    owner: Binding,
    witness: Witness,
    sec: u32,
}

// Traffic between opening the transport and binding its first owner has
// no recipient. Record that one cut separately from the write boundary.
// Some(0) is a real observation and must never be replaced on rebind.
#[derive(Default)]
struct InitialSec(Option<u32>);

impl InitialSec {
    fn bind(&mut self, head: u32, vacant: bool, idle: bool) {
        self.0.get_or_insert(if vacant && idle { head } else { 0 });
    }

    fn passive_floor(&self, consumed: u32, idle: bool) -> u32 {
        if idle {
            consumed.max(self.0.unwrap_or(0))
        } else {
            consumed
        }
    }
}

pub struct Wire {
    nodes: Nodes,
    run: u64,
    io: Io,
    lines: [Option<Line>; 2],
    calls: [u32; 2],
    sec: u32,
    initial_sec: InitialSec,
    sms: Option<(Binding, u64, u32)>,
    events: VecDeque<Event>,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    access: access::Access,
}

impl Wire {
    pub fn new(nodes: Nodes, run: u64, root: &Path, uid: u32) -> Result<Self> {
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(root.join("n084.lock"))
            .map_err(|_| Error::InProgress)?;
        let m = lock.metadata().map_err(|_| Error::Aborted)?;
        if !m.is_file()
            || m.uid() != uid
            || m.mode() & 0o7777 != 0o600
            || m.nlink() != 1
            || m.len() != 0
        {
            return Err(Error::Protocol);
        }
        let io = Io::new(lock, nodes.open(Node::Command)?)?;
        let sec = Ring::read(&nodes, Node::Sec)?.head();
        Ok(Self {
            io,
            nodes,
            run,
            lines: [None; 2],
            calls: [0; 2],
            sec,
            initial_sec: InitialSec::default(),
            sms: None,
            events: VecDeque::new(),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            access: Default::default(),
        })
    }
    fn idle_for_seed(&self) -> bool {
        self.io.uncertain().is_none() && self.sms.is_none() && self.events.is_empty()
    }
    pub fn bind(&mut self, owner: Binding, witness: Witness) -> Result<(u32, u32)> {
        let slot = owner.slot as usize;
        let calls = Ring::read(&self.nodes, Node::calls(owner.slot))?.head();
        let sec = Ring::read(&self.nodes, Node::Sec)?.head();
        if self.lines[slot].is_some() || sec < self.sec {
            return Err(Error::Stale);
        }
        self.io.bind(owner)?;
        let idle = self.idle_for_seed();
        self.initial_sec
            .bind(sec, self.lines.iter().all(Option::is_none), idle);
        self.calls[slot] = calls;
        self.lines[slot] = Some(Line {
            owner,
            witness,
            sec,
        });
        Ok((calls, sec))
    }
    pub fn interrupt(&mut self, owner: Binding) -> Result<()> {
        self.io.interrupt(owner)?;
        self.lines[owner.slot as usize] = None;
        self.events.retain(|e| e.owner != owner);
        #[cfg(all(feature = "service", not(feature = "guest")))]
        self.access.forget(owner);
        if self.sms.is_some_and(|(o, ..)| o == owner) {
            self.sms = None;
        }
        Ok(())
    }
    fn current(&self, owner: Binding) -> Result<Line> {
        self.lines[owner.slot as usize]
            .filter(|l| l.owner == owner)
            .ok_or(Error::Stale)
    }
    pub fn boundary(&self, owner: Binding, sec: bool) -> Result<u32> {
        self.current(owner)?;
        let (node, seen) = if sec {
            (Node::Sec, self.sec)
        } else {
            (Node::calls(owner.slot), self.calls[owner.slot as usize])
        };
        let ring = Ring::read(&self.nodes, node)?;
        ring.since(seen)?;
        Ok(ring.head())
    }
    fn verify(&self, owner: Binding, request: &Output<'_>) -> Result<()> {
        // Reconfirm the physical witness after fsync and before each write.
        // A fresh verifier has its own local serial. Only the private card
        // witness, run, registration, and the bound public epoch are relevant.
        let expected = self.current(owner)?.witness;
        let mut source = Source::new(
            self.nodes.clone(),
            (self.run / 1_000_000) as u32,
            Some(self.run),
        )
        .map_err(|_| Error::Protocol)?;
        let radio = per_sim_card::card_now(
            owner,
            expected,
            source.sample().map_err(|_| Error::Stale)?[owner.slot as usize],
        )?;
        if matches!(
            request,
            Output::Dial(_) | Output::Ussd(..) | Output::Lookup | Output::Submit { .. }
        ) && !radio.status.registered()
        {
            return Err(Error::WrongState);
        }
        if matches!(request, Output::Dial(_)) && !radio.circuit {
            return Err(Error::WrongState);
        }
        Ok(())
    }
    // A management request names the exact live call objects. Refuse a
    // pending change in either ring before approving any mutation.
    pub fn voice_cut(&self, owner: Binding) -> Result<VoiceCut> {
        let cut = VoiceCut {
            calls: self.boundary(owner, false)?,
            sec: self.boundary(owner, true)?,
        };
        if cut.calls != self.calls[owner.slot as usize]
            || cut.sec != self.sec
            || self.events.iter().any(|e| e.owner == owner)
        {
            return Err(Error::InProgress);
        }
        Ok(cut)
    }
    pub fn confirm_line(&self, owner: Binding) -> Result<()> {
        self.verify(owner, &Output::Inventory)
    }
    #[cfg(not(feature = "guest"))]
    fn read_template(&mut self, owner: Binding) -> Result<crate::transport::Template> {
        let mut fd = self.nodes.open(Node::Apn)?;
        let mut buf = [0; a22x_n084_io::APN_LIMIT];
        let result = self
            .io
            .read_apn(owner, &mut fd, &mut buf)
            .and_then(|n| crate::transport::Template::parse(owner, self.run, &buf[..n]));
        buf.fill(0);
        std::hint::black_box(&buf);
        self.nodes.confirm_apn(&fd)?;
        result
    }

    #[cfg(not(feature = "guest"))]
    pub(crate) fn apn_control(&mut self, owner: Binding) -> Result<crate::transport::Template> {
        if owner.slot != Slot::One || owner.generation == 0 {
            return Err(Error::Stale);
        }
        self.confirm_line(owner)?;
        let prior = self.read_template(owner)?;
        self.confirm_line(owner)?;
        let fresh = self.read_template(owner)?;
        self.confirm_line(owner)?;
        prior.confirm(fresh)
    }
    pub fn inbox(&self) -> Result<Vec<u8>> {
        self.nodes.read(Node::Inbox2)
    }

    // Inspection replies have their own bounded, correlated endpoint. A
    // successful local write must never enter the CALLS event queue.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn secondary(
        &mut self,
        owner: Binding,
        tag: u64,
        op: crate::transport::Secondary,
    ) -> Result<Delivery> {
        use crate::transport::Secondary;
        use a22x_profile_service::Observation;
        let (node, expected, issued, command) = match &op {
            Secondary::Inspect(r, current) if r.query.key == Some(current.key()) => (
                Node::SecondaryQuery,
                *current,
                r.query.issued_ns,
                Command::SecondaryQuery(&r.bytes),
            ),
            Secondary::Normal(grant, current)
                if grant.key == current.key()
                    && grant.generation == (self.run / 1_000_000) as u32 =>
            {
                (
                    Node::Command,
                    *current,
                    grant.observed_at_ns,
                    Command::Radio(a22x_n084_io::Power::On),
                )
            }
            _ => return Err(Error::Stale),
        };
        if owner.slot != Slot::Two
            || self.run != expected.key().run_ns
            || expected.sample().cs().is_some()
            || expected.sample().ps().is_some()
            || !self.events.is_empty()
            || self.sms.is_some()
        {
            return Err(Error::Stale);
        }
        self.settle_access()?;
        let fd = self.nodes.open(node)?;
        self.verify(owner, &Output::Inventory)?;
        let raw = self.nodes.read(Node::State)?;
        if !crate::profiles::secondary_port(&raw, self.run)
            || Observation::parse(&self.nodes.read(Node::Secondary)?)? != expected
        {
            return Err(Error::Stale);
        }
        let now = clock()?;
        if now.boot_ns < issued {
            return Err(Error::Stale);
        }
        self.io.submit_on(
            owner,
            tag,
            now.boot_ns,
            issued.checked_add(100_000_000).ok_or(Error::Timeout)?,
            fd,
            command,
        )
    }

    #[cfg(not(feature = "guest"))]
    pub(crate) fn release_home(&mut self) {
        self.io.release_home();
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn control(&mut self, request: crate::transport::Control<'_>) -> Result<Delivery> {
        use crate::transport::Control as Request;
        use a22x_n084_io::Control;
        let request = match request {
            Request::Pin(body) => Control::Pin(body.try_into().map_err(|_| Error::InvalidArgs)?),
            Request::Radio(slot, power) => Control::Radio(slot, power),
            Request::Networks(slot, networks) => Control::Networks(slot, networks),
            Request::SecondService(service) => Control::SecondService(service),
            Request::SecondIdentity => Control::SecondIdentity,
            Request::SecondAttach(body) => Control::SecondAttach(body),
            Request::Attach(body) => Control::Attach(body),
        };
        let file = self.nodes.open(Node::Command)?;
        self.io.control(file, request)
    }

    pub fn write(&mut self, a: Attempt, request: Output<'_>, deadline: u64) -> Result<Delivery> {
        #[cfg(all(feature = "service", not(feature = "guest")))]
        self.settle_access()?;
        self.verify(a.owner, &request)?;
        match request {
            #[cfg(not(feature = "guest"))]
            Output::HomeBegin(fd, bytes) => {
                self.nodes.confirm_home(&fd)?;
                return self.io.submit_on(
                    a.owner,
                    a.tag,
                    clock()?.boot_ns,
                    deadline,
                    fd,
                    Command::HomeBegin(bytes),
                );
            }
            #[cfg(not(feature = "guest"))]
            Output::InitialSubmit(fd, bytes) => {
                self.nodes.confirm_initial(&fd)?;
                return self.io.submit_on(
                    a.owner,
                    a.tag,
                    clock()?.boot_ns,
                    deadline,
                    fd,
                    Command::InitialSubmit(bytes),
                );
            }
            Output::Ack { sequence, row } => {
                let fd = self.nodes.open(Node::Ack)?;
                // A successful earlier ACK removes just its own row. Compare
                // the exact original bytes, tolerate new rows and physical
                // table reordering, and reject duplicate sequence numbers.
                let fresh = self.inbox()?;
                crate::incoming::recheck(&fresh, a.owner.slot, sequence, row)?;
                self.verify(a.owner, &request)?;
                return self
                    .io
                    .ack_inbox(a.owner, a.tag, clock()?.boot_ns, deadline, fd, sequence);
            }
            _ => {}
        }
        let route = Route::prepare(
            a,
            request,
            |owner| self.voice_cut(owner),
            |owner, sec| self.boundary(owner, sec),
        )?;
        route.issue(&mut self.sms, &mut self.events, |owner, tag, command| {
            let fd = self.nodes.open(Node::Command)?;
            let now = clock()?;
            let delivery = self
                .io
                .submit_on(owner, tag, now.boot_ns, deadline, fd, command)?;
            Ok((delivery, (now.monotonic_ns / 1_000_000) as u32))
        })
    }
}

// Keep the verified attempt, its one permitted command and the corresponding
// local receipt together. A route is consumed even if the transport is busy.
struct Route<'a> {
    attempt: Attempt,
    command: Command<'a>,
    receipt: Receipt,
}

enum Receipt {
    None,
    Sms(u32),
    Event,
}

impl<'a> Route<'a> {
    fn prepare(
        a: Attempt,
        request: Output<'a>,
        voice_cut: impl FnOnce(Binding) -> Result<VoiceCut>,
        boundary: impl FnOnce(Binding, bool) -> Result<u32>,
    ) -> Result<Self> {
        let (command, receipt) = match request {
            #[cfg(not(feature = "guest"))]
            Output::ModeGet => (Command::ModeGet, Receipt::None),
            #[cfg(not(feature = "guest"))]
            Output::ModeSet(networks) => (Command::ModeSet(networks), Receipt::None),
            Output::Pair(body, cut) => {
                if voice_cut(a.owner)? != cut {
                    return Err(Error::Stale);
                }
                (Command::VoiceManage(body), Receipt::Event)
            }
            Output::Dial(number) => (Command::VoiceStart { number }, Receipt::Event),
            Output::Answer(cut) => {
                if let Some(expected) = cut {
                    if voice_cut(a.owner)? != expected {
                        return Err(Error::Stale);
                    }
                }
                (Command::VoiceAnswer, Receipt::Event)
            }
            Output::Hangup(cut) => {
                if let Some(expected) = cut {
                    if voice_cut(a.owner)? != expected {
                        return Err(Error::Stale);
                    }
                }
                (Command::VoiceHangup, Receipt::Event)
            }
            Output::Inventory => (Command::VoiceList, Receipt::None),
            Output::Lookup => (Command::SmsLookup, Receipt::Sms(boundary(a.owner, false)?)),
            Output::Submit {
                centre,
                tpdu,
                number,
                total,
            } => (
                Command::SmsSubmit {
                    centre,
                    tpdu,
                    part: number,
                    total,
                },
                Receipt::Sms(boundary(a.owner, false)?),
            ),
            Output::Ussd(frame, cut) => {
                // A verdict arriving while the marker was being synced is
                // outside this transaction. Never widen the admission cut.
                if let Some(head) = cut {
                    if boundary(a.owner, true)? != head {
                        return Err(Error::Stale);
                    }
                }
                (Command::Ussd(frame), Receipt::Event)
            }
            Output::Tone(a22x_audio_core::Signal::CsStart { ascii }) => {
                (Command::ToneStart(ascii), Receipt::None)
            }
            Output::Tone(a22x_audio_core::Signal::CsStop) => (Command::ToneStop, Receipt::None),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            Output::Tone(a22x_audio_core::Signal::Ims { event }) => (
                Command::ImsTone(a22x_audio_core::Signal::ims_key(event)?),
                Receipt::None,
            ),
            #[cfg(not(all(feature = "service", not(feature = "guest"))))]
            Output::Tone(_) => return Err(Error::Unsupported),
            // Dedicated descriptors never go through the CALLS command path.
            #[cfg(not(feature = "guest"))]
            Output::HomeBegin(..) | Output::InitialSubmit(..) => return Err(Error::Unsupported),
            Output::Ack { .. } => return Err(Error::Unsupported),
        };
        Ok(Self {
            attempt: a,
            command,
            receipt,
        })
    }

    fn issue(
        self,
        sms: &mut Option<(Binding, u64, u32)>,
        events: &mut VecDeque<Event>,
        send: impl FnOnce(Binding, u64, Command<'a>) -> Result<(Delivery, u32)>,
    ) -> Result<Delivery> {
        let a = self.attempt;
        let (delivery, stamp_ms) = send(a.owner, a.tag, self.command)?;
        if delivery != Delivery::Written {
            return Ok(delivery);
        }
        match self.receipt {
            Receipt::Sms(floor) => *sms = Some((a.owner, a.tag, floor)),
            Receipt::Event => events.push_front(Event {
                sec: None,
                owner: a.owner,
                tag: a.tag,
                kind: 1,
                command: 0,
                sequence: 0,
                stamp_ms,
                data: Vec::new(),
            }),
            Receipt::None => (),
        }
        Ok(Delivery::Written)
    }
}

impl Wire {
    fn scan_sec(&mut self, batch: &mut VecDeque<Event>) -> Result<()> {
        let floor = self
            .initial_sec
            .passive_floor(self.sec, self.idle_for_seed());
        let Some(sec) = Ring::passive(self.nodes.read(Node::Sec), Kind::Sec, floor)? else {
            return Ok(());
        };
        for row in sec.since(floor)? {
            let mut fields = sec.fields(row);
            let slot = match fields.next() {
                Some(b"ipc0") => Slot::One,
                Some(b"ipc1") => Slot::Two,
                _ => continue,
            };
            let Some(line) = self.lines[slot as usize].filter(|line| row.sequence > line.sec)
            else {
                continue;
            };
            let (command, kind, frame, data) = match fields.next() {
                Some(b"0c08/3") => (
                    0x0c08,
                    3,
                    SecFrame::Indication,
                    decode(fields.next().unwrap_or_default())?,
                ),
                Some(b"8001/2") => ims_cp_receipt::response(&sec, row, line.owner)?,
                // Do not retain any payload for other SEC consumers.
                _ => (0, 0, SecFrame::Other, Vec::new()),
            };
            batch.push_back(Event {
                sec: Some(frame),
                owner: line.owner,
                tag: 0,
                command,
                kind,
                sequence: row.sequence,
                stamp_ms: row.millis,
                data,
            });
        }
        self.sec = sec.head();
        Ok(())
    }

    pub fn scan(&mut self) -> Result<()> {
        if !self.events.is_empty() {
            return Ok(());
        }
        let mut batch = VecDeque::new();
        self.scan_sec(&mut batch)?;
        for line in self.lines.into_iter().flatten() {
            let slot = line.owner.slot;
            let Some(ring) = Ring::passive(
                self.nodes.read(Node::calls(slot)),
                Kind::Calls,
                self.calls[slot as usize],
            )?
            else {
                continue;
            };
            for row in ring.since(self.calls[slot as usize])? {
                let bytes = decode(ring.fields(row).next().ok_or(Error::Protocol)?)?;
                let [a, b, kind, body @ ..] = bytes.as_slice() else {
                    return Err(Error::Protocol);
                };
                let command = u16::from_be_bytes([*a, *b]);
                let tag = if matches!(command, 0x040a | 0x0401)
                    || command == 0x8001 && body.first() == Some(&4)
                {
                    let Some((_, tag, _)) = self
                        .sms
                        .filter(|(o, _, floor)| *o == line.owner && row.sequence > *floor)
                    else {
                        continue;
                    };
                    tag
                } else if matches!(command, 0x0200..=0x02ff)
                    || command == 0x8001
                        && (body.first() == Some(&2) || body.starts_with(&[0x0c, 7, 3]))
                {
                    0
                } else {
                    continue;
                };
                batch.push_back(Event {
                    sec: None,
                    owner: line.owner,
                    tag,
                    kind: *kind,
                    command,
                    sequence: row.sequence,
                    stamp_ms: row.millis,
                    data: body.to_vec(),
                })
            }
            self.calls[slot as usize] = ring.head();
        }
        self.events = batch;
        Ok(())
    }
    pub fn queued_sec(&self) -> bool {
        self.events.iter().any(|e| e.sec.is_some())
    }
    pub fn pop(&mut self) -> Option<Event> {
        self.events.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn short_rollback_gap_and_broken_boundaries() {
        let parse = |data: &[u8]| Ring::parse(data.to_vec(), Kind::Calls);
        assert!(parse(b"6 10 020203").is_err());
        assert!(parse(b"broken\n6 10 020203\n").is_err());
        let ring = parse(b"6 10 020203\n6 10 020203\n").unwrap();
        assert_eq!(ring.since(5).unwrap().len(), 1);
        assert!(ring.since(4).is_err());
        assert!(ring.since(7).is_err());
        assert!(parse(b"6 10 020203\n8 11 020203\n")
            .unwrap()
            .since(5)
            .is_err());
        assert!(parse(b"").unwrap().since(1).is_err());
        assert_eq!(decode(b"0aCd").unwrap(), [10, 205]);
        assert!(decode(b"a").is_err());
    }
}
