// SPDX-License-Identifier: GPL-2.0-or-later
//! Shared libraries which a system may have or not. Without one the call
//! uses another codec, or is not offered. That is no reason not to start.
use std::ffi::{c_void, CStr};

pub struct Library(*mut c_void);

// The handle is only a reference count of the loader.
unsafe impl Send for Library {}
unsafe impl Sync for Library {}

impl Library {
    /// The first of these names which the loader finds.
    pub fn open(names: &[&CStr]) -> Option<Self> {
        names.iter().find_map(|name| {
            // SAFETY: a valid name. RTLD_NOW finds a missing symbol here.
            let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            (!handle.is_null()).then(|| Self(handle))
        })
    }

    /// # Safety
    /// T has to be the function pointer type of this symbol, and must not be
    /// called once the library is dropped.
    pub unsafe fn find<T: Copy>(&self, name: &CStr) -> Option<T> {
        const { assert!(size_of::<T>() == size_of::<*mut c_void>()) };
        // SAFETY: the handle is open and the name valid.
        let symbol = unsafe { libc::dlsym(self.0, name.as_ptr()) };
        // SAFETY: same size, and the caller vouches for the type.
        (!symbol.is_null()).then(|| unsafe { std::mem::transmute_copy(&symbol) })
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: opened by us, once.
        unsafe { libc::dlclose(self.0) };
    }
}
