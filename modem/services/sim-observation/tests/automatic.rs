// SPDX-License-Identifier: MIT
//! Real Sidecar, synthetic settings responses and a read-only publication sink.
#[path = "automatic/cases.rs"]
mod cases;
use a22x_sim_observation::*;
use cases::{Case, CLEAR, FLAG, IDLE, KEY, LTE, START};
use std::num::NonZeroU32;
const HEALTH: Health = Health {
    first_ms: 8,
    blocked: Some(0),
    error: 0,
    stop: 0,
    finished: 0,
};
const OWNER: Binding = Binding {
    slot: Slot::Two,
    generation: 7,
};
fn ctx(t: u64) -> Context {
    Context {
        binding: OWNER,
        radio_on: true,
        clocks: Clocks {
            boottime_ns: t,
            monotonic_ns: t - 1_000_000_000,
        },
    }
}
struct Rows(&'static str, usize);
impl Source for Rows {
    fn read(&mut self, node: Node, out: &mut [u8]) -> Result<Option<usize>, Fault> {
        let s=match node{
        Node::V2=>{self.1+=1;self.0},
        Node::Guard=>"t_first=8 error=0 stop=0 finished=0 blocked=0",
        Node::Cards=>"SIM1 NO_REPORT events=0 latest=NO_REPORT query=NOT_SENT\nSIM2 READY events=2 latest=READY query=NOT_SENT\n",
        _=>panic!(),
    };
        out[..s.len()].copy_from_slice(s.as_bytes());
        Ok(Some(s.len()))
    }
}
#[derive(Default)]
struct Port {
    handles: u32,
    removed: usize,
    seen: IncomingObservation,
    reads: u32,
    fallback: u32,
    polls: u32,
    closed: u32,
    signals: Vec<String>,
    reject: bool,
}
impl Publisher for Port {
    fn register(
        &mut self,
        bus: u64,
        _: &Interface,
        xml: &str,
        layers: Layers,
    ) -> Result<NonZeroU32, Error> {
        assert_eq!(bus, 1);
        assert!(!xml.contains("<method"));
        assert_eq!(layers, Layers::default());
        self.handles += 1;
        NonZeroU32::new(self.handles).ok_or(Error::Protocol)
    }
    fn unregister(&mut self, _: u64, _: NonZeroU32) {
        self.removed += 1;
    }
    fn emit(&mut self, bus: u64, signal: Signal<'_>) -> Result<(), Error> {
        assert_eq!(bus, 1);
        self.signals.push(match signal {
            Signal::Added(_) => "add".to_string(),
            Signal::Changed {
                path,
                name,
                properties,
            } => {
                assert!(matches!(
                    (path, name),
                    (MODEM2, MM_MODEM) | (MODEM2, MM_3GPP) | (SIM2, MM_SIM)
                ));
                let mut labels = properties.iter().map(|p| p.0).collect::<Vec<_>>();
                labels.sort();
                labels.join("+")
            }
            Signal::StateChanged {
                before,
                after,
                reason,
            } => format!("state/{before}/{after}/{reason}"),
            Signal::Removed(_) => "remove".to_string(),
        });
        if self.reject {
            return Err(Error::Aborted);
        }
        Ok(())
    }
    fn layers(&self) -> Layers {
        Layers {
            plane: true,
            services: true,
        }
    }
    fn overlay(&mut self, _: Layer, _: &mut Objects, _: bool) -> Result<(), Error> {
        panic!()
    }
}
impl ReceiverPort for Port {
    fn signal(&mut self, _: Binding, _: Snapshot) -> Result<Option<SignalRecord<'_>>, Error> {
        self.reads += 1;
        Ok(None)
    }
    fn lane(&mut self, _: Binding, _: Snapshot) -> Option<SignalRecord<'_>> {
        self.fallback += 1;
        None
    }
    fn incoming(&self) -> IncomingObservation {
        self.seen
    }
    fn poll_incoming(&mut self) -> Result<(), Error> {
        self.polls += 1;
        Ok(())
    }
    fn close_incoming(&mut self) {
        self.closed += 1;
        self.seen = IncomingObservation::default();
    }
}
fn launched(row: &'static str) -> (AutomaticCard, Rows, Port) {
    let mut line = AutomaticCard::new(KEY, Some("1"), Some(FLAG), || START);
    let mut rows = Rows(row, 0);
    let mut port = Port::default();
    line.observe(ctx(START), 1, HEALTH, &mut rows, &mut port);
    assert_eq!(line.state(), InitialState::AwaitingPacket);
    assert_eq!((port.handles, rows.1), (3, 2));
    (line, rows, port)
}
fn report(e: Snapshot, op: u8, at: u64, pair: (u8, u8), enabled: bool) -> DomainReply {
    let mut r = DomainReply::validated(e, op, at - 2, at - 1, pair.0, pair.1);
    if op == 1 {
        r.enabled = i16::from(enabled);
        r.reg = -1;
        r.act = -1;
    }
    r
}
fn owner(t: u64, e: Snapshot) -> DisplayOwner {
    DisplayOwner {
        context: ctx(t),
        bus: 1,
        candidate: Some(e.key()),
        fence: Some((e.key().run_ns, e.key().epoch)),
        last: Some(e),
    }
}
fn voice<V>(e: Snapshot, v: &V) -> PublishedVoice<'_, V> {
    PublishedVoice {
        owner: OWNER,
        bus: 1,
        event: e,
        properties: v,
    }
}
fn value(objects: &Objects, path: &str, interface: &str, key: &str) -> i64 {
    match objects.get(path, interface, key).unwrap() {
        Value::UInt(n) => n.into(),
        Value::Int(n) => n.into(),
        Value::Flag(b) => b.into(),
        _ => panic!(),
    }
}
fn check_display(objects: &Objects) -> String {
    assert_eq!(
        objects.get(MODEM2, MM_MODEM, "Model"),
        Some(Value::Text("MT6833 · SIM 2"))
    );
    assert_eq!(
        objects.get(MODEM2, MM_MODEM, "Plugin"),
        Some(Value::Text("a22x-ipc1"))
    );
    assert_eq!(
        objects.get(MODEM2, MM_MODEM, "SupportedCapabilities"),
        Some(Value::Unsigned(&[4]))
    );
    assert_eq!(value(objects, MODEM2, MM_MODEM, "CurrentCapabilities"), 4);
    format!(
        "{}/{}/{}/{}/{}",
        value(objects, MODEM2, MM_MODEM, "State"),
        value(objects, MODEM2, MM_MODEM, "AccessTechnologies"),
        value(objects, MODEM2, MM_3GPP, "RegistrationState"),
        value(objects, SIM2, MM_SIM, "Active"),
        value(objects, MODEM2, MM_3GPP, "EnabledFacilityLocks")
    )
}
#[test]
fn start_once() {
    for &(name, key, signal, incoming) in cases::STARTS {
        let mut ticks = 0;
        let card = AutomaticCard::new(key, signal, incoming, || {
            ticks += 1;
            START
        });
        assert_eq!(card.state(), InitialState::Inactive);
        assert_eq!(card.dormant_since(), None);
        let line = card.line().state();
        assert!(
            line.previous().is_none()
                && line.current().is_none()
                && line.floor().is_none()
                && !line.interrupted()
        );
        assert_eq!(line.bus(), 0);
        assert!(!card.line().output().published());
        let e = Snapshot::parse(CLEAR.as_bytes()).unwrap();
        let empty = card.decorate(ctx(START), 1, Some(voice(e, &1)));
        assert!(empty.objects.interfaces().is_empty() && empty.voice.is_none());
        let key = line
            .selection()
            .map(|k| format!("{},{},{}", k.run_ns, k.epoch, k.card_event))
            .unwrap_or_else(|| "-".into());
        let (signal, incoming) = (card.signal_on(), card.incoming_enabled());
        assert_eq!(ticks, u8::from(signal || incoming));
        assert_eq!(
            card.started_boot_ns(),
            if signal || incoming { START } else { 0 }
        );
        println!(
            "init\t{name}\t{key}\t{}\t{}\t{}\t{ticks}\tempty",
            u8::from(signal),
            u8::from(incoming),
            card.started_boot_ns()
        );
    }
}
fn scenario(case: Case) {
    let e = Snapshot::parse(case.row.as_bytes()).unwrap();
    let (mut card, mut rows, mut port) = launched(case.row);
    let mut order = vec!["packet"];
    let mut frames = vec![check_display(card.line().output().objects())];
    let mut t = START;
    let mut response = None;
    let mut voice_state = None;
    for op in [3, 2, 1] {
        t += 10;
        let r = report(
            e,
            op,
            t,
            if op == 3 { case.ps } else { case.cs },
            case.facility,
        );
        let stage = card
            .initial(
                ctx(t),
                1,
                (case.lost != op).then_some(r),
                &mut rows,
                &mut port,
            )
            .unwrap();
        assert_eq!(stage, card.state());
        match stage {
            InitialState::AwaitingCircuit => order.push("circuit"),
            InitialState::AwaitingSetting => order.push("setting"),
            InitialState::Available(value) => {
                response = Some(value);
                let properties = (case.voice.unwrap_or_default(), false, false);
                let published = case.voice.map(|_| voice(e, &properties));
                let view = card.decorate(ctx(t), 1, published);
                assert_eq!(view.voice.is_some(), case.voice.is_some());
                if let Some(v) = view.voice {
                    assert!(std::ptr::eq(v, &properties));
                    voice_state = Some(v.0);
                }
                frames.push(check_display(&view.objects));
                order.extend(["refresh", "available"]);
            }
            InitialState::Closed => {
                order.push("unavailable");
                break;
            }
            InitialState::Inactive | InitialState::AwaitingPacket => panic!(),
        }
    }
    let dormant = card.dormant_since();
    let idle = case.lost == 0 && case.row == CLEAR && case.ps == IDLE && case.cs == IDLE;
    assert_eq!(dormant, idle.then_some((e, t)));
    assert_eq!(response, (case.lost == 0).then_some(case.facility));
    let before = rows.1;
    assert_eq!(
        before,
        2 + 2
            * (if case.lost == 0 {
                3
            } else {
                4 - case.lost as usize
            })
    );
    assert_eq!(
        card.initial(ctx(t + 1), 1, None, &mut rows, &mut port),
        None
    );
    assert_eq!(rows.1, before);
    let mode = response.map_or(-1, i32::from);
    let at = dormant.map_or(0, |(_, n)| n);
    println!(
        "initial\t{}\t{}\t{mode}\t{at}\t{}\t{}\t{}\t{}",
        case.name,
        order.join(","),
        frames.join(">"),
        voice_state.map_or(-1, i32::from),
        before / 2,
        port.signals.join(",")
    );
    port.seen.listening = true;
    card.receivers(owner(t + 1, e), &mut port);
    assert_eq!(port.polls, u32::from(!idle && case.lost == 0));
    let active = !idle && case.lost == 0;
    let direct = active && !matches!(case.name, "existing-ps" | "existing-cs");
    assert_eq!(port.reads, u32::from(direct), "{}", case.name);
    assert_eq!(port.fallback, u32::from(active), "{}", case.name);
    card.withdraw(&mut port).unwrap();
    assert_eq!(port.removed, 3);
    assert_eq!(port.closed, 1);
}
#[test]
fn initial_display_and_dormant() {
    for case in cases::cases() {
        scenario(case)
    }
}
#[test]
fn invalid_receipt_cannot_restart_or_attach_voice() {
    let e = Snapshot::parse(CLEAR.as_bytes()).unwrap();
    for fault in 0..15 {
        let (mut card, mut rows, mut port) = launched(CLEAR);
        let mut t = START;
        for op in [3, 2] {
            t += 10;
            card.initial(
                ctx(t),
                1,
                Some(report(e, op, t, IDLE, false)),
                &mut rows,
                &mut port,
            )
            .unwrap();
        }
        t += 10;
        let mut context = ctx(t);
        let mut bus = 1;
        let mut r = report(e, 1, t, IDLE, false);
        match fault {
            0 => r.enabled = -1,
            1 => r.fenced = 1,
            2 => r.channel = 193,
            3 => r.phase = 1,
            4 => r.op = 2,
            5 => r.issued = START,
            6 => r.observed = t + 1,
            7 => r.key.epoch += 1,
            8 => context.binding.generation += 1,
            9 => context.radio_on = false,
            10 => context.clocks.boottime_ns += 100_000_000,
            11 => bus = 2,
            12 => rows.0 = LTE,
            13 => context = ctx(t + 4_000_000_000),
            14 => r.reg = 1,
            _ => panic!(),
        }
        assert_eq!(
            card.initial(context, bus, Some(r), &mut rows, &mut port),
            Some(InitialState::Closed)
        );
        assert_eq!(card.dormant_since(), None);
        assert!(!card.incoming_enabled());
        let n = rows.1;
        card.observe(ctx(t + 1), 1, HEALTH, &mut rows, &mut port);
        assert!(card
            .initial(
                ctx(t + 1),
                1,
                Some(report(e, 1, t, IDLE, false)),
                &mut rows,
                &mut port
            )
            .is_none());
        assert_eq!(rows.1, n);
        assert!(card
            .decorate(ctx(t + 1), 1, Some(voice(e, &1)))
            .voice
            .is_none());
    }
}
#[test]
fn no_reentry_after_owner_or_selection_loss() {
    let e = Snapshot::parse(CLEAR.as_bytes()).unwrap();
    let other = Snapshot::parse(LTE.as_bytes()).unwrap();
    let (mut card, mut rows, mut port) = launched(CLEAR);
    let mut v = voice(e, &1);
    v.bus = 2;
    assert!(card.decorate(ctx(START), 1, Some(v)).voice.is_none());
    assert!(card
        .decorate(ctx(START), 1, Some(voice(other, &1)))
        .voice
        .is_none());
    let mut v = voice(e, &1);
    v.owner.generation += 1;
    assert!(card.decorate(ctx(START), 1, Some(v)).voice.is_none());
    let mut stale = owner(START + 10, e);
    stale.candidate = None;
    port.seen.listening = true;
    card.receivers(stale, &mut port);
    assert_eq!((port.closed, card.state()), (1, InitialState::Closed));
    let n = rows.1;
    card.observe(ctx(START + 11), 1, HEALTH, &mut rows, &mut port);
    card.receivers(owner(START + 12, e), &mut port);
    assert_eq!((rows.1, port.closed, port.polls), (n, 1, 0));
}

#[test]
fn no_transient_publication_across_replacement_or_notification_failure() {
    const NEXT:&str="version=2 run_ns=8000000 channel=195 boundary=3 card_event=4 cs_event=0 ps_event=0 epoch=2 events=4 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1\n";
    Snapshot::parse(NEXT.as_bytes()).unwrap();
    let (mut current, mut rows, mut port) = launched(CLEAR);
    rows.0 = NEXT;
    current.observe(ctx(START + 10), 1, HEALTH, &mut rows, &mut port);
    assert_eq!(current.state(), InitialState::Closed);
    assert_eq!(port.signals, ["add", "remove"]);
    assert_eq!((port.handles, port.removed), (3, 3));
    let mut unmatched = AutomaticCard::new(KEY, None, None, || panic!());
    let mut blank = Port::default();
    unmatched.observe(ctx(START + 11), 1, HEALTH, &mut rows, &mut blank);
    assert!(blank.signals.is_empty());
    assert_eq!(blank.handles, 0);
    let (mut card, mut rows, mut port) = launched(CLEAR);
    let event = Snapshot::parse(CLEAR.as_bytes()).unwrap();
    let mut t = START;
    for op in [3, 2, 1] {
        t += 10;
        port.reject = op == 1;
        card.initial(
            ctx(t),
            1,
            Some(report(event, op, t, IDLE, true)),
            &mut rows,
            &mut port,
        )
        .unwrap();
    }
    assert_eq!(card.state(), InitialState::Closed);
    assert_eq!(port.signals, ["add", "EnabledFacilityLocks", "remove"]);
    assert_eq!(port.removed, 3);
    assert!(!card.line().output().published());
    assert!(card
        .initial(ctx(t + 1), 1, None, &mut rows, &mut port)
        .is_none());
    assert_eq!(port.signals.len(), 3);
}
