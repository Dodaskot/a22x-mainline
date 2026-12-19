use super::*;
use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;
type Events = Rc<RefCell<Vec<String>>>;

pub(super) fn path_name(source: ReadSource) -> &'static str {
    match source {
        ReadSource::Initial => "initial",
        ReadSource::Standalone => "standalone",
        ReadSource::Dialog { .. } => "dialog",
    }
}

fn ledger(
    count: usize,
    records: impl IntoIterator<Item = (bool, String)>,
    mut find: impl FnMut(bool, &str) -> Option<(usize, Route)>,
) -> Vec<String> {
    let mut items = BTreeMap::new();
    for (out, text) in records {
        if let Some((index, route)) = find(out, &text) {
            let (cid, seq, via) = sip::transaction_key(&text);
            items.insert(
                index,
                format!("item {} {} {cid}|{seq}|{via}", u8::from(out), route.path),
            );
        }
    }
    assert_eq!(items.len(), count);
    assert!(items.keys().copied().eq(0..count));
    std::iter::once(format!("records {count}"))
        .chain(items.into_values())
        .collect()
}

pub(super) fn remember(owner: Binding, a: &[String]) -> Vec<String> {
    let mut records = vec![];
    let mut routes = sip::Routes::new(owner, 2);
    for value in a {
        let n = number(value);
        let text = INVITE
            .replace("INVITE", "OPTIONS")
            .replace("Call-ID: call", &format!("Call-ID: {}", n / 2));
        if n.is_multiple_of(2) {
            routes.outbound(owner, 0, &text).unwrap();
        } else {
            assert!(routes.inbound(owner, 0, Route::datagram(2), &text).unwrap());
        }
        records.push((n.is_multiple_of(2), text));
    }
    ledger(routes.count(), records, |out, text| {
        routes.position_for(owner, out, text).unwrap()
    })
}

fn sim(owner: Binding, shape: &str) -> Sim {
    let mut s = Sim::new(owner);
    s.grant(240);
    s.confirm();
    s.now = SECOND;
    if matches!(shape, "overlap" | "exchange" | "tentative") {
        let mut c = s.reg.channel(owner, 1, session(), s.now).unwrap();
        assert_eq!(c.route(false, INVITE, None).unwrap().path, 2);
        assert!(c.packet(Route::datagram(2), INVITE).unwrap().is_some());
        let next = s.start(3, Kind::Refresh);
        let old = s.confirm_send(&next);
        let new = s.handoff(old.path, 3, 7, 5071);
        let _ = s.receive(new.path, &common::response(200, 4, 240));
        assert!(s.reg.poll_refresh(owner).unwrap().is_some());
    }
    if shape == "tentative" {
        let action = s.start(5, Kind::Refresh);
        let old = s.confirm_send(&action);
        let _ = s.handoff(old.path, 5, 8, 5061);
    }
    s
}

struct Source {
    now: u64,
    events: Events,
    buffered: u64,
    ready: Vec<u64>,
    records: VecDeque<(u64, i64, String)>,
    keys: Vec<(bool, String)>,
    direct: bool,
}
impl Source {
    fn new(now: u64) -> Self {
        Self {
            now,
            events: Events::default(),
            buffered: 0,
            ready: vec![],
            records: VecDeque::new(),
            keys: vec![],
            direct: false,
        }
    }
    fn trace(&self, text: String) {
        self.events.borrow_mut().push(text);
    }
    fn item(&mut self, path: u64, budget: u64, src: &str) -> Result<Option<Arrived>, Error> {
        let (delay, text) =
            if let Some(index) = self.records.iter().position(|(id, _, _)| *id == path) {
                let (_, delta, data) = self.records.remove(index).unwrap();
                (delta, data)
            } else {
                (-1, String::new())
            };
        let now = self.now;
        let elapsed = if delay < 0 { budget } else { delay as u64 * MS };
        assert!(elapsed <= budget);
        self.now += elapsed;
        let done = self.now;
        let message = if text.is_empty() { "-" } else { &text };
        self.trace(format!("read {src} {path} {now} {budget} {done} {message}"));
        if text == "!" {
            return Err(Error::Protocol);
        }
        if text.is_empty() {
            return Ok(None);
        }
        self.keys.push((false, text.clone()));
        Ok(Some(Arrived::new(text, None)))
    }
    fn finish(&self, channel: Option<&a22x_ims_registration::Channel<'_>>) -> Vec<String> {
        let mut events = self.events.borrow().clone();
        if let Some(c) = channel {
            events.extend(ledger(
                c.transaction_count(),
                self.keys.iter().cloned(),
                |out, text| c.position_for(out, text).unwrap(),
            ));
        } else {
            events.push("records 0".into());
        }
        events
    }
}

fn ids(group: &[u64]) -> String {
    group
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(",")
}
impl Reader for Source {
    type Id = u64;
    fn ids(&self, path: u64) -> &[u64] {
        self.trace(format!("ids {path}"));
        match path {
            2 => &[20, 21],
            7 => &[70, 71],
            8 => &[80, 81],
            _ => unreachable!(),
        }
    }
    fn buffered(&self, path: u64) -> bool {
        let yes = self.buffered == path;
        self.trace(format!("buffered {path} {}", u8::from(yes)));
        yes
    }
    fn ready(&mut self, group: &[u64], timeout_ns: u64) -> Result<Vec<u64>, Error> {
        self.trace(format!(
            "ready {} {timeout_ns} {}",
            ids(group),
            ids(&self.ready)
        ));
        Ok(self.ready.clone())
    }
    fn take(&mut self, path: u64, timeout_ns: u64) -> Result<Option<(Route, Arrived)>, Error> {
        let source = if self.direct { "standalone" } else { "dialog" };
        Ok(self
            .item(path, timeout_ns, source)?
            .map(|p| (Route::datagram(path), p)))
    }
}

fn read_turn(
    source: &mut Source,
    channel: &mut a22x_ims_registration::Channel<'_>,
    timeout: u64,
    exchange: Option<(u64, u64)>,
) -> Result<Option<Arrived>, Error> {
    let budget = read_timeout(
        source.now,
        timeout,
        exchange.map(|_| false),
        false,
        None,
        || {
            source.trace("wait".into());
            exchange.unwrap().0
        },
    );
    let events = source.events.clone();
    let result = channel.read_network_with(source, budget, |route, packet| {
        if let Some((_, consumed_path)) = exchange {
            let claimed = route.path == consumed_path;
            events.borrow_mut().push(format!(
                "consume {} {} {}",
                route.path,
                u8::from(claimed),
                packet.message
            ));
            Ok(claimed)
        } else {
            Ok(false)
        }
    })?;
    Ok(result.map(|packet| match packet {
        Incoming::Application(p) => p,
        Incoming::Registration { .. } => panic!("only unrelated public messages expected"),
    }))
}

pub(super) fn network(owner: Binding, a: &[String]) -> Vec<String> {
    let shape = &a[0];
    let mut s = sim(owner, shape);
    let mut reader = Source::new(number(&a[1]) * SECOND);
    reader.direct = shape == "direct";
    reader.buffered = number(&a[5]);
    reader.ready = a[7..].iter().map(|x| number(x)).collect();
    if matches!(shape.as_str(), "direct" | "single") {
        reader.records.push_back((2, 0, a[2].clone()));
    } else {
        reader
            .keys
            .extend([(true, INVITE.to_string()), (false, INVITE.to_string())]);
        reader.records.extend([
            (7, 0, a[2].clone()),
            (2, 0, a[3].clone()),
            (8, 0, a[4].clone()),
        ]);
    }
    s.reg
        .advance_with_release(owner, reader.now, |p| reader.trace(format!("release {p}")))
        .unwrap();
    let mut channel = s.reg.channel(owner, 1, session(), reader.now).unwrap();
    let exchange =
        matches!(shape.as_str(), "exchange" | "tentative").then_some((1500 * MS, number(&a[6])));
    let result = if reader.direct {
        reader.standalone(2, 2 * SECOND)
    } else {
        read_turn(&mut reader, &mut channel, 2 * SECOND, exchange)
    };
    reader.trace(match result {
        Ok(value) => format!(
            "return {}",
            value.map_or_else(|| "-".into(), |packet| packet.message)
        ),
        Err(Error::Protocol) => "io".into(),
        Err(e) => panic!("{e:?}"),
    });
    reader.trace(format!("now {}", reader.now));
    reader.finish((!reader.direct).then_some(&channel))
}

struct RequestFixture<'a> {
    source: Source,
    mode: &'a str,
    handler: bool,
    owner: Binding,
    sim: Sim,
}
impl RequestPort for RequestFixture<'_> {
    fn now_ns(&self) -> u64 {
        self.source.now
    }
    fn dialog(&self) -> bool {
        self.mode != "direct"
    }
    fn refreshing(&self) -> bool {
        self.mode == "refresh"
    }
    fn tick_refresh(&mut self) -> Result<(), Error> {
        self.source.trace(format!("tick {}", self.now_ns()));
        Ok(())
    }
    fn submit(&mut self, attempt: Attempt, projection: &str) -> Result<Outcome, Error> {
        assert_eq!(attempt.key.binding, self.owner);
        let dialog = self.dialog();
        let now = self.now_ns();
        let mut c = self.sim.reg.channel(self.owner, 1, session(), now)?;
        let chosen = outgoing(dialog.then_some(&mut c), false, projection, None)?;
        let path = match chosen {
            Target::Selected => 2,
            Target::Dialog(route) => route.path,
        };
        self.source.trace(format!("send {path} {now} {projection}"));
        self.source.keys.push((true, projection.to_string()));
        if self.mode == "send-fails" {
            Err(Error::Protocol)
        } else {
            Ok(Outcome::Confirmed)
        }
    }
    fn read(&mut self, plan: ReadStep) -> Result<Option<Arrived>, Error> {
        match plan.source {
            ReadSource::Dialog { tick_refresh } => {
                let mut c = self
                    .sim
                    .reg
                    .channel(self.owner, 1, session(), self.source.now)?;
                read_turn(
                    &mut self.source,
                    &mut c,
                    plan.timeout_ns,
                    tick_refresh.then_some((60 * SECOND, 0)),
                )
            }
            ReadSource::Standalone => self.source.item(2, plan.timeout_ns, path_name(plan.source)),
            ReadSource::Initial => unreachable!(),
        }
    }
    fn subscription(&mut self, packet: Arrived) -> Result<(), Error> {
        if self.handler {
            self.source.trace(format!("handler {}", packet.message));
        }
        Ok(())
    }
}
pub(super) fn request(owner: Binding, a: &[String]) -> Vec<String> {
    let mut io = RequestFixture {
        source: Source::new(2 * SECOND),
        mode: &a[0],
        handler: a[2] == "1",
        owner,
        sim: sim(owner, "single"),
    };
    let (steps, remainder) = a[3..].as_chunks::<2>();
    assert!(remainder.is_empty());
    for values in steps {
        io.source
            .records
            .push_back((2, values[0].parse().unwrap(), values[1].clone()));
    }
    let mut queue = Pending::default();
    let key = Key {
        binding: owner,
        serial: 1,
    };
    let mut req = Request::start(
        key,
        io.now_ns(),
        RequestKind::Ordinary {
            timeout_ns: 4 * SECOND,
        },
        &a[1],
    )
    .unwrap();
    let mut turns = 0;
    let result = loop {
        turns += 1;
        assert!(turns < 512);
        match req.turn(key, &mut io, &mut queue) {
            Ok(Turn::Pending | Turn::Displaced(_)) => continue,
            Ok(Turn::Final(packet)) => break format!("return {}", packet.message),
            Ok(Turn::TimedOut) => {
                break format!("timeout no answer to {}", a[1].split_once(' ').unwrap().0)
            }
            Err(Error::Protocol) => {
                let expected_unknown = io.mode == "send-fails";
                let next = req.turn(key, &mut io, &mut queue).unwrap();
                assert!(matches!(
                    (expected_unknown, next),
                    (true, Turn::Unknown) | (false, Turn::Rejected)
                ));
                break "io".into();
            }
            _ => panic!("unexpected delivery outcome"),
        }
    };
    io.source.trace(result);
    io.source.trace(format!("now {}", io.now_ns()));
    while let Some(p) = queue.pop() {
        io.source.trace(format!("pending {}", p.message));
    }
    let dialog = io.dialog();
    let c = io
        .sim
        .reg
        .channel(owner, 1, session(), io.source.now)
        .unwrap();
    io.source.finish(dialog.then_some(&c))
}
