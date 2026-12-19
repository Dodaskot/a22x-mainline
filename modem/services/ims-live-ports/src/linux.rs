//! Linux-only owner callbacks. No subscriber data, network state, logging,
//! or fallback on source failure.

use crate::{new, normalize_national, Binding, Entropy, Error, Inline, LivePorts};
use std::fs::{File, OpenOptions};
use std::hash::{DefaultHasher, Hasher};
use std::io::Read;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

/// IMS requests are small (up to 56 bytes today). A larger buffer must
/// never turn one dispatcher callback into a loop of partial reads.
const LIMIT: usize = 256;

fn draw(source: &mut impl Read, dest: &mut [u8]) -> Result<(), Error> {
    if dest.len() > LIMIT {
        return Err(Error::TooMany);
    }
    if dest.is_empty() {
        return Ok(());
    }
    if !matches!(source.read(dest), Ok(n) if n == dest.len()) {
        dest.fill(0);
        return Err(Error::Aborted);
    }
    Ok(())
}

// The MO wire API stores fn() -> u64. It cannot perform I/O or propagate
// failure. Seed the process once, before publishing that callback. Hash a
// distinct ordinal for each transaction across both lanes and all epochs.
// Only the wire renderer truncates to 48 bits. These are transaction IDs,
// never a substitute for OS random bytes requested through Entropy.
struct Branches {
    prefix: DefaultHasher,
    serial: AtomicU64,
}

impl Branches {
    fn new(seed: &[u8; 16]) -> Self {
        let mut prefix = DefaultHasher::new();
        prefix.write(seed);
        Self {
            prefix,
            serial: AtomicU64::new(0),
        }
    }

    fn next(&self) -> u64 {
        let mut id = self.prefix.clone();
        id.write_u64(self.serial.fetch_add(1, Ordering::Relaxed));
        id.finish()
    }
}

static BRANCHES: OnceLock<Branches> = OnceLock::new();

/// An opened Linux random source. The private constructor also lets tests
/// exercise the same reads using an in-memory source.
pub struct LinuxEntropy<R = File> {
    source: R,
}

impl LinuxEntropy {
    /// Check the open descriptor against Linux's urandom character device
    /// (major 1, minor 9). An absent or substituted source fails startup.
    pub fn open() -> Result<Self, Error> {
        let source = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open("/dev/urandom")
            .map_err(|_| Error::Aborted)?;
        let metadata = source.metadata().map_err(|_| Error::Aborted)?;
        if !metadata.file_type().is_char_device() || metadata.rdev() != libc::makedev(1, 9) {
            return Err(Error::Aborted);
        }
        Self::from_source(source)
    }
}

impl<R: Read> LinuxEntropy<R> {
    fn from_source(mut source: R) -> Result<Self, Error> {
        let mut seed = [0; 16];
        draw(&mut source, &mut seed)?;
        BRANCHES.get_or_init(|| Branches::new(&seed));
        Ok(Self { source })
    }

    /// Pass the returned callback to new when supplying a public dial plan.
    /// The process retains its sequence even if a port instance is replaced.
    pub fn fresh_branch(&self) -> fn() -> u64 {
        // Only from_source constructs a handle, after BRANCHES is installed.
        || BRANCHES.get().expect("initialized branch sequence").next()
    }
}

impl<R: Read> Entropy for LinuxEntropy<R> {
    fn fill(&mut self, binding: Binding, dest: &mut [u8]) -> Result<(), Error> {
        if binding.generation == 0 {
            return Err(Error::Stale);
        }
        draw(&mut self.source, dest)
    }
}

/// Start the two empty MM lanes with the owner's synchronous handoff and
/// an empty public numbering plan. A failed OS read refuses construction.
///
/// ```no_run
/// use a22x_ims_live_ports as live;
///
/// fn start<'a, I: live::Inline>(
///     inline: I, now_ns: u64,
/// ) -> Result<live::LivePorts<'a, live::LinuxEntropy, I>, live::Error> {
///     let mut ports = live::linux(inline)?;
///     ports.advance(now_ns)?;
///     Ok(ports)
/// }
/// ```
pub fn linux<'a, I: Inline>(inline: I) -> Result<LivePorts<'a, LinuxEntropy, I>, Error> {
    let entropy = LinuxEntropy::open()?;
    let branch = entropy.fresh_branch();
    Ok(new(
        entropy,
        inline,
        Default::default(),
        normalize_national,
        branch,
    ))
}

#[cfg(test)]
mod tests;
