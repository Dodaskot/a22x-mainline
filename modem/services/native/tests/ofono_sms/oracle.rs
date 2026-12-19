//! Host-only recorder. The original, hash-pinned D18 module runs without
//! calling main. Python receives typed objects only. No generated source.
mod cases;
#[allow(dead_code)]
#[path = "../../../data-service/tests/sim2/cpython.rs"]
mod py;
use cases::{Action, Event, Observation, CASES};
use py::{dict, flag, import, list, mock, none, ns, num, text, tuple, variant, R};

const SHA: &str = "d5bec35656471cd5f57f981d9c07d2cda594e91cd601e8fc155128cf9e9ab853";
const OWNER: &str = ":1.43";
const DRAFT: &str = "/org/freedesktop/ModemManager1/SMS/7";
const SMS: &str = "org.freedesktop.ModemManager1.Sms";
const PROPS: &str = "org.freedesktop.DBus.Properties";
const MESSAGE: &str = "org.ofono.Message";
const MANAGER: &str = "org.ofono.MessageManager";

fn load() -> R {
    let path = std::env::args().nth(1).expect("absolute D18 oFono path");
    assert!(std::path::Path::new(&path).is_absolute());
    let source = import("pathlib").attr("Path").call(&[&text(&path)]);
    let verify = || {
        let bytes = source.invoke("read_bytes", &[]);
        let digest = import("hashlib").invoke("sha256", &[&bytes]);
        assert_eq!(digest.invoke("hexdigest", &[]).string(), SHA);
    };
    verify();
    let module = import("runpy").invoke("run_path", &[&text(&path)]);
    verify();
    assert_ne!(module.at("__name__").string(), "__main__");
    module
}

fn args(mock: &R, index: i64) -> R {
    mock.attr("call_args_list").idx(index).attr("args")
}

fn count(mock: &R) -> usize {
    mock.attr("call_args_list").len()
}

fn state(props: &R) -> String {
    assert_eq!(props.len(), 1);
    props.at("State").string()
}

struct Reference {
    adapter: R,
    modem: R,
    message: R,
    conn: R,
    idle: R,
    idle_done: usize,
    path: String,
    radio: String,
}

impl Reference {
    fn new(module: &R, slot: u8, idle: &R) -> Self {
        idle.invoke("reset_mock", &[]);
        let conn = ns(&[
            ("register_object", &mock(&num(1))),
            ("unregister_object", &mock(&flag(true))),
            ("emit_signal", &mock(&none())),
            ("call", &mock(&none())),
            ("call_finish", &mock(&none())),
        ]);
        let adapter = module.at("Adapter").call(&[&conn]);
        adapter.set("mm_owner", &text(OWNER));
        let mm = format!("/org/freedesktop/ModemManager1/Modem/{}", slot - 1);
        let radio = format!("/a22x_sim{slot}_m43_g3");
        let path = format!("{radio}/message_1");
        let modem = module.at("OfModem").call(&[&adapter, &text(&mm)]);
        adapter.attr("modems").put(&mm, &modem);
        modem.set("opath", &text(&radio));
        modem.set("registered", &flag(true));
        conn.attr("register_object").set("return_value", &num(2));
        let message = module
            .at("OfMessage")
            .call(&[&modem, &text(DRAFT), &text(&path)]);
        message.invoke("register", &[]);
        let emit = conn.attr("emit_signal");
        assert_eq!(count(&emit), 1);
        let added = args(&emit, 0);
        assert_eq!(added.idx(1).string(), radio);
        assert_eq!(added.idx(2).string(), MANAGER);
        assert_eq!(added.idx(3).string(), "MessageAdded");
        let body = added.idx(4).unpack();
        assert_eq!(body.idx(0).string(), path);
        assert_eq!(state(&body.idx(1)), "pending");
        emit.invoke("reset_mock", &[]);
        message.invoke("send", &[]);
        let send = args(&conn.attr("call"), 0);
        assert_eq!(send.idx(0).string(), OWNER);
        assert_eq!(send.idx(1).string(), DRAFT);
        assert_eq!(send.idx(2).string(), SMS);
        assert_eq!(send.idx(3).string(), "Send");
        assert_eq!(send.idx(7).string(), "120000");
        Self {
            adapter,
            modem,
            message,
            conn,
            idle: idle.clone(),
            idle_done: 0,
            path,
            radio,
        }
    }

    fn method_return(&self) {
        let calls = self.conn.attr("call");
        let before = count(&calls);
        let finish = self.conn.attr("call_finish");
        finish.set("return_value", &none());
        // Complete the original Send, never issue a second one. A live
        // acknowledgement can schedule exactly one State inspection.
        args(&calls, 0).idx(9).call(&[&self.conn, &none()]);
        if count(&calls) != before {
            assert_eq!(before, 1);
            assert_eq!(count(&calls), 2);
            let get = args(&calls, 1);
            assert_eq!(get.idx(0).string(), OWNER);
            assert_eq!(get.idx(1).string(), DRAFT);
            assert_eq!(get.idx(2).string(), PROPS);
            assert_eq!(get.idx(3).string(), "Get");
            let query = get.idx(4).unpack();
            assert_eq!(query.idx(0).string(), SMS);
            assert_eq!(query.idx(1).string(), "State");
            finish.set(
                "return_value",
                &variant("(v)", &tuple(&[&variant("u", &num(4))])),
            );
            get.idx(9).call(&[&self.conn, &none()]);
        }
    }

    fn action(&mut self, step: Action) {
        match step {
            Action::Inspect => {}
            Action::Return4 => self.method_return(),
            Action::State(code) => {
                let fields = dict(&[("State", &variant("u", &num(code.into())))]);
                let params = variant("(sa{sv}as)", &tuple(&[&text(SMS), &fields, &list(&[])]));
                self.adapter.invoke(
                    "on_props",
                    &[
                        &self.conn,
                        &text(OWNER),
                        &text(DRAFT),
                        &text(PROPS),
                        &text("PropertiesChanged"),
                        &params,
                    ],
                );
            }
            Action::Deleted => {
                self.adapter.invoke(
                    "on_sms_deleted",
                    &[
                        &self.conn,
                        &text(OWNER),
                        &self.modem.attr("mpath"),
                        &text("org.freedesktop.ModemManager1.Modem.Messaging"),
                        &text("Deleted"),
                        &variant("(o)", &tuple(&[&text(DRAFT)])),
                    ],
                );
            }
            Action::Idle => {
                if self.idle_done < count(&self.idle) {
                    let callback = args(&self.idle, self.idle_done as i64).idx(0);
                    self.idle_done += 1;
                    assert!(!callback.call(&[]).yes());
                }
            }
        }
        assert!(count(&self.idle) <= 1);
    }

    fn event(&self) -> Event {
        let emit = self.conn.attr("emit_signal");
        if count(&emit) == 0 {
            return Event::Quiet;
        }
        assert_eq!(count(&emit), 1);
        let call = args(&emit, 0);
        let data = call.idx(4).unpack();
        let event = match call.idx(3).string().as_str() {
            "PropertyChanged" => {
                assert_eq!(call.idx(1).string(), self.path);
                assert_eq!(call.idx(2).string(), MESSAGE);
                assert_eq!(data.idx(0).string(), "State");
                Event::PropertyChanged(data.idx(1).string())
            }
            "MessageRemoved" => {
                assert_eq!(call.idx(1).string(), self.radio);
                assert_eq!(call.idx(2).string(), MANAGER);
                assert_eq!(data.idx(0).string(), self.path);
                Event::MessageRemoved
            }
            _ => panic!("unexpected oFono signal"),
        };
        emit.invoke("reset_mock", &[]);
        event
    }

    fn inspect(&self) -> Observation {
        let inv = ns(&[("return_value", &mock(&none()))]);
        let reply = inv.attr("return_value");
        // Unregistered children have no method to dispatch. Check both the
        // registration and the original manager's listing after drop.
        let unregister = self.conn.attr("unregister_object");
        let properties = if self.message.attr("reg").yes() {
            assert_eq!(count(&unregister), 0);
            let registered = args(&self.conn.attr("register_object"), 1);
            assert_eq!(registered.idx(0).string(), self.path);
            registered.idx(2).call(&[
                &self.conn,
                &text(":1.88"),
                &text(&self.path),
                &text(MESSAGE),
                &text("GetProperties"),
                &none(),
                &inv,
            ]);
            assert_eq!(count(&reply), 1);
            Some(state(&args(&reply, 0).idx(0).unpack().idx(0)))
        } else {
            assert_eq!(count(&unregister), 1);
            assert_eq!(args(&unregister, 0).idx(0).string(), "2");
            assert_eq!(self.modem.attr("sms_tx").len(), 0);
            None
        };
        reply.invoke("reset_mock", &[]);
        self.modem.invoke("m_MessageManager_GetMessages", &[&inv]);
        assert_eq!(count(&reply), 1);
        let rows = args(&reply, 0).idx(0).unpack().idx(0);
        let listing = match rows.len() {
            0 => None,
            1 => {
                assert_eq!(rows.idx(0).idx(0).string(), self.path);
                Some(state(&rows.idx(0).idx(1)))
            }
            _ => panic!("duplicate child"),
        };
        let calls = self.conn.attr("call");
        assert!((1..=2).contains(&count(&calls)));
        let sending =
            properties.as_deref() == Some("pending") && self.message.attr("sending").yes();
        Observation {
            event: self.event(),
            properties,
            listing,
            sending,
            inspections: count(&calls) - 1,
        }
    }
}

fn main() {
    py::init();
    let module = load();
    // Keep the module untouched. Record GLib callbacks at its external
    // boundary and invoke them explicitly, never enter a GLib main loop.
    let idle = mock(&num(1));
    let patch = import("unittest.mock").attr("patch").attr("object").call(&[
        &module.at("GLib"),
        &text("idle_add"),
        &idle,
    ]);
    patch.invoke("start", &[]);
    let quiet = import("contextlib")
        .attr("redirect_stdout")
        .call(&[&import("io").attr("StringIO").call(&[])]);
    quiet.invoke("__enter__", &[]);
    let mut trace = Vec::new();
    for slot in 1..=2 {
        for &(name, actions) in CASES {
            let mut reference = Reference::new(&module, slot, &idle);
            for (step, &action) in actions.iter().enumerate() {
                reference.action(action);
                trace.push(reference.inspect().tsv(slot, name, step, action));
            }
            assert_eq!(reference.idle_done, count(&idle));
        }
    }
    quiet.invoke("__exit__", &[&none(), &none(), &none()]);
    patch.invoke("stop", &[]);
    println!("{}", trace.join("\n"));
}
