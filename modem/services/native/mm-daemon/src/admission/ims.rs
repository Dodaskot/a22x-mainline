//! Read both BOOT-pinned IMS programs from their original file descriptors.
//! The caller owns any later process admission. Nothing here executes a file.
use super::{bytes, digest, mark, require, stamp, Fail, Profile, Result, Stamp, WRITER_LOCK};
use a22x_ims_runtime::{Config, Slot};
use std::fs::{File, Metadata, OpenOptions};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::Path;

#[path = "ims_preferences.rs"]
mod preferences;
#[cfg(test)]
pub(crate) use preferences::bench_profile;
pub(crate) use preferences::Preferences;

const PROOF: &str = "run/a22x/native-r.ims";
const WORKER: &str = "run/a22x/libexec/a22x-ims";
const NET: &str = "run/a22x/libexec/a22x-ims-net";
const STATE: &str = "var/lib/a22x-mm-native-ims.v1";
const PROOF_LEN: u64 = 3 + 64 + 1 + 64 + 1;

// Profile::load receives uid 0 from the service admission path. Use the same
// identity for the owner and group of every component, including the locks.
fn regular(md: &Metadata, uid: u32, mode: u32) -> Result<()> {
    require(
        md.is_file()
            && md.uid() == uid
            && md.gid() == uid
            && md.nlink() == 1
            && md.mode() & 0o7777 == mode,
    )
}

fn metadata(file: &File) -> Result<Metadata> {
    file.metadata().map_err(|_| Fail::Policy)
}

/// The same limit as in the supervisor which starts these two.
const MAX_WORKER: u64 = 4 << 20;

struct Program {
    file: File,
    original: Stamp,
    hash: String,
}

impl Program {
    fn open(profile: &Profile, name: &str) -> Result<Self> {
        let path = profile.root.join(name);
        profile.parents(&path)?;
        let md = path.symlink_metadata().map_err(|_| Fail::Policy)?;
        regular(&md, profile.uid, 0o755)?;
        require((64..=MAX_WORKER).contains(&md.len()))?;
        let original = mark(&md);
        // program validates the service's AArch64 ELF header and opens
        // without following symlinks. Read by offset and return this same FD.
        let file = profile.program(name, false)?;
        require(mark(&metadata(&file)?) == original)?;
        let mut data = vec![0; md.len() as usize];
        file.read_exact_at(&mut data, 0).map_err(|_| Fail::Policy)?;
        let hash = digest(&data);
        require(mark(&metadata(&file)?) == original)?;
        Ok(Self {
            file,
            original,
            hash,
        })
    }

    fn confirm(&self, profile: &Profile, name: &str) -> Result<()> {
        let path = profile.root.join(name);
        profile.parents(&path)?;
        let md = metadata(&self.file)?;
        regular(&md, profile.uid, 0o755)?;
        require(mark(&md) == self.original && stamp(&path)? == self.original)
    }
}

struct Pair {
    worker: Program,
    net: Program,
    proof: Stamp,
}

impl Pair {
    fn open(profile: &Profile) -> Result<Self> {
        let path = profile.root.join(PROOF);
        profile.parents(&path)?;
        let md = path.symlink_metadata().map_err(|_| Fail::Policy)?;
        regular(&md, profile.uid, 0o644)?;
        require(md.len() == PROOF_LEN)?;
        let proof = mark(&md);
        let line = bytes(&path, profile.uid, Some(0o644), PROOF_LEN)?;
        require(stamp(&path)? == proof)?;
        let worker = Program::open(profile, WORKER)?;
        let net = Program::open(profile, NET)?;
        // Compare the entire canonical line. This also fixes the order of
        // the two lower-case digests, the single spaces and the final LF.
        require(line == format!("R1 {} {}\n", worker.hash, net.hash).as_bytes())?;
        let pair = Self { worker, net, proof };
        pair.confirm(profile)?;
        Ok(pair)
    }

    fn confirm(&self, profile: &Profile) -> Result<()> {
        self.worker.confirm(profile, WORKER)?;
        self.net.confirm(profile, NET)?;
        require(stamp(&profile.root.join(PROOF))? == self.proof)
    }
}

fn valid_ttl(raw: &[u8]) -> bool {
    raw.strip_prefix(b"ttl ")
        .and_then(|v| v.strip_suffix(b"\n"))
        .is_some_and(|n| {
            (1..=10).contains(&n.len()) && n[0] != b'0' && n.iter().all(u8::is_ascii_digit)
        })
}

fn entry(path: &Path) -> Result<(Slot, bool)> {
    match path.file_name().and_then(|s| s.to_str()) {
        Some(".a22x-ims-1.lock") => Ok((Slot::One, true)),
        Some(".a22x-ims-2.lock") => Ok((Slot::Two, true)),
        Some("volte-registered") => Ok((Slot::One, false)),
        Some("volte-registered2") => Ok((Slot::Two, false)),
        // Includes interrupted temporary writes. No attempt is cleaned up.
        _ => Err(Fail::Reconcile),
    }
}

impl Profile {
    fn ims_authority(&self) -> Result<()> {
        require(self.paired && self.uid == 0)?;
        self.confirm()?;
        let lock = self.writer_lock.as_ref().ok_or(Fail::Policy)?;
        let md = metadata(lock)?;
        regular(&md, self.uid, 0o600)?;
        let path = self.root.join(WRITER_LOCK);
        self.parents(&path)?;
        require(md.len() == 0 && mark(&md) == stamp(&path)?)
    }

    fn ims_files(&self, slot: Slot) -> Result<(Pair, File)> {
        self.ims_authority()?;
        let pair = Pair::open(self)?;
        let dir = self.private_state(STATE)?;
        let root = self.root.join(STATE);
        let md = metadata(&dir)?;
        require(
            md.is_dir()
                && md.uid() == self.uid
                && md.gid() == self.uid
                && md.mode() & 0o7777 == 0o700
                && stamp(&root)? == mark(&md),
        )?;

        let mut target_lock = None;
        let mut seen = Vec::with_capacity(4);
        for item in root.read_dir().map_err(|_| Fail::Policy)? {
            let path = item.map_err(|_| Fail::Policy)?.path();
            let (line, lock) = entry(&path)?;
            let info = path.symlink_metadata().map_err(|_| Fail::Policy)?;
            regular(&info, self.uid, 0o600)?;
            require(info.dev() == md.dev() && seen.len() < 4)?;
            if lock {
                require(info.len() == 0)?;
                if line == slot {
                    // A running owner may have no registration marker yet.
                    // Never create a lock, truncate it or wait for release.
                    let fd = OpenOptions::new()
                        .read(true)
                        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC)
                        .open(&path)
                        .map_err(|_| Fail::Policy)?;
                    require(mark(&metadata(&fd)?) == mark(&info))?;
                    fd.try_lock().map_err(|_| Fail::Conflict)?;
                    target_lock = Some(fd);
                }
            } else {
                // The trace of an earlier owner, which may have ended without
                // a farewell. It proves no registration and blocks nobody:
                // the lock above shows that its owner is gone, and the next
                // worker takes the same trace over as its prior bound.
                let trace = bytes(&path, self.uid, Some(0o600), 15)?;
                if trace != b"unknown\n" && !valid_ttl(&trace) {
                    return Err(Fail::Reconcile);
                }
            }
            seen.push((path, mark(&info)));
        }

        self.ims_authority()?;
        pair.confirm(self)?;
        self.parents(&root)?;
        for (path, original) in seen {
            require(stamp(&path)? == original)?;
        }
        require(stamp(&root)? == mark(&md) && mark(&metadata(&dir)?) == mark(&md))?;
        // Directory::claim is still mandatory when a worker starts.
        drop(target_lock);
        Ok((pair, dir))
    }

    /// Validate the complete pair before the separate per-slot launch decision.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn ims_worker_for(&self, slot: Slot, wake: bool) -> Result<Config> {
        let (pair, marker_dir) = self.ims_files(slot)?;
        let mut hash = [0; 32];
        for (n, byte) in hash.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&pair.worker.hash[2 * n..2 * n + 2], 16)
                .map_err(|_| Fail::Policy)?;
        }
        Ok(Config {
            worker: pair.worker.file,
            digest: hash,
            marker_dir,
            wake,
        })
    }

    /// Subject network preparation to exactly the same per-slot admission.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn ims_net_for(&self, slot: Slot) -> Result<File> {
        let (pair, _) = self.ims_files(slot)?;
        Ok(pair.net.file)
    }
}

#[cfg(test)]
#[path = "ims_tests.rs"]
mod tests;
