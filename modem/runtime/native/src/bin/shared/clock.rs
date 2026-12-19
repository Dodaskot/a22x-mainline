// The n084 guest does not expose /proc/self/schedstat. The process CPU
// clock also accounts for time in the final, still-running scheduling slice.
#[allow(unsafe_code)]
pub(super) fn process_cpu_ns() -> Option<u64> {
    let mut stamp = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: libc receives a non-null, writable target-layout timespec.
    // No application or modem data is passed through the FFI boundary.
    if unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut stamp) } != 0
        || !(0..1_000_000_000).contains(&stamp.tv_nsec)
        || stamp.tv_sec < 0
    {
        return None;
    }
    (stamp.tv_sec as u64)
        .checked_mul(1_000_000_000)?
        .checked_add(stamp.tv_nsec as u64)
}
