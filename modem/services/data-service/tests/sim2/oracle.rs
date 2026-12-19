//! Build this host-side helper directly with rustc --edition 2021.
//! Only the original statements selected from the pinned source are executed.
//! All timers, bus methods, paths, files and process calls are test doubles.
mod cpython;
use cpython::*;
const REF: &str = "040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9";
const S: &str = "org.freedesktop.ModemManager1.Modem.Simple";
const M: &str = "org.freedesktop.ModemManager1.Modem";
const B: &str = "org.freedesktop.ModemManager1.Bearer";

fn row(group: &str, key: &str, value: impl std::fmt::Display) {
    println!("SIM2\t{group}\t{key}\t{value}")
}
struct Fixture {
    code: R,
    support: R,
    d: R,
    env: R,
}
impl Fixture {
    fn load() -> Self {
        let path = std::env::args().nth(1).expect("pinned MM source");
        let tests = std::env::args()
            .nth(2)
            .expect("network-core/tests location");
        let sha = std::process::Command::new("sha256sum")
            .arg(&path)
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8(sha.stdout)
                .unwrap()
                .split_whitespace()
                .next(),
            Some(REF)
        );
        init();
        import("sys")
            .attr("path")
            .invoke("insert", &[&num(0), &text(&tests)]);
        let support = import("recovery_compare");
        support.invoke(
            "install",
            &[&import("pathlib").attr("Path").call(&[&text(&path)])],
        );
        let d = support.attr("d");
        let env = d.attr("M");
        env.put("__name__", &text("__main__"));
        env.put("dataclass", &import("dataclasses").attr("dataclass"));
        let ast = import("ast");
        let defs = ast
            .invoke(
                "parse",
                &[
                    &text(&std::fs::read_to_string(&path).unwrap()),
                    &text(&path),
                ],
            )
            .attr("body");
        let original = list(&[]);
        let line = |n: &R| n.attr("lineno").string().parse::<usize>().unwrap();
        let wanted = [
            97, 99, 124, 165, 183, 221, 381, 401, 884, 887, 912, 3678, 3680, 3683, 3693, 3730,
            3916, 3927, 4405,
        ];
        for node in defs.iter() {
            if wanted.contains(&line(&node)) {
                original.invoke("append", &[&node]);
            }
            if node.attr("__class__").attr("__name__").string() == "ClassDef" {
                for sub in node.attr("body").iter() {
                    if [1084, 4615, 5337].contains(&line(&sub)) {
                        original.invoke("append", &[&sub]);
                    }
                }
            }
        }
        assert_eq!(original.len(), wanted.len() + 3);
        let module = ast.invoke("Module", &[&original, &list(&[])]);
        let code = import("builtins").invoke("compile", &[&module, &text(&path), &text("exec")]);
        Self {
            code,
            support,
            d,
            env,
        }
    }
    fn new_case(&self, physical: i64) -> Model {
        let (g, d) = (&self.env, &self.d);
        import("builtins").invoke("exec", &[&self.code, g]);
        g.put("ReadOnlySlot2", &ns(&[("revise", &g.at("revise"))]));
        g.put("PerSim", &ns(&[("same", &g.at("same"))]));
        g.put("FIREWALL", &text("unused"));
        g.put(
            "GLib",
            &ns(&[
                ("VariantType", &d.attr("GLib").attr("VariantType")),
                ("Error", &d.attr("GLib").attr("Error")),
                ("timeout_add", &mock(&num(2))),
                ("timeout_add_seconds", &mock(&num(1))),
                ("source_remove", &mock(&flag(true))),
            ]),
        );
        g.put("print", &mock(&none()));
        g.put(
            "subprocess",
            &ns(&[
                ("run", &mock(&ns(&[("returncode", &num(0))]))),
                ("Popen", &mock(&ns(&[("poll", &mock(&num(0)))]))),
                ("DEVNULL", &num(-1)),
            ]),
        );
        g.put(
            "session_addresses",
            &mock(&tuple(&[
                &text("2001:db8::1"),
                &dict(&[("address", &text("192.0.2.3")), ("dns", &list(&[]))]),
            ])),
        );
        g.put("dns64_resolvers", &mock(&list(&[])));
        let files = d.attr("FILES");
        files.put("choice", &text("2"));
        d.attr("BLOCKED").invoke("clear", &[]);
        d.attr("BLOCKED")
            .invoke("add", &[&text("/sys/class/net/a22x0")]);
        let clk = d.attr("CLOCK");
        clk.set("t", &num(1));
        let owner = d.attr("Reference").call(&[]);
        let bus = self.support.attr("Callback").call(&[&text("ok")]);
        bus.set("slot", &num(1));
        bus.set("migrated", &flag(true));
        bus.set("emit_signal", &mock(&none()));
        let token = ns(&[]);
        let sample = ns(&[("sample", &ns(&[("ps", &num(2))]))]);
        let cards = ns(&[
            ("token", &mock(&token)),
            ("card_now", &mock(&tuple(&[&token, &sample]))),
        ]);
        let lane = dict(&[
            ("lane", &num(physical)),
            ("phase", &num(5)),
            ("step", &num(0)),
            ("want", &num(0)),
            ("fail", &num(0)),
            ("switches", &num(1)),
        ]);
        for (k, v) in [
            ("_data_lane", mock(&lane)),
            ("present", flag(true)),
            ("session", flag(true)),
            ("bus", bus.clone()),
            ("owns_bus_name", flag(true)),
            ("blocked", flag(false)),
            ("persim", cards),
            ("_nm_watch_owner", mock(&flag(true))),
            ("_data_reconnect", none()),
            ("connected", mock(&flag(false))),
            ("emit", mock(&none())),
            ("export", mock(&num(1))),
            ("data_grants", list(&[&none(), &none()])),
            ("update", mock(&none())),
            ("_sim2_data_card", mock(&token)),
            ("_nm_forget", mock(&none())),
        ] {
            owner.set(k, &v);
        }
        owner.set(
            "_withdraw_internet",
            &import("types")
                .attr("MethodType")
                .call(&[&g.at("_withdraw_internet"), &owner]),
        );
        let p = g.at("Sim2Data").call(&[&owner]);
        owner.set("data2", &p);
        let m = g.at("modem_props").call(&[]);
        m.put("State", &variant("i", &num(8)));
        m.put("DeviceIdentifier", &variant("s", &text("a22x-slot2")));
        let n = dict(&[
            ("RegistrationState", &variant("u", &num(1))),
            ("OperatorCode", &variant("s", &text("test-network"))),
        ]);
        let sim = dict(&[
            ("Active", &variant("b", &flag(true))),
            ("OperatorIdentifier", &variant("s", &text("test-home"))),
        ]);
        let objs = dict(&[
            (
                &g.at("MODEM2").string(),
                &dict(&[(M, &m), (&g.at("MM_3GPP").string(), &n)]),
            ),
            (
                &g.at("SIM2").string(),
                &dict(&[(&g.at("MM_SIM").string(), &sim)]),
            ),
        ]);
        let profile = ns(&[("home", &text("fixture"))]);
        let l = ns(&[
            ("objects", &objs),
            ("bus", &bus),
            ("plane", &p),
            ("profile", &profile),
        ]);
        l.set("line", &l);
        owner.set("sim2", &l);
        p.invoke("overlay", &[&objs]);
        p.invoke("export", &[]);
        p.set("read_at", &num(1));
        let signals = mock(&none());
        signals.invoke("attach_mock", &[&owner.attr("emit"), &text("emit")]);
        signals.invoke(
            "attach_mock",
            &[&bus.attr("emit_signal"), &text("emit_signal")],
        );
        Model {
            g: g.clone(),
            d: d.clone(),
            owner,
            bus,
            signals,
            p,
            l,
            clk,
            files,
            lane,
        }
    }
}
struct Model {
    g: R,
    d: R,
    owner: R,
    bus: R,
    signals: R,
    p: R,
    l: R,
    clk: R,
    files: R,
    lane: R,
}
fn count(m: &R) -> String {
    m.attr("call_count").string()
}
fn call_arg(m: &R, i: i64) -> R {
    m.attr("call_args").idx(0).idx(i)
}
fn result(inv: &R) -> String {
    let err = inv.attr("return_dbus_error");
    let ret = inv.attr("return_value");
    assert!(
        err.attr("call_count").string().parse::<usize>().unwrap()
            + ret.attr("call_count").string().parse::<usize>().unwrap()
            <= 1
    );
    if err.attr("called").yes() {
        return call_arg(&err, 0)
            .string()
            .split('.')
            .next_back()
            .unwrap()
            .to_string();
    }
    if !ret.attr("called").yes() {
        return "waiting".into();
    }
    let value = call_arg(&ret, 0);
    if value.same(&none()) {
        "void".into()
    } else {
        value.unpack().idx(0).string()
    }
}
fn options(family: i64) -> R {
    variant(
        "(a{sv})",
        &tuple(&[&dict(&[("ip-type", &variant("u", &num(family)))])]),
    )
}
fn argpath(p: &str) -> R {
    variant("(o)", &tuple(&[&text(p)]))
}
impl Model {
    fn modem(&self) -> R {
        self.l
            .attr("objects")
            .at(&self.g.at("MODEM2").string())
            .at(M)
    }
    fn bearer(&self) -> R {
        self.g.at("PROPS").at(&self.g.at("BEARER2").string()).at(B)
    }
    fn invoke(&self, path: &str, iface: &str, method: &str, args: &R) -> R {
        let inv = ns(&[
            ("return_value", &mock(&none())),
            ("return_dbus_error", &mock(&none())),
        ]);
        let fallback = mock(&none());
        let target = if iface == B {
            self.p.attr("call")
        } else {
            self.p.invoke("handler", &[&fallback])
        };
        target.call(&[
            &self.bus,
            &self.d.attr("OWNER"),
            &self.g.at(path),
            &text(iface),
            &text(method),
            args,
            &inv,
        ]);
        inv.set("fallback", &fallback);
        inv
    }
    fn connect(&self) -> R {
        self.invoke("MODEM2", S, "Connect", &options(2))
    }
    fn pending(&self) -> R {
        self.p.attr("pending")
    }
    fn drain(&self) {
        self.bus.invoke("drain", &[]);
    }
    fn up(&self) -> bool {
        self.p.invoke("connected", &[]).yes()
    }
    fn time(&self, t: f64) {
        self.clk.set("t", &real(t))
    }
    fn poll(&self, t: f64) {
        self.time(t);
        self.p.invoke("poll", &[]);
    }
}

fn sorted(obj: &R) -> String {
    import("builtins")
        .invoke("sorted", &[obj])
        .iter()
        .map(|x| x.string())
        .collect::<Vec<_>>()
        .join(",")
}
fn xml(s: &str) -> String {
    let root = import("xml.etree.ElementTree")
        .invoke("fromstring", &[&text(&format!("<node>{s}</node>"))]);
    root.invoke("findall", &[&text("method")])
        .iter()
        .map(|method| {
            let args = method.invoke("findall", &[&text("arg")]);
            let sig = |d: &str| {
                args.iter()
                    .filter(|x| x.invoke("get", &[&text("direction")]).string() == d)
                    .map(|x| x.invoke("get", &[&text("type")]).string())
                    .collect::<String>()
            };
            format!(
                "{}({}){}",
                method.invoke("get", &[&text("name")]).string(),
                sig("in"),
                sig("out")
            )
        })
        .collect::<Vec<_>>()
        .join(",")
}
fn view(m: &Model, key: &str) {
    let v = m.modem();
    let value = |k: &str| v.at(k).unpack().string();
    let p = v.at("Ports").unpack().idx(0);
    row(
        "view",
        key,
        format!(
            "{},{},{},{},{},{},{},{},{},{}",
            m.p.invoke("visible", &[]).yes(),
            m.up(),
            value("State"),
            value("PrimaryPort"),
            p.idx(0).string(),
            p.idx(1).string(),
            value("MaxBearers"),
            value("MaxActiveBearers"),
            value("SupportedIpFamilies"),
            v.at("Bearers").unpack().len()
        ),
    );
}
fn signals(m: &Model, key: &str) {
    let mut list = Vec::new();
    // Both output ports share one ordered call log. The bus port has
    // an extra destination parameter, unlike the MM owner's emit.
    for call in m.signals.attr("mock_calls").iter() {
        let i = match call.idx(0).string().as_str() {
            "emit" => 0,
            "emit_signal" => 1,
            _ => panic!("unexpected signal source"),
        };
        let x = call.idx(1);
        let payload = x.idx(i + 3).unpack();
        let data = if x.idx(i + 2).string() == "StateChanged" {
            format!(
                "{},{},{}",
                payload.idx(0).string(),
                payload.idx(1).string(),
                payload.idx(2).string()
            )
        } else {
            sorted(&payload.idx(1))
        };
        list.push(format!(
            "{}:{}:{data}",
            x.idx(i).string(),
            x.idx(i + 2).string()
        ));
    }
    row("signals", key, list.join("|"));
    m.signals.invoke("reset_mock", &[]);
}
fn projection(f: &Fixture) {
    let m = f.new_case(1);
    view(&m, "initial");
    let primary = m.g.at("PROPS").at(&m.g.at("MODEM").string()).at(M);
    let primary_ports = primary.at("Ports").unpack();
    row(
        "init",
        "ports",
        format!(
            "{},{},{},{},{}",
            primary.at("PrimaryPort").unpack().string(),
            primary_ports.idx(0).idx(0).string(),
            primary_ports.idx(0).idx(1).string(),
            primary_ports.idx(1).idx(0).string(),
            primary_ports.idx(1).idx(1).string()
        ),
    );
    row(
        "init",
        "policy",
        format!(
            "{},{},{}",
            m.p.attr("derived").string(),
            m.p.attr("pending").yes(),
            m.up()
        ),
    );
    let old_id =
        m.l.attr("objects")
            .at(&m.g.at("SIM2").string())
            .at(&m.g.at("MM_SIM").string())
            .at("SimIdentifier")
            .unpack()
            .string();
    assert_eq!(old_id, "a22x-slot2");
    row("identity", "secondary", old_id);
    let first_id =
        m.g.at("PROPS")
            .at(&m.g.at("SIM").string())
            .at(&m.g.at("MM_SIM").string())
            .at("SimIdentifier")
            .unpack()
            .string();
    assert_eq!(first_id, "a22x-slot1");
    row("identity", "primary", first_id);
    let exp = m.owner.attr("export");
    let node = import("xml.etree.ElementTree").invoke(
        "fromstring",
        &[&text(&format!(
            "<node>{}</node>",
            call_arg(&exp, 2).string()
        ))],
    );
    let fields = node
        .invoke("findall", &[&text("property")])
        .iter()
        .map(|x| {
            let attr = |name: &str| x.invoke("get", &[&text(name)]).string();
            format!("{}:{}:{}", attr("name"), attr("type"), attr("access"))
        })
        .collect::<Vec<_>>();
    row("export", "properties", fields.join(","));
    row(
        "export",
        "bearer",
        format!(
            "{},{},{}",
            call_arg(&exp, 0).string(),
            call_arg(&exp, 1).string(),
            xml(&call_arg(&exp, 2).string())
        ),
    );
    for (path, iface) in [
        ("MODEM2", M),
        ("MODEM2", S),
        ("MODEM", M),
        ("MODEM2", "other"),
    ] {
        row(
            "schema",
            &format!("{path}-{iface}"),
            xml(&m
                .p
                .invoke("xml_extension", &[&m.g.at(path), &text(iface)])
                .string()),
        );
    }
    for state in [0, 2, 7, 8] {
        m.modem().put("State", &variant("i", &num(state)));
        m.p.invoke("overlay", &[&m.l.attr("objects")]);
        view(&m, &format!("base{state}"));
    }
    for (path, iface, name) in [
        ("MODEM", "no", "Connect"),
        ("MODEM2", M, "Enable"),
        ("MODEM2", "unrelated", "ListBearers"),
        ("MODEM2", M, "ListBearers"),
        ("MODEM2", S, "Unknown"),
        ("BEARER2", B, "Unknown"),
    ] {
        let inv = m.invoke(path, iface, name, &none());
        row(
            "handler",
            &format!("{path}-{name}-{iface}"),
            if inv.attr("fallback").attr("called").yes() {
                "fallback".into()
            } else {
                result(&inv)
            },
        );
    }
    let b2 = &m.g.at("BEARER2").string();
    for (iface, name, args, k) in [
        (M, "DeleteBearer", argpath("/"), "delete-other"),
        (M, "DeleteBearer", argpath(b2), "delete"),
        (M, "CreateBearer", options(2), "create"),
        (S, "Connect", options(3), "bad-family"),
        (S, "Connect", options(8), "unsupported"),
        (S, "Disconnect", argpath("/other"), "wrong"),
        (S, "Disconnect", argpath("/"), "all"),
        (S, "Disconnect", argpath(b2), "specific"),
    ] {
        row("calls", k, result(&m.invoke("MODEM2", iface, name, &args)));
    }
    let status = call_arg(
        &m.invoke("MODEM2", S, "GetStatus", &none())
            .attr("return_value"),
        0,
    )
    .unpack()
    .idx(0);
    assert_eq!(status.len(), 5);
    let quality = status.at("signal-quality");
    row(
        "calls",
        "status",
        format!(
            "{},{},{},{},{},{}",
            status.at("state").string(),
            status.at("m3gpp-registration-state").string(),
            status.at("access-technologies").string(),
            quality.idx(0).string(),
            quality.idx(1).yes(),
            status.at("m3gpp-operator-code").string()
        ),
    );
    let inv = m.connect();
    row("calls", "connect", result(&inv));
    let up = m.bearer();
    let ip = up.at("Ip6Config").unpack();
    row(
        "calls",
        "config",
        format!(
            "{},{},{},{},{},{},{}",
            up.at("Interface").unpack().string(),
            up.at("Properties").unpack().at("ip-type").string(),
            ip.at("address").string(),
            ip.at("prefix").string(),
            ip.at("gateway").string(),
            ip.at("mtu").string(),
            up.at("Ip4Config").unpack().at("method").string()
        ),
    );
    view(&m, "connected");
    signals(&m, "published");
    row(
        "calls",
        "list",
        call_arg(
            &m.invoke("MODEM2", M, "ListBearers", &none())
                .attr("return_value"),
            0,
        )
        .unpack()
        .idx(0)
        .idx(0)
        .string(),
    );
    m.p.invoke("refresh", &[]);
    signals(&m, "stable");
    row(
        "calls",
        "release",
        result(&m.invoke("BEARER2", B, "Disconnect", &none())),
    );
    signals(&m, "withdrawn");
    view(&m, "released");
    row("withdraw", "again", m.p.invoke("withdraw", &[]).yes());
    signals(&m, "repeat");
    m.p.set("exported", &none());
    row(
        "calls",
        "bearer",
        result(&m.invoke("BEARER2", B, "Connect", &none())),
    );
    signals(&m, "unexported");
    m.l.set("plane", &none());
    row("view", "detached", m.p.invoke("visible", &[]).yes());
    m.p.invoke("refresh", &[]);
    signals(&m, "detached");
    let m = f.new_case(1);
    for (key, value) in [
        ("one", text("1")),
        ("two", text("2")),
        ("space", text(" \n2 \t")),
        ("invalid", text("3")),
        ("empty", text("")),
        ("absent", none()),
        ("io", import("builtins").attr("OSError").call(&[])),
    ] {
        m.files.put("choice", &value);
        let choice = m.p.invoke("file_choice", &[]);
        row(
            "file",
            key,
            if choice.yes() {
                choice.string()
            } else {
                "-".into()
            },
        );
    }
}
fn prepare(f: &Fixture) {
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
        let m = f.new_case(0);
        let inv = m.connect();
        let p = m.pending();
        assert!(p.yes());
        if scenario == "normal" {
            row(
                "retained",
                "initial",
                format!(
                    "{},{},{},{}",
                    p.attr("checking").yes(),
                    p.attr("link").yes(),
                    p.attr("deadline").string(),
                    result(&inv)
                ),
            );
        }
        if scenario == "late" {
            m.p.invoke("cancel_prepare", &[]);
        }
        m.drain();
        if scenario == "normal" {
            row(
                "retained",
                "waiting",
                format!(
                    "{},{},{},{}",
                    p.attr("checking").yes(),
                    p.attr("link").yes(),
                    m.p.invoke("live_prepare", &[&p]).yes(),
                    result(&inv)
                ),
            );
        }
        match scenario {
            "duplicate" => row("retained", "duplicate-request", result(&m.connect())),
            "cancel" => {
                m.p.invoke("cancel_prepare", &[]);
                m.p.invoke("cancel_prepare", &[]);
            }
            "disconnect" => row(
                "retained",
                "disconnect-request",
                result(&m.invoke("MODEM2", S, "Disconnect", &argpath("/"))),
            ),
            "changed" => m
                .owner
                .attr("persim")
                .attr("token")
                .set("return_value", &ns(&[])),
            "owner" => m.owner.set("owns_bus_name", &flag(false)),
            "blocked" => m.owner.set("blocked", &flag(true)),
            "invisible" => m.l.set("plane", &none()),
            "selection" => m.files.put("choice", &text("1")),
            "radio" => {
                m.d.attr("BLOCKED").invoke("add", &[&text("flight")]);
            }
            "profile" => m.bus.set("version", &num(9)),
            "gone" => m.bus.set("inactive", &flag(true)),
            "failed" => {
                m.g.at("subprocess")
                    .attr("run")
                    .attr("return_value")
                    .set("returncode", &num(1))
            }
            "expired" => {
                m.g.at("GLib")
                    .attr("timeout_add_seconds")
                    .attr("call_args")
                    .idx(0)
                    .idx(1)
                    .call(&[]);
            }
            _ => (),
        }
        if [
            "changed",
            "owner",
            "blocked",
            "invisible",
            "selection",
            "radio",
            "expired",
            "cancel",
            "disconnect",
            "late",
        ]
        .contains(&scenario)
        {
            m.poll(2.);
        } else {
            m.time(11.);
            m.lane.put("lane", &num(1));
            m.p.invoke("switched", &[&num(0)]);
            m.poll(12.999999);
            if scenario != "before" {
                m.poll(13.);
                if scenario == "during" {
                    m.p.invoke("cancel_prepare", &[]);
                }
                if scenario == "session" {
                    m.owner.set("session", &flag(false));
                }
                m.drain();
            }
        }
        row(
            "activation",
            scenario,
            format!(
                "{},{},{},{}",
                result(&inv),
                m.up(),
                m.pending().yes(),
                m.p.invoke("live_prepare", &[&p]).yes()
            ),
        );
    }
}
fn policy(f: &Fixture) {
    for k in [0, 1] {
        for which in ["busy", "idle", "wrong-device", "unknown"] {
            let m = f.new_case(k);
            m.bus.set(
                "slot",
                &num(if which == "wrong-device" { k } else { 1 - k }),
            );
            if which == "idle" {
                m.bus.set("inactive", &flag(true));
            }
            if which == "unknown" {
                m.owner.set("bus", &none());
            }
            row(
                "peer",
                &format!("{k}-{which}"),
                m.p.invoke("peer_busy", &[&num(1 - k)]).yes(),
            );
        }
        for which in ["ok", "wrong", "other", "flight", "off", "settle", "busy"] {
            let m = f.new_case(k);
            m.files.put("choice", &text(&(k + 1).to_string()));
            m.bus.set("slot", &num(k));
            match which {
                "wrong" => m.lane.put("lane", &num(1 - k)),
                "other" if k == 1 => m.owner.attr("connected").set("return_value", &flag(true)),
                "other" => {
                    m.bearer().put("Connected", &variant("b", &flag(true)));
                }
                "flight" | "off" => {
                    m.d.attr("BLOCKED").invoke("add", &[&text(which)]);
                }
                "settle" => m.p.set("withdrawn_at", &list(&[&num(0), &num(0)])),
                "busy" => m.bus.set("slot", &num(1 - k)),
                _ => (),
            }
            row(
                "require",
                &format!("{k}-{which}"),
                m.p.attr("require")
                    .try_call(&[&num(k)], &m.g.at("DataSimRefused"))
                    .is_some(),
            );
        }
    }
    let m = f.new_case(1);
    for (i, (k, reason)) in [(0, "busy"), (0, "busy"), (1, "busy"), (1, "off")]
        .iter()
        .enumerate()
    {
        let before = count(&m.g.at("print"));
        assert!(m
            .p
            .attr("refuse")
            .try_call(&[&num(*k), &text(reason)], &m.g.at("DataSimRefused"))
            .is_none());
        row("refusal", &i.to_string(), before != count(&m.g.at("print")));
    }
    for which in [
        "stable", "address", "hidden", "switch", "session", "radio", "missing",
    ] {
        let m = f.new_case(1);
        m.connect();
        assert!(m.up());
        match which {
            "address" => {
                m.g.at("session_addresses")
                    .set("return_value", &tuple(&[&text("2001:db8::2"), &none()]))
            }
            "hidden" => m.l.set("plane", &none()),
            "switch" => m.lane.put("lane", &num(0)),
            "session" => m.owner.set("session", &flag(false)),
            "radio" => {
                m.d.attr("BLOCKED").invoke("add", &[&text("flight")]);
            }
            "missing" => {
                m.d.attr("BLOCKED").invoke("clear", &[]);
            }
            _ => (),
        }
        m.poll(2.);
        let up = m.up();
        let now = m.owner.attr("_data_reconnect").yes();
        m.l.set("plane", &m.p);
        m.poll(3.);
        row(
            "poll",
            which,
            format!("{up},{now},{}", m.owner.attr("_data_reconnect").yes()),
        );
    }
    let m = f.new_case(1);
    m.owner.attr("connected").set("return_value", &flag(true));
    let old = m.g.at("PROPS").at(&m.g.at("MODEM").string()).at(M);
    old.put("State", &variant("i", &num(11)));
    m.p.invoke("withdraw_primary", &[]);
    let down = m.owner.attr("update").attr("call_args_list");
    let state = down.idx(1).idx(1).at("State").unpack();
    row(
        "primary",
        "withdraw",
        format!(
            "{},{},{},{}",
            down.idx(0).idx(1).at("Connected").unpack().yes(),
            state.string(),
            m.owner.attr("session").yes(),
            m.owner.attr("_nm_forget").attr("called").yes()
        ),
    );
    for old in [0, 1] {
        for busy in [true, false] {
            let m = f.new_case(1 - old);
            m.files.put("choice", &text(&(2 - old).to_string()));
            m.bus.set("slot", &num(old));
            m.bus.set("inactive", &flag(!busy));
            m.p.invoke("switched", &[&num(old)]);
            for t in [8.999, 9., 10.] {
                m.poll(t);
                row(
                    "switched",
                    &format!("{old}-{busy}-{t}"),
                    format!(
                        "{},{}",
                        count(&m.g.at("subprocess").attr("Popen")),
                        m.owner.attr("_data_reconnect").yes()
                    ),
                );
            }
        }
    }
}

fn selection(m: &Model, k: i64, enabled: bool, high: bool) {
    let pair = |v: &R| {
        if k == 0 {
            tuple(&[v, &none()])
        } else {
            tuple(&[&none(), v])
        }
    };
    let choice = if high {
        text(&(k + 1).to_string())
    } else {
        none()
    };
    let selected = if enabled { m.d.attr("PROFILE") } else { none() };
    let response = tuple(&[&choice, &pair(&flag(enabled)), &pair(&selected)]);
    m.p.invoke("apply", &[&response]);
}
fn choice_io(m: &Model, denied: bool) {
    let os = m.g.at("os");
    for name in ["O_WRONLY", "O_CREAT", "O_TRUNC", "O_CLOEXEC", "O_NOFOLLOW"] {
        os.set(name, &num(0));
    }
    for name in ["open", "write", "fsync", "close", "replace"] {
        os.set(name, &mock(&num(1)));
    }
    if denied {
        os.attr("open")
            .set("side_effect", &import("builtins").attr("OSError").call(&[]));
    }
}
fn settings(f: &Fixture) {
    for (key, before, to, err) in [
        ("same", "2", "2", false),
        ("first", "1", "2", false),
        ("second", "2", "1", false),
        ("denied", "2", "1", true),
    ] {
        let m = f.new_case(1);
        m.files.put("choice", &text(before));
        choice_io(&m, err);
        let done = m.p.invoke("store", &[&text(to)]).yes();
        let os = m.g.at("os");
        let wrote = os.attr("replace").attr("called").yes();
        let content = if wrote {
            assert_eq!(count(&os.attr("fsync")), "1");
            assert_eq!(count(&os.attr("close")), "1");
            call_arg(&os.attr("write"), 1)
                .invoke("decode", &[])
                .string()
        } else {
            format!("{before}\n")
        };
        row("store", key, format!("{done},{wrote},{content:?}"));
    }
    for k in [0, 1] {
        for which in ["on", "low", "off", "failed", "same", "again"] {
            let m = f.new_case(k);
            choice_io(&m, which == "failed");
            m.p.set(
                "derived",
                &text(&(if which == "same" { k + 1 } else { 2 - k }).to_string()),
            );
            m.files.put("choice", &text(&(2 - k).to_string()));
            selection(&m, k, which != "off", which != "low");
            if which == "again" {
                m.p.invoke("apply", &[&none()]);
            }
            let x = m.p.invoke("reconnect_target", &[&m.lane]);
            let argv = x.idx(0);
            let target = if !x.idx(2).yes() {
                "-".into()
            } else {
                format!("{}:{}", argv.idx(-1).string(), argv.idx(4).string())
            };
            let n = count(&m.g.at("os").attr("replace"));
            row(
                "apply",
                &format!("{k}-{which}"),
                format!(
                    "{},{},{n}",
                    m.p.attr("derived").string(),
                    m.p.attr("enabled").idx(k).yes()
                ),
            );
            row(
                "target",
                &format!("{k}-{which}"),
                format!("{target},{}", x.idx(1).yes()),
            );
        }
        let m = f.new_case(k);
        let x = m.p.invoke("reconnect_target", &[&m.lane]);
        row(
            "target",
            &format!("{k}-unset"),
            format!("{},{}", x.idx(0).idx(-1).string(), x.idx(2).yes()),
        );
    }
    let m = f.new_case(1);
    let nm = mock(&none());
    m.g.put("_nm_walk", &nm);
    m.p.invoke("kick", &[]);
    for t in [1., 1.4, 1.8] {
        m.time(t);
        m.p.invoke("settings_changed", &[]);
    }
    let glib = m.g.at("GLib");
    let timer = glib.attr("timeout_add");
    row(
        "timer",
        "coalesced",
        format!("{},{}", count(&timer), call_arg(&timer, 0).string()),
    );
    m.time(2.5);
    row(
        "timer",
        "quiet",
        format!("{},{}", call_arg(&timer, 1).call(&[]).yes(), count(&nm)),
    );
    m.p.invoke("apply", &[&none()]);
    row("timer", "again", count(&nm));
    m.p.invoke("apply", &[&none()]);
    m.poll(32.499);
    row("timer", "early", count(&nm));
    m.poll(32.5);
    row("timer", "due", count(&nm));
    m.p.invoke("apply", &[&none()]);
    m.owner.set("bus", &none());
    m.poll(62.5);
    row("timer", "unavailable", count(&nm));
}
fn reconnect(f: &Fixture) {
    for k in [0, 1] {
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
            let m = f.new_case(k);
            m.files.put("choice", &text(&(k + 1).to_string()));
            m.owner.set("_data_reconnect", &list(&[&num(4), &num(3)]));
            if which != "inactive" {
                selection(&m, k, which != "disabled", false);
            }
            match which {
                "up" if k == 1 => {
                    m.bearer().put("Connected", &variant("b", &flag(true)));
                }
                "up" => m.owner.attr("connected").set("return_value", &flag(true)),
                "no-pdn" => m.owner.set("session", &flag(false)),
                "blocked" => {
                    m.d.attr("BLOCKED").invoke("add", &[&text("off")]);
                }
                "busy" => m
                    .owner
                    .set("_data_nm_proc", &ns(&[("poll", &mock(&none()))])),
                "wrong-owner" => m.lane.put("phase", &num(4)),
                "checking" => m.p.set("pending", &ns(&[])),
                _ => (),
            }
            let proc = m.g.at("subprocess").attr("Popen");
            let mut observed = Vec::new();
            for second in [3, 4, 23, 24, 43, 44, 64] {
                m.time(second as f64);
                m.owner.invoke("data_sim_poll", &[&none()]);
                observed.push(count(&proc));
            }
            let last = if proc.attr("called").yes() {
                let argv = call_arg(&proc, 0);
                format!(
                    "{}:{}",
                    argv.idx(-1).string(),
                    if argv.len() == 7 {
                        argv.idx(4).string()
                    } else {
                        "-".into()
                    }
                )
            } else {
                "-".into()
            };
            row(
                "reconnect",
                &format!("{k}-{which}"),
                format!("{}:{last}", observed.join(",")),
            );
        }
    }
}
fn apn(f: &Fixture) {
    let m = f.new_case(0);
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
            m.g.put(
                "apn_auto",
                &mock(&tuple(&[&num(kind), &text(name), &text(user), &text(pw)])),
            );
            let value = m.owner.invoke("_sim2_apn", &[]);
            row(
                "apn",
                &format!("{kind}-{i}"),
                if value.yes() {
                    value.string()
                } else {
                    "-".into()
                },
            );
        }
    }
    m.l.attr("profile").set("home", &none());
    row("apn", "absent", m.owner.invoke("_sim2_apn", &[]).yes());
}
fn defaults(f: &Fixture) {
    for (name, value) in [
        ("explicit", text("1")),
        ("malformed", text("invalid")),
        ("absent", none()),
    ] {
        let m = f.new_case(1);
        m.files.put("choice", &value);
        let write = mock(&num(1));
        let handle = ns(&[("write", &write)]);
        m.g.put(
            "open",
            &mock(&import("contextlib").attr("nullcontext").call(&[&handle])),
        );
        m.owner.invoke("data_sim_poll", &[&none()]);
        let switched = write.attr("called").yes();
        if switched {
            assert_eq!(call_arg(&write, 0).string(), "0");
        }
        if name == "absent" {
            assert!(switched);
        }
        row("default", name, switched);
    }
}
fn main() {
    let f = Fixture::load();
    projection(&f);
    prepare(&f);
    policy(&f);
    settings(&f);
    reconnect(&f);
    apn(&f);
    defaults(&f);
}
