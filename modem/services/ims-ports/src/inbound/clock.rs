//! Optional receive timestamps for one reader. All capabilities, readings,
//! and outcomes are supplied by the owner. No system calls are made here.

/// SO_TIMESTAMPNS_NEW for the two supported Linux 64-bit ABIs.
pub const TIMESTAMP_NS: i32 = 64;

/// Run the optional setup once, after the initial sample passed validation.
/// The owner requests room for a pair of signed 64-bit fields, including
/// whatever ancillary header and padding its ABI requires.
pub fn enable<T>(
    platform: &str,
    machine: &str,
    native: bool,
    recvmsg: bool,
    sample: impl FnOnce() -> Option<T>,
    activate: impl FnOnce(i32, usize) -> bool,
) -> Option<T> {
    if platform != "linux" || !matches!(machine, "aarch64" | "x86_64") || !native || !recvmsg {
        return None;
    }
    let initial = sample()?;
    activate(TIMESTAMP_NS, 16).then_some(initial)
}

/// A field already separated from ancillary headers by the reader.
pub struct Control<'a> {
    pub socket_level: bool,
    pub option: i32,
    pub data: &'a [u8],
}

/// Select an unambiguous stamp. Pass the result's as_slice() and the reader's
/// truncation flag to ArrivalClock::observe even if no stamp was selected.
/// A wall-clock jump must still invalidate the previous observation window.
pub fn stamp<'a>(fields: &[Control<'a>]) -> Option<&'a [u8]> {
    let mut stamps = fields
        .iter()
        .filter(|f| f.socket_level && f.option == TIMESTAMP_NS);
    let first = stamps.next()?;
    stamps.next().is_none().then_some(first.data)
}
