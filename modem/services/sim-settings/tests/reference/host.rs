// SPDX-License-Identifier: GPL-2.0-or-later
//! A host-only Rust capture. Only the original code objects named below run.
//! No module-level evaluation, Python source generation, file API or bus.
//! Each PyObject is confined to this bounded, single-use, single-thread test.
//! New references are retained through the last observation then the process exits.
//! CPython bindings adapted from E-rust/audio_mm/roll36/fresh17.rs.
mod cases;
use std::{
    ffi::{c_char, c_int, c_long, c_void, CStr, CString},
    io::Write,
    process::{Command, Stdio},
    ptr::null_mut,
};
type P = *mut c_void;
const NIL: P = null_mut();
#[link(name = "python3.14")]
unsafe extern "C" {
    static mut Py_IsolatedFlag: c_int;
    static mut Py_IgnoreEnvironmentFlag: c_int;
    static mut Py_DontWriteBytecodeFlag: c_int;
    static mut Py_NoSiteFlag: c_int;
    static mut Py_NoUserSiteDirectory: c_int;
    fn Py_InitializeEx(signals: c_int);
    fn Py_FinalizeEx() -> c_int;
    fn Py_CompileString(source: *const c_char, name: *const c_char, mode: c_int) -> P;
    fn PyFunction_New(code: P, globals: P) -> P;
    fn PyDict_New() -> P;
    fn PyDict_GetItem(d: P, key: P) -> P;
    fn PyDict_SetItem(d: P, key: P, v: P) -> c_int;
    fn PyList_New(size: isize) -> P;
    fn PyTuple_New(size: isize) -> P;
    fn PyTuple_SetItem(t: P, i: isize, v: P) -> c_int;
    fn PyTuple_GetItem(t: P, i: isize) -> P;
    fn PyTuple_Size(t: P) -> isize;
    fn PySequence_GetItem(o: P, i: isize) -> P;
    fn PySequence_Size(o: P) -> isize;
    fn Py_IncRef(obj: P);
    fn PyUnicode_FromString(s: *const c_char) -> P;
    fn PyUnicode_AsUTF8(s: P) -> *const c_char;
    fn PyBool_FromLong(n: c_long) -> P;
    fn PyEval_GetBuiltins() -> P;
    fn PySys_SetObject(s: *const c_char, v: P) -> c_int;
    fn PyModule_New(name: *const c_char) -> P;
    fn PyObject_GetAttrString(obj: P, k: *const c_char) -> P;
    fn PyObject_SetAttrString(obj: P, k: *const c_char, v: P) -> c_int;
    fn PyObject_HasAttrString(obj: P, k: *const c_char) -> c_int;
    fn PyObject_CallObject(obj: P, args: P) -> P;
    fn PyErr_Print();
}
fn required(p: P) -> P {
    if p.is_null() {
        unsafe { PyErr_Print() };
        panic!("missing synthetic value")
    };
    p
}
fn ok(r: c_int) {
    if r != 0 {
        unsafe { PyErr_Print() };
        panic!("ffi result {r}")
    }
}
fn c(s: &str) -> CString {
    CString::new(s).unwrap()
}
fn t(s: &str) -> P {
    required(unsafe { PyUnicode_FromString(c(s).as_ptr()) })
}
fn text(p: P) -> String {
    unsafe {
        let s = PyUnicode_AsUTF8(required(p));
        assert!(!s.is_null());
        CStr::from_ptr(s).to_str().unwrap().into()
    }
}
fn truth(v: bool) -> P {
    required(unsafe { PyBool_FromLong(v.into()) })
}
fn none() -> P {
    item(unsafe { PyEval_GetBuiltins() }, "None")
}
fn blank() -> P {
    required(unsafe { PyModule_New(c"sample".as_ptr()) })
}
fn attr(p: P, k: &str) -> P {
    required(unsafe { PyObject_GetAttrString(required(p), c(k).as_ptr()) })
}
fn set(p: P, k: &str, v: P) {
    ok(unsafe { PyObject_SetAttrString(required(p), c(k).as_ptr(), required(v)) })
}
fn item(p: P, k: &str) -> P {
    required(unsafe { PyDict_GetItem(required(p), t(k)) })
}
fn put(p: P, k: &str, v: P) {
    ok(unsafe { PyDict_SetItem(required(p), t(k), required(v)) })
}
fn dict(entries: &[(&str, P)]) -> P {
    let o = required(unsafe { PyDict_New() });
    for &(k, v) in entries {
        put(o, k, v)
    }
    o
}
fn tup(seq: &[P]) -> P {
    unsafe {
        let o = required(PyTuple_New(seq.len() as isize));
        for (i, &v) in seq.iter().enumerate() {
            Py_IncRef(required(v));
            ok(PyTuple_SetItem(o, i as isize, v));
        }
        o
    }
}
fn at(p: P, i: isize) -> P {
    required(unsafe { PyTuple_GetItem(required(p), i) })
}
fn invoke(f: P, args: &[P]) -> P {
    required(unsafe { PyObject_CallObject(required(f), tup(args)) })
}
fn code(parent: P, name: &str) -> P {
    let cs = attr(parent, "co_consts");
    let mut found = NIL;
    for i in 0..unsafe { PyTuple_Size(cs) } {
        let o = at(cs, i);
        if unsafe { PyObject_HasAttrString(o, c"co_name".as_ptr()) } == 1
            && text(attr(o, "co_name")) == name
        {
            assert!(found.is_null());
            found = o;
        }
    }
    required(found)
}
const PATH:&str="17a5639100a1e45840d5b123717a8368f648749d:packaging/a22x/modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/a22x-modemd.py";
const EXPECTED: &[u8] = b"040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9";
#[link(name = "python3.14")]
unsafe extern "C" {
    fn PyLong_FromLongLong(n: i64) -> P;
    fn PyImport_ImportModule(name: *const c_char) -> P;
    fn PyBytes_FromStringAndSize(data: *const c_char, size: isize) -> P;
    fn PyErr_Clear();
    fn PyErr_ExceptionMatches(ty: P) -> c_int;
    fn PyObject_Str(o: P) -> P;
    fn PyObject_IsTrue(o: P) -> c_int;
}
fn main() {
    let file = Command::new("git").args(["show", PATH]).output().unwrap();
    assert!(file.status.success());
    let mut sha = Command::new("sha256sum")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    sha.stdin.take().unwrap().write_all(&file.stdout).unwrap();
    let sum = sha.wait_with_output().unwrap();
    assert!(sum.status.success());
    assert_eq!(&sum.stdout[..64], EXPECTED);
    let bytes = CString::new(file.stdout).unwrap();
    unsafe {
        Py_IsolatedFlag = 1;
        Py_IgnoreEnvironmentFlag = 1;
        Py_DontWriteBytecodeFlag = 1;
        Py_NoSiteFlag = 1;
        Py_NoUserSiteDirectory = 1;
        Py_InitializeEx(0);
        let module = required(Py_CompileString(
            bytes.as_ptr(),
            c"17a5639/a22x-modemd.py".as_ptr(),
            257,
        ));
        capture(module);
        assert_eq!(Py_FinalizeEx(), 0);
    }
}

fn int(n: i64) -> P {
    required(unsafe { PyLong_FromLongLong(n) })
}
fn import(name: &str) -> P {
    required(unsafe { PyImport_ImportModule(c(name).as_ptr()) })
}
fn lit(o: P) -> String {
    text(required(unsafe { PyObject_Str(required(o)) }))
}
fn bit(o: P) -> u8 {
    match unsafe { PyObject_IsTrue(required(o)) } {
        0 => 0,
        1 => 1,
        _ => panic!("invalid truth value"),
    }
}
fn call(o: P, name: &str, args: &[P]) -> P {
    invoke(attr(o, name), args)
}
fn try_call(o: P, name: &str, args: &[P], error: &str) -> Option<P> {
    let f = attr(o, name);
    let exception = item(unsafe { PyEval_GetBuiltins() }, error);
    let value = unsafe { PyObject_CallObject(f, tup(args)) };
    if !value.is_null() {
        return Some(value);
    }
    unsafe {
        if PyErr_ExceptionMatches(exception) != 1 {
            PyErr_Print();
            panic!("{name} unexpected error")
        }
        PyErr_Clear();
    }
    None
}

struct Lab {
    env: P,
    mock: P,
    io: P,
    os: P,
    clock: P,
    glib: P,
    bus: P,
}
impl Lab {
    fn new(module: P) -> Self {
        let io = import("io");
        let mock = attr(import("unittest.mock"), "Mock");
        let re = import("re");
        let stat = import("stat");
        import("struct");
        unsafe { ok(PySys_SetObject(c"path".as_ptr(), PyList_New(0))) }
        let (os, clock, glib, bus) = (blank(), blank(), blank(), blank());
        let builtins = unsafe { PyEval_GetBuiltins() };
        let env = dict(&[
            ("__builtins__", builtins),
            ("__name__", t("offline")),
            ("re", re),
            ("stat", stat),
            ("os", os),
            ("time", clock),
            ("GLib", glib),
            ("slot2_v1", none()),
            ("slot2_v2", none()),
        ]);
        put(
            env,
            "slot2_follows",
            required(unsafe { PyFunction_New(code(module, "slot2_follows"), env) }),
        );
        for key in [
            "SIM2_STATE",
            "SIM2_V2_STATE",
            "MM_SIM",
            "MODEM2",
            "MM_3GPP",
            "SIM2",
            "MM_MODEM",
            "I",
            "RADIO_OFF",
            "STATE",
            "ROOT",
            "DBUS_OM",
        ] {
            put(env, key, t(key));
        }
        let mut base = item(builtins, "object");
        for name in [
            "ReadOnlySlot2",
            "ReadOnlySlot2V2",
            "LocalSlot2",
            "Slot2Domains",
            "SettingsSlot2",
        ] {
            let parent = match name {
                "SettingsSlot2" => item(env, "LocalSlot2"),
                "Slot2Domains" => item(builtins, "object"),
                _ => base,
            };
            let f = required(unsafe { PyFunction_New(code(module, name), env) });
            base = invoke(item(builtins, "__build_class__"), &[f, t(name), parent]);
            put(env, name, base);
        }
        let lab = Self {
            env,
            mock,
            io,
            os,
            clock,
            glib,
            bus,
        };
        // The parent observer has already supplied the synthetic snapshots.
        set(item(env, "LocalSlot2"), "poll", lab.stub(none()));
        put(env, "slot2_objects", lab.stub(lab.view()));
        put(env, "V", lab.stub(none()));
        put(env, "open", lab.stub(none()));
        put(env, "print", lab.stub(none()));
        set(bus, "emit_signal", lab.stub(none()));
        set(os, "path", blank());
        for name in ["exists", "lexists"] {
            set(attr(os, "path"), name, lab.stub(truth(false)))
        }
        for (k, v) in [
            ("O_RDONLY", 0),
            ("O_WRONLY", 1),
            ("O_CLOEXEC", 2),
            ("O_NOFOLLOW", 4),
        ] {
            set(os, k, int(v))
        }
        for name in ["read", "write"] {
            set(os, name, attr(attr(io, "BytesIO"), name))
        }
        set(os, "close", lab.stub(none()));
        set(os, "open", lab.stub(none()));
        set(os, "fstat", lab.stub(metadata(0o100400, 0)));
        set(glib, "timeout_add", lab.stub(none()));
        set(glib, "Error", item(builtins, "RuntimeError"));
        set(clock, "CLOCK_BOOTTIME", int(0));
        lab.time(cases::START);
        lab
    }
    fn stub(&self, value: P) -> P {
        let m = invoke(self.mock, &[]);
        set(m, "return_value", value);
        m
    }
    fn series(&self, items: &[P]) -> P {
        let m = self.stub(none());
        set(m, "side_effect", tup(items));
        m
    }
    fn time(&self, n: u64) {
        for name in ["clock_gettime_ns", "monotonic_ns"] {
            set(self.clock, name, self.stub(int(n as i64)))
        }
    }
    fn buffer(&self, bytes: &[u8]) -> P {
        let b = required(unsafe {
            PyBytes_FromStringAndSize(bytes.as_ptr().cast(), bytes.len() as isize)
        });
        call(self.io, "BytesIO", &[b])
    }
    fn instance(&self) -> P {
        invoke(item(self.env, "SettingsSlot2"), &[t("9,1,1")])
    }
    fn view(&self) -> P {
        dict(&[
            (
                "MODEM2",
                dict(&[("MM_MODEM", dict(&[])), ("MM_3GPP", dict(&[]))]),
            ),
            ("SIM2", dict(&[("MM_SIM", dict(&[]))])),
        ])
    }
    fn on_bus(&self, o: P, event: P) {
        set(o, "last", event);
        set(o, "previous", attr(event, "sample"));
        set(o, "crosscheck", self.stub(event));
        set(o, "bus", self.bus);
        set(o, "objects", self.view());
        set(o, "revise", self.stub(none()));
    }
}
fn metadata(mode: u32, uid: u32) -> P {
    let st = blank();
    set(st, "st_mode", int(mode.into()));
    set(st, "st_uid", int(uid.into()));
    st
}
fn event(status: &str, epoch: i64) -> P {
    let e = blank();
    let s = blank();
    set(e, "run_ns", int(9));
    for name in ["boundary", "card_event"] {
        set(e, name, int(epoch))
    }
    for name in ["cs_event", "ps_event"] {
        set(e, name, int(0))
    }
    for name in ["epoch", "events"] {
        set(s, name, int(epoch))
    }
    for name in ["cs", "ps", "cs_act", "ps_act"] {
        set(s, name, int(-1))
    }
    set(s, "status", t(status));
    set(e, "sample", s);
    e
}

fn capture(module: P) {
    let lab = Lab::new(module);
    let o = lab.instance();
    set(o, "ready_key", attr(o, "selection"));
    cases::replies(|name, op, now, raw| {
        set(attr(lab.os, "open"), "return_value", lab.buffer(raw));
        lab.time(now);
        let result = try_call(
            o,
            "reply",
            &[int(op.into()), int(cases::START as i64)],
            "ValueError",
        );
        let shown = match result {
            None => "reject".into(),
            Some(v) if v == none() => "pending".into(),
            Some(v) => {
                let field = |key| lit(item(v, key));
                let at = field("observed");
                match op {
                    1 => format!("facility:{at}:{}", field("enabled")),
                    2 | 3 => format!("domain:{at}:{}:{}", field("reg"), field("act")),
                    _ => format!("ack:{at}"),
                }
            }
        };
        println!("{name}\t{shown}");
    });
    let fd = lab.buffer(&[]);
    set(attr(lab.os, "open"), "return_value", fd);
    cases::nodes(|name, request, mode, uid| {
        set(attr(lab.os, "fstat"), "return_value", metadata(mode, uid));
        set(lab.os, "close", lab.stub(none()));
        let r = try_call(
            o,
            "open_node",
            &[
                none(),
                int(request.into()),
                int(if request { 0o200 } else { 0o400 }),
            ],
            "OSError",
        );
        let flags = at(attr(attr(attr(lab.os, "open"), "call_args"), "args"), 1);
        assert_eq!(lit(flags), if request { "7" } else { "6" });
        if let Some(h) = r {
            assert_eq!(h, fd)
        }
        println!(
            "{name}\t{}:{}",
            r.is_some() as u8,
            lit(attr(attr(lab.os, "close"), "call_count"))
        );
    });
    project(&lab);
    for scenario in cases::STAGES {
        inspection(&lab, scenario)
    }
}

fn last_args(mock: P) -> P {
    attr(attr(mock, "call_args"), "args")
}
fn project(lab: &Lab) {
    let o = lab.instance();
    println!(
        "init\t{}:{}:{}:{}:{}:{}:{}:{}",
        bit(attr(o, "ready_key")),
        bit(attr(o, "contact")),
        lit(attr(o, "mode")),
        bit(attr(o, "active_query")),
        bit(attr(o, "closed")),
        bit(attr(o, "attempted")),
        bit(attr(o, "lock_reference")),
        bit(attr(attr(o, "domains"), "anchor"))
    );
    for iface in ["MM_SIM", "OTHER"] {
        println!(
            "xml.{iface}\t[{}]",
            text(call(o, "xml_extension", &[t(iface)]))
        )
    }
    for (i, s) in cases::NOTES.iter().enumerate() {
        let input = call(lab.io, "StringIO", &[t(s)]);
        set(item(lab.env, "open"), "return_value", input);
        call(o, "note", &[t("reply"), int(3), int(2), int(33)]);
        let args = last_args(item(lab.env, "print"));
        println!(
            "note.{i}\t{}",
            (0..6)
                .map(|k| lit(at(args, k)))
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    for (i, status) in [
        "PIN_REQUIRED",
        "PUK_REQUIRED",
        "LOCKED",
        "CARD_BLOCKED",
        "READY",
    ]
    .iter()
    .enumerate()
    {
        for matching in [true, false] {
            let o = lab.instance();
            let e = event(status, 1);
            lab.on_bus(o, e);
            set(o, "profile_home", t("synthetic"));
            set(
                o,
                "profile_key",
                if matching {
                    attr(o, "selection")
                } else {
                    none()
                },
            );
            let visible = bit(call(o, "facility_visible", &[]));
            let view = call(o, "decorate", &[lab.view()]);
            let _facility = item(
                item(item(view, "MODEM2"), "MM_3GPP"),
                "EnabledFacilityLocks",
            );
            let home = bit(item(item(view, "SIM2"), "MM_SIM"));
            let last = last_args(item(lab.env, "V"));
            assert_eq!(text(at(last, 0)), if home == 1 { "s" } else { "u" });
            assert_eq!(
                lit(at(last, 1)),
                if home == 1 {
                    "synthetic".into()
                } else {
                    visible.to_string()
                }
            );
            println!("decorate.{i}.{}\t{visible}:{home}", matching as u8);
        }
    }
    for confirmed in [false, true] {
        let o = lab.instance();
        let prior = event("PIN_REQUIRED", 1);
        let fresh = event("READY", 2);
        lab.on_bus(o, prior);
        let before = bit(call(o, "facility_visible", &[]));
        set(o, "spent", truth(confirmed));
        // A pre-existing external observation only. No submit or user input.
        set(o, "note", lab.stub(none()));
        call(o, "unlocked", &[prior, fresh]);
        lab.on_bus(o, fresh);
        let after = bit(call(o, "facility_visible", &[]));
        println!(
            "transition.{}\t{before}:{after}:{}",
            confirmed as u8,
            bit(attr(o, "ready_key"))
        );
        if confirmed {
            set(o, "contact", lab.bus);
            call(
                o,
                "initial",
                &[dict(&[("op", int(1)), ("enabled", int(0))])],
            );
            let zero = bit(call(o, "facility_visible", &[]));
            let reference = bit(attr(o, "lock_reference"));
            set(o, "bus", blank());
            let detached = bit(call(o, "facility_visible", &[]));
            println!("transition.zero\t{after}:{zero}:{reference}:{detached}");
        }
    }
    for published in [true, false] {
        for previous in [true, false] {
            let o = lab.instance();
            lab.on_bus(o, event("READY", 1));
            if !published {
                set(o, "objects", dict(&[]))
            }
            if !previous {
                set(o, "previous", none())
            }
            call(o, "refresh_mode", &[]);
            println!(
                "refresh.{}.{}\t{}",
                published as u8,
                previous as u8,
                lit(attr(attr(o, "revise"), "call_count"))
            );
        }
    }
    for variant in cases::ALIVE {
        let o = lab.instance();
        lab.on_bus(o, event("READY", 1));
        set(o, "contact", lab.bus);
        set(o, "ready_key", attr(o, "selection"));
        set(
            attr(lab.os, "path"),
            "exists",
            lab.stub(truth(variant == "radio")),
        );
        match variant {
            "closed" => set(o, "closed", truth(true)),
            "contact" => set(o, "contact", none()),
            "owner" => set(o, "bus", blank()),
            "last" => set(o, "last", none()),
            "objects" => set(o, "objects", dict(&[])),
            "fresh" => set(o, "crosscheck", lab.stub(none())),
            "changed" => set(o, "crosscheck", lab.stub(event("READY", 2))),
            "locked" => set(o, "crosscheck", lab.stub(event("PIN_REQUIRED", 1))),
            "newer" => {
                let e = event("READY", 1);
                set(attr(e, "sample"), "events", int(2));
                set(o, "crosscheck", lab.stub(e));
            }
            _ => (),
        }
        let ok = try_call(o, "alive", &[], "ValueError").is_some();
        println!(
            "alive.{variant}\t{}:{}",
            ok as u8,
            lit(attr(attr(o, "crosscheck"), "call_count"))
        );
    }
    for variant in [
        "missing", "busy", "denied", "stale", "shape", "tried", "closed", "owner",
    ] {
        let o = lab.instance();
        let e = event("READY", 1);
        lab.on_bus(o, e);
        set(
            o,
            "contact",
            if variant == "owner" { blank() } else { lab.bus },
        );
        set(o, "ready_key", attr(o, "selection"));
        if variant != "missing" {
            set(o, "mode", int(1))
        }
        if variant == "stale" {
            set(o, "crosscheck", lab.stub(none()))
        }
        set(o, "closed", truth(variant == "closed"));
        set(o, "attempted", truth(variant == "tried"));
        set(o, "active_query", truth(variant == "busy"));
        set(o, "desktop", lab.stub(truth(variant != "denied")));
        let args = blank();
        set(args, "get_type_string", lab.stub(t("()")));
        let inv = blank();
        let err = lab.stub(none());
        set(inv, "return_dbus_error", err);
        call(
            o,
            "reject",
            &[
                lab.bus,
                none(),
                t("SIM2"),
                t("MM_SIM"),
                t("EnablePin"),
                args,
                inv,
            ],
        );
        assert_eq!(lit(attr(err, "call_count")), "1");
        assert_eq!(text(at(last_args(err), 1)), "SIM 2 setting unavailable");
        println!(
            "refuse.{variant}\t{}",
            text(at(last_args(err), 0))
                .strip_prefix("I.Error.")
                .unwrap()
        );
    }
}

fn inspection(lab: &Lab, scenario: &str) {
    use cases::{line, END, START, STEP};
    let o = lab.instance();
    let e = event("READY", 1);
    lab.on_bus(o, e);
    set(o, "note", lab.stub(none()));
    lab.time(START);
    set(lab.glib, "timeout_add", lab.stub(none()));
    set(attr(lab.os, "path"), "exists", lab.stub(truth(false)));
    let mut files = vec![];
    let mut stats = vec![];
    let mut requests = vec![];
    let mut stamp = START;
    for op in [3, 2, 1] {
        let w = lab.buffer(&[]);
        files.push(w);
        stats.push(metadata(0o100200, 0));
        requests.push(w);
        if scenario == "pending" && op == 3 {
            files.push(lab.buffer(line(op, stamp, true, false).as_bytes()));
            stats.push(metadata(0o100400, 0));
        }
        let raw = if scenario == "bad" && op == 2 {
            String::from("invalid\n")
        } else {
            line(op, stamp, false, scenario != "disabled")
        };
        files.push(lab.buffer(raw.as_bytes()));
        stats.push(metadata(0o100400, 0));
        stamp += if scenario == "pending" && op == 3 {
            STEP * 2
        } else {
            STEP
        };
    }
    set(lab.os, "open", lab.series(&files));
    set(lab.os, "fstat", lab.series(&stats));
    let poll = || {
        call(o, "poll", &[lab.bus, none()]);
    };
    poll();
    poll();
    let mut pending = 0;
    for tick in 1..=4 {
        if bit(attr(o, "active_query")) == 0 {
            break;
        }
        if tick == 1 {
            match scenario {
                "lost" => set(o, "crosscheck", lab.stub(none())),
                "stale" => set(o, "crosscheck", lab.stub(event("READY", 2))),
                "owner" => set(o, "bus", blank()),
                "radio" => set(attr(lab.os, "path"), "exists", lab.stub(truth(true))),
                _ => (),
            }
        }
        if scenario == "moved" && tick == 3 {
            set(o, "crosscheck", lab.series(&[e, event("READY", 2)]));
        }
        let args = last_args(attr(lab.glib, "timeout_add"));
        assert_eq!(lit(at(args, 0)), "60");
        lab.time(if scenario == "expired" {
            END
        } else {
            START + tick * STEP
        });
        pending += bit(invoke(at(args, 1), &[]));
    }
    if scenario == "owner" {
        set(o, "bus", lab.bus)
    }
    poll();
    let bytes = requests
        .into_iter()
        .map(|b| text(call(call(b, "getvalue", &[]), "hex", &[])))
        .filter(|raw| !raw.is_empty())
        .collect::<Vec<_>>()
        .join(",");
    let domains = attr(o, "domains");
    let status = |k| bit(attr(o, k));
    let calls = attr(attr(o, "note"), "call_args_list");
    let log = (0..unsafe { PySequence_Size(calls) })
        .map(|i| {
            let args = attr(required(unsafe { PySequence_GetItem(calls, i) }), "args");
            let mut words = (0..unsafe { PyTuple_Size(args) })
                .map(|j| lit(at(args, j)))
                .collect::<Vec<_>>();
            words.resize(4, "-1".into());
            words.join(" ")
        })
        .collect::<Vec<_>>()
        .join(",");
    println!(
        "flow.{scenario}\t{bytes}|{pending}:{}:{}:{}:{}:{}:{}|{log}",
        status("closed"),
        status("active_query"),
        lit(attr(o, "mode")),
        bit(call(o, "facility_visible", &[])),
        bit(attr(domains, "visible")),
        lit(attr(attr(o, "revise"), "call_count"))
    );
    call(o, "withdraw", &[]);
    println!(
        "withdraw.{scenario}\t{}:{}:{}",
        bit(attr(o, "objects")),
        bit(attr(domains, "visible")),
        bit(attr(domains, "anchor"))
    );
}
