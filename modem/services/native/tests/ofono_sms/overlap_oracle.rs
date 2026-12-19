//! Host-only recorder, invoked like oracle.rs. No event loop or generated code.
mod overlap_cases;
#[allow(dead_code)]
#[path = "../../../data-service/tests/sim2/cpython.rs"]
mod py;
use overlap_cases::{Action, Event, State, View, CASES, INITIAL};
use py::{dict, flag, import, list, mock, none, ns, num, text, tuple, variant, R};

const SHA: &str = "d5bec35656471cd5f57f981d9c07d2cda594e91cd601e8fc155128cf9e9ab853";
const PEER: &str = ":1.43";
const SMS: &str = "org.freedesktop.ModemManager1.Sms";
const PROPS: &str = "org.freedesktop.DBus.Properties";
const MESSAGE: &str = "org.ofono.Message";
const MANAGER: &str = "org.ofono.MessageManager";

fn args(mock: &R, index: usize) -> R {
    mock.attr("call_args_list").idx(index as i64).attr("args")
}

fn count(mock: &R) -> usize {
    mock.attr("call_args_list").len()
}

struct Recorder {
    conn: R,
    modem: R,
    idle: R,
    active: Vec<R>,
    reply: Option<R>,
}

impl Recorder {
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
        adapter.set("mm_owner", &text(PEER));
        let mm = format!("/org/freedesktop/ModemManager1/Modem/{}", slot - 1);
        let modem = module.at("OfModem").call(&[&adapter, &text(&mm)]);
        adapter.attr("modems").put(&mm, &modem);
        modem.set("opath", &text(&format!("/a22x_sim{slot}_m43_g3")));
        modem.set("registered", &flag(true));
        Self {
            conn,
            modem,
            idle: idle.clone(),
            active: vec![],
            reply: None,
        }
    }

    fn register(&mut self) {
        assert!(self
            .active
            .iter()
            .all(|m| m.attr("state").string() != "pending"));
        let id = self.active.len();
        assert!(id < 2);
        self.conn
            .attr("register_object")
            .set("return_value", &num(2 + id as i64));
        let draft = format!("/org/freedesktop/ModemManager1/SMS/{}", 7 + id);
        let child = self.modem.invoke("new_message", &[&text(&draft)]);
        let calls = self.conn.attr("call");
        let index = count(&calls);
        child.invoke("send", &[]);
        assert_eq!(count(&calls), index + 1);
        let call = args(&calls, index);
        assert_eq!(call.idx(0).string(), PEER);
        assert_eq!(call.idx(1).string(), draft);
        assert_eq!(call.idx(2).string(), SMS);
        assert_eq!(call.idx(3).string(), "Send");
        assert_eq!(call.idx(7).string(), "120000");
        self.reply = Some(call.idx(9));
        self.active.push(child);
    }

    fn complete(&mut self, timeout: bool, state: Option<u32>) {
        let finish = self.conn.attr("call_finish");
        let calls = self.conn.attr("call");
        let index = count(&calls);
        let error = |name| {
            import("gi.repository.Gio")
                .attr("DBusError")
                .invoke("new_for_dbus_error", &[&text(name), &text("synthetic")])
        };
        finish.set("return_value", &none());
        if timeout {
            finish.set("side_effect", &error("org.freedesktop.DBus.Error.NoReply"));
        }
        self.reply.take().unwrap().call(&[&self.conn, &none()]);
        finish.set("side_effect", &none());
        if count(&calls) > index {
            assert_eq!(count(&calls), index + 1);
            let get = args(&calls, index);
            assert_eq!(get.idx(0).string(), PEER);
            assert_eq!(
                get.idx(1).string(),
                self.active.last().unwrap().attr("spath").string()
            );
            assert_eq!(get.idx(2).string(), PROPS);
            assert_eq!(get.idx(3).string(), "Get");
            let query = get.idx(4).unpack();
            assert_eq!(query.idx(0).string(), SMS);
            assert_eq!(query.idx(1).string(), "State");
            if let Some(code) = state {
                finish.set(
                    "return_value",
                    &variant("(v)", &tuple(&[&variant("u", &num(code.into()))])),
                );
            } else {
                finish.set(
                    "side_effect",
                    &error("org.freedesktop.DBus.Error.UnknownProperty"),
                );
            }
            get.idx(9).call(&[&self.conn, &none()]);
            finish.set("side_effect", &none());
        }
    }

    fn step(&mut self, action: Action) {
        match action {
            Action::Next => self.register(),
            Action::Reply(code) => self.complete(false, code),
            Action::NoReply(_, code) => self.complete(true, Some(code)),
            Action::Delete(i) => {
                self.modem
                    .invoke("sms_gone", &[&self.active[i].attr("spath")]);
            }
            Action::Idle => {
                for i in 0..count(&self.idle) {
                    assert!(!args(&self.idle, i).idx(0).call(&[]).yes());
                }
                self.idle.invoke("reset_mock", &[]);
            }
            Action::Signal(_, _) | Action::Invalidate => {
                let (changed, invalid) = match action {
                    Action::Signal(code, _) => (
                        dict(&[("State", &variant("u", &num(code.into())))]),
                        list(&[]),
                    ),
                    _ => (dict(&[]), list(&[&text("State")])),
                };
                let params = variant("(sa{sv}as)", &tuple(&[&text(SMS), &changed, &invalid]));
                let path = self.active.last().unwrap().attr("spath");
                self.modem.attr("ad").invoke(
                    "on_props",
                    &[
                        &self.conn,
                        &text(PEER),
                        &path,
                        &text(PROPS),
                        &text("PropertiesChanged"),
                        &params,
                    ],
                );
            }
        }
    }

    fn observe(&self) -> (View, Vec<Event>) {
        let inv = ns(&[("return_value", &mock(&none()))]);
        let reply = inv.attr("return_value");
        self.modem.invoke("m_MessageManager_GetMessages", &[&inv]);
        let rows = args(&reply, 0).idx(0).unpack().idx(0);
        assert_eq!(rows.len(), self.modem.attr("sms_tx").len());
        let mut listing = rows.iter();
        let mut states = [State::Absent; 2];
        for (i, child) in self.active.iter().enumerate() {
            if !child.attr("reg").yes() {
                continue;
            }
            let path = child.attr("opath");
            let row = listing.next().unwrap();
            assert_eq!(row.idx(0).string(), path.string());
            let registered = args(&self.conn.attr("register_object"), i + 1);
            assert_eq!(registered.idx(0).string(), path.string());
            reply.invoke("reset_mock", &[]);
            registered.idx(2).call(&[
                &self.conn,
                &text(":1.88"),
                &path,
                &text(MESSAGE),
                &text("GetProperties"),
                &none(),
                &inv,
            ]);
            assert_eq!(count(&reply), 1);
            let props = args(&reply, 0).idx(0).unpack().idx(0);
            assert_eq!(props.len(), 1);
            let value = props.at("State").string();
            assert_eq!(row.idx(1).at("State").string(), value);
            states[i] = State::from_public(&value, child.attr("sending").yes());
        }
        assert!(listing.next().is_none());
        assert_eq!(
            count(&self.conn.attr("unregister_object")) + rows.len(),
            self.active.len()
        );
        let emit = self.conn.attr("emit_signal");
        let index = |path: R| {
            self.active
                .iter()
                .position(|m| m.attr("opath").string() == path.string())
                .unwrap()
        };
        let mut events = Vec::new();
        for i in 0..count(&emit) {
            let call = args(&emit, i);
            let data = call.idx(4).unpack();
            let field = call.idx(3).string();
            events.push(match field.as_str() {
                "PropertyChanged" => {
                    assert_eq!(call.idx(2).string(), MESSAGE);
                    assert_eq!(data.idx(0).string(), "State");
                    Event::Changed(
                        index(call.idx(1)),
                        State::from_public(&data.idx(1).string(), false),
                    )
                }
                "MessageRemoved" | "MessageAdded" => {
                    assert_eq!(call.idx(1).string(), self.modem.attr("opath").string());
                    assert_eq!(call.idx(2).string(), MANAGER);
                    let id = index(data.idx(0));
                    if field == "MessageRemoved" {
                        Event::Removed(id)
                    } else {
                        assert_eq!(data.idx(1).at("State").string(), "pending");
                        Event::Added(id)
                    }
                }
                _ => panic!("unexpected signal"),
            });
        }
        emit.invoke("reset_mock", &[]);
        (
            View(states, count(&self.conn.attr("call")) - self.active.len()),
            events,
        )
    }
}

fn main() {
    py::init();
    let path = std::env::args().nth(1).expect("absolute D18 oFono path");
    assert!(std::path::Path::new(&path).is_absolute());
    let verify = || {
        let file = import("pathlib").attr("Path").call(&[&text(&path)]);
        let digest = import("hashlib").invoke("sha256", &[&file.invoke("read_bytes", &[])]);
        assert_eq!(digest.invoke("hexdigest", &[]).string(), SHA);
    };
    verify();
    let module = import("runpy").invoke("run_path", &[&text(&path)]);
    verify();
    assert_ne!(module.at("__name__").string(), "__main__");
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
    for slot in 1..=2 {
        for &(name, steps) in CASES {
            let mut recorder = Recorder::new(&module, slot, &idle);
            recorder.register();
            assert_eq!(recorder.observe(), (INITIAL, vec![Event::Added(0)]));
            let mut before = INITIAL;
            for (i, &step) in steps.iter().enumerate() {
                recorder.step(step.action);
                let (after, signals) = recorder.observe();
                assert_eq!(after, step.d18, "{name} {i}");
                let row = step.row(before, after, signals);
                println!("{slot}\t{name}\t{i}\t{row}");
                before = after;
            }
            assert_eq!(count(&idle), 0);
        }
    }
    quiet.invoke("__exit__", &[&none(), &none(), &none()]);
    patch.invoke("stop", &[]);
}
