// SPDX-License-Identifier: GPL-2.0-or-later
//! The reference uses its host zlib at level 9. GNU gzip can select different
//! deflate blocks for the same input, changing both the size and BOOT ID.
//! Reuse zlib's DEFLATE stream in a fixed gzip envelope, then verify the
//! result with the separate gzip executable before returning the image.
use crate::{add, zeroed, Error, Result, MAX_RAMDISK_RAW};
use std::ffi::{c_int, c_uint, c_ulong};

#[link(name = "z")]
unsafe extern "C" {
    fn compressBound(input_len: c_ulong) -> c_ulong;
    fn compress2(
        dst: *mut u8,
        dst_len: *mut c_ulong,
        src: *const u8,
        src_len: c_ulong,
        level: c_int,
    ) -> c_int;
    fn crc32(initial: c_ulong, src: *const u8, len: c_uint) -> c_ulong;
}

// The compressed buffer can be slightly larger than the input on failure to
// fit. This lets the caller report the exact padded image size before copying
// any of its sections. The finished BOOT image is independently capped at LIMIT.
const MAX_ENCODED: usize = MAX_RAMDISK_RAW + (1 << 20);
const HEADER: [u8; 10] = [31, 139, 8, 0, 0, 0, 0, 0, 2, 255];

pub(crate) fn ramdisk_gzip(raw: &[u8]) -> Result<Vec<u8>> {
    if raw.len() > MAX_RAMDISK_RAW {
        return Err(Error::OutputLimit);
    }
    let n = c_uint::try_from(raw.len()).map_err(|_| Error::Overflow)?;
    // SAFETY: compressBound is a pure integer calculation over the checked
    // input length. The result is checked independently before any allocation.
    let bound = unsafe { compressBound(n.into()) };
    let capacity = usize::try_from(bound).map_err(|_| Error::Overflow)?;
    // Replacing a 2+4 byte zlib envelope with 10+8 gzip bytes adds 12 bytes.
    let total = add(capacity, 12)?;
    if total > MAX_ENCODED {
        return Err(Error::OutputLimit);
    }
    let mut output = zeroed(total)?;
    let mut len = bound;
    // SAFETY: src is valid for n bytes, and dst is a separate allocation with
    // at least bound writable bytes beginning at offset 8. Both calls complete
    // synchronously and neither retains a pointer. len is an in/out c_ulong.
    let (rc, crc) = unsafe {
        let rc = compress2(
            output[8..].as_mut_ptr(),
            &mut len,
            raw.as_ptr(),
            n.into(),
            9,
        );
        (rc, crc32(0, raw.as_ptr(), n) as u32)
    };
    if rc != 0 || !(6..=bound).contains(&len) {
        return Err(Error::Tool("zlib"));
    }
    let trailer = 8 + len as usize - 4;
    output[..10].copy_from_slice(&HEADER);
    output[trailer..trailer + 4].copy_from_slice(&crc.to_le_bytes());
    output[trailer + 4..trailer + 8].copy_from_slice(&n.to_le_bytes());
    output.truncate(trailer + 8);
    Ok(output)
}
