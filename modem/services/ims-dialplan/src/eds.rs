//! Optional Evolution Data Server formatter used on Debian Phosh.
//! Load on first use so missing optional libraries do not disable registration,
//! international destinations, or the pure formatter-injection API.
use std::ffi::{c_char, c_int, c_void, CStr};
use std::ptr::{self, NonNull};
use std::sync::OnceLock;

type Parse = unsafe extern "C" fn(*const c_char, *const c_char, *mut *mut c_void) -> *mut c_void;
type Format = unsafe extern "C" fn(*const c_void, c_int) -> *mut c_char;
type Free = unsafe extern "C" fn(*mut c_void);

struct Library(NonNull<c_void>);

impl Library {
    fn open(name: &CStr) -> Option<Self> {
        // SAFETY: name is a NUL-terminated static library name.
        NonNull::new(unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_LOCAL | libc::RTLD_NOW) })
            .map(Self)
    }

    fn symbol(&self, name: &CStr) -> Option<*mut c_void> {
        // SAFETY: self owns an open handle and name is NUL-terminated.
        NonNull::new(unsafe { libc::dlsym(self.0.as_ptr(), name.as_ptr()) }).map(NonNull::as_ptr)
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: only unsuccessful loads reach here, with no live symbols.
        unsafe { libc::dlclose(self.0.as_ptr()) };
    }
}

struct Eds {
    parse: Parse,
    format: Format,
    free_number: Free,
    free_text: Free,
}

impl Eds {
    fn load() -> Option<Self> {
        let book = Library::open(c"libebook-contacts-1.2.so.4")?;
        let glib = Library::open(c"libglib-2.0.so.0")?;
        // SAFETY: these are the EPhoneNumber and GLib signatures for the
        // indicated SONAMEs. On success both libraries are pinned for the
        // process lifetime alongside the OnceLock below.
        let api = unsafe {
            Self {
                parse: std::mem::transmute::<*mut c_void, Parse>(
                    book.symbol(c"e_phone_number_from_string")?,
                ),
                format: std::mem::transmute::<*mut c_void, Format>(
                    book.symbol(c"e_phone_number_to_string")?,
                ),
                free_number: std::mem::transmute::<*mut c_void, Free>(
                    book.symbol(c"e_phone_number_free")?,
                ),
                free_text: std::mem::transmute::<*mut c_void, Free>(glib.symbol(c"g_free")?),
            }
        };
        std::mem::forget(book);
        std::mem::forget(glib);
        Some(api)
    }

    fn convert(&self, number: &CStr, region: &CStr) -> Option<String> {
        const E_PHONE_NUMBER_FORMAT_E164: c_int = 0;
        // SAFETY: inputs live through the synchronous parse. EDS owns the
        // returned number until e_phone_number_free. The formatted string is
        // separately allocated, copied if ASCII, and released using g_free.
        unsafe {
            let parsed = (self.parse)(number.as_ptr(), region.as_ptr(), ptr::null_mut());
            if parsed.is_null() {
                return None;
            }
            let formatted = (self.format)(parsed, E_PHONE_NUMBER_FORMAT_E164);
            (self.free_number)(parsed);
            if formatted.is_null() {
                return None;
            }
            let value = CStr::from_ptr(formatted)
                .to_str()
                .ok()
                .filter(|s| s.is_ascii())
                .map(str::to_owned);
            (self.free_text)(formatted.cast());
            value
        }
    }
}

fn api() -> Option<&'static Eds> {
    static API: OnceLock<Option<Eds>> = OnceLock::new();
    API.get_or_init(Eds::load).as_ref()
}

/// Whether the native EDS library and required symbols can be loaded.
/// The library can still reject individual numbers or lack number metadata.
pub fn national_formatter_available() -> bool {
    api().is_some()
}

/// Ask EDS to normalize a national digit string in a two-letter region.
/// Call [crate::DialPlan::full_number] for the final E.164 eligibility check.
pub fn normalize_national(number: &str, region: &str) -> Option<String> {
    if !super::digits(number, 7..=20)
        || region.len() != 2
        || !region.as_bytes().iter().all(u8::is_ascii_uppercase)
    {
        return None;
    }
    let mut digits = [0; 21];
    digits[..number.len()].copy_from_slice(number.as_bytes());
    let mut code = [0; 3];
    code[..2].copy_from_slice(region.as_bytes());
    api()?.convert(
        CStr::from_bytes_until_nul(&digits).ok()?,
        CStr::from_bytes_with_nul(&code).ok()?,
    )
}
