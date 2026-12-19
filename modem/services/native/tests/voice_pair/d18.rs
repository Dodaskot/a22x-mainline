//! Standalone host counterpart to deadline_pair/d18.rs. Its only inputs
//! are the pinned reference and cases.rs. No D-Bus connection or main loop.
mod cases;
#[allow(dead_code)]
#[path = "../../../data-service/tests/sim2/cpython.rs"]
mod cpython;
use cases::{schedule, Case};
use cpython::*;

const SOURCE: &str =
    include_str!("../../../modem-userspace/root-usr/lib/a22x/lib/a22x-modem/a22x-ofono.py");
const PIN: &str = "d5bec35656471cd5f57f981d9c07d2cda594e91cd601e8fc155128cf9e9ab853";
const PEER: &str = ":1.42";
const MANAGER: &str = "org.ofono.VoiceCallManager";
const VOICE_CALL: &str = "org.ofono.VoiceCall";
const CHILD: &str = "/org/freedesktop/ModemManager1/Call/55";
const SECOND: &str = "/org/freedesktop/ModemManager1/Call/77";
const NO_REPLY: &str = "org.freedesktop.DBus.Error.NoReply";
const FAILED: &str = "org.freedesktop.ModemManager1.Error.Core.Failed";

fn reference() -> R {
    let source = text(SOURCE);
    let digest = import("hashlib").invoke("sha256", &[&source.invoke("encode", &[])]);
    assert_eq!(digest.invoke("hexdigest", &[]).string(), PIN);
    let ast = import("ast");
    let body = ast.invoke("parse", &[&source]).attr("body");
    let selected = list(&[]);
    let mut lines = (28..=42)
        .chain([89, 102, 104, 131, 147, 373, 971])
        .peekable();
    for node in body.iter() {
        let line = node.attr("lineno").string().parse::<usize>().unwrap();
        if lines.peek() == Some(&line) {
            lines.next();
            selected.invoke("append", &[&node]);
        }
    }
    assert!(lines.next().is_none());
    let module = ast.invoke("Module", &[&selected, &list(&[])]);
    let builtins = import("builtins");
    let code = builtins.invoke("compile", &[&module, &text("a22x-ofono.py"), &text("exec")]);
    let glib = import("gi.repository.GLib");
    let local = ns(&[("strftime", &mock(&text("2000-01-01T00:00:00+0000")))]);
    let stamp = ns(&[("astimezone", &mock(&local))]);
    let date = ns(&[("now", &mock(&stamp))]);
    let env = dict(&[
        ("__name__", &text("voice_reference")),
        ("datetime", &ns(&[("datetime", &date)])),
        ("re", &import("re")),
        ("Gio", &import("gi.repository.Gio")),
        ("V", &glib.attr("Variant")),
        ("log", &mock(&none())),
        (
            "INFO",
            &dict(&[("org.ofono.Manager", &none()), (VOICE_CALL, &none())]),
        ),
        (
            "GLib",
            &ns(&[
                ("VariantType", &glib.attr("VariantType")),
                ("Error", &glib.attr("Error")),
                ("idle_add", &mock(&num(1))),
            ]),
        ),
    ]);
    builtins.invoke("exec", &[&code, &env]);
    assert_eq!(env.at("LONG").string(), "120000");
    env
}

fn calls(f: &R) -> R {
    f.attr("call_args_list")
}

struct Fixture<'a> {
    env: &'a R,
    adapter: R,
    modem: R,
    conn: R,
    inv: R,
    count: usize,
    actions: Vec<&'static str>,
    limit: u64,
}

impl<'a> Fixture<'a> {
    fn new(env: &'a R, slot: u8) -> Self {
        let conn = ns(&[
            ("call", &mock(&none())),
            ("emit_signal", &mock(&none())),
            ("register_object", &mock(&num(1))),
            ("unregister_object", &mock(&flag(true))),
        ]);
        let inv = ns(&[
            ("return_value", &mock(&none())),
            ("return_dbus_error", &mock(&none())),
        ]);
        let adapter = env.at("Adapter").call(&[&conn]);
        adapter.set("mm_owner", &text(PEER));
        let path = format!(
            "/org/freedesktop/ModemManager1/Modem/{}",
            if slot == 1 { 42 } else { 17 }
        );
        let modem = env.at("OfModem").call(&[&adapter, &text(&path)]);
        modem.set("opath", &text(&format!("/line{slot}")));
        modem.set("registered", &flag(true));
        modem.attr("regs").put(MANAGER, &num(2));
        modem.set("refresh", &mock(&none()));
        adapter.attr("modems").put(&path, &modem);
        adapter
            .attr("cache")
            .put(&path, &dict(&[(&env.at("VOICE").string(), &dict(&[]))]));
        Self {
            env,
            adapter,
            modem,
            conn,
            inv,
            count: 0,
            actions: Vec::new(),
            limit: 0,
        }
    }

    fn take(&mut self, action: &'static str, target: &str, iface: &str) -> R {
        let args = calls(&self.conn.attr("call"))
            .idx(self.count as i64)
            .attr("args");
        self.count += 1;
        assert_eq!(args.len(), 10);
        assert_eq!(args.idx(0).string(), PEER);
        assert_eq!(args.idx(1).string(), target);
        assert_eq!(args.idx(2).string(), self.env.at(iface).string());
        assert_eq!(args.idx(3).string(), action);
        assert_eq!(
            args.idx(6).string(),
            self.env
                .at("Gio")
                .attr("DBusCallFlags")
                .attr("NO_AUTO_START")
                .string()
        );
        if action != "GetAll" {
            self.limit = args.idx(7).string().parse().unwrap();
            assert_eq!(self.limit, 120_000);
            self.actions.push(action);
        }
        args
    }

    fn finish(&self, call: R, result: R, error: Option<&str>) {
        let finish = mock(&result);
        if let Some(name) = error {
            let e = self
                .env
                .at("Gio")
                .attr("DBusError")
                .invoke("new_for_dbus_error", &[&text(name), &text("synthetic")]);
            finish.set("side_effect", &e);
        }
        self.conn.set("call_finish", &finish);
        call.idx(9).call(&[&self.conn, &none()]);
        assert_eq!(calls(&finish).len(), 1);
    }

    fn lose(&self) {
        self.adapter
            .invoke("mm_vanished", &[&self.conn, &self.env.at("MM")]);
        self.adapter.set("mm_owner", &text(":1.71"));
        assert!(!self.modem.attr("registered").yes());
    }

    fn read_child(&mut self, child: &str, state: i32, event: &str) {
        let fetch = self.take("GetAll", child, "DPROPS");
        assert_eq!(
            fetch.idx(4).unpack().idx(0).string(),
            self.env.at("CALL").string()
        );
        let fields = dict(&[
            (
                "Direction",
                &variant("i", &num(if matches!(state, 3 | 6) { 1 } else { 2 })),
            ),
            ("State", &variant("i", &num(i64::from(state)))),
            ("Number", &variant("s", &text("00001"))),
            ("Multiparty", &variant("b", &flag(false))),
        ]);
        match event {
            "lost-while-reading" => self.lose(),
            "replaced-while-reading" => {
                self.modem.invoke("new_card", &[]);
            }
            _ => (),
        }
        self.finish(fetch, variant("(a{sv})", &tuple(&[&fields])), None);
    }

    fn insert(&mut self, path: &str, state: i32) {
        self.modem.invoke("ensure_call", &[&text(path)]);
        self.read_child(path, state, "");
        assert!(self.modem.attr("calls").at(path).attr("reg").yes());
    }

    fn disturb(&self, case: Case) -> Option<&'static str> {
        match case.event {
            "lost" | "lost_error" => self.lose(),
            "replacement" => {
                self.modem.invoke("new_card", &[]);
            }
            "gone" => {
                self.modem.attr("calls").at(CHILD).invoke("drop", &[]);
            }
            "ended" if matches!(case.method, "Hangup" | "HangupAll") => {
                self.adapter
                    .attr("cache")
                    .at(CHILD)
                    .at(&self.env.at("CALL").string())
                    .put("State", &num(7));
                let idle = self.env.at("GLib").attr("idle_add");
                let before = calls(&idle).len();
                self.modem.attr("calls").at(CHILD).invoke("refresh", &[]);
                assert_eq!(calls(&idle).len(), before + 1);
                calls(&idle).idx(-1).attr("args").idx(0).call(&[]);
            }
            _ => (),
        }
        // The schedule chooses timeout on a tie. Inspect LONG as received
        // by the connection, without installing a GIO timer or sleeping.
        if case.ms >= self.limit {
            Some(NO_REPLY)
        } else if matches!(case.event, "reject" | "lost_error") {
            Some(FAILED)
        } else {
            None
        }
    }

    fn dial(&mut self, case: Case) {
        self.modem.invoke(
            "m_VoiceCallManager_Dial",
            &[&self.inv, &text("00001"), &text("default")],
        );
        let create = self.take("CreateCall", &self.modem.attr("mpath").string(), "VOICE");
        let error = if case.method == "CreateCall" {
            self.disturb(case)
        } else {
            None
        };
        self.finish(create, variant("(o)", &tuple(&[&text(CHILD)])), error);
        if calls(&self.conn.attr("call")).len() == self.count {
            return;
        }
        self.read_child(CHILD, case.initial(), case.event);
        if calls(&self.conn.attr("call")).len() == self.count {
            return;
        }
        let start = self.take("Start", CHILD, "CALL");
        let error = if case.method == "Start" {
            self.disturb(case)
        } else {
            None
        };
        if error.is_none() && !matches!(case.event, "lost" | "gone" | "replacement" | "unconfirmed")
        {
            self.adapter
                .attr("cache")
                .at(CHILD)
                .at(&self.env.at("CALL").string())
                .put("State", &num(1));
            self.modem.attr("calls").at(CHILD).invoke("refresh", &[]);
        }
        self.finish(start, none(), error);
    }

    fn control(&mut self, case: Case) {
        if case.event != "empty" {
            self.insert(CHILD, case.initial());
        }
        if case.event == "many" {
            self.insert(SECOND, 5);
        }
        let call = if case.method == "HangupAll" {
            self.modem
                .invoke("m_VoiceCallManager_HangupAll", &[&self.inv]);
            self.take("HangupAll", &self.modem.attr("mpath").string(), "VOICE")
        } else {
            let child = self.modem.attr("calls").at(CHILD);
            child.invoke(
                "method",
                &[
                    &self.conn,
                    &text(":1.31"),
                    &child.attr("opath"),
                    &text(VOICE_CALL),
                    &text(case.method),
                    &none(),
                    &self.inv,
                ],
            );
            if matches!(case.method, "GetProperties") || case.event == "not-incoming" {
                return;
            }
            self.take(
                if case.method == "Answer" {
                    "Accept"
                } else {
                    "Hangup"
                },
                CHILD,
                "CALL",
            )
        };
        let error = self.disturb(case);
        self.finish(call, none(), error);
    }

    fn run(mut self, case: Case) -> String {
        if matches!(case.method, "CreateCall" | "Start") {
            self.dial(case);
        } else {
            self.control(case);
        }
        assert_eq!(calls(&self.conn.attr("call")).len(), self.count);
        let ok = calls(&self.inv.attr("return_value"));
        let err = calls(&self.inv.attr("return_dbus_error"));
        assert_eq!(ok.len() + err.len(), 1);
        let outcome = if err.len() != 0 {
            let name = err.idx(0).attr("args").idx(0).string();
            name.strip_prefix("org.ofono.Error.").unwrap().to_owned()
        } else {
            let value = ok.idx(0).attr("args").idx(0);
            match case.method {
                "GetProperties" => {
                    assert_eq!(value.invoke("get_type_string", &[]).string(), "(a{sv})");
                    value.unpack().idx(0).at("State").string()
                }
                "CreateCall" | "Start" => {
                    assert_eq!(value.invoke("get_type_string", &[]).string(), "(o)");
                    assert_eq!(
                        value.unpack().idx(0).string(),
                        format!("/line{}/voicecall01", case.slot)
                    );
                    "ok".to_owned()
                }
                _ => {
                    assert!(value.same(&none()));
                    "ok".to_owned()
                }
            }
        };
        let actions = if self.actions.is_empty() {
            "-".to_owned()
        } else {
            self.actions.join("+")
        };
        format!("{}\t{}\t{actions}\t{outcome}", case.prefix(), self.limit)
    }
}

fn main() {
    init();
    let env = reference();
    let results: Vec<_> = schedule()
        .into_iter()
        .map(|case| Fixture::new(&env, case.slot).run(case))
        .collect();
    println!("{}", results.join("\n"));
}
