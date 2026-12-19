use super::*;
use sip::{Offer, Renewal, RenewalFailure as Failure, RenewalPort};

struct Port<'a> {
    now: u64,
    seq: u32,
    mode: &'a str,
    second: &'a str,
    events: Vec<String>,
}
impl<'a> RenewalPort<'a> for Port<'a> {
    fn now_ns(&self) -> u64 {
        self.now
    }
    fn submit(&mut self, path: u64, text: &str) -> Result<(), Failure> {
        self.events.push(format!("send {path} {} {text}", self.now));
        if (self.mode == "send-error" && self.now != 0)
            || (self.mode == "second-error" && path == 8)
        {
            return Err(Failure::Delivery);
        }
        if self.mode == "slow" {
            self.now += 250 * MS;
        }
        Ok(())
    }
    fn begin_handoff(&mut self, text: &str) -> Result<(), Failure> {
        self.events.push(format!("begin {text}"));
        if self.mode == "begin-error" {
            return Err(Failure::Owner);
        }
        Ok(())
    }
    fn poll_handoff(&mut self) -> Result<Option<Offer<'a>>, Failure> {
        let ready = self.mode != "pending" && (self.mode != "late" || self.now >= 150 * MS);
        self.events.push(format!("ready {}", u8::from(ready)));
        if self.mode == "owner-error" {
            return Err(Failure::Owner);
        }
        Ok(ready.then_some(Offer {
            path: 8,
            projection: self.second,
        }))
    }
    fn selected(&mut self, path: u64, text: &str) {
        self.seq = sip::header(text, "CSeq")
            .split_once(' ')
            .unwrap()
            .0
            .parse()
            .unwrap();
        self.events.push(format!("selected {path} {text}"));
    }
    fn bindings(&mut self, local: usize, other: usize) {
        self.events.push(format!(
            "registration bindings: local={local} other={other}"
        ));
    }
    fn accept(&mut self, path: u64, text: &str) -> Result<(), Failure> {
        self.events.push(format!("accept {path} {text}"));
        if self.mode == "reject-candidate" {
            Err(Failure::Owner)
        } else {
            let mut fields = sip::ServiceRoute {
                identity: "",
                routes: vec![],
            };
            let value = fields.accepted(
                text,
                "sip:local@ims.mnc001.mcc001.3gppnetwork.org",
                None,
                |_, _| unreachable!(),
            )?;
            self.events.push(format!("accepted {value}"));
            self.events.push(format!("identity {}", fields.identity));
            self.events
                .extend(fields.routes.iter().map(|r| format!("route {r}")));
            Ok(())
        }
    }
    fn adopt(&mut self, path: u64) {
        self.events.push(format!("adopt {path}"));
    }
    fn retire(&mut self, old: u64, end: u64) {
        self.events.push(format!("retire {old} {end}"));
        let mut routes = sip::Routes::new((), old);
        if matches!(self.mode, "held" | "expired") {
            routes.outbound((), 0, INVITE).unwrap();
        }
        let until = routes.adopt((), self.now, 8, end).unwrap();
        if until.is_none() {
            self.events.push(format!("release {old}"));
        }
        self.events.push(format!("retained {}", until.unwrap_or(0)));
    }
}

fn snapshot(exchange: &Renewal<'_, Binding>, io: &mut Port<'_>) {
    let result = exchange.result();
    let why = match result {
        Some(Err(Failure::Status(code))) => format!("re-REGISTER status {code}"),
        Some(Err(Failure::Delivery)) => "delivery".into(),
        Some(Err(Failure::Timeout)) => "no answer to REGISTER".into(),
        Some(Err(Failure::Owner)) => "owner".into(),
        Some(Err(Failure::Invalid(sip::Error::BindingMissing))) => "binding".into(),
        Some(Err(other)) => panic!("{other:?}"),
        _ => "-".to_string(),
    };
    io.events.push(format!(
        "state {} {} {} {} {} {} {why}",
        io.now,
        exchange.path(),
        exchange.attempts(),
        io.seq,
        u8::from(result.is_some()),
        exchange.wait_ns(io.now)
    ));
    io.events.push(format!(
        "result {}",
        result.and_then(Result::ok).unwrap_or("-")
    ));
}

pub(super) fn run(owner: Binding, a: &[String]) -> Vec<String> {
    let mut seq = 0;
    let first = build(&mut seq, 5062, 60, 3);
    let next = build(&mut seq, 5062, 60, 3);
    let mut port = Port {
        now: 0,
        seq: 1,
        mode: &a[0],
        second: &next,
        events: vec![],
    };
    let mut exchange = Renewal::start(
        owner,
        1,
        Offer {
            path: 2,
            projection: &first,
        },
        33 * SECOND,
        &mut port,
    )
    .unwrap();
    snapshot(&exchange, &mut port);
    let (steps, remainder) = a[1..].as_chunks::<3>();
    assert!(remainder.is_empty());
    for input in steps {
        if input[0] == "tick" {
            port.now = number(&input[1]);
            exchange.tick(owner, &mut port).unwrap();
            port.events.push("tick".into());
        } else {
            let path = number(&input[1]);
            let claimed = exchange.consume(owner, path, &input[2], &mut port).unwrap();
            port.events
                .push(format!("consume {path} {} {}", u8::from(claimed), input[2]));
        }
        snapshot(&exchange, &mut port);
    }
    port.events
}

#[test]
fn foreign_owner_cannot_poll_or_consume() {
    let mut seq = 0;
    let first = build(&mut seq, 5062, 60, 3);
    let mut port = Port {
        now: 0,
        seq: 1,
        mode: "ready",
        second: "",
        events: vec![],
    };
    let mut exchange = Renewal::start(
        A,
        1,
        Offer {
            path: 2,
            projection: &first,
        },
        33 * SECOND,
        &mut port,
    )
    .unwrap();
    assert_eq!(
        exchange.consume(B, 2, &response(200, 1, 60, None), &mut port),
        Err(sip::Error::Stale)
    );
    port.now = 5 * SECOND;
    assert_eq!(exchange.tick(B, &mut port), Err(sip::Error::Stale));
    assert_eq!(port.events.len(), 1);
    assert!(exchange.result().is_none());
}
