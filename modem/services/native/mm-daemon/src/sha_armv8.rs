// SPDX-License-Identifier: GPL-2.0-or-later
//! SHA-256 compression with the ARMv8 instructions of this phone's CPUs. The
//! start checks read more than 100 MB, several times, before the modem and
//! the desktop's network service may run.
#![allow(unsafe_code)]

/// False when this CPU has no such instructions: nothing was changed then.
#[cfg(target_arch = "aarch64")]
pub(super) fn blocks(state: &mut [u32; 8], blocks: &[[u8; 64]], k: &[u32; 64]) -> bool {
    if !std::arch::is_aarch64_feature_detected!("sha2") {
        return false;
    }
    // SAFETY: the one required CPU feature has just been detected.
    unsafe { compress(state, blocks, k) };
    true
}

#[cfg(not(target_arch = "aarch64"))]
pub(super) fn blocks(_: &mut [u32; 8], _: &[[u8; 64]], _: &[u32; 64]) -> bool {
    false
}

/// FIPS 180-4, 6.2.2, four rounds at a time.
///
/// # Safety
/// The CPU must have the sha2 feature.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon,sha2")]
unsafe fn compress(state: &mut [u32; 8], blocks: &[[u8; 64]], k: &[u32; 64]) {
    use std::arch::aarch64::*;
    // SAFETY: every load and store stays inside the fixed-size arrays: eight
    // state words, 64 constants and the 64 bytes of one block.
    unsafe {
        let mut abcd = vld1q_u32(state.as_ptr());
        let mut efgh = vld1q_u32(state.as_ptr().add(4));
        for block in blocks {
            let before = (abcd, efgh);
            let word =
                |i: usize| vreinterpretq_u32_u8(vrev32q_u8(vld1q_u8(block.as_ptr().add(16 * i))));
            let mut w = [word(0), word(1), word(2), word(3)];
            for step in 0..16 {
                let now = w[step % 4];
                if step < 12 {
                    let next = vsha256su0q_u32(now, w[(step + 1) % 4]);
                    w[step % 4] = vsha256su1q_u32(next, w[(step + 2) % 4], w[(step + 3) % 4]);
                }
                let input = vaddq_u32(now, vld1q_u32(k.as_ptr().add(4 * step)));
                let old = abcd;
                abcd = vsha256hq_u32(abcd, efgh, input);
                efgh = vsha256h2q_u32(efgh, old, input);
            }
            abcd = vaddq_u32(abcd, before.0);
            efgh = vaddq_u32(efgh, before.1);
        }
        vst1q_u32(state.as_mut_ptr(), abcd);
        vst1q_u32(state.as_mut_ptr().add(4), efgh);
    }
}
