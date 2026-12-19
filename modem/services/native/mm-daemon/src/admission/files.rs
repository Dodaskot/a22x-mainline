//! Root-owned inputs. All component paths are constants or selected here from
//! the compiled inventory. None originate in an untrusted JSON document.
use super::{layout, require, Fail, Result};
#[cfg(not(feature = "guest"))]
#[path = "data.rs"]
mod data;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "ims.rs"]
mod ims;
#[cfg(all(feature = "service", not(feature = "guest")))]
pub(crate) use ims::Preferences;
#[cfg(all(test, feature = "service", not(feature = "guest")))]
#[path = "journal_tests.rs"]
mod journal_tests;
#[path = "native_r.rs"]
mod native_r;
use crate::sha::digest;
use std::collections::BTreeSet;
use std::fs::{Metadata, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

pub const SYSTEM: &str = "/run/dbus/system_bus_socket";
pub const UNIT: &str = "/run/systemd/system/a22x-modemd.service";
pub const DROP: &str = "/run/systemd/system/a22x-modemd.service.d/00-a22x-boot-layout.conf";
const SELECTED: &str = "run/a22x-selected";
const ENTRY: &str = "libexec/a22x-mm/a22x-modemd";
const COMPONENT: &str = "libexec/a22x-mm/component.json";
const POLICY: &[u8] = include_bytes!("../../profile/a22x-modemd.conf");
const PROFILE: &[u8] = include_bytes!("../../profile/a22x-modemd-r1.service.in");
const MAX_ELF: u64 = 4 << 20;
pub const JOURNAL: &str = "var/lib/a22x-mm-native";
pub const WRITER: &str = "/run/systemd/system/a22x-sms-store.service";
pub const MARKER: &str = "/run/a22x-selected/mm.inbox.native";
const WRITER_LOCK: &str = "run/a22x-sms-writer.lock";
const WRITER_BODY: &[u8] = include_bytes!("../../profile/a22x-sms-store.service.in");
#[cfg(not(feature = "guest"))]
const SPOOL: &str = "var/lib/a22x-sms";
#[cfg(not(feature = "guest"))]
const RX_JOURNAL: &str = "var/lib/a22x-mm-native/inbox.v1";
/// Markers of operations whose owner ended before their outcome was known.
const RETIRED: &str = "var/lib/a22x-mm-retired";
const RETIRED_MAX: usize = 64;

pub fn directory(path: &Path, uid: u32, private: bool) -> Result<()> {
    let m = path.symlink_metadata().map_err(|_| Fail::Policy)?;
    require(
        m.is_dir()
            && m.uid() == uid
            && m.mode() & 0o022 == 0
            && (!private || m.mode() & 0o7777 == 0o700),
    )
}

pub fn missing(path: &Path) -> bool {
    path.symlink_metadata()
        .is_err_and(|e| e.kind() == ErrorKind::NotFound)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp(u64, u64, i64, i64, u64);
fn mark(m: &Metadata) -> Stamp {
    Stamp(m.dev(), m.ino(), m.ctime(), m.ctime_nsec(), m.len())
}
pub(super) fn stamp(path: &Path) -> Result<Stamp> {
    path.symlink_metadata()
        .map(|m| mark(&m))
        .map_err(|_| Fail::Policy)
}

fn bytes(path: &Path, uid: u32, mode: Option<u32>, limit: u64) -> Result<Vec<u8>> {
    let m = path.symlink_metadata().map_err(|_| Fail::Policy)?;
    require(
        m.is_file()
            && m.uid() == uid
            && m.nlink() == 1
            && m.mode() & 0o6022 == 0
            && mode.is_none_or(|mode| m.mode() & 0o7777 == mode)
            && m.len() <= limit,
    )?;
    let fd = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(path)
        .map_err(|_| Fail::Policy)?;
    require(mark(&fd.metadata().map_err(|_| Fail::Policy)?) == mark(&m))?;
    let mut out = Vec::with_capacity(m.len() as usize);
    fd.take(limit + 1)
        .read_to_end(&mut out)
        .map_err(|_| Fail::Policy)?;
    require(out.len() as u64 == m.len() && stamp(path)? == mark(&m))?;
    Ok(out)
}

pub fn read(path: &Path, uid: u32, private: bool, max: u64) -> Result<String> {
    String::from_utf8(bytes(path, uid, private.then_some(0o600), max)?).map_err(|_| Fail::Policy)
}

fn field<'a>(s: &'a str, tag: &str) -> Result<&'a str> {
    let (_, tail) = s.rsplit_once(tag).ok_or(Fail::Policy)?;
    Ok(tail.split_once('"').ok_or(Fail::Policy)?.0)
}

fn version(raw: &str) -> Result<&str> {
    let text = field(raw, r#""version":""#)?;
    let mut input = text.bytes();
    require(
        text.len() <= 63
            && input.next().is_some_and(|b| b.is_ascii_alphanumeric())
            && input.all(|b| b.is_ascii_alphanumeric() || b".+~-".contains(&b)),
    )?;
    Ok(text)
}

fn record(data: &[u8]) -> String {
    format!(r#"{{"sha256":"{}","size":{}}}"#, digest(data), data.len())
}

fn component(raw: &[u8], elf: &[u8]) -> Result<()> {
    let text = std::str::from_utf8(raw).map_err(|_| Fail::Policy)?;
    let git = field(text, r#""source_commit":""#)?;
    require(
        git.len() == 40
            && git.bytes().any(|b| b != b'0')
            && git
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
    )?;
    let lock = digest(include_bytes!("../../Cargo.lock"));
    let expected = format!(
        concat!(
            r#"{{"architecture":"arm64","automatic_activation":false,"cargo_lock_sha256":"{}","#,
            r#""component":"a22x-modemd-native","entry":"a22x-modemd","files":{{"a22x-modemd":{}}},"#,
            r#""requires":{{"explicit_selection":true,"only_provider":"org.freedesktop.ModemManager1","run_ns":"u64-decimal","#,
            r#""selection":"a22x-selection-r1","userspace":"a22x-userspace-r1"}},"#,
            r#""schema":"a22x-mm-component-r1","source_commit":"{}","version":"{}"}}"#,
            "\n"
        ),
        lock,
        record(elf),
        git,
        env!("CARGO_PKG_VERSION")
    );
    require(raw == expected.as_bytes())
}

pub struct Profile {
    pub root: PathBuf,
    #[cfg(not(feature = "guest"))]
    pub cs_multi: bool,
    #[cfg(not(feature = "guest"))]
    pub mode_read: bool,
    pub(super) paired: bool,
    pub(super) masks: [super::paired::StockFile; 3],
    pub(super) uid: u32,
    tracked: Vec<(PathBuf, Stamp)>,
    mutable_dirs: Vec<(PathBuf, u64, u64, u32, u32)>,
    absent: Vec<PathBuf>,
    writer_lock: Option<std::fs::File>,
    // Both descriptors move into Inbox. Keep the identities of the two
    // directories actually opened by the writer, never an SMS or its name.
    #[cfg(not(feature = "guest"))]
    inbox_dirs: std::cell::OnceCell<[(u64, u64, u32); 2]>,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    interface: Option<data::InterfacePins>,
}

impl Profile {
    fn parents(&self, path: &Path) -> Result<()> {
        for parent in path.ancestors().skip(1) {
            directory(parent, self.uid, false)?;
            require(parent.symlink_metadata().map_err(|_| Fail::Policy)?.gid() == self.uid)?;
            if parent == self.root {
                return Ok(());
            }
        }
        Err(Fail::Policy)
    }
    fn checked(&mut self, relative: &str, mode: u32, limit: u64) -> Result<Vec<u8>> {
        let path = self.root.join(relative);
        self.parents(&path)?;
        let prior = stamp(&path)?;
        require(path.symlink_metadata().map_err(|_| Fail::Policy)?.gid() == self.uid)?;
        let data = bytes(&path, self.uid, Some(mode), limit)?;
        require(!data.is_empty() && stamp(&path)? == prior)?;
        self.tracked.push((path, prior));
        Ok(data)
    }
    fn selected(&mut self, name: &str, mode: u32, max: u64) -> Result<Vec<u8>> {
        self.checked(&format!("{SELECTED}/{name}"), mode, max)
    }
    fn pair_files(&mut self) -> Result<()> {
        use super::paired::*;
        require(self.selected("ofono.enabled", 0o644, 2)? == b"1\n")?;
        require(self.selected("ofono.native", 0o644, 2)? == b"1\n")?;
        require(self.checked(&NATIVE_UNIT[1..], 0o644, 8192)? == NATIVE_UNIT_BODY)?;
        require(
            digest(&self.checked(
                "run/a22x/share/dbus-1/system.d/a22x-ofono.conf",
                0o644,
                8192,
            )?) == POLICY_SHA,
        )?;
        for dir in UNIT_DIRS {
            let path = self.root.join(dir).join("a22x-ofono-native.service");
            require(missing(&path))?;
            self.absent.push(path);
        }
        let mut installed = 0;
        for path in [
            "etc/dbus-1/system.d/a22x-ofono.conf",
            "usr/share/dbus-1/system.d/a22x-ofono.conf",
        ] {
            let file = self.root.join(path);
            if missing(&file) {
                self.absent.push(file);
            } else {
                require(digest(&self.checked(path, 0o644, 8192)?) == POLICY_SHA)?;
                installed += 1;
            }
        }
        require(installed == 1)?;
        self.stock_units()?;
        // org.ofono may never be auto-activated in this profile.
        for dir in ACTIVATION_DIRS {
            let path = self.root.join(dir).join("org.ofono.service");
            require(missing(&path))?;
            self.absent.push(path);
        }
        Ok(())
    }
    /// Inventory the first visible definition of each stock unit. A lower
    /// vendor unit can be present only under an effective mask.
    fn stock_units(&mut self) -> Result<()> {
        use super::paired::*;
        use std::os::unix::ffi::OsStrExt;
        for (index, name) in STOCK.iter().enumerate() {
            for dir in UNIT_DIRS {
                let relative = format!("{dir}/{name}");
                let file = self.root.join(&relative);
                if missing(&file) {
                    self.absent.push(file);
                    continue;
                }
                self.parents(&file)?;
                let prior = stamp(&file)?;
                let meta = file.symlink_metadata().map_err(|_| Fail::Policy)?;
                let link = std::fs::read_link(&file).ok();
                let masked = link.as_deref() == Some(Path::new("/dev/null"));
                // The enabled package's alias naming the manager (Mobian).
                let aliased = index == 1
                    && link.as_deref().is_some_and(|t| {
                        super::activation::names_manager(t.as_os_str().as_bytes())
                    });
                require(
                    meta.is_symlink()
                        && meta.uid() == self.uid
                        && meta.nlink() == 1
                        && (masked || aliased)
                        && stamp(&file)? == prior,
                )?;
                self.tracked.push((file, prior));
                let path = format!("/{relative}");
                self.masks[index] = if masked {
                    StockFile::Masked(path)
                } else {
                    StockFile::NamesManager(path)
                };
                break;
            }
        }
        // Such an alias resolves to the manager's mask, which must exist.
        require(
            !matches!(self.masks[1], StockFile::NamesManager(_))
                || matches!(self.masks[0], StockFile::Masked(_)),
        )?;
        Ok(())
    }
    // The dispatcher already checked the private profiles against the
    // selected BOOT. They are outside runtime.json. Only the data index
    // in the first file enters profile selection on the explicit data path.
    // Pin their separate inodes and reject aliases, including hard links.
    fn private_profiles(&mut self) -> Result<()> {
        for lane in ["a22x-volte", "a22x-volte2"] {
            let path = self
                .root
                .join(SELECTED)
                .join("lib")
                .join(lane)
                .join("media-stock.json");
            self.parents(&path)?;
            let m = path.symlink_metadata().map_err(|_| Fail::Policy)?;
            require(
                m.is_file()
                    && m.uid() == self.uid
                    && m.gid() == self.uid
                    && m.nlink() == 1
                    && m.mode() & 0o7777 == 0o600
                    && (1..=4 << 20).contains(&m.len()),
            )?;
            self.tracked.push((path, mark(&m)));
        }
        Ok(())
    }
    fn inventory(&mut self) -> Result<()> {
        let root = self.root.join(SELECTED);
        let mut expected = BTreeSet::new();
        for (file, _) in &self.tracked {
            if file.starts_with(&root) {
                for path in file.ancestors() {
                    if path == root {
                        break;
                    }
                    expected.insert(path.to_path_buf());
                }
            }
        }
        let mut directories = vec![root];
        while let Some(dir) = directories.pop() {
            directory(&dir, self.uid, false)?;
            let before = stamp(&dir)?;
            let md = dir.symlink_metadata().map_err(|_| Fail::Policy)?;
            require(md.gid() == self.uid && md.mode() & 0o7777 == 0o755)?;
            for item in dir.read_dir().map_err(|_| Fail::Policy)? {
                let file = item.map_err(|_| Fail::Policy)?.path();
                require(expected.remove(&file))?;
                let kind = file.symlink_metadata().map_err(|_| Fail::Policy)?;
                if kind.is_dir() {
                    directories.push(file)
                } else {
                    require(kind.is_file())?
                }
            }
            self.tracked.push((dir, before));
        }
        require(expected.is_empty())
    }
    pub fn load(root: &Path, uid: u32) -> Result<Self> {
        let mut p = Self {
            root: root.to_owned(),
            #[cfg(not(feature = "guest"))]
            cs_multi: false,
            #[cfg(not(feature = "guest"))]
            mode_read: false,
            paired: false,
            masks: Default::default(),
            uid,
            tracked: vec![],
            mutable_dirs: vec![],
            absent: vec![],
            writer_lock: None,
            #[cfg(not(feature = "guest"))]
            inbox_dirs: Default::default(),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            interface: None,
        };
        let raw = p.selected("selection.json", 0o644, 2048)?;
        let lock = p.checked("run/a22x-selector.lock", 0o600, 64)?;
        require(lock == digest(&raw).as_bytes())?;
        require(p.selected("mm.native", 0o644, 2)? == b"1\n")?;
        require(p.selected("mm.data.native", 0o644, 2)? == b"1\n")?;
        require(p.checked(&MARKER[1..], 0o644, 2)? == b"1\n")?;
        let base = p.selected("runtime.json", 0o644, 65536)?;
        let desc = p.selected(COMPONENT, 0o644, 4096)?;
        crate::stage("inventory-base");
        // R1 always requires both explicit selections and the same release
        // witness. There is no single-provider or legacy fallback here.
        p.pair_files()?;
        p.verify_release(&raw, &base, &desc)?;
        p.paired = true;
        #[cfg(all(feature = "service", not(feature = "guest")))]
        {
            p.mode_read = true;
        }
        let selected = root.join(SELECTED).join(ENTRY);
        let actual = std::env::current_exe().map_err(|_| Fail::Policy)?;
        require(actual == selected && stamp(&actual)? == stamp(&selected)?)?;
        crate::stage("private-profiles");
        p.private_profiles()?;
        crate::stage("snapshot-tree");
        p.inventory()?;
        crate::stage("policy");
        // `checked` returns only bytes that held still while read. Other
        // bytes, or the policy installed twice or not at all, are the
        // layout; a restart of this service cannot change them.
        layout(
            p.checked(
                "run/a22x/share/dbus-1/system.d/a22x-modemd.conf",
                0o644,
                8192,
            )? == POLICY,
        )?;
        let mut installed = 0;
        for name in [
            "etc/dbus-1/system.d/a22x-modemd.conf",
            "usr/share/dbus-1/system.d/a22x-modemd.conf",
        ] {
            let path = root.join(name);
            if missing(&path) {
                p.absent.push(path)
            } else {
                layout(p.checked(name, 0o644, 8192)? == POLICY)?;
                installed += 1
            }
        }
        layout(installed == 1)?;
        crate::stage("unit-files");
        layout(p.checked(&UNIT[1..], 0o644, 8192)? == PROFILE)?;
        layout(p.checked(&WRITER[1..], 0o644, 8192)? == WRITER_BODY)?;
        layout(
            p.checked(&DROP[1..], 0o644, 8192)?
                == b"[Service]\nExecCondition=/run/a22x/libexec/a22x-layout %n\n",
        )?;
        crate::stage("journal");
        p.observe_journal()?;
        #[cfg(not(feature = "guest"))]
        {
            crate::stage("data-inputs");
            p.pin_data()?;
        }
        p.confirm()?;
        Ok(p)
    }

    // Selector admission permits a verified missing journal on the first
    // installation. Keep that fact until the exclusive writer is held.
    fn observe_journal(&mut self) -> Result<()> {
        let journal = self.root.join(JOURNAL);
        self.parents(&journal)?;
        if missing(&journal) {
            let parent = journal.parent().ok_or(Fail::Policy)?;
            let md = parent.symlink_metadata().map_err(|_| Fail::Policy)?;
            self.mutable_dirs
                .push((parent.to_owned(), md.dev(), md.ino(), md.mode(), md.gid()));
            self.absent.push(journal);
            return Ok(());
        }
        // Its entries are read once this process is the only writer.
        self.pin_journal(&journal)
    }

    fn pin_journal(&mut self, journal: &Path) -> Result<()> {
        directory(journal, self.uid, true)?;
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
            .open(journal)
            .map_err(|_| Fail::Policy)?;
        let md = dir.metadata().map_err(|_| Fail::Policy)?;
        require(
            md.uid() == self.uid
                && md.gid() == self.uid
                && md.mode() & 0o7777 == 0o700
                && mark(&md) == stamp(journal)?,
        )?;
        self.mutable_dirs
            .push((journal.to_owned(), md.dev(), md.ino(), md.mode(), md.gid()));
        Ok(())
    }

    fn scan_journal(&self, journal: &Path) -> Result<()> {
        for entry in journal.read_dir().map_err(|_| Fail::Policy)? {
            let item = entry.map_err(|_| Fail::Policy)?;
            if item.file_name() == "inbox.v1" {
                directory(&item.path(), self.uid, true)?;
                require(
                    item.path()
                        .read_dir()
                        .map_err(|_| Fail::Policy)?
                        .next()
                        .is_none(),
                )?;
                continue;
            }
            require(item.file_name() == "n084.lock")?;
            require(bytes(&item.path(), self.uid, Some(0o600), 0)?.is_empty())?;
        }
        Ok(())
    }
    pub fn acquire_writer(&mut self) -> Result<()> {
        self.confirm()?;
        let path = self.root.join(WRITER_LOCK);
        self.parents(&path)?;
        if !missing(&path) {
            require(bytes(&path, self.uid, Some(0o600), 0)?.is_empty())?;
        }
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .map_err(|_| Fail::Conflict)?;
        lock.try_lock().map_err(|_| Fail::Conflict)?;
        let metadata = lock.metadata().map_err(|_| Fail::Policy)?;
        require(
            metadata.is_file()
                && metadata.mode() & 0o7777 == 0o600
                && metadata.uid() == self.uid
                && metadata.len() == 0
                && metadata.nlink() == 1
                && mark(&metadata) == stamp(&path)?,
        )?;
        self.tracked.push((path, mark(&metadata)));
        self.writer_lock = Some(lock);
        self.confirm_inputs()?;
        let journal = self.root.join(JOURNAL);
        if let Some(i) = self.absent.iter().position(|p| *p == journal) {
            self.parents(&journal)?;
            // Exclusive mkdir. A racing creator is never adopted or repaired.
            self.create_private(&journal)?;
            self.pin_journal(&journal)?;
            self.absent.swap_remove(i);
        }
        self.retire_leftovers(&journal)?;
        self.scan_journal(&journal)?;
        self.confirm()
    }

    /// The writer lock proves that the previous owner is gone. Its markers
    /// name operations with an unknown outcome. None of them is repeated,
    /// and an old marker must not keep the phone offline after a crash or
    /// a reboot, so they are moved aside as evidence. Messages stay in the
    /// spool. Their content-derived names suppress a repeated delivery.
    fn retire_leftovers(&self, journal: &Path) -> Result<()> {
        let list = |dir: &Path| -> Result<Vec<PathBuf>> {
            dir.read_dir()
                .map_err(|_| Fail::Policy)?
                .map(|e| e.map(|e| e.path()).map_err(|_| Fail::Policy))
                .collect()
        };
        let mut left: Vec<_> = list(journal)?
            .into_iter()
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.as_encoded_bytes().starts_with(b"pending."))
            })
            .collect();
        #[cfg(not(feature = "guest"))]
        {
            let receipts = self.root.join(RX_JOURNAL);
            if !missing(&receipts) {
                directory(&receipts, self.uid, true)?;
                left.extend(list(&receipts)?);
            }
            left.extend(
                ["confirming.v1", "archive-pending.v1"]
                    .map(|name| self.root.join(SPOOL).join(name))
                    .into_iter()
                    .filter(|p| !missing(p)),
            );
        }
        for path in left {
            self.retire(&path)?;
            crate::note("unfinished operation of an earlier run set aside");
        }
        Ok(())
    }

    /// Move one marker into the bounded evidence directory.
    pub(super) fn retire(&self, path: &Path) -> Result<()> {
        require(self.writer_lock.is_some())?;
        let dir = self.root.join(RETIRED);
        self.parents(&dir)?;
        if missing(&dir) {
            self.create_private(&dir)?;
        }
        directory(&dir, self.uid, true)?;
        let mut kept: Vec<_> = dir
            .read_dir()
            .map_err(|_| Fail::Policy)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        kept.sort();
        for old in kept
            .iter()
            .take((kept.len() + 1).saturating_sub(RETIRED_MAX))
        {
            let _ = std::fs::remove_file(old).or_else(|_| std::fs::remove_dir(old));
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(Fail::Policy)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| Fail::Policy)?;
        let target = dir.join(format!("{:020}-{name}", now.as_nanos()));
        require(missing(&target))?;
        std::fs::rename(path, target).map_err(|_| Fail::Policy)
    }

    fn create_private(&self, path: &Path) -> Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        require(self.writer_lock.is_some())?;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .map_err(|_| Fail::Policy)?;
        let parent = path.parent().ok_or(Fail::Policy)?;
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
            .open(parent)
            .and_then(|f| f.sync_all())
            .map_err(|_| Fail::Policy)
    }

    #[cfg(not(feature = "guest"))]
    fn private_state(&self, name: &str) -> Result<std::fs::File> {
        require(self.writer_lock.is_some())?;
        let path = self.root.join(name);
        self.parents(&path)?;
        if missing(&path) {
            self.create_private(&path)?;
        }
        directory(&path, self.uid, true)?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|_| Fail::Policy)?;
        require(mark(&file.metadata().map_err(|_| Fail::Policy)?) == stamp(&path)?)?;
        Ok(file)
    }

    #[cfg(not(feature = "guest"))]
    pub fn inbox_files(&self) -> Result<(std::fs::File, std::fs::File)> {
        self.confirm()?;
        require(self.inbox_dirs.get().is_none())?;
        let journal = self.private_state(RX_JOURNAL)?;
        let spool = self.private_state(SPOOL)?;
        let pair = [&journal, &spool].map(|fd| {
            fd.metadata()
                .map(|m| (m.dev(), m.ino(), m.gid()))
                .map_err(|_| Fail::Policy)
        });
        let [rx, sms] = pair;
        self.inbox_dirs.set([rx?, sms?]).map_err(|_| Fail::Policy)?;
        self.confirm_inbox()?;
        self.confirm()?;
        Ok((spool, journal))
    }

    #[cfg(not(feature = "guest"))]
    fn confirm_inbox(&self) -> Result<[Stamp; 2]> {
        let dirs = self.inbox_dirs.get().ok_or(Fail::Policy)?;
        let current = |name: &str, identity| -> Result<Stamp> {
            let path = self.root.join(name);
            self.parents(&path)?;
            directory(&path, self.uid, true)?;
            let m = path.symlink_metadata().map_err(|_| Fail::Policy)?;
            require((m.dev(), m.ino(), m.gid()) == identity)?;
            Ok(mark(&m))
        };
        let observed = [current(RX_JOURNAL, dirs[0])?, current(SPOOL, dirs[1])?];
        for name in ["confirming.v1", "archive-pending.v1"] {
            require(missing(&self.root.join(SPOOL).join(name)))?;
        }
        Ok(observed)
    }

    /// Re-evaluate the exact local setting at each cut. The selection only
    /// allows a read. Neither the setting nor a previous GET proves a mode.
    #[cfg(not(feature = "guest"))]
    pub fn mode_preference(&self) -> Result<()> {
        require(self.mode_read)?;
        let path = self.root.join("var/lib/a22x-modem/network-mode");
        self.parents(&path)?;
        // No saved choice: every network is allowed (W08/W09), the same as 30.
        if missing(&path) {
            return Ok(());
        }
        require(matches!(
            bytes(&path, self.uid, None, 3)?.as_slice(),
            b"30" | b"30\n"
        ))
    }

    /// The networks the user allows, kept over restarts. This is the user's
    /// choice and not a reading from the modem, so it is never published as
    /// a confirmed mode. D18 used the same value for the profile policy.
    #[cfg(not(feature = "guest"))]
    pub fn saved_modes(&self) -> Option<u32> {
        let path = self.root.join("var/lib/a22x-modem/network-mode");
        self.parents(&path).ok()?;
        // No saved choice: 2G, 3G, 4G and 5G allowed, as a new phone does.
        if missing(&path) {
            return Some(30);
        }
        let raw = bytes(&path, self.uid, None, 3).ok()?;
        let text = std::str::from_utf8(&raw).ok()?;
        text.strip_suffix('\n')
            .unwrap_or(text)
            .parse()
            .ok()
            .filter(|modes| matches!(modes, 2..=30))
    }

    /// The D18 read-only owner and the Rust owner share the same spent key.
    /// Never remove it, including on interruption and late replies.
    #[cfg(not(feature = "guest"))]
    pub fn claim_mode_read(&self, run_ns: u64, switches: u64) -> Result<()> {
        self.mode_preference()?;
        self.claim_boot(&format!("a22x-mode-{run_ns}-{switches}-read"))
    }

    /// One change of the pair per modem run and lane switch, also across MM
    /// restarts. D18 used the same name.
    #[cfg(not(feature = "guest"))]
    pub fn claim_mode_apply(&self, run_ns: u64, switches: u64) -> Result<()> {
        self.mode_preference()?;
        self.claim_boot(&format!("a22x-mode-{run_ns}-{switches}"))
    }

    // Both names survive an MM restart. A second READY indication for the
    // same card does not renew the read sequence. The radio claim is shared
    // with D18 and deliberately survives even a card replacement.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn claim_secondary(&self, run_ns: u64, epoch: Option<u64>) -> Result<()> {
        require(self.paired && self.writer_lock.is_some() && !matches!(run_ns, 0 | u64::MAX))?;
        self.confirm()?;
        require(missing(&self.root.join("run/a22x-radio-off")))?;
        let name = match epoch {
            None => format!("a22x-secondary-normal-{run_ns}"),
            Some(0 | u64::MAX) => return Err(Fail::Policy),
            Some(e) => format!("a22x-secondary-reads-{run_ns}-{e}"),
        };
        self.claim_boot(&name)
    }

    #[cfg(not(feature = "guest"))]
    fn claim_boot(&self, name: &str) -> Result<()> {
        let dir = self.root.join("run");
        directory(&dir, self.uid, false)?;
        let path = dir.join(name);
        let fd = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .map_err(|_| Fail::Policy)?;
        let m = fd.metadata().map_err(|_| Fail::Policy)?;
        require(
            m.is_file()
                && m.uid() == self.uid
                && m.nlink() == 1
                && m.mode() & 0o7777 == 0o600
                && m.len() == 0
                && mark(&m) == stamp(&path)?,
        )?;
        fd.sync_all().map_err(|_| Fail::Policy)?;
        std::fs::File::open(dir)
            .and_then(|d| d.sync_all())
            .map_err(|_| Fail::Policy)
    }

    /// Definition and activation are independently spent even across an
    /// MM restart. A new READY report for the same card cannot revive either.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn claim_pdn(&self, intent: a22x_ims_runtime::iface::Intent) -> Result<()> {
        use a22x_ims_runtime::iface::Action;
        let g = intent.generation;
        require(
            self.paired
                && self.writer_lock.is_some()
                && intent.binding.slot == a22x_telephony::subscription::Slot::Two
                && [
                    g.run_ns,
                    g.epoch,
                    g.card_event,
                    intent.binding.generation,
                    intent.serial,
                ]
                .into_iter()
                .all(|v| v != 0 && v != u64::MAX),
        )?;
        let stage = match intent.action {
            Action::Define => "define",
            Action::Activate => "activate",
            Action::Configure => return Err(Fail::Policy),
        };
        self.confirm()?;
        require(missing(&self.root.join("run/a22x-radio-off")))?;
        self.claim_boot(&format!("a22x-ims2-{}-{}-{stage}", g.run_ns, g.epoch))
    }

    pub(super) fn confirm_no_descriptor(&mut self) -> Result<()> {
        for dir in super::paired::ACTIVATION_DIRS {
            let path = self
                .root
                .join(dir)
                .join("org.freedesktop.ModemManager1.service");
            require(missing(&path))?;
            self.absent.push(path);
        }
        Ok(())
    }
    pub fn no_pending_effects(&self) -> Result<()> {
        // A clean retirement must satisfy the same journal rules as the
        // next start. A top-level check alone misses a receipt in inbox.v1
        // and a producer or archive still awaiting confirmation.
        require(self.writer_lock.is_some())?;
        self.confirm()?;
        let journal = self.root.join(JOURNAL);
        let initial = stamp(&journal)?;
        #[cfg(not(feature = "guest"))]
        let inbox = self.confirm_inbox()?;
        self.scan_journal(&journal)?;
        #[cfg(not(feature = "guest"))]
        require(self.confirm_inbox()? == inbox)?;
        require(stamp(&journal)? == initial)?;
        self.confirm()
    }
    pub fn confirm(&self) -> Result<()> {
        self.confirm_inputs()?;
        let journal = self.root.join(JOURNAL);
        if self.writer_lock.is_none() && self.absent.contains(&journal) {
            return Ok(());
        }
        directory(&journal, self.uid, true)
    }
    fn confirm_inputs(&self) -> Result<()> {
        for (path, expected) in &self.tracked {
            require(stamp(path)? == *expected)?
        }
        // The data choice is replaced atomically. Its parent ctime may
        // change, but its identity and ownership must not.
        for (path, dev, ino, mode, gid) in &self.mutable_dirs {
            self.parents(path)?;
            let md = path.symlink_metadata().map_err(|_| Fail::Policy)?;
            require(
                md.is_dir()
                    && md.uid() == self.uid
                    && md.gid() == *gid
                    && md.mode() == *mode
                    && md.dev() == *dev
                    && md.ino() == *ino,
            )?;
        }
        for path in &self.absent {
            require(missing(path))?
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if let Some(interface) = &self.interface {
            interface.confirm(self)?;
        }
        Ok(())
    }
    #[cfg(not(feature = "guest"))]
    fn program(&self, name: &str, selected: bool) -> Result<std::fs::File> {
        use std::os::unix::fs::FileExt;
        let path = self.root.join(name);
        self.parents(&path)?;
        let before = stamp(&path)?;
        if selected {
            require(self.tracked.iter().any(|(p, s)| p == &path && *s == before))?;
        }
        let fd = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|_| Fail::Policy)?;
        let md = fd.metadata().map_err(|_| Fail::Policy)?;
        require(
            md.is_file()
                && md.uid() == self.uid
                && md.nlink() == 1
                && md.mode() & 0o7777 == 0o755
                && mark(&md) == before
                && stamp(&path)? == before,
        )?;
        let mut header = [0u8; 64];
        fd.read_exact_at(&mut header, 0).map_err(|_| Fail::Policy)?;
        require(
            header.starts_with(b"\x7fELF\x02\x01\x01")
                && matches!(&header[16..18], [2, 0] | [3, 0]),
        )?;
        #[cfg(feature = "service")]
        require(header[18..20] == [183, 0])?;
        #[cfg(not(feature = "service"))]
        require(header[18..20] == [62, 0])?; // Native x86_64 stand-ins on private buses only.
        Ok(fd)
    }

    /// The speech and HFP executables come from the already authenticated
    /// inventory. The wake inhibitor is the distribution executable.
    #[cfg(not(feature = "guest"))]
    pub fn audio(&self) -> Result<a22x_audio_io::AudioIo> {
        use std::os::unix::fs::FileTypeExt;
        let voice = self.program("run/a22x-selected/lib/a22x-modem/a22x-voice", true)?;
        self.program("run/a22x-selected/libexec/a22x-hfp/a22x-hfp-bridge", true)?;
        self.program("run/a22x-selected/libexec/a22x-hfp/hfp-select", true)?;
        let inhibit = self.program("usr/bin/systemd-inhibit", false)?;
        for name in [a22x_audio_io::CONTROL, a22x_audio_io::TONE] {
            require(missing(&self.root.join("run").join(name)))?;
        }
        let root = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(self.root.join("run"))
            .map_err(|_| Fail::Policy)?;
        require(
            mark(&root.metadata().map_err(|_| Fail::Policy)?) == stamp(&self.root.join("run"))?,
        )?;
        let sink = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open("/dev/null")
            .map_err(|_| Fail::Policy)?;
        let md = sink.metadata().map_err(|_| Fail::Policy)?;
        require(md.file_type().is_char_device() && md.rdev() == libc::makedev(1, 3))?;
        self.confirm()?;
        a22x_audio_io::AudioIo::open_selected(a22x_audio_io::Config {
            root,
            uid: self.uid,
            voice,
            inhibit,
            sink,
        })
        .map_err(|_| Fail::Policy)
    }

    pub fn client(&self, user: u32) -> Result<()> {
        if user == self.uid {
            return Ok(());
        }
        let passwd = read(&self.root.join("etc/passwd"), self.uid, false, 1 << 20)?;
        let groups = read(&self.root.join("etc/group"), self.uid, false, 1 << 20)?;
        let mut identities = passwd
            .lines()
            .map(|r| r.split(':').collect::<Vec<_>>())
            .filter(|f| f.get(2).is_some_and(|u| *u == user.to_string()));
        let fields = identities.next().ok_or(Fail::Policy)?;
        require(
            fields.len() == 7
                && identities.next().is_none()
                && !fields[0].is_empty()
                && !fields[0].contains(','),
        )?;
        let (name, gid) = (fields[0], fields[3]);
        require(
            passwd
                .lines()
                .filter(|l| l.split(':').next() == Some(name))
                .count()
                == 1,
        )?;
        require(gid.parse::<u32>().is_ok_and(|n| n.to_string() == gid))?;
        let mut allowed = false;
        let mut known = BTreeSet::new();
        for line in groups.lines() {
            let g: Vec<_> = line.split(':').collect();
            require(g.len() == 4 && known.insert(g[0]))?;
            if matches!(g[0], "a22x-phone" | "wheel" | "sudo")
                && (g[2] == gid || g[3].split(',').any(|v| v == name))
            {
                allowed = true;
            }
        }
        require(allowed)
    }
}
