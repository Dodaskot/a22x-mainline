//! Standalone host oracle for api::tests::persim_frames. Compile explicitly
//! with rustc --edition 2021 tests/persim_reference.rs -lpython3.14.
//! Cargo test builds contain no interpreter. The target under comparison
//! consumes only method-call blobs on stdin, with no D-Bus connection.
#![cfg(not(test))]
#![deny(unsafe_op_in_unsafe_fn)]
#[path = "../src/sha.rs"]
mod sha;
use std::fs::File;
use std::io::{BufWriter, Write};

// Only complete, pinned, unmodified definitions are compiled by CPython.
// No generated Python source or import of the modem program.
mod cpython {
    use std::ffi::{c_char, c_int, c_void, CString};
    use std::ptr::{null_mut, NonNull};
    type Ptr = *mut c_void;
    extern "C" {
        static mut Py_IsolatedFlag: c_int;
        static mut Py_DontWriteBytecodeFlag: c_int;
        fn Py_InitializeEx(signals: c_int);
        fn PyErr_PrintEx(last: c_int);
        fn PyErr_GetRaisedException() -> Ptr;
        fn PyImport_ImportModule(name: *const c_char) -> Ptr;
        fn PyObject_GetAttrString(obj: Ptr, name: *const c_char) -> Ptr;
        fn PyObject_SetAttrString(obj: Ptr, name: *const c_char, v: Ptr) -> c_int;
        fn PyObject_GetItem(obj: Ptr, k: Ptr) -> Ptr;
        fn PyObject_SetItem(obj: Ptr, k: Ptr, v: Ptr) -> c_int;
        fn PyObject_Vectorcall(obj: Ptr, args: *const Ptr, n: usize, kw: Ptr) -> Ptr;
        fn PyUnicode_FromStringAndSize(s: *const c_char, n: isize) -> Ptr;
        fn PyUnicode_AsUTF8AndSize(obj: Ptr, len: *mut isize) -> *const c_char;
        fn PyLong_FromUnsignedLongLong(n: u64) -> Ptr;
        fn PyLong_AsUnsignedLongLong(obj: Ptr) -> u64;
        fn PyBool_FromLong(value: std::ffi::c_long) -> Ptr;
        fn PyBytes_AsStringAndSize(obj: Ptr, s: *mut *mut c_char, len: *mut isize) -> c_int;
        fn PyTuple_New(n: isize) -> Ptr;
        fn PyTuple_SetItem(obj: Ptr, i: isize, v: Ptr) -> c_int;
        fn PyDict_New() -> Ptr;
        fn PyObject_Call(obj: Ptr, args: Ptr, kwargs: Ptr) -> Ptr;
        fn PyObject_Length(obj: Ptr) -> isize;
        fn Py_IncRef(obj: Ptr);
        fn Py_DecRef(obj: Ptr);
    }

    pub fn init() {
        // SAFETY: single-threaded host test, exactly once before any C API use.
        unsafe {
            Py_IsolatedFlag = 1;
            Py_DontWriteBytecodeFlag = 1;
            Py_InitializeEx(0);
        }
    }

    // One owned reference. The host keeps the GIL for this entire process.
    // The test never passes objects to other threads or finalizes CPython.
    pub struct Py(NonNull<c_void>);
    impl Drop for Py {
        fn drop(&mut self) {
            // SAFETY: exactly one matching decref per owned reference.
            unsafe { Py_DecRef(self.ptr()) }
        }
    }
    impl Py {
        fn ptr(&self) -> Ptr {
            self.0.as_ptr()
        }
        fn take(ptr: Ptr) -> Self {
            Self(NonNull::new(ptr).unwrap_or_else(|| {
                unsafe { PyErr_PrintEx(0) };
                panic!("unexpected failure in the local oracle")
            }))
        }
        pub fn attr(&self, name: &str) -> Self {
            let name = CString::new(name).unwrap();
            // SAFETY: the name and self live through this call. New reference.
            Self::take(unsafe { PyObject_GetAttrString(self.ptr(), name.as_ptr()) })
        }
        pub fn set(&self, name: &str, v: &Self) {
            let name = CString::new(name).unwrap();
            assert_eq!(
                unsafe { PyObject_SetAttrString(self.ptr(), name.as_ptr(), v.ptr()) },
                0
            );
        }
        pub fn get(&self, key: &Self) -> Self {
            Self::take(unsafe { PyObject_GetItem(self.ptr(), key.ptr()) })
        }
        pub fn at(&self, index: u64) -> Self {
            self.get(&num(index))
        }
        pub fn put(&self, key: &str, v: &Self) {
            assert_eq!(
                unsafe { PyObject_SetItem(self.ptr(), s(key).ptr(), v.ptr()) },
                0
            );
        }
        pub fn size(&self) -> usize {
            unsafe { PyObject_Length(self.ptr()) }.try_into().unwrap()
        }
        pub fn text(&self) -> String {
            let mut size = 0;
            // SAFETY: CPython owns this buffer for the lifetime of self.
            let p = unsafe { PyUnicode_AsUTF8AndSize(self.ptr(), &mut size) };
            assert!(!p.is_null() && size >= 0);
            let bytes = unsafe { std::slice::from_raw_parts(p.cast(), size as usize) };
            std::str::from_utf8(bytes).unwrap().to_owned()
        }
        pub fn number(&self) -> u64 {
            unsafe { PyLong_AsUnsignedLongLong(self.ptr()) }
        }
        pub fn bytes(&self) -> Vec<u8> {
            let mut size = 0;
            let mut out = null_mut();
            assert_eq!(
                unsafe { PyBytes_AsStringAndSize(self.ptr(), &mut out, &mut size) },
                0
            );
            assert!(!out.is_null() && size >= 0);
            // SAFETY: on success the pointer is valid until self is dropped.
            unsafe { std::slice::from_raw_parts(out.cast(), size as usize) }.to_vec()
        }
        fn invoke(&self, args: &[&Self]) -> Ptr {
            let values: Vec<_> = args.iter().map(|p| p.ptr()).collect();
            // SAFETY: all positional arguments are borrowed while calling.
            unsafe { PyObject_Vectorcall(self.ptr(), values.as_ptr(), values.len(), null_mut()) }
        }
        pub fn call(&self, args: &[&Self]) -> Self {
            Self::take(self.invoke(args))
        }
        pub fn checked(&self, args: &[&Self]) -> Result<Self, String> {
            Self::outcome(self.invoke(args))
        }
        pub fn same(&self, other: &Self) -> bool {
            self.ptr() == other.ptr()
        }
        pub fn with_keywords(&self, args: &[&Self], kw: &Self) -> Result<Self, String> {
            let args = tuple(args);
            // SAFETY: args is an owned tuple and kw is the live keyword dictionary.
            Self::outcome(unsafe { PyObject_Call(self.ptr(), args.ptr(), kw.ptr()) })
        }
        fn outcome(value: Ptr) -> Result<Self, String> {
            if let Some(obj) = NonNull::new(value) {
                return Ok(Self(obj));
            }
            let e = Self::take(unsafe { PyErr_GetRaisedException() });
            assert_eq!(e.attr("__class__").attr("__name__").text(), "PerSimRefused");
            Err(e.attr("error").text())
        }
        pub fn unpack(&self) -> Self {
            self.attr("unpack").call(&[])
        }
    }
    pub fn import(name: &str) -> Py {
        let n = CString::new(name).unwrap();
        Py::take(unsafe { PyImport_ImportModule(n.as_ptr()) })
    }
    pub fn dict() -> Py {
        Py::take(unsafe { PyDict_New() })
    }
    pub fn s(v: &str) -> Py {
        Py::take(unsafe { PyUnicode_FromStringAndSize(v.as_ptr().cast(), v.len() as isize) })
    }
    pub fn num(v: u64) -> Py {
        Py::take(unsafe { PyLong_FromUnsignedLongLong(v) })
    }
    pub fn flag(v: bool) -> Py {
        Py::take(unsafe { PyBool_FromLong(v.into()) })
    }
    pub fn tuple(items: &[&Py]) -> Py {
        let obj = Py::take(unsafe { PyTuple_New(items.len() as isize) });
        for (i, p) in items.iter().enumerate() {
            // SAFETY: new, unshared tuple and valid index. SetItem steals one reference.
            unsafe {
                Py_IncRef(p.ptr());
                assert_eq!(PyTuple_SetItem(obj.ptr(), i as isize, p.ptr()), 0);
            }
        }
        obj
    }
}
use cpython::{dict, flag, import, num, s, tuple, Py};

const MM: &str = "org.freedesktop.ModemManager1";
const EXT: &str = "org.a22x.ModemAuthority1";
const V: &str = "org.freedesktop.ModemManager1.Modem.Voice";
const SMS: &str = "org.freedesktop.ModemManager1.Modem.Messaging";
const CALL: &str = "org.freedesktop.ModemManager1.Call";
const CHILD: &str = "org.freedesktop.ModemManager1.Sms";
const USSD: &str = "org.freedesktop.ModemManager1.Modem.Modem3gpp.Ussd";
const ROOT: &str = "/org/freedesktop/ModemManager1";
const MODEMS: [&str; 2] = [
    "/org/freedesktop/ModemManager1/Modem/0",
    "/org/freedesktop/ModemManager1/Modem/1",
];
const VOICE_PATH: &str = "/org/freedesktop/ModemManager1/Call/4294967297";
const TEXT_PATH: &str = "/org/freedesktop/ModemManager1/SMS/4294967298";
const EPOCH: [u64; 2] = [7, 11];

struct Oracle {
    env: Py,
    variant: Py,
    gio: Py,
    caps: Py,
    namespace: Py,
    mock: Py,
    frames: BufWriter<File>,
    output: BufWriter<File>,
    count: usize,
}
fn list(items: &[&Py]) -> Py {
    import("builtins").attr("list").call(&[&tuple(items)])
}
fn digest(p: &Py) -> String {
    sha::digest(p.text().as_bytes())
}
impl Oracle {
    fn new(path: &str, prefix: &str) -> Self {
        let bytes = std::fs::read(path).unwrap();
        let hash = sha::digest(&bytes);
        assert!(matches!(
            hash.as_str(),
            "040be4d1e61a7bbad32abbedd04caea9ff8fbee5f0e27bd0c9003674110835f9"
                | "ca73792460b2c53162e54f474e03b60cf665c613c69a3c54f783ed99c6b84e20"
        ));
        let builtin = import("builtins");
        let variant = import("gi.repository.GLib").attr("Variant");
        let gio = import("gi.repository.Gio");
        let caps = gio.attr("DBusCapabilityFlags").attr("NONE");
        let env = dict();
        for (k, v) in [
            ("__name__", "oracle"),
            ("I", MM),
            ("MODEM", MODEMS[0]),
            ("MODEM2", MODEMS[1]),
        ] {
            env.put(k, &s(v));
        }
        env.put("PERSIM_IFACES", &tuple(&[&s(V), &s(SMS), &s(USSD)]));
        env.put("os", &import("os"));
        env.put("re", &import("re"));
        env.put("GLib", &import("gi.repository.GLib"));
        env.put("V", &variant);
        let ast = import("ast");
        let module = ast
            .attr("parse")
            .call(&[&s(std::str::from_utf8(&bytes).unwrap())]);
        let body = module.attr("body");
        let selected = list(&[]);
        for i in 0..body.size() {
            let item = body.at(i as u64);
            let kind = item.attr("__class__").attr("__name__").text();
            if kind == "Assign" {
                let target = item.attr("targets").at(0);
                if target.attr("__class__").attr("__name__").text() == "Name"
                    && matches!(target.attr("id").text().as_str(), "EMERGENCY" | "SMS_PROPS")
                {
                    selected.attr("append").call(&[&item]);
                }
            }
            if !matches!(kind.as_str(), "ClassDef" | "FunctionDef") {
                continue;
            }
            let name = item.attr("name").text();
            if matches!(
                name.as_str(),
                "PerSimRefused"
                    | "PerSim"
                    | "ModemAuthority"
                    | "AuthorityReply"
                    | "voice_create_types"
                    | "sms_create_types"
                    | "sms_draft"
                    | "call_destination"
            ) {
                selected.attr("append").call(&[&item]);
            }
        }
        assert_eq!(selected.size(), 10);
        module.set("body", &selected);
        let code = builtin
            .attr("compile")
            .call(&[&module, &s("pinned-mm"), &s("exec")]);
        builtin.attr("exec").call(&[&code, &env]);
        let open = |suffix| BufWriter::new(File::create(format!("{prefix}.{suffix}")).unwrap());
        println!("reference {hash}");
        Self {
            env,
            variant,
            gio,
            caps,
            namespace: import("types").attr("SimpleNamespace"),
            mock: import("unittest.mock").attr("Mock"),
            frames: open("frames"),
            output: open("tsv"),
            count: 0,
        }
    }
    fn v(&self, ty: &str, val: &Py) -> Py {
        self.variant.call(&[&s(ty), val])
    }
    fn string(&self, v: &str) -> Py {
        self.v("s", &s(v))
    }
    fn values(&self, values: &[&Py]) -> Py {
        self.variant.attr("new_tuple").call(values)
    }
    fn rows(&self, entries: &[(&str, &Py)]) -> Py {
        let fields = list(&[]);
        for (key, val) in entries {
            fields.attr("append").call(&[&tuple(&[&s(key), val])]);
        }
        let v = self.v("a{sv}", &fields);
        assert_eq!(
            v.attr("n_children").call(&[]).number() as usize,
            entries.len()
        );
        v
    }
    fn serialize(&self, route: (&str, &str, &str), body: &Py) -> Vec<u8> {
        let (path, iface, method) = route;
        let msg = self.gio.attr("DBusMessage").attr("new_method_call").call(&[
            &s(MM),
            &s(path),
            &s(iface),
            &s(method),
        ]);
        msg.attr("set_serial").call(&[&num(1)]);
        msg.attr("set_body").call(&[body]);
        msg.attr("to_blob").call(&[&self.caps]).bytes()
    }
    fn draft_hash(&self, draft: &Py) -> String {
        let keys = import("builtins").attr("sorted").call(&[draft]);
        let values = list(&[]);
        for i in 0..keys.size() {
            let key = keys.at(i as u64);
            values
                .attr("append")
                .call(&[&tuple(&[&key, &draft.get(&key)])]);
        }
        let body = self.values(&[&self.v("a(sv)", &values)]);
        let raw = self.serialize((ROOT, CHILD, "Draft"), &body);
        assert_eq!(raw[0], b'l');
        let len = u32::from_le_bytes(raw[4..8].try_into().unwrap()) as usize;
        sha::digest(&raw[raw.len() - len..])
    }
    fn emit(
        &mut self,
        group: &str,
        slot: usize,
        change: u8,
        probe: u8,
        route: (&str, &str, &str),
        body: &Py,
        expected: Result<String, String>,
    ) {
        let raw = self.serialize(route, body);
        self.frames
            .write_all(&[slot as u8 + 1, change, probe])
            .unwrap();
        self.frames
            .write_all(&(raw.len() as u32).to_le_bytes())
            .unwrap();
        self.frames.write_all(&raw).unwrap();
        let result = expected.unwrap_or_else(|e| e);
        writeln!(
            self.output,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            self.count,
            group,
            slot + 1,
            change,
            route.2,
            sha::digest(&raw),
            result
        )
        .unwrap();
        self.count += 1;
    }
    fn action(&self, method: &str, inner: &Py, target: &str) -> Result<String, String> {
        let args = inner.unpack();
        let get = |name| self.env.get(&s(name));
        Ok(match method {
            "CreateCall" => {
                get("voice_create_types").checked(&[inner])?;
                let n = get("call_destination").checked(&[&args.at(0)])?;
                format!("CreateCall/{}", digest(&n))
            }
            "Create" => {
                get("sms_create_types").checked(&[inner])?;
                let draft = get("sms_draft").checked(&[&args.at(0)])?;
                format!("Create/{}", self.draft_hash(&draft))
            }
            "Start" | "Accept" | "Hangup" | "Send" => {
                format!("{method}/{}", target.rsplit('/').next().unwrap())
            }
            "Initiate" | "Respond" => format!("{method}/{}", digest(&args.at(0))),
            "Cancel" => "Cancel".to_string(),
            _ => panic!("unexpected accepted action"),
        })
    }

    // Only the owner snapshot and the eventual MM handler are doubles.
    // The pinned invoke method inspects the actual GLib argument tuple.
    fn invoke(&self, slot: usize, change: u8, body: &Py) -> Result<String, String> {
        let owner = self.namespace.call(&[]);
        let p = self.env.get(&s("PerSim"));
        owner.set(
            "persim",
            &import("builtins")
                .attr("object")
                .attr("__new__")
                .call(&[&p]),
        );
        let capture = self.mock.call(&[]);
        owner.set("call", &capture);
        let a = self.env.get(&s("ModemAuthority")).call(&[&owner]);
        let props = dict();
        self.env.put("PROPS", &props);
        let modems = dict();
        let children = dict();
        for (index, path) in MODEMS.into_iter().enumerate() {
            if index == slot && change == 3 {
                continue;
            }
            let generation = EPOCH[index] + u64::from(index == slot && change == 2);
            modems.put(
                path,
                &tuple(&[
                    &s("/SIM"),
                    &num(index as u64 + 1),
                    &num(generation),
                    &num(15),
                ]),
            );
        }
        for (category, path, iface) in [("calls", VOICE_PATH, CALL), ("sms", TEXT_PATH, CHILD)] {
            let objects = dict();
            if change == 0 {
                objects.put(path, &flag(true));
                children.put(
                    path,
                    &tuple(&[&num(slot as u64 + 1), &num(EPOCH[slot]), &flag(false)]),
                );
                props.put(path, &tuple(&[&s(iface)]));
            }
            owner.set(category, &objects);
        }
        let pair = tuple(&[&modems, &children]);
        a.set(
            "snapshot",
            &import("itertools")
                .attr("repeat")
                .call(&[&pair])
                .attr("__next__"),
        );
        let standin = self.namespace.call(&[]);
        a.attr("invoke")
            .checked(&[&standin, &s(":1.9"), body, &standin])?;
        assert_eq!(capture.attr("call_count").number(), 1);
        let call = capture.attr("call_args").attr("args");
        let target = call.at(2).text();
        let method = call.at(4).text();
        let interface = call.at(3).text();
        let expected = match method.as_str() {
            "CreateCall" => V,
            "Create" => SMS,
            "Start" | "Accept" | "Hangup" => CALL,
            "Send" => CHILD,
            _ => USSD,
        };
        assert_eq!(interface, expected);
        let parent = body
            .attr("get_child_value")
            .call(&[&num(0)])
            .unpack()
            .text();
        let index = MODEMS.iter().position(|&path| path == parent).unwrap();
        let generation = modems.get(&s(&parent)).at(2).number();
        let result = self.action(&method, &call.at(5), &target)?;
        Ok(format!("{}/{generation}/{result}", index + 1))
    }
    fn wrapped(
        &mut self,
        group: &str,
        slot: usize,
        change: u8,
        authority: (&str, u64),
        target: &str,
        method: &str,
        values: &[&Py],
    ) {
        let body = self.values(&[
            &self.v("o", &s(authority.0)),
            &self.v("t", &num(authority.1)),
            &self.v("o", &s(target)),
            &self.string(method),
            &self.v("av", &list(values)),
        ]);
        let result = self.invoke(slot, change, &body);
        self.emit(group, slot, change, 0, (ROOT, EXT, "Invoke"), &body, result);
    }
    // CASES

    fn route_cases(&mut self, slot: usize) {
        let number = self.string("+001 23");
        let text = self.string("fixture");
        let call = self.rows(&[("number", &number)]);
        let sms = self.rows(&[("text", &text), ("number", &number)]);
        let wrong = self.v("u", &num(1));
        let current = (MODEMS[slot], EPOCH[slot]);
        let other = (MODEMS[1 - slot], EPOCH[1 - slot]);
        for method in [
            "CreateCall",
            "Create",
            "Start",
            "Accept",
            "Hangup",
            "Send",
            "Initiate",
            "Respond",
            "Cancel",
        ] {
            let args = match method {
                "CreateCall" => vec![&call],
                "Create" => vec![&sms],
                "Initiate" | "Respond" => vec![&text],
                _ => vec![],
            };
            let target = match method {
                "Start" | "Accept" | "Hangup" => VOICE_PATH,
                "Send" => TEXT_PATH,
                _ => current.0,
            };
            for generation in [0, current.1 - 1, current.1, current.1 + 1, u64::MAX] {
                self.wrapped(
                    method,
                    slot,
                    0,
                    (current.0, generation),
                    target,
                    method,
                    &args,
                );
            }
            for path in [other.0, VOICE_PATH, TEXT_PATH, "/not_visible"] {
                self.wrapped("targets", slot, 0, current, path, method, &args);
            }
            self.wrapped("foreign", slot, 0, other, target, method, &args);
            self.wrapped(
                "unknown-modem",
                slot,
                0,
                ("/missing", 7),
                target,
                method,
                &args,
            );
            self.wrapped("types", slot, 0, current, target, method, &[&wrong]);
            self.wrapped("count", slot, 0, current, target, method, &[&text, &text]);
            if !args.is_empty() {
                self.wrapped("count", slot, 0, current, target, method, &[]);
            }
            for change in [1, 2, 3] {
                self.wrapped("lifecycle", slot, change, current, target, method, &args);
                if change >= 2 {
                    self.wrapped(
                        "lifecycle",
                        slot,
                        change,
                        (current.0, current.1 + 1),
                        target,
                        method,
                        &args,
                    );
                }
            }
        }
        for method in [
            "SendDtmf",
            "HoldAndAccept",
            "HangupAndAccept",
            "Delete",
            "DeleteCall",
            "Unsupported",
        ] {
            self.wrapped("nonstandard", slot, 0, current, VOICE_PATH, method, &[]);
        }
    }
    fn check(&mut self, slot: usize, voice: bool, rows: &[(&str, &Py)]) {
        let dict = self.rows(rows);
        let args = self.values(&[&dict]);
        let (probe, iface, method, name) = if voice {
            (1, V, "CreateCall", "voice_create_types")
        } else {
            (2, SMS, "Create", "sms_create_types")
        };
        let route = (MODEMS[slot], iface, method);
        let typed = self
            .env
            .get(&s(name))
            .checked(&[&args])
            .map(|_| "typed".to_owned());
        self.emit(name, slot, 0, probe, route, &args, typed);
        let expected = self
            .action(method, &args, route.0)
            .map(|action| format!("{}/{}/{action}", slot + 1, EPOCH[slot]));
        self.emit(
            if voice {
                "call_destination"
            } else {
                "sms_draft"
            },
            slot,
            0,
            0,
            route,
            &args,
            expected,
        );
        self.wrapped(
            "nested",
            slot,
            0,
            (MODEMS[slot], EPOCH[slot]),
            route.0,
            method,
            &[&dict],
        );
    }
    fn card(&self, slot: usize, flags: u8) -> (Py, Py, Py, Py) {
        let p = import("builtins")
            .attr("object")
            .attr("__new__")
            .call(&[&self.env.get(&s("PerSim"))]);
        let owner = self.namespace.call(&[]);
        owner.set("ims_proc_lane", &num(1));
        owner.set("ims_registered", &flag(flags & 64 != 0));
        p.set("owner", &owner);
        let token = |epoch| {
            if slot == 0 {
                tuple(&[&s("sim1"), &num(epoch), &num(101)])
            } else {
                self.namespace.call(&[])
            }
        };
        let current = token(EPOCH[slot]);
        let stale = token(EPOCH[slot] - 1);
        let sample = self.namespace.call(&[]);
        sample.set("cs", &num(if flags & 32 != 0 { 2 } else { 0 }));
        let ev = self.namespace.call(&[]);
        ev.set("sample", &sample);
        let cards = dict();
        if flags & 1 == 0 {
            cards
                .attr("__setitem__")
                .call(&[&num(slot as u64), &tuple(&[&current, &ev])]);
        }
        p.set("card_now", &cards.attr("get"));
        (p, owner, current, stale)
    }

    fn requirements(&mut self, slot: usize) {
        let none = import("builtins").attr("None");
        let lane = num(slot as u64);
        for flags in 0..=u8::MAX {
            let (p, _, current, stale) = self.card(slot, flags);
            // SIM1 compares independently read tuples by value. For SIM2 the
            // stale namespace compares equal but has a different identity.
            let equivalent = tuple(&[&s("sim1"), &num(EPOCH[slot]), &num(101)]);
            let retained = if slot == 0 { &equivalent } else { &current };
            let guard = match flags & 12 {
                0 => none.attr("__class__").call(&[]),
                4 => tuple(&[&lane, retained]),
                8 => tuple(&[&lane, &stale]),
                _ => tuple(&[&num(1 - slot as u64), &current]),
            };
            p.set("guard", &guard);
            let generation = match flags & 6 {
                0 => &none,
                4 => retained,
                _ => &stale,
            };
            let number = if flags & 128 == 0 { "00123" } else { "112" };
            let options = dict();
            options.put("number", &s(number));
            options.put("voice", &flag(flags & 16 != 0));
            let expected = p
                .attr("require")
                .with_keywords(&[&lane, generation], &options)
                .map(|result| {
                    assert!(result.same(&current));
                    format!("{}/{}", slot + 1, EPOCH[slot])
                });
            let route = (MODEMS[slot], V, "CreateCall");
            let body = self.values(&[&self.rows(&[("number", &self.string(number))])]);
            self.emit("require", slot, flags, 3, route, &body, expected);
        }
    }
    fn send_checks(&mut self, slot: usize) {
        let path = "/org/freedesktop/ModemManager1/SMS/4294967297";
        for condition in 0..4 {
            let (p, owner, current, stale) = self.card(slot, 0);
            let owners = dict();
            owners.put(
                path,
                &tuple(&[
                    &num(slot as u64),
                    if condition == 2 { &stale } else { &current },
                ]),
            );
            p.set("owner_of", &owners);
            let meta = dict();
            meta.put("attempted", &flag(condition == 3));
            let sms = dict();
            sms.put(path, &meta);
            owner.set("sms", &sms);
            let row = dict();
            row.put(
                "PduType",
                &self.v("u", &num(if condition == 1 { 1 } else { 2 })),
            );
            row.put(
                "State",
                &self.v(
                    "u",
                    &num(match condition {
                        1 => 3,
                        3 => 4,
                        _ => 0,
                    }),
                ),
            );
            let entries = dict();
            entries.put(CHILD, &row);
            let props = dict();
            props.put(path, &entries);
            self.env.put("PROPS", &props);
            let expected = p
                .attr("check_send")
                .checked(&[&s(path)])
                .map(|_| "accepted".into());
            self.emit(
                "check_send",
                slot,
                condition,
                4,
                (path, CHILD, "Send"),
                &self.values(&[]),
                expected,
            );
        }
    }
    fn dictionary_cases(&mut self, slot: usize) {
        let number = self.string("+001 23");
        let text = self.string("fixture");
        let invalid = self.v("i", &num(1));
        let unknown = self.v("v", &invalid);
        let n = ("number", &number);
        let t = ("text", &text);
        let u = ("unsupported", &unknown);
        let bad = ("number", &invalid);
        for voice in [false, true] {
            for rows in [
                vec![],
                vec![n],
                vec![bad],
                vec![n, t],
                vec![u],
                vec![u, n],
                vec![u, bad],
                vec![bad, u],
                vec![n, u, n],
                vec![n, n],
                vec![n, u, u],
                vec![u, t, u],
                vec![n, t, t],
                vec![u, ("unsupported", &invalid)],
            ] {
                self.check(slot, voice, &rows);
            }
            for raw in [
                "",
                "+",
                ".",
                "+",
                "123#*",
                "00/1",
                "12;3",
                "0+1",
                "００",
                "0 1 (2).3-4",
                "+00001",
                "x",
                "0\n",
            ] {
                let value = self.string(raw);
                let mut entries = vec![("number", &value)];
                if !voice {
                    entries.push(t)
                }
                self.check(slot, voice, &entries);
            }
            for len in [1, 19, 20, 21, 63, 64, 65, 79, 80, 81, 127, 128, 129] {
                for raw in ["0".repeat(len), " ".repeat(len - 1) + "0"] {
                    let val = self.string(&raw);
                    let mut entries = vec![("number", &val)];
                    if !voice {
                        entries.push(t)
                    }
                    self.check(slot, voice, &entries);
                }
            }
        }
        for key in ["text", "data", "delivery-report-request", "validity"] {
            for val in [&invalid, &unknown, &number] {
                self.check(slot, false, &[n, (key, val)]);
                self.check(slot, false, &[n, t, (key, val), u]);
                self.check(slot, false, &[u, (key, val), n, t]);
            }
        }
        for minutes in [0, 1, 5, 721, 1440, 635040, 635041, u32::MAX as u64] {
            for kind in [0, 1, 2] {
                let v = self.v("(uv)", &tuple(&[&num(kind), &self.v("u", &num(minutes))]));
                for report in [true, false] {
                    let r = self.v("b", &flag(report));
                    self.check(
                        slot,
                        false,
                        &[n, t, ("validity", &v), ("delivery-report-request", &r)],
                    );
                }
                self.check(slot, false, &[n, t, ("validity", &v), ("validity", &v)]);
            }
        }
        for inner in [
            self.v("q", &num(1)),
            self.v("i", &num(1)),
            self.v("t", &num(1)),
            self.v("b", &flag(true)),
            self.v("v", &invalid),
        ] {
            let v = self.v("(uv)", &tuple(&[&num(1), &inner]));
            self.check(slot, false, &[n, t, ("validity", &v)]);
        }
        for data in [self.v("ay", &list(&[])), self.v("ay", &list(&[&num(1)]))] {
            self.check(slot, false, &[n, ("data", &data)]);
            self.check(slot, false, &[n, t, ("data", &data)]);
            self.check(
                slot,
                false,
                &[n, ("text", &self.string("")), ("data", &data)],
            );
        }
        for raw in [
            "".into(),
            "π".repeat(12),
            "x".repeat(255 * 153),
            "x".repeat(255 * 153 + 1),
        ] {
            let v = self.string(&raw);
            self.check(slot, false, &[n, ("text", &v)]);
        }
    }
}
fn main() {
    let args: Vec<_> = std::env::args().collect();
    assert_eq!(args.len(), 3);
    cpython::init();
    let mut oracle = Oracle::new(&args[1], &args[2]);
    for slot in 0..2 {
        oracle.route_cases(slot);
        oracle.dictionary_cases(slot);
        oracle.requirements(slot);
        oracle.send_checks(slot);
    }
    oracle.frames.flush().unwrap();
    oracle.output.flush().unwrap();
    println!("cases {}", oracle.count);
}
