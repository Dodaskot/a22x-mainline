//! Test-only line oracle. Accepts generated synthetic records on stdin.
use a22x_ims_worker::{
    marker::{Bound, Marker, Store},
    registration::refresh_delay_ns,
    service::{idle_request, Idle},
    session::{packet_lte, Session},
    wire::{outgoing, Command, Commands},
    Slot, SECOND,
};
use std::io::{self, BufRead};

#[derive(Default)]
struct Memory(Bound);
impl Store for Memory {
    fn load(&self, _: Slot, _: u64) -> io::Result<Bound> {
        Ok(self.0)
    }
    fn write(&mut self, _: Slot, _: u64, value: Bound) -> io::Result<()> {
        self.0 = value;
        Ok(())
    }
}
fn seconds(b: Bound) -> String {
    match b {
        Bound::Clear => "0".into(),
        Bound::Until(t) => (t / SECOND).to_string(),
        Bound::Unknown => "inf".into(),
    }
}
fn probe(line: &str) -> String {
    let mut parts = line.split('|');
    let mut next = || parts.next().unwrap();
    let slot = Slot::try_from(next().parse::<u8>().unwrap()).unwrap();
    match next() {
        "refresh" => refresh_delay_ns(next().parse().unwrap())
            .map_or_else(|_| "error".into(), |v| v.to_string()),
        "call" => {
            let mut input = Commands::default();
            input.feed(format!("call {}\n", next()).as_bytes()).unwrap();
            let Command::Call { id, number } = input.take().pop().unwrap() else {
                unreachable!()
            };
            format!("{number}|{}", outgoing(id, "fallback not-registered"))
        }
        "idle" => {
            let method = next();
            let subscription = next() == "1";
            match idle_request(method, subscription, false, false) {
                Idle::Incoming => "incoming".into(),
                Idle::Ignore => "ignore".into(),
                Idle::Reply(code, text, extra) => format!("{code}|{text}|{}", extra.trim_end()),
            }
        }
        "lte" => u8::from(packet_lte(slot, next())).to_string(),
        "session" => {
            let alias = next();
            let rows = next().replace(';', "\n");
            let Some(s) = Session::parse(slot, alias, &rows) else {
                return "-".into();
            };
            format!(
                "{}|{}|{}",
                s.local(),
                s.primary(),
                s.backup().map_or_else(|| "-".into(), |p| p.to_string())
            )
        }
        "same" => {
            let row = next();
            let old = Session::parse(slot, next(), row).unwrap();
            let current = Session::parse(slot, next(), row);
            let peer = next().parse().ok();
            u8::from(current.is_some_and(|s| old.same(s, peer))).to_string()
        }
        "marker" => {
            let prior = match next() {
                "0" => Bound::Clear,
                "inf" => Bound::Unknown,
                t => Bound::Until(t.parse::<u64>().unwrap() * SECOND),
            };
            let mut m = Marker::new(Memory(prior), slot, 0).unwrap();
            for op in parts {
                let (t, action) = op.split_once(':').unwrap();
                let now = t.parse::<u64>().unwrap() * SECOND;
                match action {
                    "b" => m.begin(now).unwrap(),
                    "f" => m.finish(now, false).unwrap(),
                    "r" => m.finish(now, true).unwrap(),
                    "e" => m.expire_prior(now).unwrap(),
                    life => m
                        .confirmed(now, now + life.parse::<u64>().unwrap() * SECOND)
                        .unwrap(),
                }
            }
            format!(
                "{}|{}|{}",
                seconds(m.prior()),
                seconds(m.current()),
                seconds(m.store().0)
            )
        }
        _ => unreachable!(),
    }
}
fn main() {
    for line in io::stdin().lock().lines() {
        println!("{}", probe(&line.unwrap()));
    }
}
