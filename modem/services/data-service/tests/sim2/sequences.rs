//! Print actual public policy decisions for sim2/compare.rs. No daemon is started
//! except the inherited synthetic fixture's isolated, address-specific bus.
use super::*;
use bearer::Success;
use mm::{Arguments, Route, Signal, View};
use net::nm::Value as V;
const M: &str = mm::MODEM;
const B: &str = mm::BEARER;
const SIMPLE: &str = mm::SIMPLE;
const P: &str = MODEMS[1];
const B2: &str = bearer::BEARER2;
fn row(group: &str, key: &str, v: impl std::fmt::Display) {
    println!("SIM2\t{group}\t{key}\t{v}")
}
fn result(u: &Update, serial: u64) -> String {
    let mut replies = u.replies.iter().filter(|r| r.serial == serial);
    let status = match replies.next().map(|r| r.result) {
        Some(Ok(Success::Path(p))) => p.to_owned(),
        Some(Ok(Success::Empty)) => "void".into(),
        Some(Err(e)) => e.mm().to_owned(),
        None => "waiting".into(),
    };
    assert!(replies.next().is_none());
    status
}
fn number(s: Option<Slot>) -> &'static str {
    match s {
        Some(Slot::One) => "1",
        Some(Slot::Two) => "2",
        None => "-",
    }
}
fn view(v: View, k: &str) {
    let p = v.ports()[0];
    row(
        "view",
        k,
        format!(
            "{},{},{},{},{},{},{},{},{},{}",
            v.visible,
            v.config.connected(),
            v.state,
            v.port(),
            p.0,
            p.1,
            v.max_bearers,
            v.max_active_bearers,
            v.supported_ip_families,
            v.active_path().iter().count()
        ),
    );
}
fn signals(old: View, new: View, exported: bool, k: &str) {
    let keys = |props: &[(bool, &str)]| {
        props
            .iter()
            .filter(|x| x.0)
            .map(|x| x.1)
            .collect::<Vec<_>>()
            .join(",")
    };
    let mut parts = Vec::new();
    for change in new.changes(old, exported).unwrap() {
        match change {
            Signal::Bearer(b) => parts.push(format!(
                "{}:PropertiesChanged:{}",
                new.bearer_path(),
                keys(&[
                    (b.connected, "Connected"),
                    (b.interface, "Interface"),
                    (b.ipv4, "Ip4Config"),
                    (b.ipv6, "Ip6Config"),
                    (b.properties, "Properties")
                ])
            )),
            Signal::Modem { bearers, state } => parts.push(format!(
                "{P}:PropertiesChanged:{}",
                keys(&[(bearers, "Bearers"), (state, "State")])
            )),
            Signal::StateChanged { before, after } => {
                parts.push(format!("{P}:StateChanged:{before},{after},0"))
            }
        }
    }
    row("signals", k, parts.join("|"));
}
fn schema(path: &str, iface: &str) -> String {
    mm::members(path, iface)
        .iter()
        .map(|m| format!("{}({}){}", m.name, m.input, m.output))
        .collect::<Vec<_>>()
        .join(",")
}
fn req(path: &str, iface: &str, method: &str, args: Arguments<'_>) -> Result<Request, Error> {
    match mm::route(path, iface, method, args)? {
        Route::Request(req) => Ok(req),
        _ => panic!("expected request"),
    }
}
fn simple() -> Request {
    req(
        P,
        SIMPLE,
        "Connect",
        Arguments::Fields(&[("ip-type", bearer::Value::U32(2))]),
    )
    .unwrap()
}
fn observe(s: &mut Service, snapshot: Snapshot) -> Update {
    s.observe(TWO, snapshot.files.now_ns, snapshot).unwrap()
}
fn apply(bus: &mut Bus, request: Request, serial: u64) -> Update {
    let u = bus
        .service
        .prepare(TWO, serial, S, request, &bus.nm.unique_name())
        .unwrap();
    assert!(u.replies.is_empty());
    let operation = bus.drive(S).effects.pop().unwrap().operation();
    bus.service
        .complete(operation, S, Outcome::Confirmed, cut(S, TWO, TWO))
        .unwrap()
}
#[test]
fn projection() {
    let mut bus = Bus::new(Slot::Two);
    bus.observe(S, TWO, TWO);
    let v = bus.service.projection(TWO).unwrap();
    let primary = bus.service.projection(ONE).unwrap();
    view(v, "initial");
    let ports = primary.ports();
    row(
        "init",
        "ports",
        format!(
            "{},{},{},{},{}",
            primary.port(),
            ports[0].0,
            ports[0].1,
            ports[1].0,
            ports[1].1
        ),
    );
    row(
        "init",
        "policy",
        format!(
            "{},{},{}",
            number(bus.service.selected()),
            bus.service.pending().is_some(),
            v.config.connected()
        ),
    );
    for (name, slot) in [("primary", primary), ("secondary", v)] {
        assert_eq!(slot.sim_identifier, "");
        row("identity", name, slot.sim_identifier);
    }
    let exported = mm::secondary_bearer();
    assert_eq!(exported.path, v.bearer_path());
    assert_eq!(
        exported.methods,
        mm::members(exported.path, exported.interface)
    );
    row(
        "export",
        "bearer",
        format!(
            "{},{},{}",
            exported.path,
            exported.interface,
            schema(exported.path, exported.interface)
        ),
    );
    let props = exported
        .read_only
        .iter()
        .map(|(name, sig)| format!("{name}:{sig}:read"))
        .collect::<Vec<_>>();
    row("export", "properties", props.join(","));
    for (key, path, iface) in [
        ("MODEM2", P, M),
        ("MODEM2", P, SIMPLE),
        ("MODEM", MODEMS[0], M),
        ("MODEM2", P, "other"),
    ] {
        row("schema", &format!("{key}-{iface}"), schema(path, iface));
    }
    for state in [0, 2, 7, 8] {
        let mut sample = cut(S, TWO, TWO);
        sample.lines[1].as_mut().unwrap().state = state;
        let _ = observe(&mut bus.service, sample);
        view(
            bus.service.projection(TWO).unwrap(),
            &format!("base{state}"),
        );
    }
    for (key, path, iface, name) in [
        ("MODEM", MODEMS[0], "no", "Connect"),
        ("MODEM2", P, M, "Enable"),
        ("MODEM2", P, "unrelated", "ListBearers"),
        ("MODEM2", P, M, "ListBearers"),
        ("MODEM2", P, SIMPLE, "Unknown"),
        ("BEARER2", B2, B, "Unknown"),
    ] {
        let routed = match mm::route(path, iface, name, Arguments::Empty) {
            Ok(Route::Fallback) => "fallback".into(),
            Ok(Route::Bearers) => format!(
                "{:?}",
                bus.service
                    .bearer()
                    .list_bearers(Slot::Two)
                    .collect::<Vec<_>>()
            ),
            Err(e) => format!("{e:?}"),
            _ => panic!(),
        };
        row("handler", &format!("{key}-{name}-{iface}"), routed);
    }
    let bad = [("ip-type", bearer::Value::U32(3))];
    let unsupported = [("ip-type", bearer::Value::U32(8))];
    for (i, (iface, name, args, k)) in [
        (M, "DeleteBearer", Arguments::Path("/"), "delete-other"),
        (M, "DeleteBearer", Arguments::Path(B2), "delete"),
        (M, "CreateBearer", Arguments::Fields(&[]), "create"),
        (SIMPLE, "Connect", Arguments::Fields(&bad), "bad-family"),
        (
            SIMPLE,
            "Connect",
            Arguments::Fields(&unsupported),
            "unsupported",
        ),
        (SIMPLE, "Disconnect", Arguments::Path("/other"), "wrong"),
        (SIMPLE, "Disconnect", Arguments::Path("/"), "all"),
        (SIMPLE, "Disconnect", Arguments::Path(B2), "specific"),
    ]
    .into_iter()
    .enumerate()
    {
        let serial = i as u64 + 1;
        let res = req(P, iface, name, args).and_then(|req| {
            bus.service
                .prepare(TWO, serial, S, req, &bus.nm.unique_name())
        });
        row(
            "calls",
            k,
            match res {
                Err(e) => format!("{e:?}"),
                Ok(u) => result(&u, serial),
            },
        );
    }
    assert_eq!(
        mm::route(P, SIMPLE, "GetStatus", Arguments::Empty),
        Ok(Route::Status)
    );
    let status = bearer::simple_status(bearer::StatusInput {
        state: v.state,
        registration: Some(1),
        operator_code: "test-network",
        ..Default::default()
    });
    assert_eq!(status.current_bands, None);
    assert_eq!(status.operator_name, None);
    let (quality, current) = status.signal_quality.unwrap();
    row(
        "calls",
        "status",
        format!(
            "{},{},{},{quality},{current},{}",
            status.state,
            status.registration.unwrap(),
            status.access_technologies.unwrap(),
            status.operator_code.unwrap()
        ),
    );
    let inv = apply(&mut bus, simple(), 10);
    row("calls", "connect", result(&inv, 10));
    let up = bus.service.projection(TWO).unwrap();
    let cfg = up.config;
    let ip = cfg.ipv6.unwrap();
    row(
        "calls",
        "config",
        format!(
            "{},{},{},{},{},{},{}",
            cfg.interface,
            cfg.family.unwrap() as u32,
            ip.address,
            ip.prefix,
            ip.gateway.unwrap(),
            ip.mtu,
            if cfg.ipv4.is_some() { 2 } else { 0 }
        ),
    );
    view(up, "connected");
    signals(v, up, true, "published");
    row(
        "calls",
        "list",
        bus.service.bearer().list_bearers(Slot::Two).next().unwrap(),
    );
    signals(up, bus.service.projection(TWO).unwrap(), true, "stable");
    let disconnect = req(B2, B, "Disconnect", Arguments::Empty).unwrap();
    row(
        "calls",
        "release",
        result(
            &bus.service.prepare(TWO, 11, S, disconnect, "").unwrap(),
            11,
        ),
    );
    let down = bus.service.projection(TWO).unwrap();
    signals(up, down, true, "withdrawn");
    view(down, "released");
    row(
        "withdraw",
        "again",
        bus.service
            .prepare(TWO, 12, S, disconnect, "")
            .unwrap()
            .changed,
    );
    signals(down, bus.service.projection(TWO).unwrap(), true, "repeat");
    row(
        "calls",
        "bearer",
        result(
            &apply(
                &mut bus,
                req(B2, B, "Connect", Arguments::Empty).unwrap(),
                13,
            ),
            13,
        ),
    );
    let again = bus.service.projection(TWO).unwrap();
    signals(down, again, false, "unexported");
    let mut hidden = cut(S, TWO, TWO);
    hidden.lines[1].as_mut().unwrap().visible = false;
    let _ = observe(&mut bus.service, hidden);
    let h = bus.service.projection(TWO).unwrap();
    row("view", "detached", h.visible);
    signals(h, h, true, "detached");
    assert_eq!(primary.changes(h, true), Err(Error::Stale));
    let _ = bus.service.interrupt(TWO).unwrap();
    assert!(matches!(bus.service.projection(TWO), Err(Error::Stale)));
    use net::Setting::{Invalid, Missing, Text};
    for (k, v) in [
        ("one", Text("1")),
        ("two", Text("2")),
        ("space", Text(" \n2 \t")),
        ("invalid", Text("3")),
        ("empty", Text("")),
        ("absent", Missing),
        ("io", Invalid),
    ] {
        row("file", k, number(v.explicit()));
    }
}

use net::PreparationStage::{Confirming, Initial, Rechecking, Setup, Waiting};
fn transition(bus: &mut Bus, scenario: &str) -> Update {
    let apn = net::Apn::new(6, "example", "", "").unwrap();
    let mut swap = bus
        .service
        .confirm(TWO, 11 * S, cut(11 * S, TWO, ONE), Some(apn))
        .unwrap();
    let Some(Effect::Switch { op, .. }) = swap.effects.pop() else {
        panic!("missing switch")
    };
    let out = bus
        .service
        .complete(op, 11 * S, Outcome::Confirmed, cut(11 * S, TWO, TWO))
        .unwrap();
    assert!(out.effects.is_empty() && out.replies.is_empty());
    bus.observe(13 * S - 1000, TWO, TWO);
    let u = bus.drive(13 * S - 1000);
    assert!(u.effects.is_empty() && u.replies.is_empty());
    if scenario == "before" {
        return u;
    }
    bus.observe(13 * S, TWO, TWO);
    match scenario {
        "profile" => bus.mock.version += 1,
        "gone" => bus.mock.state = 30,
        "during" | "session" => {
            let u = bus.drive_until(13 * S, Some(Confirming));
            assert!(u.replies.is_empty() && u.effects.is_empty());
            let retained = bus.service.retained().unwrap();
            assert_eq!(retained.stage, Confirming);
            let u = if scenario == "session" {
                let mut s = cut(13 * S, TWO, TWO);
                s.files.session = None;
                observe(&mut bus.service, s)
            } else {
                bus.service.cancel_activation(retained.op, 13 * S).unwrap()
            };
            let late = bus.drive(13 * S);
            assert!(late.effects.is_empty());
            if u.replies.is_empty() {
                return late;
            }
            assert!(late.replies.is_empty());
            return u;
        }
        _ => (),
    }
    let u = bus.drive(13 * S);
    if !u.replies.is_empty() {
        return u;
    }
    let op = setup(u, TWO, 1);
    assert_eq!(bus.service.retained().unwrap().stage, Setup);
    let outcome = if scenario == "failed" {
        Outcome::Rejected
    } else {
        Outcome::Confirmed
    };
    let u = bus
        .service
        .complete(op, 14 * S, outcome, cut(14 * S, TWO, TWO))
        .unwrap();
    if !u.replies.is_empty() {
        return u;
    }
    assert_eq!(bus.service.retained().unwrap().stage, Rechecking);
    bus.drive(14 * S)
}
#[test]
fn retained_invocation() {
    for scenario in [
        "normal",
        "before",
        "changed",
        "session",
        "gone",
        "profile",
        "owner",
        "blocked",
        "invisible",
        "selection",
        "radio",
        "expired",
        "cancel",
        "during",
        "disconnect",
        "duplicate",
        "failed",
        "late",
    ] {
        let mut bus = Bus::new(Slot::Two);
        bus.observe(S, TWO, ONE);
        let begin = bus
            .service
            .prepare(TWO, 1, S, simple(), &bus.nm.unique_name())
            .unwrap();
        assert!(begin.replies.is_empty() && begin.effects.is_empty());
        let reply = bus.drive_until(S, Some(Initial));
        let p = bus.service.retained().unwrap();
        assert_eq!(p.stage, Initial);
        if scenario == "normal" {
            row(
                "retained",
                "initial",
                format!(
                    "{},{},{},{}",
                    p.stage == Initial,
                    p.stage == Waiting,
                    p.expires_ns / S,
                    result(&reply, 1)
                ),
            );
        }
        let u = if scenario == "late" {
            let u = bus.service.cancel_activation(p.op, S).unwrap();
            let late = bus.drive(S);
            assert!(late.replies.is_empty() && late.effects.is_empty());
            u
        } else {
            let reply = bus.drive(S);
            let current = bus.service.retained().unwrap();
            assert_eq!(current.stage, Waiting);
            if scenario == "normal" {
                row(
                    "retained",
                    "waiting",
                    format!(
                        "{},{},{},{}",
                        current.stage == Initial,
                        current.stage == Waiting,
                        current.op == p.op,
                        result(&reply, 1)
                    ),
                );
            }
            match scenario {
                "cancel" | "blocked" => {
                    assert!(matches!(
                        bus.service
                            .cancel_activation(Operation { serial: 2, ..p.op }, 2 * S),
                        Err(Error::Stale)
                    ));
                    let u = bus.service.cancel_activation(p.op, 2 * S).unwrap();
                    assert!(matches!(
                        bus.service.cancel_activation(p.op, 2 * S),
                        Err(Error::Stale)
                    ));
                    u
                }
                "changed" => bus.service.interrupt(TWO).unwrap(),
                "owner" => bus.service.reset(2 * S).unwrap(),
                "expired" => observe(&mut bus.service, cut(101 * S, TWO, ONE)),
                "invisible" | "selection" | "radio" => {
                    let mut s = cut(2 * S, if scenario == "selection" { ONE } else { TWO }, ONE);
                    if scenario == "invisible" {
                        s.lines[1].as_mut().unwrap().visible = false;
                    }
                    if scenario == "radio" {
                        s.files.radio_on = false;
                    }
                    observe(&mut bus.service, s)
                }
                "disconnect" => {
                    let req = req(P, SIMPLE, "Disconnect", Arguments::Path("/")).unwrap();
                    let u = bus.service.prepare(TWO, 2, 2 * S, req, "").unwrap();
                    row("retained", "disconnect-request", result(&u, 2));
                    u
                }
                _ => {
                    if scenario == "duplicate" {
                        let e = bus
                            .service
                            .prepare(TWO, 2, S, simple(), &bus.nm.unique_name())
                            .err()
                            .unwrap();
                        row("retained", "duplicate-request", e.mm());
                    }
                    transition(&mut bus, scenario)
                }
            }
        };
        let held = bus.service.retained();
        row(
            "activation",
            scenario,
            format!(
                "{},{},{},{}",
                result(&u, 1),
                bus.service.bearer().connected(Slot::Two),
                held.is_some(),
                held.is_some_and(|r| r.op == p.op)
            ),
        );
        assert_eq!(
            u.replies.iter().filter(|r| r.serial == 1).count(),
            usize::from(scenario != "before"),
            "{scenario}"
        );
        assert_eq!(bus.mock.writes, 0);
        assert!(u.effects.is_empty());
        assert!(!bus.service.bearer().connected(Slot::One));
    }
}
#[test]
fn no_replay_after_abandoned_or_uncertain_setup() {
    for unknown in [false, true] {
        let mut bus = Bus::new(Slot::Two);
        let op = held_setup(&mut bus);
        let u = if unknown {
            bus.service
                .complete(op, 14 * S, Outcome::Unknown, cut(14 * S, TWO, TWO))
                .unwrap()
        } else {
            bus.service.cancel_activation(op, 14 * S).unwrap()
        };
        assert_eq!(u.replies.len(), 1);
        assert!(u.replies[0].result.is_err());
        assert_eq!(bus.service.uncertain(), Some(op));
        assert!(matches!(
            bus.service
                .complete(op, 15 * S, Outcome::Confirmed, cut(15 * S, TWO, TWO)),
            Err(Error::Stale)
        ));
        for (i, b) in [ONE, TWO].into_iter().enumerate() {
            let _ = bus.service.observe(b, 16 * S, cut(16 * S, b, b)).unwrap();
            assert!(matches!(
                bus.service
                    .prepare(b, 2 + i as u64, 16 * S, simple(), "caller"),
                Err(Error::WrongState)
            ));
            let o = bus
                .service
                .step(&bus.conn, &bus.mm.unique_name(), 16 * S)
                .unwrap();
            assert!(o.effects.is_empty() && o.replies.is_empty());
            assert!(!bus.service.bearer().connected(b.slot));
        }
        assert_eq!(bus.mock.writes, 0);
    }
}

fn snap(binding: Binding) -> bearer::Snapshot {
    let s = cut(S, binding, binding);
    bearer::Snapshot {
        selected: s.files.selected,
        owner: s.files.owner,
        mobile_enabled: true,
        radio_on: true,
        visible: true,
        present: true,
        peer_idle: true,
        held: false,
        registration: s.lines[binding.slot as usize]
            .as_ref()
            .unwrap()
            .registration,
        session: s.files.session,
        dns64: s.files.dns64,
        nm_caller: false,
        mms_present: false,
        reconnect_pending: false,
    }
}
fn sample(state: &mut bearer::State, b: Binding, now: u64, s: bearer::Snapshot) -> bearer::Update {
    state.observe(b, now, bearer::Event::Snapshot(s)).unwrap()
}
fn activate(state: &mut bearer::State, b: Binding) {
    let s = snap(b);
    let _ = sample(state, b, S, s);
    let u = state.prepare(b, 1, S, simple()).unwrap();
    assert!(matches!(u.action, Some(bearer::Action::Setup { .. })));
    let u = state
        .observe(
            b,
            S,
            bearer::Event::Completed {
                serial: 1,
                outcome: Outcome::Confirmed,
                activation: None,
                snapshot: s,
            },
        )
        .unwrap();
    assert_eq!(u.published, Some(b.slot));
}
#[test]
fn shared_lane() {
    for (k, (b, other)) in [(ONE, TWO), (TWO, ONE)].into_iter().enumerate() {
        for which in ["busy", "idle", "wrong-device", "unknown"] {
            let dev = if which == "wrong-device" { b } else { other };
            let state = if which == "idle" {
                30
            } else if dev == TWO {
                40
            } else {
                100
            };
            let root = &[("Devices", V::Paths(&[DEVICE]))];
            let docs = [net::nm::Device {
                path: DEVICE,
                props: &[
                    ("Udi", V::Text(MODEMS[dev.slot as usize])),
                    ("State", V::U32(state)),
                ],
                modem: &[],
            }];
            let idle = net::nm::peer_idle(
                other.slot,
                root,
                if which == "unknown" { &[] } else { &docs },
            );
            row("peer", &format!("{k}-{which}"), !idle);
        }
        for which in ["ok", "wrong", "other", "flight", "off", "settle", "busy"] {
            let mut state = bearer::State::default();
            let mut s = snap(b);
            match which {
                "wrong" => s.owner = None,
                "flight" => s.radio_on = false,
                "off" => s.mobile_enabled = false,
                "busy" => s.peer_idle = false,
                "settle" => {
                    let _ = sample(&mut state, other, 0, snap(other));
                    let _ = state.observe(other, 0, bearer::Event::Switched).unwrap();
                }
                _ => (),
            }
            let _ = sample(&mut state, b, S, s);
            if which == "other" {
                activate(&mut state, other);
            }
            let ok = state.prepare(b, 2, S, Request::BearerConnect).is_ok();
            row("require", &format!("{k}-{which}"), ok);
        }
    }
    use mm::Refusal::{DataOff, PeerBusy};
    let mut rs = mm::Refusals::default();
    for (i, (b, reason)) in [
        (ONE, PeerBusy),
        (ONE, PeerBusy),
        (TWO, PeerBusy),
        (TWO, DataOff),
    ]
    .into_iter()
    .enumerate()
    {
        row("refusal", &i.to_string(), rs.changed(b, reason));
    }
    rs.clear();
    assert!(rs.changed(TWO, DataOff));
    for which in [
        "stable", "address", "hidden", "switch", "session", "radio", "missing",
    ] {
        let mut state = bearer::State::default();
        activate(&mut state, TWO);
        let mut s = snap(TWO);
        match which {
            "address" => s.session = Some(bearer::Session::parse("test 2001:db8::2").unwrap()),
            "hidden" => s.visible = false,
            "switch" => s.owner = None,
            "session" | "missing" => s.session = None,
            "radio" => s.radio_on = false,
            _ => (),
        }
        let u = sample(&mut state, TWO, 2 * S, s);
        let up = state.connected(Slot::Two);
        let immediate = matches!(u.reconnect,Some(bearer::Reconnect::Schedule{slot:Slot::Two,delay_ns}) if delay_ns==3*S);
        s.visible = true;
        s.reconnect_pending = immediate;
        let next = sample(&mut state, TWO, 3 * S, s);
        let scheduled = matches!(next.reconnect,Some(bearer::Reconnect::Schedule{slot:Slot::Two,delay_ns}) if delay_ns==3*S);
        row(
            "poll",
            which,
            format!("{up},{immediate},{}", immediate || scheduled),
        );
    }
    let mut bus = Bus::new(Slot::One);
    bus.observe(S, ONE, ONE);
    let op = setup(bus.connect(ONE, 1, S), ONE, 1);
    let done = bus
        .service
        .complete(op, S, Outcome::Confirmed, cut(S, ONE, ONE))
        .unwrap();
    assert!(done.replies[0].result.is_ok());
    let mut after = cut(2 * S, TWO, ONE);
    let u = observe(&mut bus.service, after.clone());
    let view = bus.service.projection(ONE).unwrap();
    row(
        "primary",
        "withdraw",
        format!(
            "{},{},{},{}",
            view.config.connected(),
            view.state,
            !u.primary_down,
            u.forget_primary
        ),
    );
    after.files.session = None;
    let _ = observe(&mut bus.service, after);
    for (i, (old, next)) in [(ONE, TWO), (TWO, ONE)].into_iter().enumerate() {
        for busy in [true, false] {
            let mut state = bearer::State::default();
            let _ = sample(&mut state, old, S, snap(old));
            let _ = state.observe(old, S, bearer::Event::Switched).unwrap();
            let mut s = snap(next);
            s.peer_idle = !busy;
            let mut n = 0;
            let mut pending = false;
            for (ms, key) in [(8999, "8.999"), (9000, "9"), (10000, "10")] {
                let u = sample(&mut state, next, ms * 1_000_000, s);
                n += usize::from(u.peer_disconnect == Some(old.slot));
                pending |= matches!(u.reconnect,Some(bearer::Reconnect::Schedule{slot,delay_ns}) if slot==next.slot&&delay_ns==3*S);
                row(
                    "switched",
                    &format!("{i}-{busy}-{key}"),
                    format!("{n},{pending}"),
                );
            }
            assert!(n <= 1);
        }
    }
}

fn initial(slot: Slot) -> net::Setting<'static> {
    net::Setting::Text(number(Some(slot)))
}
fn choice(
    settings: &mut net::Settings,
    slot: Binding,
    auto: bool,
    high: bool,
    existing: net::Setting<'_>,
) -> Option<net::Store> {
    let i = slot.slot as usize;
    let read = settings.poll(slot, 1, S, true).unwrap().unwrap();
    let entries = [net::nm::Connection {
        path: PATH,
        version: 4,
        rechecked: Some(4),
        sections: &[
            (
                "connection",
                &[
                    ("type", V::Text("gsm")),
                    ("autoconnect", V::Bool(auto)),
                    ("interface-name", V::Text(PORTS[i])),
                ],
            ),
            ("gsm", &[("device-id", V::Text(DEVICE_IDS[i]))]),
            (
                "ipv4",
                &[
                    ("method", V::Text("auto")),
                    ("route-metric", V::I64(if high { 1040 } else { 1050 })),
                ],
            ),
        ],
    }];
    settings
        .complete(
            read,
            S,
            net::nm_choice(":1.19", &entries, ":1.19"),
            existing,
        )
        .unwrap()
}
#[test]
fn settings() {
    for (i, (b, other)) in [(ONE, TWO), (TWO, ONE)].into_iter().enumerate() {
        for which in ["on", "low", "off", "failed", "same", "again"] {
            let file = initial(other.slot);
            let mut s = net::Settings::new(if which == "same" {
                initial(b.slot)
            } else {
                file
            });
            let write = choice(&mut s, b, which != "off", which != "low", file);
            let mut applied = 0;
            if let Some(w) = write {
                assert_eq!(w.selected, b.slot);
                let result = if which == "failed" {
                    Outcome::Rejected
                } else {
                    applied += 1;
                    Outcome::Confirmed
                };
                s.stored(w.op, result).unwrap();
            }
            if which == "again" {
                let op = s.poll(b, 2, 31 * S, true).unwrap().unwrap();
                assert!(s.complete(op, 31 * S, Err(Error::Protocol), file).is_err());
            }
            let target = s.reconnect_target(b.slot).map_or_else(
                || "-".into(),
                |t| format!("{}:{}", t.interface, t.path.unwrap()),
            );
            let state = bearer::State::default();
            row(
                "apply",
                &format!("{i}-{which}"),
                format!(
                    "{},{},{applied}",
                    number(s.derived()),
                    s.enabled()[i].unwrap()
                ),
            );
            row(
                "target",
                &format!("{i}-{which}"),
                format!("{target},{}", state.connected(b.slot)),
            );
        }
        let pending = net::Settings::new(initial(b.slot));
        let empty = pending.reconnect_target(b.slot);
        row(
            "target",
            &format!("{i}-unset"),
            format!("{},{}", empty.unwrap().interface, empty.is_some()),
        );
    }
    let file = initial(Slot::Two);
    let mut s = net::Settings::new(file);
    let op = s.poll(TWO, 1, S, true).unwrap().unwrap();
    let mut reads = 1;
    let mut timers = 0;
    for t in [1000, 1400, 1800] {
        let old = s.deadline_ns();
        s.changed(t * 1_000_000);
        timers += usize::from(old != s.deadline_ns());
    }
    row(
        "timer",
        "coalesced",
        format!("{timers},{}", (s.deadline_ns().unwrap() - S) / 1_000_000),
    );
    let now = 2500 * 1_000_000;
    let quiet = s.poll(TWO, 2, now, true).unwrap().is_some();
    reads += usize::from(quiet);
    row("timer", "quiet", format!("{quiet},{reads}"));
    let empty = || net::nm_choice(":1.19", &[], ":1.19");
    assert!(s.complete(op, now, empty(), file).unwrap().is_none());
    let mut serial = 2;
    for (key, t, bus) in [
        ("again", 2500, true),
        ("early", 32499, true),
        ("due", 32500, true),
        ("unavailable", 62500, false),
    ] {
        let at = t * 1_000_000;
        if let Some(ticket) = s.poll(TWO, serial, at, bus).unwrap() {
            reads += 1;
            serial += 1;
            assert!(s.complete(ticket, at, empty(), file).unwrap().is_none());
        }
        row("timer", key, reads);
    }
}
#[test]
fn reconnect() {
    for (k, b) in [ONE, TWO].into_iter().enumerate() {
        for which in [
            "ok",
            "up",
            "no-pdn",
            "disabled",
            "inactive",
            "blocked",
            "busy",
            "wrong-owner",
            "checking",
        ] {
            if k == 0 && which == "checking" {
                continue;
            }
            let file = initial(b.slot);
            let mut settings = net::Settings::new(file);
            if which != "inactive" {
                assert!(choice(&mut settings, b, which != "disabled", false, file).is_none());
            }
            let mut state = net::State::default();
            state.schedule_reconnect(b, S, 3 * S).unwrap();
            let mut lane = cut(S, b, b).files.lane.unwrap();
            if which == "wrong-owner" {
                lane.phase = 4;
            }
            let current = net::View {
                lane: Some(lane),
                selected: Some(b.slot),
                present: true,
                blocked: which == "blocked",
                secondary: None,
            };
            let mut times = Vec::new();
            let mut count = 0u32;
            let mut destination = "-".to_owned();
            let mut connected = [false; 2];
            connected[k] = which == "up";
            for t in [3, 4, 23, 24, 43, 44, 64] {
                let r = net::Request {
                    current,
                    settings: Some(&settings),
                    session: which != "no-pdn",
                    connected,
                    preparing: if which == "checking" {
                        net::Preparing::Checking
                    } else {
                        net::Preparing::No
                    },
                    nm_busy: which == "busy",
                    ..Default::default()
                };
                match state.prepare(b, t, t * S, r).unwrap() {
                    net::Intent::Connect { op, target } => {
                        assert_eq!(op.binding, b);
                        destination =
                            format!("{}:{}", target.interface, target.path.unwrap_or("-"));
                        count += 1;
                        let _ = state
                            .observe(
                                b,
                                t * S,
                                net::Event {
                                    serial: op.serial,
                                    outcome: Outcome::Confirmed,
                                },
                            )
                            .unwrap();
                    }
                    net::Intent::Idle => (),
                    net::Intent::Switch { .. } => panic!("unsolicited switch"),
                }
                times.push(count.to_string());
            }
            row(
                "reconnect",
                &format!("{k}-{which}"),
                format!("{}:{destination}", times.join(",")),
            );
        }
    }
}

use a22x_data_files as data_files;
use std::fs::{self, DirBuilder, File};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::PathBuf;
fn file_fixture(initial: &str, denied: bool) -> (data_files::Files, PathBuf) {
    let name = format!(
        "mm-simulated-{}-{}-{}",
        std::env::consts::ARCH,
        std::process::id(),
        INDEX.fetch_add(1, Ordering::Relaxed)
    );
    let path = std::env::temp_dir().join(name);
    DirBuilder::new().mode(0o700).create(&path).unwrap();
    for dir in ["sms", "interface", "markers", "settings"] {
        DirBuilder::new()
            .mode(0o700)
            .create(path.join(dir))
            .unwrap();
    }
    let write = |k: &str, v: &str| {
        let p = path.join(k);
        fs::write(&p, v).unwrap();
        fs::set_permissions(p, fs::Permissions::from_mode(0o600)).unwrap();
    };
    write("sms/state","pdn=5 stop=0 finished=0 blocked=0 error=0 registered=12 state=2 t_first=20 t_def=50 t_act=60 t_cfg=70 t_rs=7 t_ra=8 t_up=100\n");
    write(
        "sms/data_lane",
        &format!(
            "{}lane=0 phase=5 want=0 step=0 fail=0 switches=7\n",
            " ".repeat(128)
        ),
    );
    write("interface/ifalias", "fixture 2001:db8::1 v4=192.0.2.3\n");
    write("settings/data-sim", &format!("{initial}\n"));
    if denied {
        write("settings/data-sim.new", "held\n");
    }
    let dir = |s: &str| File::open(path.join(s)).unwrap();
    let mut files = data_files::Files::open(data_files::Config {
        sms: dir("sms"),
        settings: dir("settings"),
        interface: Some(dir("interface")),
        markers: dir("markers"),
    })
    .unwrap();
    files.bind(TWO).unwrap();
    (files, path)
}
#[test]
fn store() {
    for (key, before, to, denied) in [
        ("same", "2", TWO, false),
        ("first", "1", TWO, false),
        ("second", "2", ONE, false),
        ("denied", "2", ONE, true),
    ] {
        let (mut files, path) = file_fixture(before, denied);
        let snap = files.snapshot(S, S).unwrap();
        let target = path.join("settings/data-sim");
        let before = fs::metadata(&target).unwrap().ino();
        let op = Operation {
            binding: TWO,
            serial: 1,
        };
        let effect = data_files::Effect::Store(net::Store {
            op,
            selected: to.slot,
        });
        let receipt = files.apply(TWO, 1, S, S, effect, &snap);
        let done = receipt == Ok(Outcome::Confirmed);
        if denied {
            assert_eq!(receipt, Err(data_files::Error::Changed));
            assert_eq!(
                fs::read(path.join("settings/data-sim.new")).unwrap(),
                b"held\n"
            );
        } else {
            assert!(!path.join("settings/data-sim.new").exists())
        }
        let wrote = fs::metadata(&target).unwrap().ino() != before;
        let content = fs::read_to_string(&target).unwrap();
        row("store", key, format!("{done},{wrote},{content:?}"));
    }
}
#[test]
fn apn() {
    for kind in [2, 5, 6, 9] {
        for (i, (name, user, pw)) in [
            ("fixture", "", ""),
            ("fixture", "x", ""),
            ("fixture", "", "y"),
            ("fixture", "x", "y"),
            ("", "", ""),
            ("bad name", "", ""),
            (&"a".repeat(99), "", ""),
            (&"b".repeat(100), "", ""),
        ]
        .into_iter()
        .enumerate()
        {
            let result = match net::Apn::new(kind, name, user, pw) {
                Ok(apn) => {
                    let (mut files, path) = file_fixture("2", false);
                    let snap = files.snapshot(S, S).unwrap();
                    let op = Operation {
                        binding: TWO,
                        serial: 1,
                    };
                    let effect = data_files::Effect::Switch {
                        op,
                        from: snap.lane.unwrap(),
                        apn: Some(apn),
                    };
                    let lane = path.join("sms/data_lane");
                    let before = fs::read(&lane).unwrap();
                    assert_eq!(
                        files.apply(TWO, 1, S, S, effect, &snap),
                        Ok(Outcome::Confirmed)
                    );
                    let after = fs::read(lane).unwrap();
                    // A plain file keeps bytes past the one write. Its old
                    // lane suffix must still match beyond the write length.
                    assert_eq!(after[128..], before[128..]);
                    std::str::from_utf8(&after[..128])
                        .unwrap()
                        .trim_end_matches(' ')
                        .to_owned()
                }
                Err(Error::Unsupported | Error::InvalidArgs) => "-".into(),
                _ => panic!(),
            };
            row("apn", &format!("{kind}-{i}"), result);
        }
    }
    let (mut files, _path) = file_fixture("2", false);
    let snap = files.snapshot(S, S).unwrap();
    let op = Operation {
        binding: TWO,
        serial: 1,
    };
    let effect = data_files::Effect::Switch {
        op,
        from: snap.lane.unwrap(),
        apn: None,
    };
    row(
        "apn",
        "absent",
        files.apply(TWO, 1, S, S, effect, &snap).is_ok(),
    );
}

#[test]
fn explicit_only() {
    for (key, selected, explicit) in [
        ("explicit", Some(Slot::One), Some(Slot::One)),
        ("malformed", None, None),
        ("absent", Some(Slot::One), None),
    ] {
        let mut service = service();
        let mut sample = cut(S, ONE, TWO);
        sample.files.selected = selected;
        sample.files.explicit = explicit;
        let start = service.observe(ONE, S, sample.clone()).unwrap();
        assert!(start.effects.is_empty());
        let reply = service.confirm(ONE, S, sample, None);
        let switched = match reply {
            Ok(u) => matches!(u.effects.as_slice(),[Effect::Switch{op,..}] if op.binding==ONE),
            Err(Error::Stale) if selected.is_none() => false,
            _ => panic!("invalid observation"),
        };
        assert_eq!(switched, explicit.is_some());
        row("default", key, switched);
    }
}
