//! Pin directories by descriptor. The only writable files are the live
//! projection and the three collector histories, all in their own roots.
use super::{json::Value, labels};
use std::fs::{self, File, Metadata, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub(super) const CURRENT: &str = "current.json";
pub(super) const HISTORY: &str = "last-read.json";
pub(super) const UICC: &str = "uicc-file.json";
pub(super) const ATR: &str = "atr.json";
pub(super) type Stamp = (u64, u64, i128, u64);

fn invalid() -> io::Error {
    ErrorKind::InvalidData.into()
}
fn id(meta: &Metadata) -> Stamp {
    (
        meta.dev(),
        meta.ino(),
        i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec()),
        meta.len(),
    )
}
fn safe(meta: &Metadata, uid: u32) -> bool {
    meta.uid() == uid && meta.mode() & 0o022 == 0
}
fn open(path: &Path, flags: i32) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | flags)
        .open(path)
}

struct Directory {
    file: File,
    path: PathBuf,
}
impl Directory {
    fn open(path: &Path) -> io::Result<Self> {
        let file = open(path, libc::O_DIRECTORY)?;
        let path = PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()));
        Ok(Self { file, path })
    }
}

pub(super) struct Files {
    dir: Directory,
    root: PathBuf,
    uid: u32,
}
impl Files {
    pub fn new(path: &Path, uid: u32) -> io::Result<Self> {
        let dir = Directory::open(path)?;
        if !safe(&dir.file.metadata()?, uid) {
            return Err(invalid());
        }
        Ok(Self {
            dir,
            root: path.to_owned(),
            uid,
        })
    }
    // This optional profile needs Rust 1.89+ for nonblocking file locks.
    #[allow(clippy::incompatible_msrv)]
    pub fn lock(&self) -> io::Result<()> {
        self.dir
            .file
            .try_lock()
            .map_err(|_| io::Error::from(ErrorKind::WouldBlock))
    }
    fn check(&self) -> io::Result<()> {
        let current = self.root.symlink_metadata()?;
        let pinned = self.dir.file.metadata()?;
        if !safe(&current, self.uid)
            || !current.is_dir()
            || current.dev() != pinned.dev()
            || current.ino() != pinned.ino()
        {
            return Err(invalid());
        }
        Ok(())
    }
    fn regular(&self, meta: &Metadata) -> io::Result<()> {
        if !safe(meta, self.uid) || !meta.is_file() || meta.nlink() != 1 {
            return Err(invalid());
        }
        Ok(())
    }
    pub fn stamp(&self, name: &str) -> io::Result<Option<Stamp>> {
        let meta = match self.dir.path.join(name).symlink_metadata() {
            Ok(meta) => meta,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        self.regular(&meta)?;
        Ok(Some(id(&meta)))
    }
    pub fn read(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        self.check()?;
        let Some(before) = self.stamp(name)? else {
            return Ok(None);
        };
        if before.3 > 4096 {
            return Err(invalid());
        }
        let entry = open(&self.dir.path.join(name), 0)?;
        if id(&entry.metadata()?) != before {
            return Err(invalid());
        }
        let mut bytes = Vec::with_capacity(before.3 as usize);
        entry.take(4097).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != before.3 || self.stamp(name)? != Some(before) {
            return Err(invalid());
        }
        Ok(Some(bytes))
    }
    pub fn load(&self, name: &str) -> io::Result<Value> {
        match self.read(name)? {
            None => Ok(Value::Null),
            Some(bytes) => Value::parse(&bytes).ok_or_else(invalid),
        }
    }
    pub fn write(&self, name: &str, data: &Value) -> io::Result<()> {
        if !matches!(name, CURRENT | HISTORY | UICC | ATR) {
            return Err(invalid());
        }
        let body = format!("{data}\n");
        if body.len() > 4096 {
            return Err(invalid());
        }
        self.check()?;
        let expected = self.stamp(name)?;
        let path = self.dir.path.join(name);
        let mut pending = None;
        for nonce in 0..16 {
            let tmp = self
                .dir
                .path
                .join(format!(".{name}.{}.{}.tmp", std::process::id(), nonce));
            match OpenOptions::new()
                .write(true)
                .mode(0o600)
                .create_new(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&tmp)
            {
                Ok(f) => {
                    pending = Some((tmp, f));
                    break;
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        let (tmp, mut file) = pending.ok_or_else(invalid)?;
        let result = (|| -> io::Result<()> {
            file.write_all(body.as_bytes())?;
            file.set_permissions(Permissions::from_mode(0o644))?;
            if name != CURRENT {
                file.sync_all()?;
            }
            self.check()?;
            if self.stamp(name)? != expected {
                return Err(invalid());
            }
            fs::rename(&tmp, path)?;
            if name != CURRENT {
                self.dir.file.sync_all()?;
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
}

fn label(dir: &Directory, name: &str, buffer: &mut [u8; 513]) -> io::Result<usize> {
    let mut file = open(&dir.path.join(name), 0)?;
    let limit = if name == "sim-atr" { 129 } else { 513 };
    let mut used = 0;
    while used < limit {
        let n = file.read(&mut buffer[used..limit])?;
        if n == 0 {
            break;
        }
        if name == "service-continuity" {
            if let Some(i) = buffer[used..used + n].iter().position(|&b| b == b'\n') {
                return Ok(used + i + 1);
            }
        }
        used += n;
    }
    if used == 0 || used == limit || name == "service-continuity" {
        return Err(invalid());
    }
    Ok(used)
}

#[derive(Default)]
pub(super) struct Reader {
    cache: [Option<(Vec<u8>, Value)>; 5],
}
impl Reader {
    fn endpoint(&mut self, dir: &Directory, index: usize) -> Value {
        let name = labels::NAMES[index];
        let mut data = [0u8; 513];
        let used = match label(dir, name, &mut data) {
            Ok(used) => used,
            Err(e) if e.kind() == ErrorKind::NotFound => return Value::Null,
            Err(e) if e.kind() == ErrorKind::PermissionDenied => return object!("unreadable"=>true),
            Err(_) => return object!("invalid"=>true),
        };
        let row = &data[..used];
        if let Some((old, value)) = &self.cache[index] {
            if row == old {
                return value.clone();
            }
        }
        let Some(result) = labels::parse(name, row) else {
            return object!("invalid"=>true);
        };
        self.cache[index] = Some((row.to_vec(), result.clone()));
        result
    }

    pub fn state(&mut self, driver: &Path, mock: bool) -> Value {
        let dir = match Directory::open(driver) {
            Ok(d) => d,
            Err(e) if e.kind() == ErrorKind::NotFound && (mock || mounted(driver.parent())) => {
                return object!("state"=>"NO_LIVE_MODEM")
            }
            Err(_) => return object!("state"=>"UNAVAILABLE"),
        };
        let meta = match dir.path.join(labels::NAMES[0]).symlink_metadata() {
            Ok(meta) => Some(meta),
            Err(e) if e.kind() == ErrorKind::NotFound => dir.file.metadata().ok(),
            Err(_) => None,
        };
        let Some(meta) = meta else {
            return object!("state"=>"UNAVAILABLE");
        };
        let presence = self.endpoint(&dir, 0);
        let status = self.endpoint(&dir, 1);
        let uicc = self.endpoint(&dir, 2);
        let atr = self.endpoint(&dir, 3);
        let runtime = self.endpoint(&dir, 4);
        if presence.flag("unreadable") || status.flag("unreadable") {
            return object!("state"=>"UNAVAILABLE");
        }
        if presence == Value::Null && status == Value::Null {
            return object!("state"=>"NO_ENDPOINTS");
        }
        let state = match runtime {
            Value::Text(ref name) if name == "ENDED" => "RUNTIME_ENDED",
            Value::Text(_) => "LIVE",
            _ => "LIFECYCLE_UNKNOWN",
        };
        let (device, inode, ctime, _) = id(&meta);
        object!("state"=>state,"instance"=>format!("{device}:{inode}:{ctime}"),"presence"=>presence,"status"=>status,"uicc"=>uicc,"atr"=>atr)
    }
}
fn mounted(path: Option<&Path>) -> bool {
    path.and_then(|path| {
        Some((
            path.symlink_metadata().ok()?,
            path.parent()?.metadata().ok()?,
        ))
    })
    .is_some_and(|(a, b)| a.is_dir() && (a.dev() != b.dev() || a.ino() == b.ino()))
}
