//! A host-only Rust capture. Only the original code objects named below run.
//! No module-level evaluation, Python source generation, file API or bus.
//! Each PyObject is confined to this bounded, single-use, single-thread test.
//! New references are retained through the last observation then the process exits.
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

// The helpers above are shared in style with the offline roll36 Rust
// captures. This file is a standalone host tool, never linked into the driver.
mod cases;
use cases::{Case, Queue, Stamp};
const BASE: &str = "17a5639100a1e45840d5b123717a8368f648749d";
const HASHES: [[&str; 2]; 2] = [
    [
        "55512b6e74f14b411a9eda4310105014bd8175c21ab17850d98613778391d644",
        "c1777ce7ea10942ba7276aae4f2dcb923a6cdf4ff6c80e51d4bb7dbcb9e03156",
    ],
    [
        "6f985e653d81de060a4a4e7023201c99fc7c97a50bf66556ed29154c39b24793",
        "fab095a038ee0ffc86dac2b8132fbc0db4d11c155ff2069004f941ae2aaa4c0d",
    ],
];
#[repr(C)]
struct Def {
    name: *const c_char,
    callback: unsafe extern "C" fn(P, P) -> P,
    flags: c_int,
    doc: *const c_char,
}
unsafe extern "C" {
    fn PyImport_ImportModule(name: *const c_char) -> P;
    fn PyLong_FromLongLong(v: i64) -> P;
    fn PyFloat_FromDouble(v: f64) -> P;
    fn PyFloat_AsDouble(v: P) -> f64;
    fn PyCFunction_NewEx(def: *const Def, ctx: P, module: P) -> P;
    fn PyList_Append(p: P, v: P) -> c_int;
    fn PyList_Size(p: P) -> isize;
    fn PyList_GetItem(p: P, i: isize) -> P;
    fn PyObject_Str(v: P) -> P;
    fn PyErr_SetNone(exc: P);
    fn PyErr_ExceptionMatches(exc: P) -> c_int;
    fn PyErr_Clear();
    fn PyObject_RichCompareBool(a: P, b: P, op: c_int) -> c_int;
}
fn imported(name: &str) -> P {
    required(unsafe { PyImport_ImportModule(c(name).as_ptr()) })
}
fn builtin(key: &str) -> P {
    item(unsafe { PyEval_GetBuiltins() }, key)
}
fn number(n: i64) -> P {
    required(unsafe { PyLong_FromLongLong(n) })
}
fn float(n: f64) -> P {
    required(unsafe { PyFloat_FromDouble(n) })
}
fn ns(v: Option<u64>) -> P {
    v.map_or_else(none, |n| number(n.try_into().unwrap()))
}
fn stamp(value: Stamp) -> P {
    value.map_or_else(none, |(rx, age)| {
        tup(&[number(rx), age.map_or_else(none, number)])
    })
}
fn string(p: P) -> String {
    text(required(unsafe { PyObject_Str(p) }))
}
fn list(values: &[P]) -> P {
    invoke(builtin("list"), &[tup(values)])
}
fn len(p: P) -> usize {
    usize::try_from(unsafe { PyList_Size(p) }).unwrap()
}
fn entry(p: P, i: usize) -> P {
    required(unsafe { PyList_GetItem(p, i as isize) })
}
fn stub(ctx: P, callback: unsafe extern "C" fn(P, P) -> P) -> P {
    let def = Box::leak(Box::new(Def {
        name: c"sample".as_ptr(),
        callback,
        flags: 1,
        doc: std::ptr::null(),
    }));
    required(unsafe { PyCFunction_NewEx(def, ctx, NIL) })
}
// Both hooks are called synchronously by the original functions under the
// interpreter lock. Return a new reference on success or an exception.
unsafe extern "C" fn capture(ctx: P, args: P) -> P {
    unsafe {
        if PyList_Append(PyTuple_GetItem(ctx, 0), args) != 0 {
            return NIL;
        }
        let n = PyTuple_GetItem(ctx, 1);
        if PyTuple_Size(ctx) == 3 {
            PyErr_SetNone(PyTuple_GetItem(ctx, 2));
            return NIL;
        }
        Py_IncRef(n);
        n
    }
}
fn module(source: &[u8]) -> P {
    let source = CString::new(source).unwrap();
    required(unsafe { Py_CompileString(source.as_ptr(), c"17a5639/ims".as_ptr(), 257) })
}
fn original(slot: usize, file: &str, hash: &str) -> Vec<u8> {
    let lane = if slot == 1 {
        "a22x-volte"
    } else {
        "a22x-volte2"
    };
    let path = format!("{BASE}:packaging/a22x/modem-userspace/root-usr/lib/a22x/lib/{lane}/{file}");
    let out = Command::new("git").args(["show", &path]).output().unwrap();
    assert!(out.status.success());
    let mut sha = Command::new("sha256sum")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    sha.stdin.take().unwrap().write_all(&out.stdout).unwrap();
    let sum = sha.wait_with_output().unwrap();
    assert!(sum.status.success());
    assert_eq!(&sum.stdout[..64], hash.as_bytes());
    out.stdout
}
fn function(parent: P, name: &str, env: P) -> P {
    let f = required(unsafe { PyFunction_New(code(parent, name), env) });
    put(env, name, f);
    f
}
struct Original {
    env: P,
    clock: P,
    cls: P,
    attach: P,
    queue: P,
    deque: P,
}
impl Original {
    fn new(service: P, ims: P, re: P, deque: P) -> Self {
        let clock = blank();
        set(clock, "CLOCK_BOOTTIME", number(7));
        let fields = blank();
        let env = dict(&[
            ("__builtins__", unsafe { PyEval_GetBuiltins() }),
            ("re", re),
            ("time", clock),
            ("I_", fields),
        ]);
        for name in ["headers", "header"] {
            set(fields, name, function(ims, name, env));
        }
        for name in [
            "_unquoted_parts",
            "cancel_codes",
            "cancel_relation",
            "elapsed",
            "idle_observation",
            "report_mt_timing",
            "mt_clock",
            "offer_age",
            "arrival",
            "report_offer",
        ] {
            function(service, name, env);
        }
        let cls = invoke(
            builtin("type"),
            &[t("ArrivedText"), tup(&[builtin("str")]), dict(&[])],
        );
        let attach = function(code(ims, "ArrivedText"), "attach", env);
        let queue = function(code(ims, "Ims"), "queued_cancel", env);
        Self {
            env,
            clock,
            cls,
            attach,
            queue,
            deque,
        }
    }
    fn msg(&self, text: &str, dt: Stamp) -> P {
        invoke(self.attach, &[self.cls, t(text), stamp(dt)])
    }
    fn queued(&self, q: &Queue) -> String {
        let all: Vec<_> = q
            .all()
            .enumerate()
            .map(|(i, msg)| self.msg(msg, Queue::stamp(i, msg)))
            .collect();
        let pending = invoke(self.deque, &[tup(&all[..q.pending.len()]), number(32)]);
        let mut available = all[q.pending.len()..].to_vec();
        available.push(none());
        let net = list(&available);
        let owner = blank();
        set(owner, "pending", pending);
        set(owner, "_read_network", attr(net, "pop"));
        let selected = invoke(self.queue, &[owner, t(&q.invite)]);
        let index = |p| {
            let i = all.iter().position(|v| *v == p).expect("message identity");
            let msg = q.all().nth(i).unwrap();
            assert_eq!(text(p), msg);
            if let Some(dt) = Queue::stamp(i, msg) {
                assert_eq!(
                    unsafe { PyObject_RichCompareBool(attr(p, "timing"), stamp(Some(dt)), 2) },
                    1
                );
            }
            i
        };
        let queue = invoke(builtin("list"), &[pending]);
        let order = (0..len(queue)).map(|i| index(entry(queue, i))).collect();
        let reads = available.len() - len(net);
        for i in 0..len(net) {
            assert_eq!(entry(net, i), available[reads + i]);
        }
        let output = cases::queue_result(
            (selected != none()).then(|| index(selected)),
            order,
            reads,
            len(net).saturating_sub(1),
        );
        assert_eq!(output, q.expected(q.python));
        output
    }
    fn sample(&self, method: &str, boot: u64, error: Option<&str>) -> String {
        let reads = list(&[]);
        let seconds = method == "elapsed";
        let value = if seconds {
            float(boot as f64 / 1e9)
        } else {
            number(boot as i64)
        };
        let mut ctx = vec![reads, value];
        if let Some(err) = error {
            ctx.push(builtin(err));
        }
        set(
            self.clock,
            if seconds {
                "clock_gettime"
            } else {
                "clock_gettime_ns"
            },
            stub(tup(&ctx), capture),
        );
        let result = unsafe { PyObject_CallObject(item(self.env, method), tup(&[])) };
        if result.is_null() {
            assert!(seconds);
            let name = error.unwrap();
            unsafe {
                assert_eq!(PyErr_ExceptionMatches(builtin(name)), 1);
                PyErr_Clear();
            }
            assert_eq!(len(reads), 1);
            assert_eq!(string(entry(reads, 0)), "(7,)");
            return format!("error={name}");
        }
        assert_eq!(len(reads), 1);
        assert_eq!(string(entry(reads, 0)), "(7,)");
        if seconds {
            format!("seconds={:.9}", unsafe { PyFloat_AsDouble(result) })
        } else {
            string(result)
        }
    }
    fn run(&self, method: &str, name: &str, case: &Case) -> String {
        let f = item(self.env, method.rsplit('.').next().unwrap());
        let logged = list(&[]);
        let mut ctx = vec![logged, none()];
        if name == "sink_failure" {
            ctx.push(builtin("OSError"));
        }
        put(self.env, "log", stub(tup(&ctx), capture));
        let output = match case {
            Case::Codes(s) => {
                let codes = invoke(f, &[t(s)]);
                assert_eq!(unsafe { PyTuple_Size(codes) }, 2);
                return format!("{} {}", text(at(codes, 0)), text(at(codes, 1)));
            }
            Case::Relation(a, b) => return text(invoke(f, &[t(a), t(b)])),
            Case::Clock { boot, mono, error } => {
                assert!(mono <= boot);
                return self.sample(method, *boot, *error);
            }
            Case::Age(s, wall) => return text(invoke(f, &[t(s), wall.map_or_else(none, float)])),
            Case::Arrival(dt) => {
                return string(invoke(f, &[self.msg(&cases::packet("INVITE", ""), *dt)]))
            }
            Case::Timing(i, c, times) => invoke(
                f,
                &[
                    self.msg(&cases::packet("INVITE", ""), *i),
                    self.msg(&cases::packet("CANCEL", ""), *c),
                    ns(times[0]),
                    ns(times[1]),
                    ns(times[2]),
                    ns(times[3]),
                ],
            ),
            Case::Offer {
                invite,
                stamp,
                wall,
                start,
                marks,
                reliable,
                qos,
            } => {
                let st = dict(&[]);
                for (key, n) in [
                    "trying_boot",
                    "prepare_boot",
                    "prepared_boot",
                    "ring_boot",
                    "cancel_arrival",
                ]
                .into_iter()
                .zip(*marks)
                {
                    if n.is_some() {
                        put(st, key, ns(n));
                    }
                }
                invoke(
                    f,
                    &[
                        self.msg(invite, *stamp),
                        wall.map_or_else(none, float),
                        ns(*start),
                        st,
                        truth(*reliable),
                        truth(*qos),
                    ],
                )
            }
            Case::Queue(q) => return self.queued(q),
        };
        assert_eq!(output, none());
        assert_eq!(len(logged), 1);
        let args = entry(logged, 0);
        (0..unsafe { PyTuple_Size(args) })
            .map(|i| string(at(args, i)))
            .collect::<Vec<_>>()
            .join(" ")
    }
}
fn main() {
    let sources: Vec<_> = HASHES
        .iter()
        .enumerate()
        .map(|(i, h)| {
            (
                original(i + 1, "a22x_ims.py", h[0]),
                original(i + 1, "ims.py", h[1]),
            )
        })
        .collect();
    unsafe {
        Py_IsolatedFlag = 1;
        Py_IgnoreEnvironmentFlag = 1;
        Py_DontWriteBytecodeFlag = 1;
        Py_NoSiteFlag = 1;
        Py_NoUserSiteDirectory = 1;
        Py_InitializeEx(0);
    }
    let re = imported("re");
    let deque = attr(imported("collections"), "deque");
    imported("email.utils");
    ok(unsafe { PySys_SetObject(c"path".as_ptr(), PyList_New(0)) });
    for (index, (service, ims)) in sources.iter().enumerate() {
        let original = Original::new(module(service), module(ims), re, deque);
        cases::matrix(|method, name, input| {
            let result = original.run(method, name, &input);
            println!("{}\t{method}\t{name}\t{result}", index + 1);
        });
    }
    assert_eq!(unsafe { Py_FinalizeEx() }, 0);
}
