//! ABI v1. Neither a worker nor a transport client.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
use core::{mem, ptr, slice};
use engine::events::{self, Error, Kind, Row};

#[cfg(not(test))]
#[link(name = "c")]
extern "C" {
    fn abort() -> !;
}

#[cfg(not(test))]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    // SAFETY: libc abort takes no arguments. A Rust panic must not cross
    // this ABI. All malformed inputs are handled by ordinary error codes.
    unsafe { abort() }
}

const INVALID: i32 = -1;
const LIMIT: i32 = -2;
const BOUNDARY: i32 = -3;
const CAPACITY: i32 = -4;
const CALLS: u32 = 1;
const STRICT: u32 = 2;

#[no_mangle]
pub extern "C" fn a22x_mm_abi_v1() -> u32 {
    0x0001_0000
}

/// Select complete rows without retaining caller memory.
///
/// # Safety
/// Caller provides a read-only input for len bytes and an exclusive
/// non-overlapping writable output for capacity aligned Rows. Pointers may
/// be null for empty regions. Both remain valid for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn a22x_mm_events_v1(
    input: *const u8,
    len: usize,
    seen: u32,
    flags: u32,
    out: *mut Row,
    capacity: usize,
) -> i32 {
    if flags & !(CALLS | STRICT) != 0
        || (len > 0 && input.is_null())
        || (capacity > 0 && (out.is_null() || out as usize % mem::align_of::<Row>() != 0))
    {
        return INVALID;
    }
    if len > events::MAX_BYTES {
        return LIMIT;
    }
    if len == 0 {
        return 0;
    }
    let Some(input_end) = (input as usize).checked_add(len) else {
        return INVALID;
    };
    let max = capacity.min(events::MAX_ROWS);
    let Some(output_end) = (out as usize).checked_add(max * mem::size_of::<Row>()) else {
        return INVALID;
    };
    if max != 0 && (out as usize) < input_end && (input as usize) < output_end {
        return INVALID;
    }
    // SAFETY: caller provides len readable bytes. Null, excessive lengths
    // and address wrapping were rejected before constructing the slice.
    let bytes = unsafe { slice::from_raw_parts(input, len) };
    let mut rows = [Row::default(); events::MAX_ROWS];
    let kind = if flags & CALLS != 0 {
        Kind::Calls
    } else {
        Kind::Sec
    };
    match events::select(bytes, seen, kind, flags & STRICT != 0, &mut rows[..max]) {
        Err(Error::TooLarge) => LIMIT,
        Err(Error::Boundary) => BOUNDARY,
        Err(Error::Capacity) => CAPACITY,
        Ok(0) => 0,
        Ok(count) => {
            // SAFETY: count <= max <= capacity. Caller supplies exclusive
            // aligned output. No error path modifies any output byte.
            unsafe { ptr::copy_nonoverlapping(rows.as_ptr(), out, count) };
            count as i32
        }
    }
}
