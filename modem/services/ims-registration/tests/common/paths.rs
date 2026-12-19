use super::*;
use a22x_ims_registration::{outgoing, pending_ready, Target};

const INVITE:&str="INVITE sip:b@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP host;branch=key\r\nCall-ID: call\r\nCSeq: 1 INVITE\r\nContent-Length: 0\r\n\r\n";
fn reply(text: &str) -> String {
    format!("SIP/2.0 200 Test\r\n{}", text.split_once("\r\n").unwrap().1)
}

fn sim(owner: Binding, shape: &str, server: Option<&str>) -> Sim {
    let mut s = Sim::new(owner);
    s.grant(240);
    s.confirm();
    s.now = SECOND;
    if matches!(shape, "overlap" | "tentative") {
        let mut channel = s.reg.channel(owner, 1, session(), s.now).unwrap();
        assert_eq!(channel.route(false, INVITE, None).unwrap().path, 2);
        if let Some(transport) = server {
            let text = INVITE.replace("/UDP", &format!("/{transport}"));
            let route = Route {
                path: 2,
                stream: (transport == "TCP").then_some(1),
            };
            assert!(channel.packet(route, &text).unwrap().is_some());
        }
        let output = s.start(3, Kind::Refresh);
        let offer = s.confirm_send(&output);
        let next = s.handoff(offer.path, 3, 7, 5071);
        let _ = s.receive(next.path, &response(200, 4, 240));
        assert_eq!(
            s.reg.poll_refresh(owner).unwrap().unwrap().result,
            RefreshEnd::Renewed
        );
    }
    if shape == "tentative" {
        let output = s.start(5, Kind::Refresh);
        let offer = s.confirm_send(&output);
        let _ = s.handoff(offer.path, 5, 8, 5061);
    }
    s
}

struct Source {
    calls: RefCell<Vec<String>>,
    buffered: u64,
    ready: Vec<u64>,
    records: Vec<(u64, String)>,
}
impl Source {
    fn new() -> Self {
        Self {
            calls: RefCell::new(vec![]),
            buffered: 0,
            ready: vec![],
            records: vec![],
        }
    }
    fn trace(&self, event: String) {
        self.calls.borrow_mut().push(event);
    }
}
impl Reader for Source {
    type Id = u64;
    fn ids(&self, path: u64) -> &[u64] {
        self.trace(format!("readers {path}"));
        match path {
            2 => &[20, 21],
            7 => &[70, 71],
            8 => &[80, 81],
            _ => unreachable!(),
        }
    }
    fn buffered(&self, path: u64) -> bool {
        self.trace(format!("buffered {path}"));
        self.buffered == path
    }
    fn ready(&mut self, ids: &[u64], timeout_ns: u64) -> Result<Vec<u64>, Error> {
        let id_text = ids.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
        self.trace(format!("select {id_text} {timeout_ns}"));
        Ok(self.ready.clone())
    }
    fn take(&mut self, path: u64, timeout_ns: u64) -> Result<Option<(Route, Arrived)>, Error> {
        self.trace(format!("read {path} {timeout_ns}"));
        Ok(self
            .records
            .iter()
            .find(|(id, text)| *id == path && !text.is_empty())
            .map(|(_, text)| (Route::datagram(path), arrived(text))))
    }
}

fn reader(owner: Binding, method: &str, a: &[String]) -> Vec<String> {
    let mut s = sim(owner, &a[0], Some("UDP"));
    let mut channel = s.reg.channel(owner, 1, session(), 2 * SECOND).unwrap();
    let mut reader = Source::new();
    match method {
        "Ims.read_sockets" => {
            let ids = channel.read_sockets(&reader);
            for id in ids {
                reader.trace(format!("id {id}"));
            }
        }
        "Ims.has_pending" => {
            reader.buffered = number(&a[1]);
            let mut queue = Pending::default();
            if a[2] == "1" {
                queue.push(arrived(INVITE)).unwrap();
            }
            let ready = match a[0].as_str() {
                "none" => pending_ready(&queue, Some(&channel), None::<&Source>),
                "standalone" | "queued" => pending_ready(&queue, None, Some(&reader)),
                _ => channel.has_pending(&queue, &reader),
            };
            reader.trace(format!("return {}", truth(ready)));
        }
        "Ims._read_network" if a[0] == "standalone" => {
            reader.records.push((2, a[1].clone()));
            let packet = reader.standalone(2, 2 * SECOND).unwrap();
            let text = packet.map_or_else(|| "-".to_owned(), |m| m.message);
            reader.trace(format!("return {text}"));
        }
        "Ims._read_network" => {
            let current = if a[0] == "one" { 2 } else { 7 };
            reader.records.push((current, a[1].clone()));
            reader.records.push((2, a[2].clone()));
            reader.buffered = if a[3] == "1" { 2 } else { 0 };
            reader.ready = a[4..].iter().map(|s| number(s)).collect();
            let received = channel.read_network(&mut reader, 2 * SECOND).unwrap();
            let text = match received {
                None => "-".into(),
                Some(Incoming::Application(m)) => m.message,
                Some(Incoming::Registration { .. }) => panic!("unmatched registration"),
            };
            reader.trace(format!("return {text}"));
        }
        _ => unreachable!(),
    }
    reader.calls.into_inner()
}

fn routes(owner: Binding, method: &str, a: &[String]) -> Vec<String> {
    let mut out = vec![];
    match method {
        "Ims._paths" => {
            let now = number(&a[0]) * SECOND;
            let shape = if a[1] == "1" && a[2] == "0" {
                "tentative"
            } else {
                "overlap"
            };
            let mut s = sim(owner, shape, None);
            s.reg
                .advance_with_release(owner, now, |path| out.push(format!("release {path}")))
                .unwrap();
            let mut channel = s.reg.channel(owner, 1, session(), now).unwrap();
            out.extend(channel.readers().map(|path| format!("path {path}")));
            let old = channel
                .packet(Route::datagram(2), &reply(INVITE))
                .unwrap()
                .is_some();
            out.push(format!("old {}", u8::from(old)));
        }
        "Ims.send" if a.len() == 2 => {
            let mut s = sim(owner, "one", None);
            let mut channel = s.reg.channel(owner, 1, session(), 2 * SECOND).unwrap();
            let dispatcher = a[0].starts_with("REGISTER ").then_some(&mut channel);
            assert_eq!(
                outgoing(dispatcher, false, &a[0], None),
                Ok(Target::Selected)
            );
            out.push(format!("send 2 {}", a[0]));
            out.push("return".into());
        }
        "Ims.send" => {
            let mut s = sim(owner, "overlap", None);
            let mut channel = s.reg.channel(owner, 1, session(), 2 * SECOND).unwrap();
            let Target::Dialog(route) = outgoing(Some(&mut channel), false, &a[0], None).unwrap()
            else {
                unreachable!()
            };
            let path = route.path;
            out.push(format!("send {path} {}", a[0]));
            let old = channel
                .packet(Route::datagram(2), &reply(&a[0]))
                .unwrap()
                .is_some();
            let remembered = if old { 2 } else { 7 };
            out.push(format!("remembered {remembered}"));
        }
        "Ims.answer" if a[0] == "standalone" => {
            assert_eq!(outgoing(None, true, &a[3], None), Ok(Target::Selected));
            out.push(format!("send 2 {}", a[3]));
            out.push("return".into());
        }
        "Ims.answer" => {
            let tcp = if a[0] == "none" { "UDP" } else { "TCP" };
            let mut s = sim(owner, "overlap", (a[1] == "1").then_some(tcp));
            let now = number(&a[2]) * SECOND;
            s.reg
                .advance_with_release(owner, now, |path| out.push(format!("release {path}")))
                .unwrap();
            let mut channel = s.reg.channel(owner, 1, session(), now).unwrap();
            let live = (a[0] == "live").then_some(Route {
                path: 2,
                stream: Some(1),
            });
            match outgoing(Some(&mut channel), true, &a[3], live) {
                Ok(Target::Selected) => unreachable!(),
                Ok(Target::Dialog(route)) => {
                    let medium = if route.stream.is_some() {
                        "stream"
                    } else {
                        "send"
                    };
                    out.push(format!("{medium} {} {}", route.path, a[3]));
                    out.push("return".into());
                }
                Err(Error::Stale) => out.push("expired-stream".into()),
                Err(other) => panic!("{other:?}"),
            }
        }
        "Ims.retire" => {
            let mut routes = sip::Routes::new(owner, 2);
            if a[0] == "1" {
                routes.outbound(owner, 0, INVITE).unwrap();
            }
            let until = routes
                .adopt(owner, SECOND, 7, number(&a[1]) * SECOND)
                .unwrap();
            if until.is_none() {
                out.push("release 2".into());
            }
            out.push(format!("retained-ns {}", until.unwrap_or(0)));
        }
        "Ims._remember" => {
            let mut routes = sip::Routes::new(owner, 2);
            for (i, text) in a[1..].iter().enumerate() {
                if i == 256 && a[0] == "1" {
                    routes.outbound(owner, 0, &a[1]).unwrap();
                }
                routes.outbound(owner, 0, text).unwrap();
            }
            routes.adopt(owner, SECOND, 7, 90 * SECOND).unwrap();
            let mut flags = String::new();
            for text in &a[1..] {
                let allowed = routes
                    .inbound(owner, SECOND, Route::datagram(2), &reply(text))
                    .unwrap();
                flags.push(if allowed { '1' } else { '0' });
            }
            out.push(format!("members {flags}"));
            out.push(format!("size {}", flags.matches('1').count()));
        }
        "Ims.read_timeout" => {
            let now = 10 * SECOND;
            let state = match a[0].as_str() {
                "none" => RefreshWait::Idle,
                "True" => RefreshWait::Completed,
                "False" => RefreshWait::Due(now + number(&a[1]) * SECOND),
                _ => unreachable!(),
            };
            let wake = a[2] == "1";
            let end = a[3..].iter().map(|s| number(s) * SECOND).min();
            let completed = (state != RefreshWait::Idle).then_some(state == RefreshWait::Completed);
            let ns =
                a22x_ims_registration::read_timeout(now, 25 * SECOND, completed, wake, end, || {
                    out.push("wait".into());
                    number(&a[1]) * SECOND
                });
            assert_eq!(ns, wait_ns(now, 25 * SECOND, state, wake, end));
            out.push(format!("wait-ns {ns}"));
        }
        _ => unreachable!(),
    }
    out
}

fn refresh(owner: Binding, method: &str, mode: &str) -> Vec<String> {
    let mut s = sim(
        owner,
        if method == "Ims.stop_refresh" && mode == "1" {
            "overlap"
        } else {
            "one"
        },
        None,
    );
    let mut out = vec![];
    match method {
        "Ims.start_refresh" => {
            let ticket = Ticket {
                owner,
                kind: Kind::Refresh,
                serial: 3,
            };
            let output = one(s.action(Action::Exchange {
                ticket,
                session: session(),
                requested: 7200,
                deadline_ns: s.now + 30 * SECOND,
            }));
            if mode == "duplicate" {
                assert!(s
                    .reg
                    .start_refresh(&output, s.now, leg(3), true)
                    .unwrap()
                    .is_some());
            }
            let started = s
                .reg
                .start_refresh_with(&output, s.now, leg(3), || {
                    out.push("ready? False".into());
                    mode != "blocked"
                })
                .unwrap()
                .is_some();
            out.push(format!("started {}", truth(started)));
            out.push(format!("pending {}", truth(s.reg.ticket().is_some())));
        }
        "Ims.poll_refresh" => {
            if mode != "absent" {
                let output = s.start(3, Kind::Refresh);
                let send = s.confirm_send(&output);
                if mode != "pending" {
                    let _ = s.receive(
                        send.path,
                        &response(if mode == "accepted" { 200 } else { 403 }, 3, 60),
                    );
                }
            }
            let result = match s.reg.poll_refresh(owner).unwrap().map(|v| v.result) {
                None => "none",
                Some(RefreshEnd::Renewed) => "accepted",
                Some(RefreshEnd::Refused) => "refused",
                _ => unreachable!(),
            };
            assert!(s.reg.poll_refresh(owner).unwrap().is_none());
            out.push(result.into());
            out.push(format!("pending {}", truth(s.reg.ticket().is_some())));
        }
        "Ims.cancel_refresh" => {
            let mut pending = Pending::default();
            pending.push(arrived(INVITE)).unwrap();
            if mode == "1" {
                let output = s.start(3, Kind::Refresh);
                let sub = s.confirm_send(&output);
                let cancel = one(s.action(Action::CancelExchange { ticket: sub.ticket }));
                s.reg.cancel(&cancel, s.now).unwrap();
                assert_eq!(
                    s.reg.poll_refresh(owner).unwrap().unwrap().result,
                    RefreshEnd::Cancelled
                );
            }
            out.push(format!("pending {}", truth(s.reg.ticket().is_some())));
            out.push(format!("queued {}", usize::from(pending.has_pending())));
        }
        "Ims.stop_refresh" => {
            let ids = s.reg.stop_refresh(owner, 1).unwrap();
            out.extend(ids.into_iter().map(|id| format!("release {id}")));
            let mut channel = s.reg.channel(owner, 1, session(), s.now).unwrap();
            out.push(format!("paths {}", channel.readers().count() - 1));
            let retained = mode == "1"
                && channel
                    .packet(Route::datagram(2), &reply(INVITE))
                    .unwrap()
                    .is_some();
            out.push(format!("records {}", usize::from(retained)));
        }
        _ => unreachable!(),
    }
    out
}

pub(super) fn run(owner: Binding, method: &str, a: &[String]) -> Vec<String> {
    match method {
        "Ims.read_sockets" | "Ims.has_pending" | "Ims._read_network" => reader(owner, method, a),
        "Ims.start_refresh" | "Ims.poll_refresh" | "Ims.cancel_refresh" | "Ims.stop_refresh" => {
            refresh(owner, method, &a[0])
        }
        _ => routes(owner, method, a),
    }
}

#[test]
fn tentative_reader_only_yields_the_matching_register_to_its_owner() {
    let mut s = sim(A, "tentative", None);
    let mut reader = Source::new();
    reader.buffered = 8;
    reader.records.push((8, INVITE.to_string()));
    assert!(s
        .reg
        .channel(A, 1, session(), 2 * SECOND)
        .unwrap()
        .read_network(&mut reader, SECOND)
        .unwrap()
        .is_none());
    reader.records[0].1 = response(200, 6, 60);
    let incoming = s
        .reg
        .channel(A, 1, session(), 2 * SECOND)
        .unwrap()
        .read_network(&mut reader, SECOND)
        .unwrap()
        .unwrap();
    let Incoming::Registration {
        ticket,
        source,
        packet,
    } = incoming
    else {
        panic!("expected registration")
    };
    assert_eq!(ticket.serial, 5);
    assert_eq!(source.id, 8);
    assert!(matches!(s.reg.state(),ExchangeState::Watching(t) if t==ticket));
    s.now = 2 * SECOND;
    let _ = s.receive(source, &packet.message);
    assert!(matches!(s.reg.state(), ExchangeState::Idle));
    assert_eq!(
        s.reg
            .profile(A, 1, session(), s.now)
            .unwrap()
            .registration
            .port,
        5061
    );
}
