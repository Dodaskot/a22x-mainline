// SPDX-License-Identifier: GPL-2.0-or-later
//! Open only fixed paths from the trusted root descriptor. Preserve a witness
//! for every parent, file and missing policy candidate until the second sample.
use crate::{DROP_IN, MM, OFONO, STORE, WRITER_PATH, ensure};
use a22x_admission_native::{
    GENERATION, LAUNCHER, MM_POLICY, R1_DROP_IN, R1_MM_UNIT, R1_OFONO_UNIT, R1_READY, Result,
    STORE_UNIT, drop_in, sha256,
};
use std::ffi::CString;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

const POLICY_LIMIT: u64 = 8192;
const UNIT_LIMIT: u64 = 4096;
const TOOL_LIMIT: u64 = 16 * 1024 * 1024;
const READER: &str = "/run/a22x/native-r.reader";
const OFONO_POLICY: &str = "1d3becb1d9ee4c51b336e6b2fb0fe7131c99a6fb87f1b7aae97291b08ccc2bd1";

#[derive(PartialEq, Eq)]
struct Stamp {
    dev: u64,
    ino: u64,
    uid: u32,
    gid: u32,
    mode: u32,
    links: u64,
    len: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl From<Metadata> for Stamp {
    fn from(m: Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
            uid: m.uid(),
            gid: m.gid(),
            mode: m.mode(),
            links: m.nlink(),
            len: m.len(),
            modified: (m.mtime(), m.mtime_nsec()),
            changed: (m.ctime(), m.ctime_nsec()),
        }
    }
}

fn stamp(file: &File) -> Result<Stamp> {
    file.metadata().map(Stamp::from).map_err(|_| "unit-stat")
}

fn open_at(parent: &File, name: &CString, flags: i32) -> io::Result<File> {
    // SAFETY: parent and name are live, and neither mode nor creation flags
    // are used. The returned descriptor has one owner on success.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a fresh descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// The same directory with the same rights. Other programs create their own
/// files in /run and /etc at any moment, and every such file changes the
/// directory's times, size and links. That once refused the modem a whole
/// boot. A replaced, added or removed file is seen in its own stamp.
#[derive(PartialEq, Eq)]
struct Place {
    dev: u64,
    ino: u64,
    uid: u32,
    gid: u32,
    mode: u32,
}

impl From<Stamp> for Place {
    fn from(s: Stamp) -> Self {
        Self {
            dev: s.dev,
            ino: s.ino,
            uid: s.uid,
            gid: s.gid,
            mode: s.mode,
        }
    }
}

#[derive(PartialEq, Eq)]
struct Witness {
    path: String,
    parents: Vec<Place>,
    leaf: Option<Stamp>,
}

pub(super) struct Files {
    root: File,
    owner: (u32, u32),
    paths: Vec<Witness>,
}

impl Files {
    pub fn system() -> Result<Self> {
        let root = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open("/")
            .map_err(|_| "unit-root")?;
        Ok(Self {
            root,
            owner: (0, 0),
            paths: Vec::new(),
        })
    }

    #[cfg(test)]
    pub fn fixture(root: File) -> Self {
        let m = root.metadata().unwrap();
        Self {
            root,
            owner: (m.uid(), m.gid()),
            paths: Vec::new(),
        }
    }

    fn lookup(&self, path: &str) -> Result<(Witness, File, CString)> {
        let mut witness = Witness {
            path: path.into(),
            parents: Vec::new(),
            leaf: None,
        };
        let mut parent = self.root.try_clone().map_err(|_| "unit-root")?;
        let mut names = path
            .strip_prefix('/')
            .ok_or("unit-path")?
            .split('/')
            .peekable();
        while let Some(part) = names.next() {
            ensure(!matches!(part, "" | "." | ".."), "unit-path")?;
            let dir = stamp(&parent)?;
            ensure(
                (dir.uid, dir.gid) == self.owner
                    && dir.ino != 0
                    && dir.mode & libc::S_IFMT == libc::S_IFDIR
                    && dir.mode & 0o022 == 0,
                "unit-parent",
            )?;
            witness.parents.push(dir.into());
            let name = CString::new(part).map_err(|_| "unit-path")?;
            let flags = if names.peek().is_some() {
                libc::O_DIRECTORY
            } else {
                0
            };
            let entry = match open_at(&parent, &name, libc::O_PATH | flags) {
                Ok(f) => f,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    return Ok((witness, parent, name));
                }
                Err(_) => return Err("unit-lookup"),
            };
            if flags == 0 {
                witness.leaf = Some(stamp(&entry)?);
                return Ok((witness, parent, name));
            }
            parent = entry;
        }
        Err("unit-path")
    }

    fn read(&mut self, path: &str, mode: u32, limit: u64) -> Result<Option<Vec<u8>>> {
        let owner = self.owner;
        self.fetch(path, limit, |s| {
            (s.uid, s.gid) == owner && s.mode == (libc::S_IFREG | mode) && s.len > 0
        })
    }

    /// One link and a nonzero inode; `accept` judges owner, mode and size.
    fn fetch(
        &mut self,
        path: &str,
        limit: u64,
        accept: impl Fn(&Stamp) -> bool,
    ) -> Result<Option<Vec<u8>>> {
        let (seen, parent, name) = self.lookup(path)?;
        let bytes = if let Some(before) = &seen.leaf {
            ensure(
                accept(before) && before.ino != 0 && before.links == 1 && before.len <= limit,
                "unit-file",
            )?;
            let file = open_at(&parent, &name, libc::O_RDONLY | libc::O_NOCTTY)
                .map_err(|_| "unit-open")?;
            ensure(stamp(&file)? == *before, "unit-replaced")?;
            let mut data = Vec::with_capacity(before.len as usize + 1);
            (&file)
                .take(before.len + 1)
                .read_to_end(&mut data)
                .map_err(|_| "unit-read")?;
            ensure(
                data.len() as u64 == before.len && stamp(&file)? == *before,
                "unit-changed",
            )?;
            Some(data)
        } else {
            None
        };
        self.paths.push(seen);
        Ok(bytes)
    }

    /// A distribution's type-wide service drop-in which systemd lists on
    /// our units (Fedora's 10-timeout-abort.conf): a regular file of the
    /// owner, one link, no group or other write bit, under the same trusted
    /// parents, with only the reviewed settings. Witnessed for recheck; its
    /// bytes enter no pin or digest.
    pub fn shared(&mut self, path: &str) -> Result<()> {
        ensure(drop_in::shared_service(path), "unit-shared-drop-in")?;
        let owner = self.owner.0;
        let data = self
            .fetch(path, drop_in::MAX_BYTES, |s| {
                s.uid == owner && s.mode & libc::S_IFMT == libc::S_IFREG && s.mode & 0o022 == 0
            })?
            .ok_or("unit-shared-drop-in")?;
        ensure(drop_in::inert_settings(&data), "unit-shared-drop-in")
    }

    fn required(&mut self, path: &str, mode: u32, limit: u64) -> Result<Vec<u8>> {
        self.read(path, mode, limit)?.ok_or("unit-missing")
    }

    fn unit(&mut self, name: &str, pin: &str) -> Result<String> {
        let path = format!("/run/systemd/system/{name}");
        pinned(self.required(&path, 0o644, UNIT_LIMIT)?, pin)
    }

    fn tool(&mut self, path: &str) -> Result<String> {
        Ok(hash(self.required(path, 0o755, TOOL_LIMIT)?))
    }

    fn policy(&mut self, name: &str, pin: &str) -> Result<Policy> {
        let source = format!("/run/a22x/share/dbus-1/system.d/{name}");
        let boot = pinned(self.required(&source, 0o644, POLICY_LIMIT)?, pin)?;
        let mut matches = Vec::new();
        for dir in ["/etc", "/usr/share"] {
            let path = format!("{dir}/dbus-1/system.d/{name}");
            if let Some(data) = self.read(&path, 0o644, POLICY_LIMIT)? {
                matches.push(pinned(data, pin)?);
            }
        }
        let count = matches.len() as u8;
        ensure(count == 1, "unit-policy-count")?;
        Ok(Policy {
            boot,
            installed: matches.pop().ok_or("unit-policy-count")?,
            count,
        })
    }

    pub fn measure(&mut self) -> Result<Hashes> {
        let launcher = self.tool(LAUNCHER)?;
        let record = self.required(READER, 0o644, 198)?;
        let generation = contract(&record, &launcher)?;
        let policy = self.policy("a22x-modemd.conf", MM_POLICY)?;
        self.policy("a22x-ofono.conf", OFONO_POLICY)?;
        Ok(Hashes {
            launcher,
            generation,
            policy,
            mm: self.unit(MM, R1_MM_UNIT)?,
            drop_in: pinned(self.required(DROP_IN, 0o644, UNIT_LIMIT)?, R1_DROP_IN)?,
            ofono: self.unit(OFONO, R1_OFONO_UNIT)?,
            ready: self.tool(R1_READY[0][0])?,
            store: self.unit(STORE, STORE_UNIT)?,
            writer: hash(self.required(WRITER_PATH, 0o755, 1 << 20)?),
        })
    }

    pub fn recheck(&self) -> Result<()> {
        for seen in &self.paths {
            ensure(self.lookup(&seen.path)?.0 == *seen, "unit-tree-changed")?;
        }
        Ok(())
    }
}

pub(super) fn hash(data: Vec<u8>) -> String {
    sha256(data).iter().map(|b| format!("{b:02x}")).collect()
}

fn pinned(data: Vec<u8>, expected: &str) -> Result<String> {
    let measured = hash(data);
    ensure(measured == expected, "unit-pin")?;
    Ok(measured)
}

fn contract(record: &[u8], launcher: &str) -> Result<String> {
    const SOURCE: &str = env!("A22X_READER_SOURCE");
    let expected = format!("R1 {SOURCE} {GENERATION} {launcher}\n");
    ensure(record == expected.as_bytes(), "unit-reader")?;
    // Return the measured field only after checking all separators and pins.
    let fields = std::str::from_utf8(record).map_err(|_| "unit-reader")?;
    fields
        .split(' ')
        .nth(2)
        .map(str::to_owned)
        .ok_or("unit-reader")
}

pub(super) struct Policy {
    pub boot: String,
    pub installed: String,
    pub count: u8,
}

pub(super) struct Hashes {
    pub launcher: String,
    pub generation: String,
    pub policy: Policy,
    pub mm: String,
    pub drop_in: String,
    pub ofono: String,
    pub ready: String,
    pub store: String,
    pub writer: String,
}
