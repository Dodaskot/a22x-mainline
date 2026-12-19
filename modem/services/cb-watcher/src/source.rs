//! The shared SEC snapshot is borrowed. Only the two fixed dedicated names
//! are opened relative to the MM owner's directory descriptor.
use crate::{Binding, Error, Result, AUTHORIZE_NS};
use a22x_cb_core::cb_head;
use a22x_cb_service::{Event, Service, Update, MAX_HEAD_BYTES, MAX_ROWS_BYTES};
use a22x_mm_core::events::MAX_BYTES;
use std::ffi::CStr;
use std::fs::{File, Metadata};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;
use std::time::{Duration, Instant};

#[path = "bounded.rs"]
mod bounded;

pub(super) struct Sources {
    dir: File,
    uid: u32,
}

impl Sources {
    pub fn open(dir: File, journal: &File, uid: u32) -> Result<Self> {
        let sources = Self { dir, uid };
        let root = sources.metadata()?;
        let journal = journal.metadata().map_err(|_| Error::Aborted)?;
        if (root.dev(), root.ino()) == (journal.dev(), journal.ino()) {
            return Err(Error::Protocol);
        }
        Ok(sources)
    }

    fn metadata(&self) -> Result<Metadata> {
        let m = self.dir.metadata().map_err(|_| Error::Aborted)?;
        if !m.is_dir() || m.uid() != self.uid || m.nlink() == 0 || m.mode() & 0o022 != 0 {
            return Err(Error::Protocol);
        }
        Ok(m)
    }

    fn read(&self, name: &CStr, limit: usize, fresh: impl Fn() -> bool) -> Result<String> {
        if !fresh() {
            return Err(Error::Aborted);
        }
        let dev = self.metadata()?.dev();
        // SAFETY: name is a fixed C string, the directory remains borrowed,
        // and no O_CREAT mode argument is needed.
        let fd = unsafe {
            libc::openat(
                self.dir.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NONBLOCK | libc::O_NOFOLLOW,
            )
        };
        if fd < 0 {
            return Err(
                if io::Error::last_os_error().kind() == io::ErrorKind::NotFound {
                    Error::NotFound
                } else {
                    Error::Aborted
                },
            );
        }
        // SAFETY: openat just returned a new descriptor, transferred once.
        let file = unsafe { File::from_raw_fd(fd) };
        let stamp = |f: &File| {
            let m = f.metadata().map_err(|_| Error::Aborted)?;
            if !m.is_file()
                || m.uid() != self.uid
                || m.nlink() != 1
                || m.dev() != dev
                || m.mode() & 0o7777 != 0o400
            {
                return Err(Error::Protocol);
            }
            Ok((m.len(), m.ctime(), m.ctime_nsec()))
        };
        let before = stamp(&file)?;
        // seq_file can have st_size zero even when data are available.
        let text = bounded::snapshot(&file, limit, &fresh).ok_or(Error::Protocol)?;
        if stamp(&file)? != before || !fresh() {
            return Err(Error::Protocol);
        }
        Ok(text)
    }

    pub fn observe(
        &self,
        service: &mut Service,
        owner: Binding,
        now_ns: u64,
        sec: Option<&[u8]>,
    ) -> Result<Update> {
        // The head and rows share a single budget. This bounds continued
        // reads after a slow syscall. Apply still checks CLOCK_BOOTTIME
        // independently after any suspension, fsync or line recheck.
        let start = Instant::now();
        let fresh = || start.elapsed() < Duration::from_nanos(AUTHORIZE_NS);
        let head = match self.read(c"cb_heads", MAX_HEAD_BYTES, fresh) {
            Err(Error::NotFound) if !service.dedicated() => {
                let event = sec
                    .filter(|s| fresh() && s.len() <= MAX_BYTES)
                    .and_then(|s| std::str::from_utf8(s).ok())
                    .map_or(Event::ReadFault, Event::Legacy);
                return service.process(owner, now_ns, event);
            }
            // Even a malformed dedicated head must latch the source. It
            // cannot be treated as permission to import legacy rows later.
            result => result.unwrap_or_default(),
        };
        let rows = if service.dedicated()
            && cb_head(&head)
                .zip(service.cursor())
                .is_some_and(|(high, old)| high > old)
        {
            self.read(c"cb0", MAX_ROWS_BYTES, fresh).ok()
        } else {
            None
        };
        // This receiver never prepares channel changes, so no response is
        // timed. Supplying zero cannot qualify a command response.
        service.process(
            owner,
            now_ns,
            Event::Dedicated {
                head: &head,
                rows: rows.as_deref(),
                seen_ms: 0,
            },
        )
    }
}
