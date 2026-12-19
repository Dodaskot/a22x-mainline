//! Same generated inputs, independent effects from the production reducer.
//! Keep the input and result separate: the Rust runner receives no Python verdict.
use super::common::*;
use a22x_profile_auto::*;
use std::fmt::Write as _;

fn reason(diagnostic: Diagnosis) -> String {
    use Gate::*;
    match diagnostic {
        Diagnosis::Registration { packet, circuit } => {
            let code = |n: Option<u8>| n.map_or(-1, i16::from);
            format!("ps={} cs={}", code(packet), code(circuit))
        }
        Diagnosis::Status(status) => {
            use a22x_profile_auto::Status as CardStatus;
            let name = match status {
                CardStatus::NoReport => "NO_REPORT",
                CardStatus::Unknown => "UNKNOWN",
                CardStatus::Absent => "CARD_NOT_PRESENT",
                CardStatus::Error => "CARD_ERROR",
                CardStatus::Pin => "PIN_REQUIRED",
                CardStatus::Puk => "PUK_REQUIRED",
                CardStatus::Blocked => "CARD_BLOCKED",
                CardStatus::Locked => "LOCKED",
                CardStatus::Ready => panic!("a ready card cannot block on status"),
            };
            format!("status-{name}")
        }
        Diagnosis::Reason(gate) => match gate {
            Open => "ok",
            Card => "card",
            Line => "line",
            Flight => "flight",
            Awake => "awake",
            Query => "query",
            Objects => "objects",
            Idle => "idle",
            PrimaryQuery => "imsi",
            Clock => "clock",
            Port => "port",
            Generation => "generation",
            Reg1 => "reg1",
            Lost => "lost",
            Witness => "witness",
            Conflict => "cs!=ps",
            Mms => "mms",
            Legacy => "legacy",
            _ => panic!("not a registration diagnostic: {gate:?}"),
        }
        .into(),
    }
}

fn no_domains(mode: &str) -> Snapshot {
    let (status, card) = match mode {
        "empty" => ("READY", 3),
        "NO_REPORT" | "UNKNOWN" => (mode, 0),
        _ => (mode, 1),
    };
    let row = format!("version=2 run_ns=1000000000 channel=195 boundary=1 card_event={card} cs_event=0 ps_event=0 epoch=1 events=3 status={status} cs=-1 ps=-1 cs_act=-1 ps_act=-1\n");
    let mut s = ready();
    s.current = Observation::parse(row.as_bytes()).unwrap();
    s.evidence.crosscheck = Some(s.current);
    s
}

fn guard(w: &[&str]) -> String {
    let mut s = match w[1] {
        "packet" => ready(),
        "conflict" => sample(6, 2, 3, 3, 4, 5),
        "wait" | "circuit" => sample(2, 1, 3, 3, 4, 5),
        other => no_domains(other),
    };
    // Observe the verified sample without arming a lookup. The diagnosis
    // consumes the resulting packet/circuit verdict and has no mutable input.
    let mut state = State::new(true);
    let mut quiet = s;
    quiet.evidence.quiet_since_monotonic_ns = None;
    let mut now = clock(START);
    assert!(state.track(CARD, now, quiet).unwrap().ticket.is_none());
    if w[1] == "circuit" {
        now = clock(START + CS_GRACE_NS);
        assert!(state.track(CARD, now, quiet).unwrap().ticket.is_none());
    }
    let mut key = s.current.key();
    let e = &mut s.evidence;
    for flag in &w[2..4] {
        match *flag {
            "ok" => (),
            "card" => key.card_event += 1,
            "line" => e.current_line = false,
            "flight" => e.no_flight = false,
            "bus" | "owner" => e.same_bus_owned = false,
            "awake" => e.awake = false,
            "query" => e.query_idle = false,
            "objects" => e.objects = false,
            "idle" => e.idle = false,
            "primary" => e.primary_query_done = false,
            "clock" => e.wake_offset_ns = Some(100_000_000),
            "port" => e.port_ready = false,
            "generation" => e.line_generation = Some(1001),
            "absent-gen" => e.observed_generation = None,
            "reg1" => e.registration_count = Some(0),
            "lost" => e.lost = Some(1),
            "cross" | "last" => e.crosscheck = None,
            "witness" => e.crosscheck = Some(sample(2, 2, 3, 3, 6, 7).current),
            "mms" => e.mms_idle = false,
            "flags" => e.legacy.flags = Some(30),
            "run" => e.legacy.d_run = Some(SEC + 1),
            "erun" => e.legacy.e_run = Some(SEC + 1),
            "apn" => e.legacy.no_apn_override = false,
            "switch" => e.legacy.data_enabled = false,
            "ims" => e.legacy.ims_unregistered = false,
            "initial" => e.legacy.no_initial_pending = false,
            "modes" => e.legacy.allowed_modes = 6,
            _ => panic!("unknown evidence flag"),
        }
    }
    let legacy = w[4] == "1";
    let via = state.registration();
    let diagnostic = state.why_observed(key, now, s, legacy);
    assert_eq!(diagnostic, state.why(key, now, s, legacy));
    assert_eq!(diagnostic, s.why(key, now, via, legacy));
    let why = reason(diagnostic);
    let valid = s.guard(key, now, via, legacy) == Gate::Open;
    format!("{}\t{why}", u8::from(valid))
}

fn check_cut(field: &str) -> String {
    let mut c = cut();
    let b = &mut c.cards[1];
    match field {
        "ok" => (),
        "run" => c.run += 1,
        "epoch" => b.epoch += 1,
        "boundary" => b.boundary += 1,
        "event" => b.card_event += 1,
        "stamp" => b.card_ns += 1,
        "status" => b.status += 1,
        "ps" => c.ps += 1,
        "ps_event" => c.ps_event += 1,
        "source" => c.source += 1,
        "control" => c.control += 1,
        "head" => c.head += 1,
        _ => panic!("unknown cut field"),
    }
    let s = ready();
    let mut state = State::new(true);
    let t = inspect(&mut state);
    let step = state
        .complete(
            t,
            clock(START),
            s,
            Completion::Inspected {
                cut: c,
                lookup: Lookup::Absent,
            },
        )
        .unwrap();
    let allowed = step
        .ticket
        .is_some_and(|ticket| ticket.effect() == Effect::ClaimLookup);
    format!("{}\t{}", u8::from(c.matches(s.current)), u8::from(allowed))
}

fn registration(w: &[&str]) -> String {
    let first: u8 = w[1].parse().unwrap();
    let delta: i64 = w[3].parse().unwrap();
    let mut state = State::new(true);
    let mut binding = CARD;
    let mut results = Vec::new();
    let mut observe = |state: &mut State, binding, t, mut s: Snapshot| {
        s.evidence.quiet_since_monotonic_ns = None;
        let now = clock(t);
        assert!(state.track(binding, now, s).unwrap().ticket.is_none());
        let via = state.registration();
        let kind = match via {
            Registration::Packet => "ps",
            Registration::Circuit => "cs",
            Registration::Wait => "-",
        };
        let diagnostic = state.why_observed(s.current.key(), now, s, false);
        assert_eq!(diagnostic, state.why(s.current.key(), now, s, false));
        assert_eq!(diagnostic, s.why(s.current.key(), now, via, false));
        let why = reason(diagnostic);
        results.push(format!("{kind}:{why}"));
    };
    let initial = sample(first, 1, 3, 3, 4, 5);
    observe(&mut state, binding, START, initial);
    let second = match w[2] {
        "none" => initial,
        "packet" => sample(first, first, 3, 3, 6, 7),
        "loss" => sample(1, 1, 3, 3, 6, 7),
        "roam" => sample(8 - first, 1, 3, 3, 6, 7),
        other => {
            match other {
                "manual" => state.interrupt_registration(),
                "record" => {
                    let _ = state.interrupt(binding).unwrap();
                    binding.generation += 1;
                }
                "repeat" => (),
                _ => panic!("unknown interruption"),
            }
            sample(first, 1, 3, 3, 6, 7)
        }
    };
    observe(&mut state, binding, START + SEC, second);
    let back = sample(first, 1, 3, 3, 8, 9);
    observe(&mut state, binding, START + 2 * SEC, back);
    for sec in 20..=22 {
        observe(
            &mut state,
            binding,
            (START + sec * SEC).checked_add_signed(delta).unwrap(),
            back,
        );
    }
    results.join(";")
}

fn label(w: Work) -> &'static str {
    match w {
        Work::Idle => "idle",
        Work::Reading => "reading",
        Work::Resolved => "resolved",
        Work::Policy => "policy",
        Work::Unavailable => "unavailable",
        Work::Submitted => "submitted",
        Work::Uncertain => "uncertain",
        Work::Held => "held",
    }
}

struct Trace<'a> {
    mode: &'a str,
    state: State,
    now: u64,
    view: Snapshot,
    actions: Vec<String>,
    rows: Vec<String>,
    first: Cut,
    lookup: Lookup,
    waits: u8,
    poll: Option<Ticket>,
    begin: Option<Ticket>,
}

impl<'a> Trace<'a> {
    fn new(mode: &'a str) -> Self {
        Self {
            mode,
            state: State::new(mode != "disabled"),
            now: START,
            view: ready(),
            actions: Vec::new(),
            rows: Vec::new(),
            first: cut(),
            lookup: Lookup::Absent,
            waits: 0,
            poll: None,
            begin: None,
        }
    }
    fn accept(&mut self, out: Update) -> Option<Ticket> {
        if let Some(t) = out.cancel {
            assert!(matches!(t.effect(), Effect::ReadSettings { .. }));
            self.actions.push("cancel".into());
        }
        if out.close_reader {
            self.actions.push("close".into());
        }
        match out.home {
            HomeChange::None => (),
            HomeChange::Publish(home) => {
                assert!(self.state.home() == Some(home));
                self.actions.push("publish".into());
            }
            HomeChange::Clear => self.actions.push("clear".into()),
        }
        let expected = out.work.filter(|w| *w != Work::Idle).map(label);
        let actual = out
            .profile_note()
            .map(|note| note.strip_prefix("profile-").unwrap());
        assert_eq!(actual, expected);
        if let Some(note) = actual {
            self.actions.push(note.into());
        }
        out.ticket
    }
    fn record(&mut self) {
        let home = match self.state.home().as_ref().map(Home::as_str) {
            None => 0,
            Some("00101") => 1,
            Some("001001") => 2,
            _ => panic!("unexpected publication"),
        };
        let phase = match self.state.pending().map(|t| t.effect()) {
            Some(Effect::ReadSettings { .. }) => "policy",
            None if self.state.origin().is_some() => "reader",
            None => "-",
            _ => panic!("unconsumed outward action"),
        };
        let left = self
            .state
            .deadline_ns()
            .unwrap_or_default()
            .saturating_sub(self.now);
        let actions = if self.actions.is_empty() {
            "-".into()
        } else {
            self.actions.join("/")
        };
        self.rows.push(format!(
            "{},{home},{phase},{left},{actions}",
            label(self.state.work())
        ));
        self.actions.clear();
    }
    fn result(&self) -> String {
        self.rows.join(";")
    }
    fn resolved(&self, cut: Cut) -> Completion {
        let operator = match self.mode {
            "six" => "001001",
            "disallowed" => "00102",
            "malformed" => "abc",
            _ => "00101",
        };
        match Home::new(operator) {
            Ok(home) => Completion::Resolved {
                cut,
                home,
                allowed: matches!(operator, "00101" | "001001"),
            },
            Err(_) => Completion::Failed,
        }
    }

    fn port(&mut self, ticket: Ticket) -> Option<Completion> {
        use Outcome::*;
        let reply = match ticket.effect() {
            Effect::Inspect => {
                self.actions.push("inspect".into());
                if self.mode == "inspect-failed" {
                    Completion::Failed
                } else {
                    Completion::Inspected {
                        cut: self.first,
                        lookup: self.lookup,
                    }
                }
            }
            Effect::Restore(pair) => {
                self.actions.push(format!(
                    "restore.{}.{}.{}",
                    pair.event - 1,
                    self.first.head,
                    pair.event
                ));
                let mut c = self.first;
                match self.mode {
                    "stale-read" => c.head += 1,
                    "stale-guard" => self.view.evidence.mms_idle = false,
                    "resolve-failed" => return Some(Completion::Failed),
                    _ => (),
                }
                self.resolved(c)
            }
            Effect::ClaimLookup => {
                self.actions.push("lookup".into());
                Completion::Claimed(if self.mode == "lookup-failed" {
                    Rejected
                } else {
                    Confirmed
                })
            }
            Effect::Begin => {
                assert!(self.state.authorize(
                    ticket,
                    clock(self.now),
                    self.view,
                    Recheck::Begin(self.first)
                ));
                self.begin = Some(ticket);
                self.actions.push("begin".into());
                Completion::Begun(if self.mode == "begin-rejected" {
                    Rejected
                } else {
                    Confirmed
                })
            }
            Effect::Poll => {
                self.poll = Some(ticket);
                self.actions.push("poll".into());
                if self.waits != 0 {
                    self.waits -= 1;
                    return Some(Completion::Waiting);
                }
                let mut c = reply();
                match self.mode {
                    "phase" => {
                        c.receipts[1].phase = 4;
                        c.receipts[1].event = 0;
                    }
                    "serial" => c.receipts[1].serial += 1,
                    "ordinal" => c.receipts[1].event -= 1,
                    "stale" => c.ps_event += 1,
                    "blocked" => self.view.evidence.mms_idle = false,
                    "poll-error" => return Some(Completion::Failed),
                    _ => (),
                }
                self.resolved(c)
            }
            Effect::ClaimPair(pair) => {
                let mut encoded = String::from("pair.");
                for byte in pair.encode() {
                    write!(encoded, "{byte:02x}").unwrap();
                }
                self.actions.push(encoded);
                Completion::Claimed(if self.mode == "pair-failed" {
                    Rejected
                } else {
                    Confirmed
                })
            }
            Effect::ReadSettings { roaming } => {
                self.actions.push(format!("read.{}", u8::from(roaming)));
                return None;
            }
            Effect::Build => {
                self.actions.push("build".into());
                let mut raw = body().to_vec();
                match self.mode {
                    "missing" => return Some(Completion::Built(None)),
                    "bad-format" => raw[319] = 1,
                    "short" => {
                        raw.pop();
                    }
                    _ => (),
                }
                match Profile::new(ticket.serial(), &raw) {
                    Ok(p) => Completion::Built(Some(p)),
                    Err(_) => Completion::Failed,
                }
            }
            Effect::ClaimAttach => {
                self.actions.push("attach".into());
                let exists = self.mode != "claim-failed";
                self.view.evidence.legacy.attach_exists = Some(exists);
                Completion::Claimed(if exists { Confirmed } else { Rejected })
            }
            Effect::Submit(profile) => {
                let check = Recheck::Submit {
                    profile,
                    original: &body(),
                    rebuilt: &body(),
                    same_selection: true,
                };
                assert!(self
                    .state
                    .authorize(ticket, clock(self.now), self.view, check));
                self.actions.push("submit".into());
                Completion::Submitted(if self.mode == "uncertain" {
                    Unknown
                } else {
                    Confirmed
                })
            }
        };
        Some(reply)
    }
    fn drain(&mut self, mut out: Update) {
        while let Some(ticket) = self.accept(out) {
            assert!(ticket.binding() == CARD && self.state.pending() == Some(ticket));
            let Some(answer) = self.port(ticket) else {
                break;
            };
            out = self
                .state
                .complete(ticket, clock(self.now), self.view, answer)
                .unwrap();
        }
        self.record();
    }
    fn track(&mut self, now: u64) {
        self.now = now;
        let update = self.state.track(CARD, clock(self.now), self.view).unwrap();
        self.drain(update);
    }
    fn stale(&mut self, t: Ticket, result: Completion) {
        assert!(matches!(
            self.state.complete(t, clock(self.now), self.view, result),
            Err(Error::Stale)
        ));
    }
    fn restored(&mut self, phase: u8, age: u32) {
        self.first = reply();
        self.first.head += age;
        if phase == 4 {
            self.first.receipts[1].phase = 4;
            self.first.receipts[1].event = 0;
        }
        let mut p = pair();
        let mut m = MarkerMetadata {
            uid: 0,
            regular: true,
            links: 1,
            mode: 0o600,
        };
        match self.mode {
            "uid" => m.uid = 1,
            "regular" => m.regular = false,
            "mode" => m.mode = 0o640,
            "links" => m.links = 2,
            "serial" => p.serial += 1,
            "event" => p.event += 1,
            "source" => p.source += 1,
            "control" => p.control += 1,
            "zero" => p.event = 0,
            _ => (),
        }
        let mut buf = p.encode().to_vec();
        match self.mode {
            "long" => buf.push(42),
            "short-marker" => buf.truncate(31),
            _ => (),
        }
        self.lookup = match Pair::decode(&buf, m) {
            Ok(v) => Lookup::Existing(v),
            Err(_) => Lookup::Unpaired,
        };
    }
    fn prepare(&mut self) {
        match self.mode {
            "busy1" | "busy2" => {
                let ix = usize::from(self.mode == "busy2");
                self.first.receipts[ix] = Receipt {
                    serial: 1,
                    phase: 2,
                    event: 0,
                };
            }
            "crossed" => self.first.ps_event += 1,
            "wrong-ps" => self.first.ps = 6,
            "wrong-run" => self.first.run -= 1,
            _ => (),
        }
        self.track(START);
        self.track(START + 2 * SEC - 1);
    }
    fn lookup(&mut self, waits: u8) {
        self.track(START);
        if self.mode == "stale-callback" {
            let t = self.begin.unwrap();
            self.stale(t, Completion::Begun(Outcome::Confirmed));
            self.record();
        }
        self.track(START + FIRST_POLL_NS - 1);
        self.waits = waits;
        for _ in 0..waits {
            self.track(self.state.deadline_ns().unwrap());
            self.track(self.state.deadline_ns().unwrap() - 1);
        }
        self.track(self.state.deadline_ns().unwrap());
        self.stale(self.poll.unwrap(), Completion::Waiting);
        self.record();
    }
    fn circuit(&mut self, roaming: bool) {
        self.restored(3, 0);
        self.track(START);
        let clean = sample(if roaming { 6 } else { 2 }, 1, 3, 3, 6, 7);
        self.view = clean;
        self.track(START + SEC);
        let due = START + SEC + CS_GRACE_NS;
        self.track(due - 1);
        let e = &mut self.view.evidence;
        match self.mode {
            "port" => e.port_ready = false,
            "generation" => e.line_generation = Some(1001),
            "reg1" => e.registration_count = Some(0),
            "lost" => e.lost = Some(1),
            "witness" => e.crosscheck = None,
            "idle" => e.idle = false,
            "mms" => e.mms_idle = false,
            "clock" => e.wake_offset_ns = Some(100_000_000),
            "suspend" => {
                self.state.interrupt_registration();
                e.quiet_since_monotonic_ns = Some(due);
            }
            "flags" => e.legacy.flags = Some(2),
            _ => panic!("unknown interruption"),
        }
        self.track(due);
        self.view = clean;
        if self.mode == "suspend" {
            self.view.evidence.quiet_since_monotonic_ns = Some(due);
        }
        self.track(due + 1);
        if self.state.pending().is_none() {
            let since = due + u64::from(self.mode != "suspend");
            self.track(since + CS_GRACE_NS - 1);
            self.track(since + CS_GRACE_NS);
        }
    }

    fn decide(&mut self, roaming: bool, lag: u64) {
        self.restored(3, 0);
        self.track(START);
        self.track(START + SEC - 1);
        let code = if roaming { 6 } else { 2 };
        self.view = sample(
            code,
            code,
            3,
            if self.mode == "packet-only" { 33 } else { 3 },
            6,
            7,
        );
        let e = &mut self.view.evidence;
        match self.mode {
            "existing" => e.legacy.attach_exists = Some(true),
            "quiet" => e.quiet_since_monotonic_ns = Some(START),
            "modes" => e.legacy.allowed_modes = 6,
            "nodevice" => e.legacy.device_present = false,
            _ => (),
        }
        self.track(START + SEC);
        let Some(t) = self.state.pending() else {
            return;
        };
        self.now += lag;
        let verdict = Completion::Settings(self.mode != "denied");
        match self.mode {
            "foreign" => {
                let mut other = State::new(true);
                let foreign = inspect(&mut other);
                self.stale(foreign, verdict);
                self.record();
            }
            "blocked" => self.view.evidence.mms_idle = false,
            "changed" => self.view = sample(code, code, 3, 3, 8, 9),
            _ => (),
        }
        let out = match self.mode {
            "cancel" => self.state.policy_changed(clock(self.now)),
            "reset" => self.state.interrupt(CARD),
            _ => self.state.complete(t, clock(self.now), self.view, verdict),
        }
        .unwrap();
        if matches!(self.mode, "cancel" | "reset") {
            self.stale(t, verdict);
        }
        self.drain(out);
        self.stale(t, Completion::Settings(true));
        self.record();
        if matches!(self.mode, "cancel" | "missing" | "denied") {
            let due = self.state.deadline_ns().unwrap();
            self.track(due - 1);
            self.track(due);
        }
    }
}

fn run(input: &str) -> String {
    let w: Vec<_> = input.split(' ').collect();
    let mut trace = Trace::new(w[1]);
    match w[0] {
        "G" => return guard(&w),
        "C" => return check_cut(w[1]),
        "R" => return registration(&w),
        "A" => trace.prepare(),
        "P" => trace.lookup(w[2].parse().unwrap()),
        "M" => {
            trace.restored(w[2].parse().unwrap(), w[3].parse().unwrap());
            trace.track(START);
            trace.track(START + SEC - 1);
        }
        "F" => trace.circuit(w[2] == "1"),
        "D" => trace.decide(w[2] == "1", w[3].parse().unwrap()),
        "U" => {
            trace.track(START);
            trace.track(START + FIRST_POLL_NS);
            assert!(trace.state.unresolved() == trace.begin);
            assert!(trace.state.pending().is_none());
        }
        _ => panic!("unknown script {input}"),
    }
    trace.result()
}

/// D18 kept a card held until the next start. A hold without a home network
/// and with nothing outstanding plans again after HELD_RETRY_NS. Only the
/// deadline of such a held step, the time left until then, may differ.
fn replanned(a: &str, b: &str) -> bool {
    let (old, new): (Vec<_>, Vec<_>) = (a.split(',').collect(), b.split(',').collect());
    old.len() == new.len()
        && old.len() > 3
        && old[0] == "held"
        && old[3] == "0"
        && new[3]
            .parse::<u64>()
            .is_ok_and(|left| left > 0 && left <= HELD_RETRY_NS)
        && old
            .iter()
            .zip(&new)
            .enumerate()
            .all(|(i, (x, y))| i == 3 || x == y)
}

fn only_replanned(expected: &str, observed: &str) -> bool {
    let (old, new): (Vec<_>, Vec<_>) =
        (expected.split(';').collect(), observed.split(';').collect());
    old.len() == new.len() && old.iter().zip(&new).all(|(a, b)| a == b || replanned(a, b))
}

/// Two intended differences: the circuit registration counts after 2 s instead
/// of 20 s, and a registration which moved during the preparation is taken
/// again after 1 s instead of 30 s. Nothing else about a row may differ,
/// apart from the planned end of a hold above.
fn sooner(input: &str, expected: &str, observed: &str) -> bool {
    let (old, new): (Vec<_>, Vec<_>) =
        (expected.split(';').collect(), observed.split(';').collect());
    old.len() == new.len()
        && old.iter().zip(&new).all(|(a, b)| {
            a == b
                || replanned(a, b)
                || input.starts_with("R ") && a.starts_with("-:ps=1 cs=") && *b == "cs:ok"
                || input.starts_with("D changed ")
                    && a.starts_with("policy,")
                    && *b == a.replace(",30000000000,", ",1000000000,")
        })
}

#[test]
fn automatic_profile_step_and_effect_traces() {
    let rows = if let Some(path) = std::env::var_os("A22X_PROFILE_TRACES") {
        std::fs::read_to_string(path).unwrap()
    } else {
        let script = std::process::Command::new("python3")
            .args(["-IB", "tests/differential/traces.py"])
            .output()
            .unwrap();
        assert!(
            script.status.success(),
            "{}",
            String::from_utf8_lossy(&script.stderr)
        );
        String::from_utf8(script.stdout).unwrap()
    };
    let mut actual = String::new();
    let mut count = 0;
    let mut mismatches = Vec::new();
    let mut fenced = 0;
    let mut retried = 0;
    let mut early = 0;
    let mut replans = 0;
    for row in rows.lines() {
        let (input, expected) = row.split_once('\t').unwrap();
        let observed = run(input);
        writeln!(actual, "{input}\t{observed}").unwrap();
        if input == "U poll-error" {
            // Loss of the reply to an issued request must retain its original
            // ticket until an independent reconciliation. Python merely holds.
            assert_eq!(expected,"reading,0,reader,200000000,inspect/lookup/begin/reading;held,0,-,0,poll/close/held");
            assert_eq!(observed,"reading,0,reader,200000000,inspect/lookup/begin/reading;uncertain,0,-,0,poll/close/uncertain");
            fenced += 1;
        } else if input == "A begin-rejected" {
            // D18 stayed offline for the whole boot after a request that was
            // refused before it was sent. Rust takes a new sample instead.
            assert_eq!(
                expected,
                "held,0,-,0,inspect/lookup/begin/close/held;held,0,-,0,-"
            );
            assert_eq!(
                observed,
                "idle,0,-,3000000000,inspect/lookup/begin/close;idle,0,-,1000000001,-"
            );
            retried += 1;
        } else if input == "A lookup-failed" {
            // Nor did a marker that could not be written ask for anything.
            assert_eq!(
                expected,
                "held,0,-,0,inspect/lookup/close/held;held,0,-,0,-"
            );
            assert_eq!(
                observed,
                "idle,0,-,1000000000,inspect/lookup/close;idle,0,-,1000000000,inspect/lookup/close"
            );
            retried += 1;
        } else if input == "A inspect-failed" {
            // D18 also ended here after one unstable local sample.
            assert_eq!(expected, "held,0,-,0,inspect/close/held;held,0,-,0,-");
            assert_eq!(observed, "idle,0,-,2000000000,inspect/close;idle,0,-,1,-");
            retried += 1;
        } else if observed != expected && only_replanned(expected, &observed) {
            replans += 1;
        } else if observed != expected && sooner(input, expected, &observed) {
            early += 1;
        } else if observed != expected && mismatches.len() < 8 {
            mismatches.push((input, expected, observed));
        }
        count += 1;
    }
    if let Some(path) = std::env::var_os("A22X_PROFILE_TRACE_RESULTS") {
        std::fs::write(path, actual).unwrap();
    }
    assert!(mismatches.is_empty(), "{mismatches:?}");
    assert_eq!((count, fenced, retried), (1928, 1, 3));
    assert_eq!(early, 48);
    assert_eq!(replans, 147);
    println!(
        "AutomaticProfile {count} step traces, {fenced} intentionally fenced response loss, {replans} planned ends of a hold"
    );
}
