//! Host-only test bridge to named definitions from an immutable Python oracle.
//! Build directly with rustc. This file is not linked into either target crate.
//! The caller owns CPython's initial GIL for this entire single-threaded tool.
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::ptr::null_mut;
use std::rc::Rc;
type Ptr = *mut c_void;
#[link(name = "python3.14")]
extern "C" {
    static mut Py_IsolatedFlag: c_int;
    static mut Py_DontWriteBytecodeFlag: c_int;
    fn Py_Initialize();
    fn PyErr_PrintEx(set_sys_last_vars: c_int);
    fn PyErr_Clear();
    fn PyErr_ExceptionMatches(error: Ptr) -> c_int;
    fn Py_IncRef(obj: Ptr);
    fn Py_DecRef(obj: Ptr);
    fn PyImport_ImportModule(name: *const c_char) -> Ptr;
    fn PyObject_GetAttrString(obj: Ptr, name: *const c_char) -> Ptr;
    fn PyObject_SetAttrString(obj: Ptr, name: *const c_char, value: Ptr) -> c_int;
    fn PyObject_GetItem(obj: Ptr, key: Ptr) -> Ptr;
    fn PyObject_SetItem(obj: Ptr, key: Ptr, value: Ptr) -> c_int;
    fn PyObject_Call(obj: Ptr, args: Ptr, kwargs: Ptr) -> Ptr;
    fn PyObject_Str(obj: Ptr) -> Ptr;
    fn PyObject_IsTrue(obj: Ptr) -> c_int;
    fn PyObject_Length(obj: Ptr) -> isize;
    fn PyUnicode_FromString(name: *const c_char) -> Ptr;
    fn PyUnicode_AsUTF8(s: Ptr) -> *const c_char;
    fn PyLong_FromLong(v: i64) -> Ptr;
    fn PyBool_FromLong(v: i64) -> Ptr;
    fn PyFloat_FromDouble(v: f64) -> Ptr;
    fn PyTuple_New(n: isize) -> Ptr;
    fn PyTuple_SetItem(t: Ptr, i: isize, item: Ptr) -> c_int;
    fn PyDict_New() -> Ptr;
    fn PyList_New(n: isize) -> Ptr;
    fn PyList_Append(l: Ptr, item: Ptr) -> c_int;
}

// R owns exactly one strong reference. No Send or Sync. We intentionally
// leave interpreter shutdown to the process after the last R is dropped.
#[derive(Clone)]
pub struct R(Rc<Handle>);
struct Handle(Ptr);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { Py_DecRef(self.0) }
    }
}
fn key(s: &str) -> CString {
    CString::new(s).unwrap()
}
fn failed() -> ! {
    unsafe { PyErr_PrintEx(0) };
    panic!("reference call failed")
}
fn check(n: c_int) {
    if n < 0 {
        failed()
    }
}
pub fn init() {
    unsafe {
        Py_IsolatedFlag = 1;
        Py_DontWriteBytecodeFlag = 1;
        Py_Initialize();
    }
}
impl R {
    fn ptr(&self) -> Ptr {
        self.0 .0
    }
    fn new(raw: Ptr) -> Self {
        if raw.is_null() {
            failed()
        }
        Self(Rc::new(Handle(raw)))
    }
    pub fn attr(&self, s: &str) -> R {
        R::new(unsafe { PyObject_GetAttrString(self.ptr(), key(s).as_ptr()) })
    }
    pub fn set(&self, s: &str, v: &R) {
        check(unsafe { PyObject_SetAttrString(self.ptr(), key(s).as_ptr(), v.ptr()) })
    }
    pub fn put(&self, s: &str, v: &R) {
        check(unsafe { PyObject_SetItem(self.ptr(), text(s).ptr(), v.ptr()) })
    }
    pub fn at(&self, s: &str) -> R {
        R::new(unsafe { PyObject_GetItem(self.ptr(), text(s).ptr()) })
    }
    pub fn idx(&self, n: i64) -> R {
        R::new(unsafe { PyObject_GetItem(self.ptr(), num(n).ptr()) })
    }
    pub fn call(&self, args: &[&R]) -> R {
        R::new(unsafe { PyObject_Call(self.ptr(), tuple(args).ptr(), null_mut()) })
    }
    pub fn kw(&self, fields: &[(&str, &R)]) -> R {
        R::new(unsafe { PyObject_Call(self.ptr(), tuple(&[]).ptr(), dict(fields).ptr()) })
    }
    pub fn try_call(&self, args: &[&R], expected: &R) -> Option<R> {
        let r = unsafe { PyObject_Call(self.ptr(), tuple(args).ptr(), null_mut()) };
        if r.is_null() {
            if unsafe { PyErr_ExceptionMatches(expected.ptr()) } != 1 {
                failed()
            }
            unsafe { PyErr_Clear() };
            None
        } else {
            Some(R::new(r))
        }
    }
    pub fn invoke(&self, s: &str, args: &[&R]) -> R {
        self.attr(s).call(args)
    }
    pub fn len(&self) -> usize {
        let n = unsafe { PyObject_Length(self.ptr()) };
        if n < 0 {
            failed()
        }
        n as usize
    }
    pub fn yes(&self) -> bool {
        let v = unsafe { PyObject_IsTrue(self.ptr()) };
        check(v);
        v != 0
    }
    pub fn same(&self, other: &R) -> bool {
        self.ptr() == other.ptr()
    }
    pub fn string(&self) -> String {
        let s = R::new(unsafe { PyObject_Str(self.ptr()) });
        let p = unsafe { PyUnicode_AsUTF8(s.ptr()) };
        if p.is_null() {
            failed()
        }
        unsafe { CStr::from_ptr(p) }.to_str().unwrap().to_owned()
    }
    pub fn unpack(&self) -> R {
        self.invoke("unpack", &[])
    }
    pub fn iter(&self) -> impl Iterator<Item = R> + '_ {
        (0..self.len()).map(|i| self.idx(i as i64))
    }
}
pub fn import(s: &str) -> R {
    R::new(unsafe { PyImport_ImportModule(key(s).as_ptr()) })
}
pub fn text(s: &str) -> R {
    R::new(unsafe { PyUnicode_FromString(key(s).as_ptr()) })
}
pub fn num(n: i64) -> R {
    R::new(unsafe { PyLong_FromLong(n) })
}
pub fn flag(b: bool) -> R {
    R::new(unsafe { PyBool_FromLong(b as i64) })
}
pub fn real(v: f64) -> R {
    R::new(unsafe { PyFloat_FromDouble(v) })
}
pub fn none() -> R {
    import("builtins").attr("None")
}
pub fn tuple(args: &[&R]) -> R {
    let v = R::new(unsafe { PyTuple_New(args.len() as isize) });
    for (i, arg) in args.iter().enumerate() {
        // PyTuple_SetItem steals the additional strong reference.
        unsafe {
            Py_IncRef(arg.ptr());
            check(PyTuple_SetItem(v.ptr(), i as isize, arg.ptr()));
        }
    }
    v
}
pub fn dict(fields: &[(&str, &R)]) -> R {
    let v = R::new(unsafe { PyDict_New() });
    for (k, item) in fields {
        v.put(k, item)
    }
    v
}
pub fn list(args: &[&R]) -> R {
    let l = R::new(unsafe { PyList_New(0) });
    for item in args {
        check(unsafe { PyList_Append(l.ptr(), item.ptr()) })
    }
    l
}
pub fn ns(fields: &[(&str, &R)]) -> R {
    import("types").attr("SimpleNamespace").kw(fields)
}
pub fn mock(result: &R) -> R {
    import("unittest.mock")
        .attr("Mock")
        .kw(&[("return_value", result)])
}
pub fn variant(sig: &str, v: &R) -> R {
    import("gi.repository.GLib")
        .attr("Variant")
        .call(&[&text(sig), v])
}
