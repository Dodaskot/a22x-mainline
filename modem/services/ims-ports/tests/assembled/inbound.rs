//! Replay independent synthetic inputs through the real inbound state,
//! registration timestamps and SIP parser. No sockets or device handles.
use a22x_ims_ports::{
    inbound::{clock, Endpoint, Header, ImsInbound, Note, Path, Peer, Poll, Port, Reader, Scope},
    Binding, Error, Outcome, Slot,
};
use a22x_ims_registration::timing::{
    Arrival, ArrivalClock, Arrived, DeliveryTimes, Event, Relative, Sample,
};
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::net::Ipv6Addr;
use std::path::PathBuf;
use std::time::Duration;
const LOCAL: &str = "2001:db8::1";
const REMOTE: &str = "2001:db8::2";
const OTHER: &str = "2001:db8::3";

fn path() -> Path {
    Path::new(ENDPOINT, 4, LOCAL, REMOTE).unwrap()
}

fn segment(h: Header) -> Vec<u8> {
    let mut bytes = vec![0; h.available.max(20)];
    bytes[0..2].copy_from_slice(&h.endpoint.peer.to_be_bytes());
    bytes[2..4].copy_from_slice(&h.endpoint.local.to_be_bytes());
    bytes[12] = (h.header_bytes as u8 / 4) << 4;
    bytes[13] = h.flags;
    for (index, byte) in bytes[20..].iter_mut().enumerate() {
        *byte = index as u8;
    }
    bytes.truncate(h.available);
    bytes
}

const N: u64 = 1_000_000_000;
const ENDPOINT: Endpoint = Endpoint {
    peer: 1,
    local: 2,
    channel: 3,
};

fn hex(bytes: &[u8]) -> String {
    let mut result = String::new();
    for byte in bytes {
        write!(result, "{byte:02x}").unwrap();
    }
    result
}

fn decode(input: &str) -> Vec<u8> {
    (0..input.len())
        .step_by(2)
        .map(|n| u8::from_str_radix(&input[n..n + 2], 16).unwrap())
        .collect()
}

fn pair(stamp: Option<Arrival>) -> String {
    stamp.map_or("-".into(), |a| format!("{}:{}", a.received_ns, a.age_ns))
}

fn native(seconds: i64, ns: i64) -> Vec<u8> {
    [seconds.to_ne_bytes(), ns.to_ne_bytes()].concat()
}

fn project_sample(left: u64, wall: u64, right: u64) -> String {
    let Some(initial) = Sample::new(left, wall, right) else {
        return "-".into();
    };
    let stamp = native((wall / N) as i64, (wall % N) as i64);
    [0, -2_000_001, -2_000_000, 2_000_000, 2_000_001]
        .into_iter()
        .map(|extra| {
            let time = (wall + N + (right - left).div_ceil(2))
                .checked_add_signed(extra)
                .unwrap();
            let next = Sample::new(right + N, time, right + N);
            pair(ArrivalClock::new(initial).observe(next, &[&stamp], false))
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn observe_clock(clock: &mut ArrivalClock, args: &[&str]) -> String {
    let mode = args[0];
    let now = args[1].parse::<u64>().unwrap();
    let drift = args[2].parse::<u64>().unwrap();
    let left = if mode == "slow" { now - 1_000_001 } else { now };
    let sample = Sample::new(left, 100 * N + now + drift, now);
    let mut bytes = native(args[3].parse().unwrap(), args[4].parse().unwrap());
    if mode == "short" {
        bytes.pop();
    } else if mode == "long" {
        bytes.push(0);
    }
    let field = |socket_level, option| clock::Control {
        socket_level,
        option,
        data: &bytes,
    };
    let fields = match mode {
        "missing" => vec![],
        "duplicate" => vec![field(true, 64), field(true, 64)],
        "other" => vec![field(false, 64), field(true, 65)],
        "extra" => vec![field(true, 64), field(false, 64), field(true, 65)],
        _ => vec![field(true, 64)],
    };
    let stamp = clock::stamp(&fields);
    pair(clock.observe(sample, stamp.as_slice(), matches!(mode, "trunc" | "ctrunc")))
}

fn header(args: &[&str]) -> Header {
    Header {
        endpoint: Endpoint {
            channel: args[0].parse().unwrap(),
            peer: args[1].parse().unwrap(),
            local: args[2].parse().unwrap(),
        },
        header_bytes: 4 * args[3].parse::<usize>().unwrap(),
        available: args[4].parse().unwrap(),
        flags: args[5].parse().unwrap(),
    }
}

fn describe(observation: Relative) -> String {
    let name = match observation.event {
        Event::TcpOpen => "tcp-open",
        Event::TcpOther => "tcp-other",
        Event::UdpSubscribeOk => "udp-subscribe-ok",
        Event::UdpCancel => "udp-cancel",
        Event::UdpNotify => "udp-notify",
        Event::UdpInvite => "udp-invite",
    };
    format!("{name}-{}", observation.offset_ms)
}

fn delivery(
    observation: &mut (Endpoint, DeliveryTimes),
    op: &str,
    args: &[&str],
    effects: &mut Vec<String>,
) -> String {
    let mut now = N;
    let mut timing = None;
    let event = match op {
        "new" => {
            *observation = (
                Endpoint::new(
                    args[0].parse().unwrap(),
                    args[1].parse().unwrap(),
                    args[2].parse().unwrap(),
                ),
                DeliveryTimes::default(),
            );
            Some(Event::UdpInvite)
        }
        "tcp" => {
            let h = header(args);
            Event::tcp(observation.0.owns(h), h.header_bytes, h.available, h.flags)
        }
        "udp" => Event::udp(&String::from_utf8(decode(args[0])).unwrap()),
        "attach" => {
            let text = String::from_utf8(decode(args[0])).unwrap();
            let timing = (args[1] == "1").then_some(Arrival {
                received_ns: 5,
                age_ns: 1,
            });
            let arrived = Arrived::new(text, timing);
            return format!(
                "{}.{}",
                hex(arrived.message.as_bytes()),
                pair(arrived.timing)
            );
        }
        "emit" => {
            now = args[0].parse().unwrap();
            timing = args[1].parse().ok().map(|received_ns| Arrival {
                received_ns,
                age_ns: args[2].parse().unwrap(),
            });
            Some(Event::UdpInvite)
        }
        _ => panic!("unknown delivery operation"),
    };
    if let Some(record) = event.and_then(|e| observation.1.emit(now, e, timing)) {
        effects.push(describe(record));
    }
    "-".into()
}

struct Fixture {
    scope: Scope,
    now: u64,
    effects: Vec<String>,
    entry: String,
    frames: VecDeque<String>,
    forwarding: Outcome,
    chunk: Vec<u8>,
    read_state: String,
    candidate: String,
    send: Outcome,
}

impl Fixture {
    fn new(slot: Slot) -> Self {
        Self {
            scope: Scope {
                binding: Binding {
                    slot,
                    generation: 1,
                },
                path: 1,
            },
            now: 0,
            effects: vec![],
            entry: "ok".into(),
            frames: VecDeque::new(),
            forwarding: Outcome::Confirmed,
            chunk: vec![],
            read_state: String::new(),
            candidate: "ok".into(),
            send: Outcome::Confirmed,
        }
    }

    fn trace(&mut self, value: &str) {
        self.effects.push(value.into())
    }

    fn push(&mut self, frames: &str) {
        if frames != "-" {
            self.frames.extend(frames.split('/').map(str::to_string));
        }
    }
}

impl Port for Fixture {
    fn scope(&self) -> Scope {
        self.scope
    }
    fn now_ns(&self) -> u64 {
        self.now
    }
    fn note(&mut self, note: Note) -> Result<(), Error> {
        let label = match note {
            Note::Listening => "listener",
            Note::Closed => "closed",
            Note::Connected => "connected",
            Note::Unavailable => "unavailable",
            Note::IoError => "io-error",
            Note::FramingError => "framing-error",
            Note::LinkError => "link-error",
            Note::QueueFull => "queue-full",
            Note::TxError => "tx-error",
            Note::Received(method) => &format!("rx-{method}"),
            Note::Reply(code) => &format!("reply-{code}"),
        };
        self.trace(label);
        if self.entry == "no-note" {
            Err(Error::Rejected)
        } else {
            Ok(())
        }
    }
    fn begin(&mut self, local: Ipv6Addr, peer: Ipv6Addr, server: u16) -> bool {
        self.trace(&format!("begin-{local}-{peer}-{server}"));
        self.entry != "missing"
    }
    fn enqueue(&mut self, prefix: &[u8; 40], data: &[u8]) -> Poll<usize> {
        self.trace(&format!("put-{}{}", hex(prefix), hex(data)));
        match self.entry.as_str() {
            "full" => Poll::Blocked,
            "failed" => Poll::Failed,
            "short" => Poll::Ready(prefix.len() + data.len() - 1),
            _ => Poll::Ready(prefix.len() + data.len()),
        }
    }
    fn output(&mut self, limit: usize) -> Poll<Vec<u8>> {
        assert_eq!(limit, 65575);
        self.trace("out");
        let Some(frame) = self.frames.pop_front() else {
            return Poll::Blocked;
        };
        match frame.as_str() {
            "fail" => return Poll::Failed,
            "ended" => return Poll::Ready(Vec::new()),
            _ => {}
        }
        self.forwarding = match frame.as_str() {
            "refused" => Outcome::Rejected,
            "unknown" => Outcome::Unknown,
            _ => Outcome::Confirmed,
        };
        let mut bytes = vec![0u8; 60];
        if frame == "body" {
            bytes.extend_from_slice(b"ordinary-message")
        }
        bytes[0] = if frame == "version" { 0x40 } else { 0x60 };
        bytes[6] = if frame == "protocol" { 17 } else { 6 };
        let local = if frame == "local" { OTHER } else { LOCAL };
        let peer = if frame == "peer" { OTHER } else { REMOTE };
        bytes[8..24].copy_from_slice(&local.parse::<Ipv6Addr>().unwrap().octets());
        bytes[24..40].copy_from_slice(&peer.parse::<Ipv6Addr>().unwrap().octets());
        let declared = if frame == "declared" {
            21
        } else {
            bytes.len() as u16 - 40
        };
        bytes[4..6].copy_from_slice(&declared.to_be_bytes());
        bytes[41] = if frame == "source" { 9 } else { 2 };
        bytes[43] = if frame == "destination" { 9 } else { 1 };
        if frame == "short" {
            bytes.pop();
        }
        Poll::Ready(bytes)
    }
    fn forward(&mut self, channel: u64, data: &[u8]) -> Outcome {
        self.trace(&format!("forward-{channel}-{}", hex(data)));
        self.forwarding
    }
    fn read(&mut self, limit: usize) -> Poll<&[u8]> {
        self.trace(&format!("read-{limit}"));
        match self.read_state.as_str() {
            "blocked" => Poll::Blocked,
            "fail" => Poll::Failed,
            "eof" => Poll::Ready(&[]),
            _ => Poll::Ready(&self.chunk),
        }
    }
    fn accept(&mut self) -> Poll<Peer> {
        self.trace("accept");
        match self.candidate.as_str() {
            "blocked" => Poll::Blocked,
            "fail" => Poll::Failed,
            value => Poll::Ready(Peer {
                address: if value == "other" { OTHER } else { REMOTE }
                    .parse()
                    .unwrap(),
                port: if value == "port" { 6 } else { 1 },
            }),
        }
    }
    fn select(&mut self, accepted: bool) {
        self.trace(if accepted { "select" } else { "decline" })
    }
    fn reply(&mut self, epoch: u64, message: &str, timeout: Duration) -> Outcome {
        assert!(epoch > 0);
        self.trace(&format!(
            "reply-{}-{}",
            timeout.as_millis(),
            hex(message.as_bytes())
        ));
        self.send
    }
    fn release(&mut self, reader: Reader) {
        self.trace(match reader {
            Reader::Connection => "drop-connection",
            Reader::Link => "drop-link",
            Reader::Listener => "drop-listener",
        })
    }
}

fn response(method: &str, number: &str) -> String {
    format!("SIP/2.0 200 OK\r\nVia: SIP/2.0/TCP local;branch=b{number}\r\nFrom: x\r\nTo: y\r\nCall-ID: c{number}\r\nCSeq: {number} {method}\r\nContent-Length: 0\r\n\r\n")
}

fn stream(s: &mut ImsInbound<Arrival>, port: &mut Fixture, op: &str, args: &[&str]) -> String {
    let mut result = "-".to_owned();
    match op {
        "address" => match Path::new(ENDPOINT, 4, args[0], args[1]) {
            Ok(path) => {
                let (local, peer) = path.addresses();
                return format!("{}.{}", hex(&local.octets()), hex(&peer.octets()));
            }
            Err(Error::InvalidArgs) => return "error".into(),
            _ => panic!("unexpected address outcome"),
        },
        "new" => {
            *port = Fixture::new(port.scope.binding.slot);
            *s = ImsInbound::new(
                port.scope,
                Path::new(ENDPOINT, 4, args[0], args[1]).unwrap(),
            )
            .unwrap();
        }
        "receive" => {
            port.now = args[0].parse::<u64>().unwrap() * N;
            port.entry = args[1].into();
            let header = header(&args[3..]);
            let timing = args[2].parse().ok().map(|age_ns| Arrival {
                received_ns: port.now,
                age_ns,
            });
            let bytes = segment(header);
            let channel = header.endpoint.channel;
            result = u8::from(Header::parse(channel, &bytes).is_some_and(|h| ENDPOINT.matches(h)))
                .to_string();
            s.receive(port, channel, &bytes, timing).unwrap();
            port.entry = "ok".into();
        }
        "process" => {
            port.candidate = args[2].into();
            port.read_state = args[1].into();
            if !matches!(args[1], "-" | "eof" | "blocked" | "fail") {
                port.chunk = decode(args[1]);
            }
            port.push(args[3]);
            let ready = args[0]
                .chars()
                .map(|c| match c {
                    'o' => Reader::Link,
                    'l' => Reader::Listener,
                    'r' => Reader::Connection,
                    _ => panic!("reader"),
                })
                .collect::<Vec<_>>();
            s.process(port, s.epoch(), &ready).unwrap();
        }
        "take" => {
            let (channel, arrived) = s.take(port, Arrived::new).unwrap().unwrap();
            result = format!(
                "{channel}:{}:{}",
                hex(arrived.message.as_bytes()),
                pair(arrived.timing)
            );
        }
        "invalid-take" => {
            assert!(matches!(s.take(port, Arrived::new), Err(Error::Protocol)));
            assert!(port.effects.is_empty());
            result = "Protocol".into();
        }
        "invalid-answer" | "ambiguous-answer" => {
            let text = String::from_utf8(decode(args[0])).unwrap();
            assert_eq!(s.answer(port, &text), Err(Error::Protocol));
            assert!(port.effects.is_empty());
            result = "Protocol".into();
        }
        "key" => {
            let text = String::from_utf8(decode(args[0])).unwrap();
            result = u8::from(s.answer(port, &text).unwrap()).to_string()
        }
        "answer" => {
            port.send = if args[2] == "fail" {
                Outcome::Rejected
            } else {
                Outcome::Confirmed
            };
            port.push(args[3]);
            result = match s.answer(port, &response(args[0], args[1])) {
                Ok(value) => u8::from(value).to_string(),
                Err(Error::Stale | Error::Rejected) => "error".into(),
                _ => panic!("unexpected delivery outcome"),
            }
        }
        "close" => s.close(port).unwrap(),
        "disconnect" => s.disconnect(port).unwrap(),
        _ => panic!("unknown operation"),
    }
    let mut readers = s
        .readers()
        .iter()
        .map(|r| match r {
            Reader::Link => 'o',
            Reader::Listener => 'l',
            Reader::Connection => 'r',
        })
        .collect::<String>();
    if readers.is_empty() {
        readers.push('-')
    }
    let delay = s
        .next_open_ns()
        .map_or_else(|| "-".into(), |ns| (ns / N).to_string());
    format!("{result}|{readers}|{}|{}|{delay}", s.epoch(), s.pending())
}

fn reference(name: &str) -> String {
    if let Some(dir) = std::env::var_os("IMS_INBOUND_TRACES") {
        return std::fs::read_to_string(PathBuf::from(dir).join(format!("{name}.tsv"))).unwrap();
    }
    let root = std::env::var_os("IMS_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("../../../modem-userspace/root-usr/lib/a22x/lib"));
    let output = std::process::Command::new("python3")
        .args(["-I", "-B", "inbound_ref.py"])
        .arg(root.join(name).join("ims.py"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn run(name: &str, slot: Slot) {
    let mut port = Fixture::new(slot);
    let mut state = ImsInbound::<Arrival>::new(port.scope, path()).unwrap();
    let mut clock: Option<ArrivalClock> = None;
    let mut times = (ENDPOINT, DeliveryTimes::default());
    let expected = reference(name);
    let mut actual = String::new();
    let mut counts = [0usize; 3];
    let mut refusals = 0;
    for (index, line) in expected.lines().enumerate() {
        let row: Vec<_> = line.split('\t').collect();
        assert_eq!(row.len(), 5);
        let args: Vec<_> = row[2].split(',').collect();
        let value = match row[0] {
            "clock" => {
                counts[0] += 1;
                match row[1] {
                    "sample" => project_sample(
                        args[0].parse().unwrap(),
                        args[1].parse().unwrap(),
                        args[2].parse().unwrap(),
                    ),
                    "enable" => {
                        let mode = args[2];
                        clock = clock::enable(
                            args[0],
                            args[1],
                            mode != "wrong",
                            mode != "missing",
                            || Sample::new(0, 100 * N, if mode == "slow" { 2_000_000 } else { 0 }),
                            |option, space| {
                                port.trace(&format!("space-{space}"));
                                port.trace(&format!("activate-{option}"));
                                mode != "fail"
                            },
                        )
                        .map(ArrivalClock::new);
                        u8::from(clock.is_some()).to_string()
                    }
                    "observe" => observe_clock(clock.as_mut().unwrap(), &args),
                    _ => panic!("unknown clock operation"),
                }
            }
            "delivery" => {
                counts[1] += 1;
                delivery(&mut times, row[1], &args, &mut port.effects)
            }
            "stream" => {
                counts[2] += 1;
                stream(&mut state, &mut port, row[1], &args)
            }
            _ => panic!("unknown scenario"),
        };
        let effects = if port.effects.is_empty() {
            "-".into()
        } else {
            port.effects.join(",")
        };
        port.effects.clear();
        let rust = format!("{}\t{}\t{}\t{value}\t{effects}", row[0], row[1], row[2]);
        writeln!(actual, "{rust}").unwrap();
        let contract = match row[1] {
            "invalid-answer" => Some(("0", "-".to_owned())),
            "ambiguous-answer" => Some(("1", format!("reply-250-{},out,reply-200", row[2]))),
            "invalid-take" => Some(("accepted", "rx-OPTIONS".to_owned())),
            _ => None,
        };
        if let Some((python, actions)) = contract {
            assert_eq!(row[3], format!("{python}|olr|1|0|-"));
            assert_eq!(row[4], actions);
            assert_eq!(value, "Protocol|olr|1|0|-");
            assert_eq!(effects, "-");
            refusals += 1;
        } else {
            assert_eq!(rust, line, "{name} scenario {}", index + 1);
        }
    }
    assert_eq!(counts, [40, 68, 657]);
    assert_eq!(refusals, 7);
    if let Some(dir) = std::env::var_os("IMS_INBOUND_RESULTS") {
        std::fs::write(PathBuf::from(dir).join(format!("{name}.tsv")), actual).unwrap();
    }
    eprintln!("{name} matched 40 clock, 68 delivery and 650 stream cases, with 7 separately asserted invalid-key refusals");
}

#[test]
fn first_source() {
    run("a22x-volte", Slot::One)
}
#[test]
fn second_source() {
    run("a22x-volte2", Slot::Two)
}

#[test]
fn stale_and_uncertain_events_never_replay() {
    for slot in [Slot::One, Slot::Two] {
        let mut p = Fixture::new(slot);
        let mut s = ImsInbound::<Arrival>::new(p.scope, path()).unwrap();
        let scope = p.scope;
        let h = Header {
            endpoint: ENDPOINT,
            header_bytes: 20,
            available: 20,
            flags: 2,
        };
        p.scope.path += 1;
        assert_eq!(s.receive(&mut p, 3, &segment(h), None), Err(Error::Stale));
        p.scope = scope;
        p.scope.binding.generation += 1;
        assert_eq!(s.process(&mut p, 0, &[Reader::Link]), Err(Error::Stale));
        assert!(p.effects.is_empty());
        p.scope = scope;
        s.receive(&mut p, 3, &segment(h), None).unwrap();
        s.process(&mut p, 0, &[Reader::Listener]).unwrap();
        assert_eq!(s.process(&mut p, 0, &[Reader::Listener]), Err(Error::Stale));
        p.push("unknown/ok");
        assert_eq!(s.process(&mut p, 1, &[Reader::Link]), Err(Error::Aborted));
        assert!(s.uncertain());
        assert_eq!(p.frames.len(), 1);
        let count = p.effects.len();
        assert_eq!(s.receive(&mut p, 3, &segment(h), None), Err(Error::Aborted));
        assert_eq!(s.process(&mut p, 1, &[Reader::Link]), Err(Error::Aborted));
        assert_eq!(count, p.effects.len());
        assert_eq!(
            p.effects
                .iter()
                .filter(|e| e.starts_with("forward-"))
                .count(),
            1
        );
    }
}

#[test]
fn uncertain_reply_cannot_reach_a_replacement_connection() {
    for slot in [Slot::One, Slot::Two] {
        let mut p = Fixture::new(slot);
        let mut s = ImsInbound::<Arrival>::new(p.scope, path()).unwrap();
        let h = Header {
            endpoint: ENDPOINT,
            header_bytes: 20,
            available: 20,
            flags: 2,
        };
        s.receive(&mut p, 3, &segment(h), None).unwrap();
        s.process(&mut p, 0, &[Reader::Listener]).unwrap();
        let reply = response("OPTIONS", "1");
        p.chunk = reply
            .replacen("SIP/2.0 200 OK", "OPTIONS sip:item@invalid SIP/2.0", 1)
            .into_bytes();
        s.process(&mut p, 1, &[Reader::Connection]).unwrap();
        assert!(s.take(&mut p, Arrived::new).unwrap().is_some());
        p.send = Outcome::Unknown;
        assert_eq!(s.answer(&mut p, &reply), Err(Error::Aborted));
        assert!(s.uncertain());
        let count = p.effects.len();
        p.send = Outcome::Confirmed;
        assert_eq!(s.answer(&mut p, &reply), Err(Error::Aborted));
        assert_eq!(
            s.process(&mut p, 1, &[Reader::Listener]),
            Err(Error::Aborted)
        );
        assert_eq!(count, p.effects.len());
        s.close(&mut p).unwrap();
        assert_eq!(s.receive(&mut p, 3, &segment(h), None), Err(Error::Aborted));
    }
}
