//! Compile with rustc --edition 2021 on the host. This interpreter is never
//! linked into an MM crate or an ARM64 binary. No new Python program is used.
mod cases;
#[allow(dead_code)]
#[path = "../../../data-service/tests/sim2/cpython.rs"]
mod cp;

use cases::*;
use cp::{dict, flag, import, list, mock, none, ns, num, real, text, tuple, R};

fn n(t: u64) -> R {
    num(t.try_into().unwrap())
}
fn count(port: &R) -> usize {
    port.attr("call_count").string().parse().unwrap()
}
fn seq(port: &R, values: &[&R]) {
    port.set("side_effect", &list(values));
}
fn result(port: &R, v: &R) {
    port.set("return_value", v);
}
fn obj() -> R {
    import("builtins").invoke("object", &[])
}
fn exception(name: &str) -> R {
    import("builtins").attr(if name == "GLib" {
        "ArithmeticError"
    } else {
        name
    })
}

fn load(path: &str, shift: usize) -> R {
    let source = std::fs::read_to_string(path).unwrap();
    let ast = import("ast");
    let nodes = ast
        .invoke("parse", &[&text(&source), &text(path)])
        .attr("body");
    // All imported bodies are unchanged. No module-level code, class
    // initializers, drivers, configuration readers or actual services.
    let wanted = [
        (1229, "slot2_follows"),
        (1368, "witness"),
        (2385, "detach"),
        (2408, "port"),
        (2446, "emit"),
        (2459, "enable"),
        (2487, "flight_changed"),
        (2505, "follow"),
        (2526, "poll"),
        (2535, "advance"),
    ];
    let chosen = list(&[]);
    let select = |node: &R| {
        if node.attr("__class__").attr("__name__").string() != "FunctionDef" {
            return;
        }
        let line: usize = node.attr("lineno").string().parse().unwrap();
        if let Some((_, name)) = wanted.iter().find(|(old, _)| line == old + shift) {
            assert_eq!(node.attr("name").string(), *name);
            chosen.invoke("append", &[node]);
        }
    };
    for node in nodes.iter() {
        select(&node);
        if node.attr("__class__").attr("__name__").string() == "ClassDef"
            && matches!(
                node.attr("name").string().as_str(),
                "AutomaticSecond" | "LocalSlot2"
            )
        {
            for sub in node.attr("body").iter() {
                select(&sub);
            }
        }
    }
    assert_eq!(chosen.len(), wanted.len());
    let defs = ast.invoke("Module", &[&chosen, &list(&[])]);
    import("builtins").invoke("compile", &[&defs, &text(path), &text("exec")])
}

fn sample(run: u64, epoch: u64, cs: bool) -> R {
    let event = if cs { epoch + 1 } else { 0 };
    ns(&[
        ("run_ns", &n(run)),
        ("boundary", &n(epoch)),
        ("card_event", &n(epoch)),
        ("cs_event", &n(event)),
        ("ps_event", &n(0)),
        (
            "sample",
            &ns(&[
                ("epoch", &n(epoch)),
                ("events", &n(epoch.max(event))),
                ("status", &text("READY")),
                ("cs", &num(if cs { 2 } else { -1 })),
                ("ps", &num(-1)),
                ("cs_act", &num(if cs { 3 } else { -1 })),
                ("ps_act", &num(-1)),
            ]),
        ),
    ])
}

fn status(ready: bool, registered: bool) -> R {
    let state = dict(&[
        ("d17c_ready", &flag(ready)),
        ("d17q_reg1", &num(registered.into())),
    ]);
    for name in [
        "d17c_uncertain",
        "blocked",
        "stop",
        "finished",
        "error",
        "d17q_seq1",
        "d17q_bad1",
        "d17q_seq0",
        "d17q_bad0",
        "dpm_lost",
        "irq_rc",
        "sms_bad",
        "sms_seen",
        "sms_acked",
    ] {
        state.put(name, &num(0));
    }
    state
}

struct Model {
    a: R,
    g: R,
    line: R,
    bus: R,
    current: R,
    journal: R,
    state: R,
}

impl Model {
    fn new(code: &R) -> Self {
        let g = dict(&[]);
        let builtins = import("builtins");
        builtins.invoke("exec", &[code, &g]);
        let journal = mock(&none());
        let port = |name: &str, default: &R| {
            let m = mock(default);
            journal.invoke("attach_mock", &[&m, &text(name)]);
            m
        };
        let empty_class =
            |name: &str| builtins.invoke("type", &[&text(name), &tuple(&[]), &dict(&[])]);
        let class = empty_class("AutomaticCard");
        g.put("AutomaticCard", &class);
        g.put("LocalSlot2", &ns(&[("poll", &port("passive", &none()))]));
        g.put(
            "GLib",
            &ns(&[
                ("Error", &exception("GLib")),
                ("timeout_add", &port("timer", &n(1))),
            ]),
        );
        g.put("time", &ns(&[("sleep", &port("sleep", &none()))]));
        g.put("print", &port("report", &none()));
        // Opaque object markers and mocks only. Even an accidental access to
        // a real file path would be impossible via these globals.
        g.put("CALLS", &obj());
        g.put("RADIO_OFF", &obj());
        let metadata = ns(&[
            ("st_uid", &num(0)),
            ("st_gid", &num(0)),
            ("st_nlink", &num(1)),
            ("st_mode", &num(0o600)),
        ]);
        g.put(
            "os",
            &ns(&[
                ("path", &ns(&[("lexists", &port("marker", &flag(true)))])),
                ("O_WRONLY", &num(0)),
                ("O_CLOEXEC", &num(0)),
                ("O_NOFOLLOW", &num(0)),
                ("open", &port("enter", &obj())),
                ("fstat", &mock(&metadata)),
                ("write", &port("sink", &num(15))),
                ("close", &port("exit", &none())),
            ]),
        );
        g.put(
            "stat",
            &ns(&[
                ("S_ISREG", &mock(&flag(true))),
                ("S_IMODE", &mock(&num(0o600))),
            ]),
        );
        let current = sample(RUN, 1, false);
        let bus = obj();
        let state = status(true, false);
        let line = class.call(&[]);
        let probe = ns(&[
            ("generation_of", &port("generation", &num(1))),
            ("crosscheck", &port("read", &current)),
            ("witness", &g.at("witness")),
        ]);
        let a = ns(&[
            (
                "owner",
                &ns(&[
                    ("owns_bus_name", &flag(true)),
                    ("bus", &bus),
                    ("persim", &obj()),
                ]),
            ),
            ("probe", &probe),
            (
                "profile",
                &ns(&[
                    ("reset", &port("reset", &none())),
                    ("track", &port("track", &none())),
                    ("interrupt_registration", &port("interrupt", &none())),
                ]),
            ),
            ("line", &none()),
            ("last", &none()),
            ("flight", &none()),
            ("candidate", &none()),
            ("quiet", &none()),
            ("wake", &none()),
            ("fence", &none()),
            ("serial", &num(0)),
            ("flight_run", &none()),
            ("max_age", &n(AGE)),
            ("quiet_ns", &n(QUIET)),
            ("line_type", &port("create", &line)),
            ("status", &port("status", &state)),
            ("clock", &mock(&n(NOW))),
            ("elapsed", &mock(&n(NOW))),
            ("awake", &mock(&flag(true))),
            ("idle", &mock(&flag(true))),
            ("claim", &port("claim", &none())),
            ("emit", &g.at("emit")),
            ("port", &g.at("port")),
        ]);
        for name in [
            "poll",
            "advance",
            "enable",
            "detach",
            "flight_changed",
            "follow",
        ] {
            let bound = import("types").invoke("MethodType", &[&g.at(name), &a]);
            let measured = import("unittest.mock")
                .attr("Mock")
                .kw(&[("wraps", &bound)]);
            a.set(name, &measured);
        }
        let key = probe.invoke("witness", &[&current]);
        for (name, value) in [
            ("selection", key.clone()),
            ("ready_key", key),
            ("bus", bus.clone()),
            ("last", current.clone()),
            ("objects", flag(true)),
            ("witness", g.at("witness")),
            ("_sms2", ns(&[("close", &port("close", &none()))])),
        ] {
            line.set(name, &value);
        }
        for name in ["contact", "mode", "dormant"] {
            line.set(name, &none());
        }
        for name in [
            "closed",
            "interrupted",
            "spent",
            "attempted",
            "active_query",
        ] {
            line.set(name, &flag(false));
        }
        for name in ["withdraw", "receivers", "stop_receivers", "note", "poll"] {
            line.set(
                name,
                &port(if name == "poll" { "settings" } else { name }, &none()),
            );
        }
        Self {
            a,
            g,
            line,
            bus,
            current,
            journal,
            state,
        }
    }

    fn clock(&self, t: u64, drift: u64) {
        result(&self.a.attr("clock"), &n(t));
        result(&self.a.attr("elapsed"), &n(t + drift));
    }

    fn calls(&self) -> impl Iterator<Item = (String, R)> {
        let records = self.journal.attr("mock_calls");
        records
            .iter()
            .map(|call| (call.idx(0).string(), call.idx(1)))
            .collect::<Vec<_>>()
            .into_iter()
    }

    fn reset(&self) {
        self.journal.invoke("reset_mock", &[]);
    }

    fn started(&self) {
        for now in [START, START + QUIET - 1, START + QUIET] {
            self.clock(now, 0);
            self.a.invoke("poll", &[&self.bus, &self.state]);
            assert_eq!(self.a.attr("line").same(&self.line), now == START + QUIET);
        }
        assert!(self.line.attr("mt_spent").yes());
        assert_eq!(count(&self.a.attr("profile").attr("track")), 1);
        self.reset();
        self.clock(NOW, 0);
    }
    fn poll(&self, read: Producer, change: Change) -> Row {
        use Change::*;
        self.started();
        let a = &self.a;
        let l = &self.line;
        let probe = a.attr("probe");
        let p = probe.attr("crosscheck");
        let sleeper = self.g.at("time").attr("sleep");
        let owner = a.attr("owner");
        let current = sample(
            if change == StaleRun { RUN - 1 } else { RUN },
            if change == NewCard { 2 } else { 1 },
            change == CsOnly,
        );
        let at = NOW + if read.delayed() { DELAY } else { 0 };
        self.clock(at, if let Wake(delta) = change { delta } else { 0 });
        result(&p, &current);
        l.set("last", &current);
        let mut bus = self.bus.clone();
        let lose = |port: &R, key: &R| {
            let state = dict(&[]);
            state.invoke("__setitem__", &[key, &flag(true)]);
            owner.set("owns_bus_name", &state);
            // Remove the final entry while executing the specified port.
            // The originally truthy ownership object then becomes false.
            port.set("side_effect", &state.attr("pop"));
        };
        match change {
            NoBus => bus = none(),
            OtherBus => bus = obj(),
            LostName => owner.set("owns_bus_name", &flag(false)),
            MissingGeneration => result(&probe.attr("generation_of"), &none()),
            Asleep => result(&a.attr("awake"), &flag(false)),
            Flight => a.set("flight", &tuple(&[&flag(true), &n(1), &n(NOW)])),
            WrongLine => l.set("bus", &obj()),
            NoObjects => l.set("objects", &flag(false)),
            MissingLast => l.set("last", &none()),
            OldLast => l.set("last", &sample(RUN - 1, 1, false)),
            ChangedBinding => seq(&probe.attr("generation_of"), &[&n(1), &n(2)]),
            CallbackLostName => lose(&l.attr("poll"), &self.bus),
            CallbackFault(error) => l.attr("poll").set("side_effect", &exception(error)),
            WithdrawalFault => {
                l.attr("poll").set("side_effect", &exception("OSError"));
                l.attr("withdraw").set("side_effect", &exception("OSError"));
            }
            Busy(age) | BusyPort(age) => {
                if change == Busy(age) {
                    result(&a.attr("idle"), &flag(false));
                } else {
                    self.state.put("d17c_ready", &num(0));
                }
                l.set("dormant", &tuple(&[&current, &n(NOW - age)]));
            }
            _ => {}
        }
        let blocked = |err| exception("BlockingIOError").call(&[&num(err), &text("fixture")]);
        let again = blocked(11);
        match read {
            Producer::Stable => {}
            Producer::Missing => result(&p, &none()),
            Producer::Blocked => seq(&p, &[&again, &current]),
            Producer::BlockedTwice => seq(&p, &[&again, &blocked(11)]),
            Producer::BlockedThenMissing => seq(&p, &[&again, &none()]),
            Producer::BlockedThenError => seq(&p, &[&again, &exception("OSError")]),
            Producer::LoseDuringWait => {
                seq(&p, &[&again, &current]);
                lose(&sleeper, &real(0.024));
            }
            Producer::OtherErrno => p.set("side_effect", &blocked(1)),
            Producer::ReadFault(name) => p.set("side_effect", &exception(name)),
        }
        let returned = a.invoke("poll", &[&bus, &self.state]);
        assert!(returned.same(&none()));
        if change == CallbackLostName || read == Producer::LoseDuringWait {
            assert!(!owner.attr("owns_bus_name").yes());
        }
        let mut actions = Vec::new();
        let mut reads = 0;
        for (port, args) in self.calls() {
            match port.as_str() {
                "read" => reads += 1,
                "sleep" => {
                    let delay = args.idx(0).string().parse::<f64>().unwrap() * SECOND as f64;
                    assert_eq!(delay as u64, DELAY);
                    actions.push(format!("delay={delay:.0}"));
                }
                "generation" => {}
                _ => actions.push(port),
            }
        }
        assert_eq!(count(&sleeper), usize::from(read.delayed()));
        if read.delayed() {
            assert_eq!(reads, 2);
        }
        let present = a.attr("line").same(l);
        Row {
            observable: line(
                &actions,
                present,
                present && l.attr("closed").yes(),
                present && l.attr("dormant").yes(),
            ),
            detail: format!(
                "reads={reads};generation_checks={};owns={};quiet={};wake={};prior_closed={}",
                count(&probe.attr("generation_of")),
                owner.attr("owns_bus_name").yes(),
                a.attr("quiet").string(),
                a.attr("wake").string(),
                l.attr("closed").yes()
            ),
        }
    }

    fn enable(&self, gate: Gate) -> Row {
        use Gate::*;
        self.started();
        let (a, l) = (&self.a, &self.line);
        let current = sample(
            RUN,
            if gate == LocalUnlock { 2 } else { 1 },
            gate == CsArrived,
        );
        let probe = a.attr("probe");
        result(&probe.attr("crosscheck"), &current);
        l.set("ready_key", &probe.invoke("witness", &[&current]));
        l.set("last", &current);
        l.set("contact", &self.bus);
        if gate != NoItem {
            let item = match gate {
                Moved => sample(RUN - 1, 1, false),
                CsArrived => self.current.clone(),
                _ => current.clone(),
            };
            l.set("dormant", &tuple(&[&item, &n(gate.at())]));
        }
        match gate {
            Closed => l.set("closed", &flag(true)),
            Attempted => l.set("attempted", &flag(true)),
            Interrupted => l.set("interrupted", &flag(true)),
            LocalUnlock => {
                l.set("spent", &flag(true));
                l.set("interrupted", &flag(true));
            }
            FlightRun => a.set("flight_run", &n(RUN)),
            OtherOwner => a.set("line", &none()),
            ActiveQuery => l.set("active_query", &flag(true)),
            WrongWitness => l.set("ready_key", &tuple(&[&n(RUN), &num(2), &num(2)])),
            NoContact => l.set("contact", &none()),
            OldGeneration => result(&probe.attr("generation_of"), &num(2)),
            Registered => result(&a.attr("status"), &status(true, true)),
            MissingCount => {
                let state = status(true, false);
                state.invoke("pop", &[&text("d17q_reg1")]);
                result(&a.attr("status"), &state);
            }
            MissingCrosscheck => result(&probe.attr("crosscheck"), &none()),
            MovedCrosscheck => result(&probe.attr("crosscheck"), &sample(RUN, 1, true)),
            StaleLast => l.set("last", &sample(RUN, 1, true)),
            NoPort => result(&a.attr("status"), &status(false, false)),
            Busy => result(&a.attr("idle"), &flag(false)),
            Asleep => result(&a.attr("awake"), &flag(false)),
            Drift(d) => self.clock(NOW, d),
            ClaimFailed => a.attr("claim").set("side_effect", &exception("OSError")),
            EmitFailed => result(&self.g.at("os").attr("write"), &num(0)),
            ChangedDuringEmit => seq(&a.attr("status"), &[&self.state, &status(false, false)]),
            LostDuringEmit => seq(&probe.attr("generation_of"), &[&num(1), &num(2)]),
            _ => {}
        }
        let generation = if gate == MissingLineGeneration {
            none()
        } else {
            num(1)
        };
        let returned = a.invoke("enable", &[l, &current, &generation]);
        assert!(returned.same(&none()) && l.attr("dormant").same(&none()));
        let mut actions = Vec::new();
        let mut checks = 0;
        for (port, args) in self.calls() {
            match port.as_str() {
                "claim" | "sink" => actions.push(port),
                "note" => actions.push(args.idx(0).string()),
                "status" => checks += 1,
                _ => {}
            }
        }
        let claims = count(&a.attr("claim"));
        let sinks = count(&self.g.at("os").attr("write"));
        assert!(claims <= 1 && sinks <= claims);
        if matches!(gate, Ready | LocalUnlock | AlmostOld | Drift(99_999_999)) {
            assert_eq!(actions, ["claim", "sink", "normal-queued"]);
        }
        // Repeat the exact callback with no fresh item.
        a.invoke("enable", &[l, &current, &generation]);
        assert_eq!(count(&a.attr("claim")), claims);
        assert_eq!(count(&self.g.at("os").attr("write")), sinks);
        Row {
            observable: format!(
                "{};dormant={}",
                actions.join("/"),
                u8::from(l.attr("dormant").yes())
            ),
            detail: format!("checks={checks};claims={claims};sink={sinks};repeat=0"),
        }
    }
    fn pending(&self) -> Option<u64> {
        let flight = self.a.attr("flight");
        flight
            .yes()
            .then(|| flight.idx(2).string().parse::<u64>().unwrap() + FOLLOW)
    }

    fn changed(&self, edge: Edge) -> Row {
        self.started();
        match edge {
            Edge::NoLine => self.a.set("line", &none()),
            Edge::NoProfile => self.a.set("profile", &none()),
            Edge::WithoutInbox => self.line.set("_sms2", &none()),
            Edge::NoLast => self.a.set("last", &none()),
            _ => {}
        }
        let reverse = edge == Edge::Reverse;
        self.a.invoke("flight_changed", &[&flag(true)]);
        if reverse {
            self.clock(NOW + 1, 0);
            self.a.invoke("flight_changed", &[&flag(false)]);
        }
        let mut actions = Vec::new();
        for (port, args) in self.calls() {
            if port == "timer" {
                assert!(args.idx(1).same(&self.a.attr("follow")));
                let ms = args.idx(0).string().parse::<u64>().unwrap();
                assert_eq!(ms * 1_000_000, FOLLOW);
                actions.push(format!("timer={}:{}", ms * 1_000_000, args.idx(2).string()));
            } else {
                actions.push(port);
            }
        }
        let serial = self.a.attr("serial").string().parse::<u64>().unwrap();
        assert_eq!(serial, 1 + u64::from(reverse));
        assert_eq!(self.pending(), Some(NOW + u64::from(reverse) + FOLLOW));
        let off = self.a.attr("flight").idx(0).yes();
        assert_ne!(off, reverse);
        Row {
            observable: flight(&actions, serial, self.pending()),
            detail: format!("off={off};run={}", self.a.attr("flight_run").string()),
        }
    }

    fn follow(&self, f: Follow) -> Row {
        use Follow::*;
        let reversal = matches!(f, Reverse | Replaced);
        let _ = self.changed(if reversal {
            Edge::Reverse
        } else {
            Edge::Confirm
        });
        self.reset();
        self.clock(NOW + u64::from(reversal) + f.age(), 0);
        let (a, os) = (&self.a, self.g.at("os"));
        let marker = os.attr("path").attr("lexists");
        result(&marker, &flag(!reversal));
        match f {
            NoOwner => a.attr("owner").set("owns_bus_name", &flag(false)),
            NoPort => result(&a.attr("status"), &status(false, false)),
            MarkerChanged => result(&marker, &flag(false)),
            SecondOwnerLost => {
                let owner = import("unittest.mock").invoke("MagicMock", &[]);
                // A failed short-circuit expression returns the original
                // object, which its caller tests for truth one more time.
                seq(
                    &owner.attr("__bool__"),
                    &[&flag(true), &flag(false), &flag(false)],
                );
                a.attr("owner").set("owns_bus_name", &owner);
            }
            SecondPortLost => seq(&a.attr("status"), &[&self.state, &status(false, false)]),
            SecondMarkerChanged => seq(&marker, &[&flag(true), &flag(false)]),
            SinkFailed => result(&os.attr("write"), &num(0)),
            ReadFailed => a.attr("status").set("side_effect", &exception("OSError")),
            MissingGeneration => result(&a.attr("probe").attr("generation_of"), &none()),
            _ => {}
        }
        let serial = a.attr("serial").string().parse::<u64>().unwrap();
        let wanted = n(serial - u64::from(f == Replaced));
        assert!(a.invoke("follow", &[&wanted]).same(&flag(false)));
        let actions = if count(&os.attr("write")) == 1 {
            vec![if reversal { "on" } else { "off" }.into()]
        } else {
            Vec::new()
        };
        let report = self.g.at("print");
        let verdict = if count(&report) == 1 {
            report.attr("call_args").attr("args").idx(1).string()
        } else {
            "silent".into()
        };
        assert_eq!(self.pending().is_some(), f == Replaced);
        let before = self.journal.attr("mock_calls").len();
        assert!(a.invoke("follow", &[&wanted]).same(&flag(false)));
        assert_eq!(self.journal.attr("mock_calls").len(), before);
        Row {
            observable: flight(&actions, serial, self.pending()),
            detail: format!(
                "checks={};result={verdict};repeat=0",
                count(&a.attr("status"))
            ),
        }
    }
}

fn main() {
    cp::init();
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("path to original a22x-modemd.py");
    let shift = args.next().expect("line offset (0 or 59)").parse().unwrap();
    assert!(matches!(shift, 0 | 59));
    let code = load(&path, shift);
    let names = ["enable", "flight_changed", "follow", "poll", "advance"];
    let mut calls = [0; 5];
    let mut reference = include_str!("expected.tsv").lines();
    for case in cases() {
        let model = Model::new(&code);
        let row = match case {
            Case::Poll(read, change) => model.poll(read, change),
            Case::Enable(g) => model.enable(g),
            Case::Flight(e) => model.changed(e),
            Case::Follow(f) => model.follow(f),
        };
        for (i, name) in names.iter().enumerate() {
            calls[i] += count(&model.a.attr(name));
        }
        compare(case, &row, reference.next().unwrap(), true);
        print!("{}", row.tsv(case));
    }
    assert!(reference.next().is_none());
    for (name, count) in names.into_iter().zip(calls) {
        eprintln!("AutomaticSecond.{name}\t{count}");
    }
}
