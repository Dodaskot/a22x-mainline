//! Host-only D18 reference for the owner deadline tests. Compile this one
//! file with rustc --edition 2021. No bus, main loop, timer or input files.
mod cases;
#[allow(dead_code)]
#[path = "../../../data-service/tests/sim2/cpython.rs"]
mod cpython;
use cases::{schedule, Case};
use cpython::*;

const SOURCE: &str =
    include_str!("../../../modem-userspace/root-usr/lib/a22x/lib/a22x-modem/a22x-ofono.py");
// external_ofono.py::OFONO_VOICE_ACK_SHA, as used by owner_diff.py.
const PIN: &str = "d5bec35656471cd5f57f981d9c07d2cda594e91cd601e8fc155128cf9e9ab853";
const PEER: &str = ":1.42";
const DRAFT: &str = "/org/freedesktop/ModemManager1/SMS/7";
const FAILURE: &str = "org.freedesktop.ModemManager1.Error.Core.Failed";
const NO_REPLY: &str = "org.freedesktop.DBus.Error.NoReply";

fn reference() -> R {
    let source = text(SOURCE);
    let digest = import("hashlib").invoke("sha256", &[&source.invoke("encode", &[])]);
    assert_eq!(digest.invoke("hexdigest", &[]).string(), PIN);
    let ast = import("ast");
    let body = ast.invoke("parse", &[&source]).attr("body");
    let selected = list(&[]);
    let mut lines = (28..=42).chain([94, 131, 147, 373, 1061]).peekable();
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
    let env = dict(&[
        ("__name__", &text("deadline_reference")),
        ("re", &import("re")),
        ("Gio", &import("gi.repository.Gio")),
        ("V", &glib.attr("Variant")),
        ("log", &mock(&none())),
        (
            "INFO",
            &dict(&[
                ("org.ofono.Manager", &none()),
                ("org.ofono.Message", &none()),
            ]),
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

fn invocation() -> R {
    ns(&[
        ("return_value", &mock(&none())),
        ("return_dbus_error", &mock(&none())),
    ])
}

fn calls(f: &R) -> R {
    f.attr("call_args_list")
}

fn verdict(inv: &R, method: &str) -> &'static str {
    let ok = calls(&inv.attr("return_value"));
    let err = calls(&inv.attr("return_dbus_error"));
    assert_eq!(ok.len() + err.len(), 1);
    if err.len() == 1 {
        return match err.idx(0).attr("args").idx(0).string().as_str() {
            "org.ofono.Error.Timedout" => "Timedout",
            "org.ofono.Error.Failed" => "Failed",
            _ => panic!("unexpected D18 error"),
        };
    }
    let result = ok.idx(0).attr("args").idx(0);
    match method {
        "Create" => {
            assert_eq!(result.invoke("get_type_string", &[]).string(), "(o)");
            assert!(result.unpack().idx(0).string().ends_with("/message_01"));
        }
        "Initiate" => {
            assert_eq!(result.invoke("get_type_string", &[]).string(), "(sv)");
            let pair = result.unpack();
            assert_eq!(pair.idx(0).string(), "USSD");
            assert_eq!(pair.idx(1).string(), "ok");
        }
        "Cancel" => assert!(result.same(&none())),
        _ => unreachable!(),
    }
    "ok"
}

struct Fixture<'a> {
    env: &'a R,
    adapter: R,
    modem: R,
    conn: R,
    next: usize,
}

impl<'a> Fixture<'a> {
    fn new(env: &'a R, case: Case) -> Self {
        let conn = ns(&[
            ("call", &mock(&none())),
            ("emit_signal", &mock(&none())),
            ("register_object", &mock(&num(1))),
            ("unregister_object", &mock(&flag(true))),
        ]);
        let adapter = env.at("Adapter").call(&[&conn]);
        adapter.set("mm_owner", &text(PEER));
        let path = format!("/org/freedesktop/ModemManager1/Modem/{}", case.slot - 1);
        let modem = env.at("OfModem").call(&[&adapter, &text(&path)]);
        modem.set("opath", &text(&format!("/line{}", case.slot)));
        modem.set("registered", &flag(true));
        // The property refresh is a passive boundary, as is the connection.
        modem.set("refresh", &mock(&none()));
        adapter.attr("modems").put(&path, &modem);
        let active = case.method == "Cancel" && !case.held();
        let state = dict(&[("State", &num(if active { 2 } else { 1 }))]);
        adapter.attr("cache").put(
            &path,
            &dict(&[
                (&env.at("MSG").string(), &dict(&[])),
                (&env.at("USSD").string(), &state),
            ]),
        );
        Self {
            env,
            adapter,
            modem,
            conn,
            next: 0,
        }
    }

    fn take(&mut self, method: &str) -> R {
        let call = calls(&self.conn.attr("call"))
            .idx(self.next as i64)
            .attr("args");
        self.next += 1;
        assert_eq!(call.len(), 10);
        assert_eq!(call.idx(0).string(), PEER);
        assert_eq!(call.idx(3).string(), method);
        let (target, iface) = match method {
            "Send" => (text(DRAFT), "SMS"),
            "Create" => (self.modem.attr("mpath"), "MSG"),
            "Get" => (text(DRAFT), "DPROPS"),
            "Initiate" | "Cancel" => (self.modem.attr("mpath"), "USSD"),
            _ => unreachable!(),
        };
        assert_eq!(call.idx(1).string(), target.string());
        assert_eq!(call.idx(2).string(), self.env.at(iface).string());
        if method != "Get" {
            assert_eq!(call.idx(7).string(), self.env.at("LONG").string());
        }
        call
    }

    fn finish(&self, call: R, result: R, error: Option<&str>) {
        // Consume this transport completion exactly once. No GLib source
        // is installed. The captured Adapter.mm closure still calls
        // call_finish and compares the unique owner and generation.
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

    fn create(&self, inv: &R) {
        self.modem.invoke(
            "m_MessageManager_SendMessage",
            &[inv, &text("00001"), &text("fixture")],
        );
    }

    fn initiate(&self, inv: &R) {
        self.modem
            .invoke("m_SupplementaryServices_Initiate", &[inv, &text("*123#")]);
    }

    fn run(&mut self, case: Case) -> String {
        let inv = invocation();
        let original = invocation();
        let idle = self.env.at("GLib").attr("idle_add");
        let before_idle = calls(&idle).len();
        match case.method {
            "Create" => self.create(&inv),
            "Send" => {
                self.create(&inv);
                let create = self.take("Create");
                self.finish(create, variant("(o)", &tuple(&[&text(DRAFT)])), None);
                assert_eq!(verdict(&inv, "Create"), "ok");
            }
            "Initiate" => self.initiate(&inv),
            "Cancel" => {
                if case.held() {
                    self.initiate(&original);
                }
                self.modem.invoke("m_SupplementaryServices_Cancel", &[&inv]);
                if case.held() {
                    let start = self.take("Initiate");
                    self.finish(start, none(), Some(FAILURE));
                }
            }
            _ => unreachable!(),
        }
        let call = self.take(case.method);
        let timeout = call.idx(7).string().parse::<u64>().unwrap();
        if case.lost() {
            self.adapter
                .invoke("mm_vanished", &[&self.conn, &self.env.at("MM")]);
            self.adapter.set("mm_owner", &text(":1.71"));
            assert!(!self.modem.attr("registered").yes());
        }
        // The real adapter hands this deadline to GIO. In this synthetic
        // scheduler the timeout wins an exact tie. GIO is not timed here.
        let error = if case.ms >= timeout {
            Some(NO_REPLY)
        } else if case.rejected() {
            Some(FAILURE)
        } else {
            None
        };
        let result = match case.method {
            "Create" => variant("(o)", &tuple(&[&text(DRAFT)])),
            "Initiate" => variant("(s)", &tuple(&[&text("ok")])),
            _ => none(),
        };
        self.finish(call, result, error);
        let outcome = if case.method == "Send" {
            let msg = self.modem.attr("sms_tx").at(DRAFT);
            if error.is_none() {
                assert_eq!(msg.attr("state").string(), "pending");
                let get = self.take("Get");
                self.finish(get, variant("(v)", &tuple(&[&variant("u", &num(5))])), None);
            }
            let state = msg.attr("state").string();
            assert!(matches!(state.as_str(), "sent" | "failed"));
            assert_eq!(calls(&idle).len(), before_idle + 1);
            assert_eq!(self.modem.attr("msgs").len(), 1);
            calls(&idle).idx(-1).attr("args").idx(0).call(&[]);
            assert_eq!(self.modem.attr("msgs").len(), 0);
            assert_eq!(self.modem.attr("sms_tx").len(), 0);
            assert_eq!(verdict(&inv, "Create"), "ok");
            state
        } else {
            let status = verdict(&inv, case.method);
            if case.method == "Create" && status == "ok" {
                self.take("Send");
                assert_eq!(self.modem.attr("sms_tx").len(), 1);
            }
            status.to_owned()
        };
        let prior = if case.held() {
            verdict(&original, "Initiate")
        } else {
            "-"
        };
        assert_eq!(self.next, calls(&self.conn.attr("call")).len());
        format!("{}\t{timeout}\t{outcome}\t{prior}", case.prefix())
    }
}

fn main() {
    init();
    let env = reference();
    let results: Vec<_> = schedule()
        .into_iter()
        .map(|case| Fixture::new(&env, case).run(case))
        .collect();
    assert_eq!(results.len(), 52);
    println!("{}", results.join("\n"));
}
