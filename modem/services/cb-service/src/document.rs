//! An atomically published local profile under the owner's preopened run
//! directory. The descriptor and final name must still identify one file.
use crate::files::open_at;
use a22x_cb_core::{Document, FileIdentity, FileStamp, MAX_DOCUMENT};
use std::fs::{File, Metadata};
use std::io::Read;
use std::os::unix::fs::MetadataExt;

const PROFILE: &std::ffi::CStr = c"a22x-cb-profile-v1.json";

fn identity(md: &Metadata) -> FileIdentity {
    FileIdentity {
        device: md.dev(),
        inode: md.ino(),
    }
}

fn stamp(md: Metadata) -> FileStamp {
    let ns = |sec: i64, sub: i64| i128::from(sec) * 1_000_000_000 + i128::from(sub);
    FileStamp {
        identity: identity(&md),
        regular: md.is_file(),
        uid: md.uid(),
        links: md.nlink(),
        mode: md.mode() & 0o7777,
        size: md.len(),
        ctime_ns: ns(md.ctime(), md.ctime_nsec()),
        mtime_ns: ns(md.mtime(), md.mtime_nsec()),
    }
}

pub(super) trait ProfileSource {
    fn metadata(&mut self) -> Option<FileStamp>;
    fn read_once(&mut self, buf: &mut [u8]) -> Option<usize>;
    fn named(&mut self) -> Option<FileIdentity>;
    fn close(self) -> bool;
}

struct Opened<'a> {
    run: &'a File,
    file: File,
}

impl ProfileSource for Opened<'_> {
    fn metadata(&mut self) -> Option<FileStamp> {
        self.file.metadata().ok().map(stamp)
    }
    fn read_once(&mut self, buf: &mut [u8]) -> Option<usize> {
        self.file.read(buf).ok()
    }
    fn named(&mut self) -> Option<FileIdentity> {
        // O_PATH with O_NOFOLLOW observes a replacement link itself.
        let name = open_at(self.run, PROFILE, libc::O_PATH).ok()?;
        Some(identity(&name.metadata().ok()?))
    }
    fn close(self) -> bool {
        use std::os::fd::IntoRawFd;
        // SAFETY: ownership of this valid descriptor passes exclusively to
        // close. Never retry a failed close on a possibly reused number.
        unsafe { libc::close(self.file.into_raw_fd()) == 0 }
    }
}

pub(super) fn observe(source: impl ProfileSource, buffer: &mut Vec<u8>) -> Option<Document<'_>> {
    let mut source = source;
    let sample = (|| {
        let before = source.metadata()?;
        if !before.admissible() {
            return None;
        }
        buffer.resize(MAX_DOCUMENT + 1, 0);
        let count = source.read_once(buffer)?;
        let after = source.metadata()?;
        if count as u64 != before.size || before != after {
            return None;
        }
        let path = source.named()?;
        (path == after.identity).then_some((count, before, after, path))
    })();
    let closed = source.close();
    let Some((count, before, after, path)) = sample.filter(|_| closed) else {
        buffer.clear();
        return None;
    };
    buffer.truncate(count);
    Document::checked(buffer, before, after, path)
}

/// Read the fixed local profile once. A failed sample cannot leave a
/// previous grant in the scratch buffer. No channel change is authorized
/// here. The owner still verifies context and expiry on both samples.
pub fn cb_document<'a>(run: &File, buffer: &'a mut Vec<u8>) -> Option<Document<'a>> {
    buffer.clear();
    let file = open_at(run, PROFILE, libc::O_RDONLY).ok()?;
    observe(Opened { run, file }, buffer)
}
