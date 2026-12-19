// SPDX-License-Identifier: GPL-2.0-or-later
use a22x_mode_control::{packet, run, Action, Port, Snapshot, Submit};
use a22x_network_core::dds::{executor::Recovery, Stop, LTE, NR};

const START: u64 = 100_000_000_000;
const LIMIT: u64 = START + 12_000_000_000;
const PAIR:&str=concat!(
"version=1 run_ns=100 channel=193 boundary=2 card_event=3 cs_event=0 ps_event=0 epoch=1 events=3 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1 gaps=0 card_ns=200 cs_ns=0 ps_ns=0\n",
"version=1 run_ns=100 channel=195 boundary=4 card_event=5 cs_event=6 ps_event=0 epoch=2 events=6 status=READY cs=1 ps=-1 cs_act=3 ps_act=-1 gaps=0 card_ns=210 cs_ns=220 ps_ns=0\n");
fn line(i: usize, id: u64, requested: u8, sent: u64, value: i32) -> String {
    let (phase, kind, seq, active, received) = if id == 0 {
        (0, 0, 0, 0, 0)
    } else {
        (
            2,
            if requested == 0 { 2 } else { 3 },
            id + 21 + 13 * i as u64,
            sent + 4_000,
            sent + 5_300_000,
        )
    };
    format!("version=1 slot={} channel={} run_ns=100 card_epoch={} card_event={} id={id} seq={seq} phase={phase} type={kind} requested={requested} value={value} sent_ns={sent} active_ns={active} received_ns={received} faults=0\n",i+1,193+2*i,i+1,3+2*i)
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    None,
    Hotplug,
    Foreign,
    Queue,
    Silent,
    Clock,
    Stale,
    Unclear,
    Faults,
    Skip,
    Peer,
    Refused,
    Ignore,
    NewOwner,
    Delay,
}
struct Sim {
    now: u64,
    sent: Vec<(usize, Action)>,
    actual: [u8; 2],
    target: usize,
    permit: &'static str,
    ids: [u64; 2],
    raw: [String; 2],
    defect: (usize, Fault),
    calls: u32,
}
impl Sim {
    fn new(target: usize) -> Self {
        let mut actual = [75; 2];
        actual[target] = 11;
        Self {
            now: START,
            sent: Vec::new(),
            actual,
            target,
            permit: "30 apply",
            ids: [0; 2],
            raw: std::array::from_fn(|i| line(i, 0, 0, 0, -1)),
            defect: (0, Fault::None),
            calls: 0,
        }
    }
    fn packet(&self) -> String {
        format!("mode1 103 400 100 {} {} 2 4 peer-down\nlane={} cid=5 phase=5 want=0 step=0 fail=0 switches=1\n{PAIR}{}{}",self.target+1,self.permit,self.target,self.raw[0],self.raw[1])
    }
    fn fault(&self) -> Fault {
        if self.sent.len() == self.defect.0 {
            self.defect.1
        } else {
            Fault::None
        }
    }
}
impl Port for Sim {
    fn read(&mut self, until: u64) -> Option<Snapshot> {
        self.now += 500_000;
        self.calls += 1;
        if self.now >= until {
            return None;
        }
        let mut x = packet::decode(self.packet().as_bytes(), self.now, self.now - 1)?;
        match self.fault() {
            Fault::Hotplug => x.witness[1].card_epoch += 1,
            Fault::Foreign => x.scope.foreign_pending = true,
            Fault::NewOwner => x.scope.owner += 1,
            Fault::Clock => x.scope.now_ns = 1,
            Fault::Stale => x.scope.now_ns = until,
            _ => (),
        }
        Some(x)
    }
    fn send(&mut self, request: Submit, until: u64) -> Option<()> {
        assert!(self.now < until);
        let i = request.line as usize;
        assert_eq!(request.previous_ids, self.ids);
        assert_eq!(request.ordinal as usize, self.sent.len() + 1);
        assert_eq!(request.serial, 400);
        let formatted = packet::command(&request, until);
        assert!(formatted.starts_with("tx 400 "));
        self.sent.push((i, request.action));
        let req = match request.action {
            Action::Get => 0,
            Action::LowerToLte => {
                assert_eq!(i, 1 - self.target);
                assert_eq!(self.actual[i], 75);
                11
            }
            Action::AllowNr => {
                assert_eq!(i, self.target);
                assert_eq!(self.actual, [11, 11]);
                75
            }
        };
        let f = self.fault();
        if f == Fault::Queue {
            return None;
        }
        if f == Fault::Silent {
            return Some(());
        }
        if req > 0 && f != Fault::Ignore && f != Fault::Refused {
            self.actual[i] = req;
        }
        let val = if f == Fault::Refused {
            99
        } else if req == 0 {
            self.actual[i] as i32
        } else {
            32768
        };
        // A read-only diagnosis may observe two previously enabled lines.
        // No change can create this assignment.
        if req != 0 {
            assert_ne!(self.actual, [75, 75]);
        }
        self.ids[i] += if f == Fault::Skip { 2 } else { 1 };
        let stamp = self.now + 100;
        self.now += if f == Fault::Delay {
            5_500_000_000
        } else {
            6_000_000
        };
        self.raw[i] = line(i, self.ids[i], req, stamp, val);
        if f == Fault::Peer {
            self.raw[1 - i] = line(1 - i, 92, 0, stamp, 11);
        }
        if f == Fault::Faults {
            self.raw[i] = self.raw[i].replace("faults=0", "faults=1");
        }
        if f == Fault::Unclear {
            self.raw[i] = self.raw[i]
                .replace("phase=2", "phase=4")
                .replace(&format!("value={val}"), "value=-1");
        }
        Some(())
    }
    fn delay(&mut self, until: u64) -> Option<()> {
        self.now += 15_000_000;
        (self.now < until).then_some(())
    }
}

#[test]
fn transfer_in_each_direction() {
    use Action::*;
    for t in 0..2 {
        let o = 1 - t;
        let mut port = Sim::new(t);
        let report = run(&mut port, LIMIT).unwrap();
        assert_eq!(report.stop, Stop::Complete);
        assert_eq!(report.original[t], Some(LTE));
        assert_eq!(report.verified[t], Some(NR));
        assert_eq!(report.verified[o], Some(LTE));
        assert_eq!(report.recovery, Recovery::None);
        assert_eq!(
            port.sent,
            vec![
                (o, Get),
                (t, Get),
                (o, LowerToLte),
                (o, Get),
                (t, Get),
                (t, AllowNr),
                (o, Get),
                (t, Get)
            ]
        );
        assert_eq!(
            packet::terminal(Some(report)),
            if t == 1 {
                "verified changed 14 30\n"
            } else {
                "verified changed 30 14\n"
            }
        );
    }
}
#[test]
fn cannot_raise_without_a_matching_pair() {
    for target in 0..2 {
        for primary in [1, 3, 11, 75] {
            for other in [1, 3, 11, 75] {
                let mut p = Sim::new(target);
                p.actual = [primary, other];
                if p.actual[target] == 11 && p.actual[1 - target] == 75 {
                    continue;
                }
                let r = run(&mut p, LIMIT).unwrap();
                assert_eq!(p.sent.len(), 2);
                assert_eq!(
                    r.stop,
                    if p.actual == [11, 11] {
                        Stop::BothLte
                    } else if p.actual[target] == 75 && p.actual[1 - target] == 11 {
                        Stop::AlreadyCorrect
                    } else {
                        Stop::OtherModes
                    }
                );
            }
        }
    }
}
#[test]
fn read_only_policy_and_invalid_selection() {
    for permission in ["30 read", "- read", "14 read", "2 read", "6 read"] {
        let mut port = Sim::new(1);
        port.permit = permission;
        assert_eq!(run(&mut port, LIMIT).unwrap().stop, Stop::Policy);
        assert_eq!(port.sent.len(), 2);
    }
    for permission in ["14 apply", "30 unknown", "- apply", "0 read", "30  apply"] {
        let mut port = Sim::new(1);
        port.permit = permission;
        assert!(run(&mut port, LIMIT).is_none());
        assert!(port.sent.is_empty());
    }
}
#[test]
fn loss_at_every_step_stops_without_a_duplicate() {
    use Fault::*;
    for i in 1..=8 {
        for f in [
            Hotplug, Foreign, Queue, Silent, Clock, Stale, Unclear, Faults, Skip, Peer, Refused,
            NewOwner, Delay,
        ] {
            let mut port = Sim::new(1);
            port.defect = (i, f);
            let report = run(&mut port, LIMIT).unwrap();
            assert_ne!(report.stop, Stop::Complete);
            assert_eq!(port.sent.len(), i);
            assert!(port.calls < 420);
            if i >= 3 {
                assert_eq!(report.recovery, Recovery::Reconcile);
            }
        }
    }
}
#[test]
fn accepted_but_ignored_does_not_authorize_another_change() {
    for (n, last) in [(3, 4), (6, 8)] {
        let mut port = Sim::new(1);
        port.defect = (n, Fault::Ignore);
        let result = run(&mut port, LIMIT).unwrap();
        assert_eq!(result.recovery, Recovery::Reconcile);
        assert_eq!(port.sent.len(), last);
        assert_eq!(result.verified, [None; 2]);
    }
}
#[test]
fn invalid_transport_never_reaches_a_command() {
    let p = Sim::new(1);
    let valid = p.packet();
    for i in 0..valid.len() {
        assert!(
            packet::decode(&valid.as_bytes()[..i], START, START).is_none(),
            "prefix {i}"
        );
    }
    for (k, v) in [
        ("mode1", "mode3"),
        ("peer-down", "peer-up"),
        ("owner", "owner2"),
        ("lane=1", "lane=0"),
        ("want=0", "want=1"),
        ("fail=0", "fail=1"),
        ("channel=193", "channel=195"),
        ("READY", "ABSENT"),
        ("gaps=0", "gaps=3"),
        ("faults=0", "faults=1"),
        ("run_ns=100", "run_ns=99"),
        ("card_epoch=1", "card_epoch=7"),
        ("400", "000400"),
    ] {
        if !valid.contains(k) {
            continue;
        }
        assert!(
            packet::decode(valid.replacen(k, v, 1).as_bytes(), START, START).is_none(),
            "{k}"
        );
    }
}
#[test]
fn captured_get_may_expire_but_unresolved_writes_remain_fenced() {
    let mut p = Sim::new(1);
    p.ids = [1, 1];
    p.raw = std::array::from_fn(|i| {
        line(i, 1, 0, START - 7_000_000_000, -1).replace("phase=2", "phase=3")
    });
    assert_eq!(run(&mut p, LIMIT).unwrap().stop, Stop::Complete);
    let mut p = Sim::new(1);
    p.raw[0] = line(0, 1, 11, START - 7_000_000_000, -1).replace("phase=2", "phase=3");
    assert!(run(&mut p, LIMIT).is_none());
    assert!(p.sent.is_empty());
}

// A registration change can briefly unpublish the data SIM after SET(NR).
// Production can then request *only* a new read-only observation, never replay.
struct Renewal {
    sim: Sim,
    skip: usize,
    observed: usize,
    fault: &'static str,
}

impl Port for Renewal {
    fn read(&mut self, until: u64) -> Option<Snapshot> {
        use a22x_network_core::dds::executor::Authorization;
        let mut cut = self.sim.read(until)?;
        if self.sim.sent.len() < 6 {
            return Some(cut);
        }
        let i = self.sim.target;
        let o = 1 - i;
        self.observed += 1;
        if self.observed <= self.skip {
            if matches!(self.fault, "wait" | "changed-seq") {
                let s = String::from_utf8(cut.raw[i].clone()).ok()?;
                let mut s = s
                    .replace("phase=2", "phase=1")
                    .replace("value=32768", "value=-1");
                if self.fault == "changed-seq" {
                    s = s.replace(&format!("seq={}", 24 + 13 * i), "seq=140");
                }
                cut.raw[i] = s.into_bytes();
            }
            return Some(cut);
        }
        let scope = &mut cut.scope;
        scope.authorization = Authorization::Inspect;
        scope.cards[i].generation += 1;
        match self.fault {
            "owner" => scope.owner += 1,
            "serial" => scope.serial += 1,
            "apply" => scope.authorization = Authorization::Apply,
            "switch" => scope.lane.switches += 1,
            "skip" => scope.cards[i].generation += 1,
            "peer" => scope.cards[o].generation += 1,
            "event" => cut.witness[i].card_event += 1,
            "slot" => scope.selected = Some(scope.cards[o].slot),
            "twice" if self.sim.sent.len() >= 7 => scope.cards[i].generation += 1,
            _ => (),
        }
        cut.witness[i].owner = scope.cards[i];
        cut.witness[o].owner = scope.cards[o];
        scope.previous_down = Some(scope.cards[o]);
        Some(cut)
    }
    fn send(&mut self, req: Submit, until: u64) -> Option<()> {
        if self.sim.sent.len() >= 6 {
            assert_eq!(req.action, Action::Get);
        }
        self.sim.send(req, until)
    }
    fn delay(&mut self, until: u64) -> Option<()> {
        self.sim.delay(until)
    }
}

#[test]
fn renewed_slot_requires_two_new_reads_after_confirmed_nr() {
    for target in 0..2 {
        for (skip, fault) in [(0, ""), (1, ""), (1, "wait"), (2, "wait")] {
            let mut r = Renewal {
                sim: Sim::new(target),
                skip,
                observed: 0,
                fault,
            };
            let report = run(&mut r, LIMIT).unwrap();
            assert_eq!(
                report.stop,
                Stop::AlreadyCorrect,
                "target {target} skip {skip} {fault}"
            );
            assert_eq!(report.verified[target], Some(NR));
            assert_eq!(report.verified[1 - target], Some(LTE));
            assert_eq!(r.sim.sent.len(), 8);
            assert_eq!(
                r.sim.sent[6..],
                [(1 - target, Action::Get), (target, Action::Get)]
            );
        }
    }
}

#[test]
fn no_reissue_or_publication_on_ambiguous_generation_or_receipt() {
    for target in 0..2 {
        for fault in [
            "owner",
            "serial",
            "apply",
            "switch",
            "skip",
            "peer",
            "event",
            "slot",
            "twice",
            "changed-seq",
        ] {
            let mut r = Renewal {
                sim: Sim::new(target),
                skip: usize::from(fault == "changed-seq"),
                observed: 0,
                fault,
            };
            let output = packet::terminal(run(&mut r, LIMIT));
            assert!(output.starts_with("stop "), "{fault} {output}");
            assert_eq!(
                r.sim.sent.len(),
                if fault == "twice" { 7 } else { 6 },
                "{fault}"
            );
        }
        for f in [
            Fault::Hotplug,
            Fault::Foreign,
            Fault::Queue,
            Fault::Silent,
            Fault::Clock,
            Fault::Stale,
            Fault::Unclear,
            Fault::Faults,
            Fault::Skip,
            Fault::Peer,
            Fault::Refused,
            Fault::Ignore,
            Fault::NewOwner,
            Fault::Delay,
        ] {
            let mut r = Renewal {
                sim: Sim::new(target),
                skip: 0,
                observed: 0,
                fault: "",
            };
            r.sim.defect = (6, f);
            let output = packet::terminal(run(&mut r, LIMIT));
            assert!(output.starts_with("stop "), "{output}");
            assert_eq!(r.sim.sent.len(), if f == Fault::Ignore { 8 } else { 6 });
        }
    }
}
