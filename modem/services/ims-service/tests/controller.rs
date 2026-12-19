//! Deterministic long-duration companion to the real process tests.
//! No changes to the production clock or executable.
use a22x_ims_service::dispatch::adapters::worker::{
    marker::{Bound, Store},
    registration::{Action, Grant, Kind, Lease, Loss, ResultOf},
    service::{idle_request, Idle, Intent, Service, Voice},
    session::{Network, Session},
    wire::Commands,
    Binding, Clock, Slot, SECOND,
};
use std::io;

struct Memory {
    fail_clear: bool,
}
impl Store for Memory {
    fn load(&self, _: Slot, _: u64) -> io::Result<Bound> {
        Ok(Bound::Clear)
    }
    fn write(&mut self, _: Slot, _: u64, bound: Bound) -> io::Result<()> {
        if self.fail_clear && bound == Bound::Clear {
            Err(io::Error::other("synthetic"))
        } else {
            Ok(())
        }
    }
}
fn network(name: &str) -> Network {
    let last = if name == "b" { 4 } else { 3 };
    let local = if name == "c" { 5 } else { 1 };
    let addr = |n| format!("2001:db8::{n}").parse().unwrap();
    let session = if name == "m" {
        None
    } else {
        Session::new(addr(local), addr(2), Some(addr(last)))
    };
    Network {
        lte: name != "f",
        session,
    }
}
fn bound(b: Bound) -> String {
    match b {
        Bound::Clear => "0".into(),
        Bound::Unknown => "?".into(),
        Bound::Until(t) => (t / SECOND).to_string(),
    }
}
struct Trial<'a> {
    owner: Binding,
    now: Clock,
    mode: &'a str,
    core: Service<Memory>,
    out: Vec<Intent>,
    trace: Vec<String>,
}
impl<'a> Trial<'a> {
    fn new(slot: Slot, mode: &'a str, life: u32) -> Self {
        let now = Clock::default();
        let owner = Binding {
            slot,
            generation: 7,
        };
        let core = Service::new(
            owner,
            now,
            Memory {
                fail_clear: mode == "marker-error",
            },
        )
        .unwrap();
        let mut t = Self {
            owner,
            now,
            mode,
            core,
            out: Vec::new(),
            trace: Vec::new(),
        };
        t.sample(if mode == "no-fds" { "f" } else { "t" });
        if life > 0 {
            t.tick();
            t.grant(life);
            t.trace.clear();
        }
        t
    }
    fn sample(&mut self, name: &str) {
        self.core
            .sample(self.owner, self.now, network(name))
            .unwrap();
    }
    fn grant(&mut self, life: u32) {
        self.complete(ResultOf::Granted(Grant {
            lifetime: life,
            peer: "2001:db8::2".parse().unwrap(),
            sole_aor: true,
            subscribe: true,
        }));
        if self
            .core
            .registration()
            .pending()
            .is_some_and(|t| t.kind == Kind::Confirm)
        {
            self.complete(ResultOf::Confirmed);
        }
    }
    fn complete(&mut self, result: ResultOf) {
        let t = self.core.registration().pending().unwrap();
        self.core
            .complete(t, self.now, result, &mut self.out)
            .unwrap();
        self.collect();
    }
    fn mark(&mut self, text: &str) {
        self.trace.push(text.into());
    }
    fn collect(&mut self) {
        for event in std::mem::take(&mut self.out) {
            match event {
                Intent::Registration(Action::Unregistered { reason, .. }) => {
                    self.mark(reason.as_str())
                }
                Intent::Registration(Action::Close { .. }) => self.mark("close"),
                Intent::Registration(Action::Lease(Lease::Radio)) => self.mark("radio"),
                Intent::Registration(Action::Exchange { ticket, .. }) => match ticket.kind {
                    Kind::Initial => {
                        self.mark("initial");
                        if self.mode == "register-error" {
                            self.complete(ResultOf::Refused);
                        }
                    }
                    Kind::Refresh => self.mark("refresh"),
                    Kind::Withdraw => {
                        self.mark("withdraw");
                        self.complete(if matches!(self.mode, "refused" | "deregister-error") {
                            ResultOf::Refused
                        } else {
                            ResultOf::Withdrawn
                        });
                    }
                    Kind::Confirm => unreachable!(),
                },
                Intent::Line(s) if s.ends_with("fallback not-registered") => self.mark("fallback"),
                Intent::Line(s) if s == "multi ready" => self.mark("multi"),
                Intent::Line(s) if s.ends_with(" lost -") => self.mark("lost"),
                Intent::Voice {
                    action: Voice::Dial { .. },
                    ..
                } => self.mark("call"),
                Intent::Ussi { voice, .. } => self.mark(if voice { "busy" } else { "ussi" }),
                _ => {}
            }
        }
    }
    fn tick(&mut self) {
        self.core.tick(self.owner, self.now, &mut self.out).unwrap();
        self.collect();
    }
    fn fail(&mut self) {
        if self.mode == "radio-error" {
            self.sample("f");
        }
        self.core.fail(self.owner, self.now, &mut self.out).unwrap();
        self.collect();
    }
    fn step(&mut self, s: &str) {
        let mut fields = s.split(':');
        let commands = fields.next().unwrap();
        let method = fields.next().unwrap();
        let source = fields.next().unwrap();
        let mut queue = Commands::default();
        for c in commands.chars() {
            let frame = match c {
                'd' => "call @7 555",
                'q' => "quit",
                'e' => "multi enable",
                'u' => "ussi start a 0000000000000001",
                'x' => "garbage",
                'w' => "busy",
                'a' => "answer",
                'h' => "hangup",
                '-' => continue,
                _ => unreachable!(),
            };
            queue.feed(format!("{frame}\n").as_bytes()).unwrap();
        }
        self.core
            .commands(self.owner, self.now, queue.take(), &mut self.out)
            .unwrap();
        if self.core.registration().stopping() {
            self.mark("quit");
            self.collect();
            return;
        }
        self.collect();
        if commands.contains('d') {
            match self.mode {
                "call-lost" => {
                    self.sample("f");
                    self.tick();
                }
                "call-error" => self.fail(),
                _ => {}
            }
            return;
        }
        self.tick();
        if source == "select-error" && self.core.registration().online() {
            self.fail();
            return;
        }
        if source == "wake" {
            self.tick();
        }
        if !matches!(source, "socket" | "coalesced" | "pending" | "other") {
            return;
        }
        let removed = self.core.registration().binding_loss().is_some();
        if !self.core.registration().online() && !removed {
            return;
        }
        if !self.core.reader_ready(self.owner, self.now).unwrap() {
            assert!(self.core.deadline_ns().unwrap() <= self.now.boot_ns + SECOND / 10);
            self.mark("wait");
            return;
        }
        match method {
            "read-error" => self.fail(),
            "read-lost" => {
                let epoch = self.core.registration().epoch();
                self.core
                    .incoming(self.owner, epoch, &mut self.out)
                    .unwrap();
                self.sample("f");
                self.tick();
            }
            "NONE" => {}
            _ => match idle_request(
                method.trim_end_matches("REG"),
                method == "NOTIFYREG",
                removed,
                false,
            ) {
                Idle::Incoming => self.mark("incoming"),
                Idle::Reply(code, ..) => self.mark(&code.to_string()),
                Idle::Ignore => {}
            },
        }
    }
    fn run(&mut self, ops: &str) -> String {
        for op in ops.split(',') {
            let (kind, arg) = op.split_at(1);
            match kind {
                "t" => {
                    let ns = arg.parse::<u64>().unwrap() * SECOND;
                    self.now = Clock {
                        boot_ns: ns,
                        mono_ns: ns,
                    };
                }
                "n" => self.sample(arg),
                "s" => self.step(arg),
                "l" => {
                    let loss = match arg {
                        "deactivated" => Loss::Deactivated,
                        "rejected" => Loss::Rejected,
                        "unregistered" => Loss::Unregistered,
                        _ => unreachable!(),
                    };
                    let epoch = self.core.registration().epoch();
                    self.core
                        .removed(self.owner, epoch, self.now, loss, true, &mut self.out)
                        .unwrap();
                    self.collect();
                }
                "u" => self.tick(),
                "e" => self.fail(),
                "d" => {
                    self.core.stop(self.owner, self.now, &mut self.out).unwrap();
                    self.collect();
                }
                "g" | "o" => self.grant(600),
                "r" => self.complete(ResultOf::Refused),
                _ => panic!("unsupported operation {op}"),
            }
        }
        let r = self.core.registration();
        format!(
            "{}/{},{},{},{},{},{}",
            self.trace.join(","),
            r.online() as u8,
            r.usable() as u8,
            r.stopped() as u8,
            r.binding_loss().map_or("-", |v| v.as_str()),
            bound(r.marker().prior()),
            bound(r.marker().current())
        )
    }
}

#[test]
#[ignore = "explicit offline A22X_SERVICE_ORACLE"]
fn compare_both_legacy_controllers() {
    let corpus = std::fs::read_to_string(std::env::var_os("A22X_SERVICE_ORACLE").unwrap()).unwrap();
    let mut counts = [[0; 3]; 2];
    let mut failures = 0;
    for line in corpus.lines() {
        let [slot, kind, life, mode, ops, expected]: [&str; 6] =
            line.split('|').collect::<Vec<_>>().try_into().unwrap();
        let index = match kind {
            "step" => 0,
            "lost" => 1,
            "upkeep" => 2,
            "process" => continue,
            _ => panic!(),
        };
        let slot = Slot::try_from(slot.parse::<u8>().unwrap()).unwrap();
        counts[slot as usize][index] += 1;
        let actual = Trial::new(slot, mode, life.parse().unwrap()).run(ops);
        if actual != expected {
            failures += 1;
            if failures <= 25 {
                eprintln!("{line} -> {actual}");
            }
        }
    }
    assert_eq!(counts, [[330, 75, 492]; 2]);
    assert_eq!(failures, 0);
    println!("SIM1 and SIM2 Python step/lost/upkeep {counts:?}");
}
