//! Test-only ordered profile projections. Synthetic fixtures, no transport.
#[path = "../tests/common/mod.rs"]
#[allow(dead_code)]
mod common;
use a22x_profile_service::*;
use common::*;
use std::fmt::Write;

const INPUTS: Inputs<'static> = Inputs {
    data: File::Bytes(br#"{"data_profiles_v1":{"00101":["ipv4v6","Data.test"]}}"#),
    initial: File::Missing,
    mbpi: b"<r/>",
    android: b"<apns/>",
    override_exists: false,
};
fn hex(value: &[u8]) -> String {
    let mut out = String::new();
    for x in value {
        write!(out, "{x:02x}").unwrap()
    }
    out
}
struct Case {
    service: Service,
    sample: Snapshot,
    time: u64,
    log: Vec<String>,
}
impl Case {
    fn note(&mut self, s: &str) {
        self.log.push(s.to_string())
    }
    fn accept(&mut self, u: Update) {
        if let Some(t) = u.cancel {
            if matches!(t.effect(), Effect::ReadSettings { .. }) {
                self.note("cancel")
            }
        }
        if u.close_reader {
            self.note("close")
        }
        match u.home {
            HomeChange::Clear => self.note("clear"),
            HomeChange::Publish(h) => {
                assert_eq!(h.as_str(), "00101");
                self.note("publish")
            }
            _ => {}
        }
        if let Some(work) = u.work {
            if work != Work::Idle {
                self.note(&format!("{work:?}").to_lowercase())
            }
        }
        if let Some(t) = u.ticket {
            match t.effect() {
                Effect::Inspect => self.note("inspect"),
                Effect::ClaimLookup => self.note("claim.lookup"),
                Effect::Begin => self.note("begin"),
                Effect::Poll => self.note("poll"),
                Effect::Restore(p) => self.note(&format!("restore.{}", hex(&p.encode()))),
                Effect::ClaimPair(p) => self.note(&format!("claim.pair.{}", hex(&p.encode()))),
                Effect::ReadSettings { roaming } => self.note(if roaming {
                    "settings.roam"
                } else {
                    "settings.home"
                }),
                Effect::Build => self.note("build"),
                Effect::ClaimAttach => self.note("claim.attach"),
                Effect::Submit(_) => {}
            }
        }
    }
    fn observe(&mut self) {
        let u = self
            .service
            .observe(OWNER, clock(self.time), self.sample)
            .unwrap();
        self.accept(u)
    }
    fn complete(&mut self, result: Completion<'_>) {
        let t = self.service.pending().unwrap();
        let u = self
            .service
            .complete(t, clock(self.time), result, self.sample)
            .unwrap();
        self.accept(u)
    }
    fn delay(&mut self) {
        if let Some(t) = self.service.deadline_ns() {
            self.note(&format!("delay.{}", (t - self.time) / 1_000_000))
        }
    }
    fn reset(&mut self) {
        let u = self.service.interrupt(OWNER).unwrap();
        self.accept(u)
    }
    fn report(&self, group: &str, name: &str) {
        let home = usize::from(self.service.home().is_some());
        let waiting = usize::from(self.service.pending().is_some());
        let work = format!("{:?}", self.service.work()).to_lowercase();
        println!(
            "{group}\t{name}\t{}|{work}|{home}|{waiting}|none",
            self.log.join(",")
        )
    }
}
fn start(enabled: bool) -> Case {
    let mut service = Service::new(enabled);
    let _ = service.bind(OWNER).unwrap();
    Case {
        service,
        sample: snapshot(),
        time: NOW,
        log: Vec::new(),
    }
}
fn flow(path: &str, mode: &str) {
    let mut c = start(mode != "homeonly");
    let mut cut = reply();
    if path != "restore" {
        cut.head = 8;
        cut.receipts[1] = cut.receipts[0]
    }
    if path == "busy" {
        cut.receipts[1].serial = 1;
        cut.receipts[1].phase = 2
    }
    let lookup = if path == "restore" {
        Lookup::Existing(Pair {
            serial: 1,
            event: 9,
            source: SEC,
            control: 1,
        })
    } else {
        Lookup::Absent
    };
    c.observe();
    c.complete(Completion::Inspected { cut, lookup });
    if path == "busy" {
        c.delay();
        return c.report("flow", path);
    }
    if path != "restore" {
        c.complete(Completion::Claimed(Outcome::Confirmed));
        let t = c.service.pending().unwrap();
        assert!(matches!(
            c.service
                .authorize(t, clock(c.time), c.sample, Recheck::Begin(cut)),
            Ok(Permit::Begin)
        ));
        c.complete(Completion::Begun(Outcome::Confirmed));
        c.delay();
        c.time += 200_000_000;
        c.observe();
        if path == "wait" {
            c.complete(Completion::Waiting);
            c.delay();
            c.time += 80_000_000;
            c.observe()
        }
    }
    let h = Home::new("00101").unwrap();
    c.complete(Completion::Resolved {
        cut: reply(),
        home: h,
        inputs: INPUTS,
    });
    if path != "restore" {
        c.complete(Completion::Claimed(Outcome::Confirmed))
    }
    c.delay();
    c.time += SEC - 1;
    c.observe();
    assert!(c.service.pending().is_none());
    c.time += 1;
    if mode == "attached" {
        c.sample.evidence.legacy.attach_exists = Some(true)
    }
    if mode == "device" {
        c.sample.evidence.legacy.device_present = false
    }
    c.observe();
    match mode {
        "attached" | "device" | "homeonly" => {}
        "reset" => c.reset(),
        "cancel" => {
            let u = c.service.policy_changed(clock(c.time)).unwrap();
            c.accept(u);
            c.delay();
        }
        _ => {
            let read = c.service.pending().unwrap();
            let decision = decision(read, mode != "deny");
            c.complete(Completion::Settings(decision));
            if mode == "deny" {
                c.delay()
            } else {
                let inputs = if mode == "missing" {
                    Inputs {
                        initial: File::Invalid,
                        ..INPUTS
                    }
                } else {
                    INPUTS
                };
                c.complete(Completion::Build(inputs));
                if mode == "missing" {
                    c.delay()
                } else if mode == "claim_error" {
                    c.complete(Completion::Claimed(Outcome::Rejected))
                } else {
                    c.sample.evidence.legacy.attach_exists = Some(true);
                    c.complete(Completion::Claimed(Outcome::Confirmed));
                    let t = c.service.pending().unwrap();
                    let Permit::Submit(body) = c
                        .service
                        .authorize(t, clock(c.time), c.sample, Recheck::Submit(inputs))
                        .unwrap()
                    else {
                        panic!()
                    };
                    let text = format!("submit.{}", hex(body));
                    c.note(&text);
                    c.complete(Completion::Submitted(if mode == "submit" {
                        Outcome::Confirmed
                    } else {
                        Outcome::Unknown
                    }));
                }
            }
        }
    }
    c.report("flow", &format!("{path}.{mode}"))
}
fn fallback(mode: &str) {
    let mut c = start(true);
    c.observe();
    c.complete(Completion::Inspected {
        cut: reply(),
        lookup: Lookup::Unpaired,
    });
    c.log.clear();
    let request = c
        .service
        .begin_fallback(OWNER, clock(c.time), c.sample)
        .unwrap()
        .unwrap();
    c.note("request");
    c.time += if mode == "expired" { 10 * SEC + 1 } else { SEC };
    let answer = (mode != "empty").then_some(Home::new("00101").unwrap());
    let inputs = if mode == "missing" {
        Inputs {
            data: File::Invalid,
            ..INPUTS
        }
    } else {
        INPUTS
    };
    match c
        .service
        .complete_fallback(request, clock(c.time), c.sample, answer, inputs)
    {
        Ok(u) => {
            c.accept(u);
            c.delay()
        }
        Err(Error::Timeout) if mode == "expired" => {}
        Err(Error::Rejected) if mode == "missing" => {}
        _ => panic!(),
    }
    assert!(c
        .service
        .begin_fallback(OWNER, clock(c.time), c.sample)
        .unwrap()
        .is_none());
    c.report("fallback", mode)
}
fn main() {
    guards();
    for path in ["fresh", "wait", "restore"] {
        for mode in [
            "submit",
            "unknown",
            "missing",
            "deny",
            "reset",
            "cancel",
            "claim_error",
            "homeonly",
            "device",
            "attached",
        ] {
            flow(path, mode)
        }
    }
    flow("busy", "none");
    for mode in ["resolved", "empty", "missing", "expired"] {
        fallback(mode)
    }
}

fn guards() {
    let blocks = [
        "ok",
        "line",
        "flight",
        "awake",
        "query",
        "objects",
        "idle",
        "primary",
        "clock",
        "port",
        "generation",
        "reg1",
        "lost",
        "witness",
        "mms",
        "run",
        "flags",
        "override",
        "switch",
        "ims",
        "initial",
        "mode",
        "owner",
        "bus",
    ];
    for name in blocks {
        let mut s = snapshot();
        let e = &mut s.evidence;
        match name {
            "ok" => {}
            "line" => e.current_line = false,
            "flight" => e.no_flight = false,
            "awake" => e.awake = false,
            "query" => e.query_idle = false,
            "objects" => e.objects = false,
            "idle" => e.idle = false,
            "primary" => e.primary_query_done = false,
            "clock" => e.wake_offset_ns = Some(100_000_000),
            "port" => e.port_ready = false,
            "generation" => e.line_generation = Some(2),
            "reg1" => e.registration_count = Some(0),
            "lost" => e.lost = Some(1),
            "witness" => e.crosscheck = None,
            "mms" => e.mms_idle = false,
            "run" => e.legacy.d_run = Some(2 * SEC),
            "flags" => e.legacy.flags = Some(2),
            "override" => e.legacy.no_apn_override = false,
            "switch" => e.legacy.data_enabled = false,
            "ims" => e.legacy.ims_unregistered = false,
            "initial" => e.legacy.no_initial_pending = false,
            "mode" => e.legacy.allowed_modes = 0,
            "owner" | "bus" => e.same_bus_owned = false,
            _ => unreachable!(),
        }
        let guard = |legacy| s.guard(s.current.key(), clock(NOW), Registration::Packet, legacy);
        println!(
            "guard\t{name}\t{}|{}|{:?}",
            u8::from(guard(false) == Gate::Open),
            u8::from(guard(true) == Gate::Open),
            guard(false)
        )
    }
    for cs in [0, 1, 2, 6] {
        for ps in [0, 1, 2, 6] {
            for ca in [0, 1, 2, 3, 33, 255] {
                for pa in [0, 1, 2, 3, 33, 255] {
                    let mut c = start(true);
                    let row=format!("version=2 run_ns=1000000000 channel=195 boundary=1 card_event=3 cs_event=4 ps_event=5 epoch=1 events=5 status=READY cs={cs} ps={ps} cs_act={ca} ps_act={pa}\n");
                    c.sample.current = Observation::parse(row.as_bytes()).unwrap();
                    c.sample.evidence.crosscheck = Some(c.sample.current);
                    let mut states = Vec::new();
                    for t in [NOW, NOW + 20 * SEC - 1, NOW + 20 * SEC] {
                        c.time = t;
                        c.observe();
                        states.push(format!("{:?}", c.service.registration()))
                    }
                    let s = c.sample;
                    let guard = |legacy| {
                        s.guard(
                            s.current.key(),
                            clock(c.time),
                            c.service.registration(),
                            legacy,
                        ) == Gate::Open
                    };
                    println!(
                        "registration\t{cs}.{ps}.{ca}.{pa}\t{}|{}|{}",
                        states.join(","),
                        u8::from(guard(false)),
                        u8::from(guard(true))
                    );
                }
            }
        }
    }
    for phase in [3, 4] {
        for age in 0..10 {
            for bad in 0..5 {
                let mut cut = reply();
                cut.receipts[1].phase = phase;
                if phase == 4 {
                    cut.receipts[1].event = 0
                }
                cut.head += age;
                let mut pair = Pair {
                    serial: 1,
                    event: 9,
                    source: SEC,
                    control: 1,
                };
                match bad {
                    1 => pair.serial += 1,
                    2 => pair.event += 1,
                    3 => pair.source += 1,
                    4 => pair.control += 1,
                    _ => {}
                }
                println!(
                    "marker\t{phase}.{age}.{bad}\t{}",
                    if pair.matches(cut) {
                        "resolved"
                    } else {
                        "invalid"
                    }
                );
            }
        }
    }
}
