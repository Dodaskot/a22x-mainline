use super::*;
use sip::client_flow::{Client, ClientPort, Failure, Notice};
use std::collections::VecDeque;

struct Driver<'a> {
    mode: &'a str,
    symbol: &'a str,
    expires: u32,
    owner: Binding,
    path: u64,
    now: u64,
    planned: VecDeque<Option<String>>,
    events: Vec<String>,
}

impl RequestPort for Driver<'_> {
    fn now_ns(&self) -> u64 {
        self.now
    }
    fn dialog(&self) -> bool {
        true
    }
    fn refreshing(&self) -> bool {
        false
    }
    fn tick_refresh(&mut self) -> Result<(), Error> {
        unreachable!()
    }
    fn subscription(&mut self, _: Arrived) -> Result<(), Error> {
        unreachable!()
    }
    fn submit(&mut self, a: Attempt, text: &str) -> Result<Outcome, Error> {
        assert_eq!(a.key.binding, self.owner);
        self.events
            .push(format!("send {} {} {text}", self.path, self.now));
        Ok(Outcome::Confirmed)
    }
    fn read(&mut self, plan: ReadStep) -> Result<Option<Arrived>, Error> {
        let path = self.path;
        let start = self.now;
        let src = reader::path_name(plan.source);
        let budget = plan.timeout_ns;
        if plan.source == ReadSource::Initial {
            self.events.push(format!("timeout {path} {budget}"));
        }
        let data = if let Some(row) = self.planned.pop_front() {
            self.now += 250 * MS;
            row
        } else {
            self.now += budget;
            None
        };
        let msg = data.as_deref().unwrap_or("-");
        self.events.push(format!(
            "read {src} {path} {start} {budget} {} {msg}",
            self.now
        ));
        Ok(data.map(|text| Arrived::new(text, None)))
    }
}
impl Driver<'_> {
    fn exchange(&mut self, kind: RequestKind, text: &str) -> Result<Option<String>, Failure> {
        let key = Key {
            binding: self.owner,
            serial: self.now + 1,
        };
        let mut req = Request::start(key, self.now, kind, text).unwrap();
        let mut q = Pending::default();
        for _ in 0..64 {
            match req.turn(key, self, &mut q) {
                Ok(Turn::Pending) => continue,
                Ok(Turn::Final(packet)) => return Ok(Some(packet.message)),
                Ok(Turn::TimedOut) => return Ok(None),
                _ => return Err(Failure::Io),
            }
        }
        panic!("request failed to progress")
    }
    fn make(&self, path: Option<u64>) -> Client {
        Client {
            domain: DOMAIN.into(),
            contact: contact(),
            client_port: 5061,
            sequence: 0,
            path,
            selected: None,
            proxies: if self.mode == "empty" { 0 } else { 2 },
        }
    }
}
impl ClientPort for Driver<'_> {
    fn drain(&mut self) -> Result<(), Failure> {
        self.events.push("drain 1".into());
        if self.mode == "drain-fail" {
            Err(Failure::Owner)
        } else {
            Ok(())
        }
    }
    fn check_change(&mut self, _: &Client) -> Result<bool, Failure> {
        let changed = self.mode == "changed";
        if changed {
            self.events
                .push("observe registration equipment changed".into());
        }
        Ok(changed)
    }
    fn first(&mut self, owner: &mut Client, expires: u32) -> Result<String, Failure> {
        Ok(build(&mut owner.sequence, 5060, expires, 1))
    }
    fn open(&mut self, index: u8) -> Result<(), Failure> {
        self.events.push(format!("open {index}"));
        if self.mode == "open-fail" {
            Err(Failure::Io)
        } else {
            Ok(())
        }
    }
    fn bind(&mut self, index: u8) -> Result<(), Failure> {
        let lane = if self.owner == A { 1 } else { 2 };
        self.events.extend([
            format!("bind-slot {index} {lane}"),
            format!("bind {index} 5060"),
        ]);
        if self.mode == "bind-fail" {
            Err(Failure::Io)
        } else {
            Ok(())
        }
    }
    fn connect(&mut self, index: u8) -> Result<(), Failure> {
        self.events.push(format!("connect {index} 5060"));
        if index == 1 {
            match self.mode {
                "refused" => return Err(Failure::Refused),
                "timeout" => return Err(Failure::Timeout),
                "network" => return Err(Failure::NetworkUnreachable),
                "host" => return Err(Failure::HostUnreachable),
                "bad-io" | "fresh-io" => return Err(Failure::Io),
                _ => {}
            }
        }
        Ok(())
    }
    fn initial(&mut self, index: u8, text: &str) -> Result<Option<String>, Failure> {
        self.path = u64::from(index);
        let challenge = Some(response(401, 1, 60, None));
        self.planned = match (index, self.mode) {
            (_, "none") | (1, "silent") => VecDeque::new(),
            (1, "unmatched") => VecDeque::from([
                Some(response(401, 2, 60, None)),
                Some(response(100, 1, 60, None)),
                Some(response(200, 1, 60, Some("other"))),
            ]),
            (1, "late") => VecDeque::from([None, challenge]),
            _ => VecDeque::from([challenge]),
        };
        self.exchange(RequestKind::Initial, text)
    }
    fn close_proxy(&mut self, index: u8) {
        self.events.push(format!("close-proxy {index}"));
    }
    fn report(&mut self, notice: Notice) {
        self.events.push(match notice {
            Notice::Bindings { local, other } => {
                format!("registration bindings: local={local} other={other}")
            }
            Notice::Proxy { index, answered } => {
                let word = if answered {
                    "response"
                } else {
                    "no matching response"
                };
                format!("registration challenge exchange: {word} from proxy slot {index}")
            }
            Notice::FailedWithdrawal { fresh, reason } => {
                let scope = if fresh { "with fresh" } else { "over current" };
                let error = match reason {
                    Failure::Io => "OSError",
                    Failure::Binding => "ValueError",
                    _ => "RuntimeError",
                };
                format!("deregister {scope} association: {error}")
            }
        });
    }
    fn offer(
        &mut self,
        owner: &mut Client,
        candidate: &mut Client,
        expires: u32,
    ) -> Result<String, Failure> {
        self.events.push(format!("offer {expires}"));
        if self.mode == "offer-fail" {
            return Err(Failure::Owner);
        }
        candidate.client_port = 5071;
        Ok(build(&mut owner.sequence, 5062, expires, 3))
    }
    fn request(&mut self, owner: &Client, text: &str, timeout_ns: u64) -> Result<String, Failure> {
        self.path = owner.path.unwrap();
        let code = if self.mode == "reject"
            || (self.symbol == "Ims.deregister"
                && !matches!(self.mode, "ok" | "active" | "challenge-withdraw"))
        {
            403
        } else if matches!(
            self.mode,
            "move" | "owner-error" | "early-error" | "challenge-withdraw"
        ) {
            401
        } else {
            200
        };
        let duration = if self.mode == "active" {
            60
        } else {
            self.expires
        };
        if self.mode != "timeout" {
            self.planned
                .push_back(Some(response(code, 1, duration, None)));
        }
        self.exchange(RequestKind::Ordinary { timeout_ns }, text)?
            .ok_or(Failure::Timeout)
    }
    fn complete(
        &mut self,
        owner: &mut Client,
        answer: &str,
        expires: u32,
        withdrawal: Option<&str>,
    ) -> Result<String, Failure> {
        self.events.push(format!(
            "complete {expires} {} {answer}",
            withdrawal.unwrap_or("-")
        ));
        owner.sequence += 1;
        if self.mode == "early-error" {
            return Err(Failure::Owner);
        }
        owner.path = Some(8);
        if self.mode == "owner-error" {
            return Err(Failure::Owner);
        }
        Ok(response(200, owner.sequence, expires, None))
    }
    fn release(&mut self, path: u64) {
        self.events.push(format!("release {path}"));
    }
    fn fresh(&mut self) -> Result<Client, Failure> {
        self.events.push("fresh".into());
        if self.mode == "fresh-error" {
            return Err(Failure::Owner);
        }
        let mut retry = self.make(None);
        if self.mode == "different-contact" {
            retry.contact = retry.contact.replace("5062", "5072");
        }
        if self.mode == "different-domain" {
            retry.domain = "other.invalid".into();
        }
        Ok(retry)
    }
    fn rotate(&mut self, owner: &mut Client) -> Result<(), Failure> {
        self.events.push("rotate".into());
        owner.client_port = 5071;
        Ok(())
    }
}

fn snapshot(label: &str, c: &Client) -> String {
    format!(
        "{label} {} {} {} {}",
        c.client_port,
        c.sequence,
        c.path.unwrap_or(0),
        c.selected.unwrap_or(0)
    )
}

pub(super) fn run(owner: Binding, symbol: &str, a: &[String]) -> Vec<String> {
    let mode = a[0].as_str();
    let expires = a[1].parse().unwrap();
    let mut io = Driver {
        owner,
        mode,
        symbol,
        expires,
        path: 2,
        now: 0,
        planned: VecDeque::new(),
        events: vec![],
    };
    let mut current = io.make((symbol != "Ims.register").then_some(2));
    if mode == "new-client" {
        current.client_port = 5071;
    }
    let mut retry = None;
    let result = match symbol {
        "Ims.register" => current.register(expires, &mut io),
        "Ims.refresh" => current.refresh(expires, &mut io),
        _ => Ok(
            flag(current.deregister_with(&mut io, |c| retry = Some(snapshot("retry", c)))).into(),
        ),
    };
    io.events.push(match result {
        Ok(text) => format!("return {text}"),
        Err(Failure::Status(code)) => format!("runtime re-REGISTER status {code}"),
        Err(Failure::Io) => "io".into(),
        Err(Failure::Binding) => "binding".into(),
        Err(Failure::Changed) => "runtime radio changed before registration".into(),
        Err(Failure::NoProxy) => "runtime no matching answer from the P-CSCF".into(),
        Err(Failure::Owner) => "runtime owner".into(),
        Err(Failure::Timeout) => "runtime no answer to REGISTER".into(),
        Err(e) => panic!("{e:?}"),
    });
    io.events.push(snapshot("current", &current));
    io.events.extend(retry);
    io.events.push(format!("now {}", io.now));
    io.events
}
