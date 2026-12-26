//! All filenames are fixed and resolved beneath the supplied directory FD.
//! A fresh temporary file, and the still-open tone it became after verification.
use super::{Error, Result};
use a22x_audio_core::{Control, RINGBACK};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;

pub const CONTROL: &str = "a22x-voice-ctl";
pub const TONE: &str = "a22x-voice-tone";
pub const STATUS: &str = "a22x-voice-bt-status";
const LOCK: &str = ".a22x-mm-audio.lock";
const LIMIT: usize = 512;
const FLAGS: i32 = libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;

#[derive(Clone, Copy)]
pub(crate) enum Publication {
    Control(Option<Control>),
    Tone(bool),
}

impl Publication {
    fn name(self) -> &'static str {
        match self {
            Self::Control(_) => CONTROL,
            Self::Tone(_) => TONE,
        }
    }

    fn body(self) -> Option<String> {
        match self {
            Self::Control(ctl) => ctl.map(|c| c.to_string()),
            Self::Tone(on) => on.then(|| RINGBACK.to_owned()),
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct Stamp {
    dev: u64,
    ino: u64,
    size: u64,
    ctime: (i64, i64),
}

impl Stamp {
    fn same_file(self, other: Self) -> bool {
        self.dev == other.dev && self.ino == other.ino
    }
}

/// A held descriptor prevents inode reuse. rename changes ctime, so retain
/// the stamp obtained from post-commit readback, not the temporary name.
pub(crate) struct Tone {
    file: File,
    stamp: Stamp,
}

pub(crate) struct Files {
    root: File,
    dir: PathBuf,
    uid: u32,
    lock: File,
    #[cfg(test)]
    pub(crate) fail_sync_once: bool,
}

fn regular(md: &Metadata, uid: u32) -> Result<Stamp> {
    if !md.is_file() || md.nlink() != 1 || md.uid() != uid || md.mode() & 0o022 != 0 {
        return Err(Error::UnsafeFile);
    }
    Ok(Stamp {
        dev: md.dev(),
        ino: md.ino(),
        size: md.len(),
        ctime: (md.ctime(), md.ctime_nsec()),
    })
}

fn check_directory(root: &File, uid: u32) -> Result<()> {
    let md = root.metadata()?;
    if !md.is_dir() || md.uid() != uid || md.mode() & 0o022 != 0 {
        return Err(Error::UnsafeFile);
    }
    Ok(())
}

impl Files {
    pub fn open(root: File, uid: u32) -> Result<Self> {
        check_directory(&root, uid)?;
        let dir = PathBuf::from(format!("/proc/self/fd/{}", root.as_raw_fd()));
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(FLAGS)
            .open(dir.join(LOCK))?;
        regular(&lock.metadata()?, uid)?;
        lock.try_lock().map_err(|_| Error::Busy)?;
        let files = Self {
            root,
            dir,
            uid,
            lock,
            #[cfg(test)]
            fail_sync_once: false,
        };
        files.check()?;
        Ok(files)
    }

    pub fn check(&self) -> Result<()> {
        check_directory(&self.root, self.uid)?;
        let stamp = regular(&self.lock.metadata()?, self.uid)?;
        if self.stamp(LOCK)? != Some(stamp) {
            return Err(Error::Stale);
        }
        Ok(())
    }

    fn stamp(&self, name: &str) -> Result<Option<Stamp>> {
        match self.dir.join(name).symlink_metadata() {
            Ok(md) => regular(&md, self.uid).map(Some),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn clear(&self) -> Result<bool> {
        self.check()?;
        Ok(self.stamp(CONTROL)?.is_none() && self.stamp(TONE)?.is_none())
    }

    fn read(&self, name: &str) -> Result<Option<(Stamp, String)>> {
        self.check()?;
        let Some(expected) = self.stamp(name)? else {
            return Ok(None);
        };
        if expected.size > LIMIT as u64 {
            return Err(Error::Malformed);
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(FLAGS)
            .open(self.dir.join(name))?;
        if regular(&file.metadata()?, self.uid)? != expected {
            return Err(Error::Stale);
        }
        let mut data = String::with_capacity(expected.size as usize);
        file.take(LIMIT as u64 + 1).read_to_string(&mut data)?;
        if data.len() as u64 != expected.size || self.stamp(name)? != Some(expected) {
            return Err(Error::Stale);
        }
        Ok(Some((expected, data)))
    }

    pub fn local_control(&self, expected: Option<Control>) -> Result<bool> {
        if expected.is_some_and(|ctl| ctl.bt.is_some() || ctl.bt_release.is_some()) {
            return Ok(false);
        }
        Ok(self.read(CONTROL)?.map(|(_, raw)| raw) == expected.map(|ctl| ctl.to_string()))
    }

    pub fn status(&self, token: u64) -> Result<Option<String>> {
        let Some((_, mut value)) = self.read(STATUS)? else {
            return Ok(None);
        };
        if value.ends_with('\n') {
            value.pop();
        }
        let (raw, word) = value.split_once(' ').ok_or(Error::Malformed)?;
        if !matches!(word, "active" | "reverted" | "blocked")
            || !raw.bytes().all(|b| b.is_ascii_digit())
            || raw.starts_with('0')
        {
            return Err(Error::Malformed);
        }
        let seen = raw.parse::<u64>().map_err(|_| Error::Malformed)?;
        Ok((seen == token).then_some(value))
    }

    /// The commit point is rename/unlink. Failures before it leave the live
    /// path untouched. After entry to either syscall, require fresh evidence.
    pub fn publish(&mut self, op: Publication, serial: u64) -> Result<Commit> {
        self.check()?;
        let name = op.name();
        let target = self.dir.join(name);
        let before = self.stamp(name)?;
        let body = op.body();
        let mut tone_fd = None;
        let expected = if let Some(data) = body.as_ref() {
            if data.len() > LIMIT {
                return Err(Error::Malformed);
            }
            let tmp = self
                .dir
                .join(format!(".{name}.{}.{serial}.new", std::process::id()));
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(FLAGS)
                .open(&tmp)?;
            let cleanup = Temp {
                path: tmp,
                file: &file,
            };
            if (&file).write(data.as_bytes())? != data.len() {
                return Err(Error::Io);
            }
            (&file).flush()?;
            file.sync_all()?;
            self.check()?;
            let stamp = regular(&file.metadata()?, self.uid)?;
            if self.stamp(name)? != before
                || stamp.size != data.len() as u64
                || regular(&cleanup.path.symlink_metadata()?, self.uid)? != stamp
            {
                return Err(Error::Stale);
            }
            if fs::rename(&cleanup.path, target).is_err() {
                return Ok(Commit::Unknown { before });
            }
            if matches!(op, Publication::Tone(true)) {
                drop(cleanup);
                tone_fd = Some(file);
            }
            Some(stamp)
        } else {
            if before.is_none() {
                return Ok(Commit::Done(None));
            }
            self.check()?;
            if self.stamp(name)? != before {
                return Err(Error::Stale);
            }
            if fs::remove_file(target).is_err() {
                return Ok(Commit::Unknown { before });
            }
            None
        };
        #[cfg(test)]
        if std::mem::take(&mut self.fail_sync_once) {
            return Ok(Commit::Unknown { before });
        }
        let mut tone = None;
        let verified = self.root.sync_all().is_ok()
            && match (expected, self.read(name)) {
                (None, Ok(None)) => true,
                (Some(old), Ok(Some((now, text))))
                    if old.same_file(now) && body.as_ref() == Some(&text) =>
                {
                    tone = tone_fd.map(|file| Tone { file, stamp: now });
                    true
                }
                _ => false,
            };
        Ok(if verified {
            Commit::Done(tone)
        } else {
            Commit::Unknown { before }
        })
    }

    pub fn check_tone(&self, tone: &Tone) -> Result<()> {
        self.check()?;
        if self.stamp(CONTROL)?.is_some()
            || regular(&tone.file.metadata()?, self.uid)? != tone.stamp
            || !self
                .read(TONE)?
                .is_some_and(|(stamp, body)| stamp == tone.stamp && body == RINGBACK)
        {
            return Err(Error::Stale);
        }
        Ok(())
    }

    /// Final exit only, under the same exclusive directory writer lock as
    /// publish(). Consume the proof even if the single unlink is uncertain.
    pub fn finish_tone(&self, tone: Tone) -> Result<()> {
        self.check_tone(&tone)?;
        self.check()?;
        if self.stamp(TONE)? != Some(tone.stamp) {
            return Err(Error::Stale);
        }
        fs::remove_file(self.dir.join(TONE)).map_err(|_| Error::Uncertain)?;
        if self.root.sync_all().is_err() || !self.clear().unwrap_or(false) {
            return Err(Error::Uncertain);
        }
        Ok(())
    }

    pub fn reconcile(&self, op: Publication, before: Option<Stamp>) -> Result<bool> {
        self.root.sync_all()?;
        let current = self.read(op.name())?;
        if current.as_ref().map(|(_, text)| text.as_str()) == op.body().as_deref() {
            return Ok(true);
        }
        if current.map(|(stamp, _)| stamp) == before {
            return Ok(false);
        }
        Err(Error::Uncertain)
    }
}

pub(crate) enum Commit {
    Done(Option<Tone>),
    Unknown { before: Option<Stamp> },
}

struct Temp<'a> {
    path: PathBuf,
    file: &'a File,
}

impl Drop for Temp<'_> {
    fn drop(&mut self) {
        if let (Ok(opened), Ok(named)) = (self.file.metadata(), self.path.symlink_metadata()) {
            if opened.dev() == named.dev() && opened.ino() == named.ino() {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}
