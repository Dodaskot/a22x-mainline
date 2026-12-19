//! Sole production profile for the R1 owner. Rebuild the receipt from the
//! independent BOOT pins, never from mutable preferences for the next boot.
use super::{authority, missing, stamp, Fail, Result, Selection, Stamp, SELECTED};
use std::fs::{File, Metadata};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[path = "native_r/manager.rs"]
mod manager;
#[allow(dead_code)]
#[path = "../../../../release-pins/src/pins.rs"]
mod pins;
#[path = "native_r/receipt.rs"]
mod receipt;
// This optional target already requires Rust 1.89 for File::try_lock.
#[allow(clippy::incompatible_msrv)]
#[path = "../../../mm-daemon/src/sha.rs"]
mod sha;
#[cfg(test)]
#[path = "native_r/tests.rs"]
mod tests;

use pins::{Record, Source};
use sha::digest;

const MM: &str = "/run/a22x-selected/libexec/a22x-mm/a22x-modemd";
const OWNER: &str = "/run/a22x-selected/libexec/a22x-ofono/a22x-ofono-owner";
const RETIRE_ARGS: &[u8] =
    b"--retire\0--bus-socket\0/run/dbus/system_bus_socket\0--acknowledge-quiescent\0";
const MM_UNIT: &str = "/run/systemd/system/a22x-modemd.service";
const OWNER_UNIT: &str = "/run/systemd/system/a22x-ofono.service";
const LOCK: &str = "/run/a22x-selector.lock";
const MAX_ELF: u64 = 4 << 20;
const MM_DROP: &str = "/run/systemd/system/a22x-modemd.service.d/00-a22x-boot-layout.conf";
const UNITS: [(&str, &str); 3] = [
    (
        MM_DROP,
        "821e14786ad410d7e1818dedfb8b244b837f84656fae29beabb14c12466ea055",
    ),
    (
        MM_UNIT,
        "c856d605b3065e2092df14bfe721938163734453259738f6abfeb47845e5fe9f",
    ),
    (
        OWNER_UNIT,
        "527a163f4c22279ab91b3eecc85ea98f94907e52ed0ab3d0d5bbc094fc1177a3",
    ),
];
const POLICIES: [(&str, &str); 2] = [
    (
        "a22x-modemd.conf",
        "55584a2cb107c689d16b88a53c337d725855c4243c2f437ad4df127f11a95a49",
    ),
    (
        "a22x-ofono.conf",
        "1d3becb1d9ee4c51b336e6b2fb0fe7131c99a6fb87f1b7aae97291b08ccc2bd1",
    ),
];

fn require(condition: bool) -> Result<()> {
    condition.then_some(()).ok_or(Fail::Policy)
}

fn identity(m: &Metadata) -> (u64, u64) {
    (m.dev(), m.ino())
}

fn directory(path: &Path) -> Result<Metadata> {
    let m = path.symlink_metadata().map_err(|_| Fail::Policy)?;
    require(m.is_dir() && m.uid() == 0 && m.gid() == 0 && m.mode() & 0o7022 == 0)?;
    Ok(m)
}

fn file_stamp(m: &Metadata) -> Stamp {
    Stamp(m.dev(), m.ino(), m.ctime(), m.ctime_nsec())
}

struct Inputs {
    root: PathBuf,
    directories: Vec<(PathBuf, (u64, u64))>,
    files: Vec<(PathBuf, Stamp)>,
    absent: Vec<PathBuf>,
}

impl Inputs {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            directories: vec![],
            files: vec![],
            absent: vec![],
        }
    }

    fn path(&self, absolute: &str) -> PathBuf {
        // Only constants and the literal relative names below reach this API.
        self.root.join(&absolute[1..])
    }

    fn regular(&mut self, absolute: &str, mode: u32, max: u64) -> Result<(PathBuf, Metadata)> {
        let path = self.path(absolute);
        let mut parent = self.root.clone();
        let relative = &absolute[1..];
        let parts = Path::new(relative).parent().ok_or(Fail::Policy)?;
        for part in parts {
            parent.push(part);
            if !self.directories.iter().any(|(p, _)| p == &parent) {
                let meta = directory(&parent)?;
                if parent.starts_with(self.root.join(SELECTED)) {
                    require(meta.mode() & 0o7777 == 0o755)?;
                    self.files.push((parent.clone(), file_stamp(&meta)));
                }
                self.directories.push((parent.clone(), identity(&meta)));
            }
        }
        let m = path.symlink_metadata().map_err(|_| Fail::Policy)?;
        require(
            m.is_file()
                && m.uid() == 0
                && m.gid() == 0
                && m.nlink() == 1
                && m.mode() & 0o7777 == mode
                && m.len() > 0
                && m.len() <= max,
        )?;
        self.files.push((path.clone(), file_stamp(&m)));
        Ok((path, m))
    }

    fn read(&mut self, absolute: &str, mode: u32, max: u64) -> Result<Vec<u8>> {
        let (path, m) = self.regular(absolute, mode, max)?;
        let file = File::open(&path).map_err(|_| Fail::Policy)?;
        let opened = file.metadata().map_err(|_| Fail::Policy)?;
        require(file_stamp(&opened) == file_stamp(&m))?;
        let mut bytes = Vec::with_capacity(m.len() as usize);
        (&file)
            .take(max + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Fail::Policy)?;
        require(
            bytes.len() as u64 == m.len()
                && file_stamp(&file.metadata().map_err(|_| Fail::Policy)?) == file_stamp(&m)
                && stamp(&path)? == file_stamp(&m),
        )?;
        Ok(bytes)
    }

    fn immutable(&mut self, path: &str, hash: &str) -> Result<()> {
        require(digest(&self.read(path, 0o644, 8192)?) == hash)
    }

    fn executable(&mut self, path: &str, hash: &str) -> Result<usize> {
        let data = self.read(path, 0o755, MAX_ELF)?;
        require(
            data.len() >= 64
                && data.starts_with(b"\x7fELF\x02\x01\x01")
                // EXEC or DYN: a statically linked musl program is EXEC (W10).
                && matches!(data[16..18], [2, 0] | [3, 0])
                && data[18..20] == [183, 0]
                && digest(&data) == hash,
        )?;
        Ok(data.len())
    }

    fn policies(&mut self, units: &[(&str, &str)], policies: &[(&str, &str)]) -> Result<()> {
        for &(name, digest) in units {
            self.immutable(name, digest)?;
        }
        for &(name, digest) in policies {
            self.immutable(&format!("/run/a22x/share/dbus-1/system.d/{name}"), digest)?;
            let mut installed = 0;
            for base in ["/etc/dbus-1/system.d", "/usr/share/dbus-1/system.d"] {
                let absolute = format!("{base}/{name}");
                let path = self.path(&absolute);
                if missing(&path) {
                    self.absent.push(path);
                } else {
                    self.immutable(&absolute, digest)?;
                    installed += 1;
                }
            }
            require(installed == 1)?;
        }
        Ok(())
    }

    fn current(&self) -> Result<()> {
        for (dir, id) in &self.directories {
            require(identity(&directory(dir)?) == *id)?;
        }
        for (path, seal) in &self.files {
            require(stamp(path)? == *seal)?;
        }
        require(self.absent.iter().all(|p| missing(p)))
    }
}

struct Process {
    dir: PathBuf,
    id: (u64, u64),
    birth: u64,
    image: File,
    exe: Stamp,
    command: Vec<u8>,
    verification: Verification,
}

#[derive(PartialEq, Eq)]
enum Verification {
    Direct,
    SealedMm {
        record: Box<Selection>,
        receipt: String,
        expected: String,
    },
}

impl Process {
    fn open(input: &Inputs, pid: u32, program: &str, verification: Verification) -> Result<Self> {
        require(pid > 1 && pid != u32::MAX)?;
        require(program == MM || verification == Verification::Direct)?;
        let dir = input.root.join("proc").join(pid.to_string());
        let meta = dir.symlink_metadata().map_err(|_| Fail::Owner)?;
        require(meta.is_dir() && meta.uid() == 0)?;
        // Keep the exact, already hashed selected inode open until exit.
        let selected = input.path(program);
        let image = File::open(&selected).map_err(|_| Fail::Owner)?;
        let exe = file_stamp(&image.metadata().map_err(|_| Fail::Owner)?);
        require(
            input
                .files
                .iter()
                .any(|(path, id)| *path == selected && *id == exe),
        )?;
        let birth = Self::birth(&dir)?;
        let command = Self::cmdline(&dir)?;
        let rest = command
            .strip_prefix(program.as_bytes())
            .and_then(|b| b.strip_prefix(b"\0"))
            .ok_or(Fail::Owner)?;
        if program == MM {
            let raw = rest
                .strip_prefix(b"--service\0--run-ns\0")
                .and_then(|s| s.strip_suffix(b"\0"))
                .and_then(|s| std::str::from_utf8(s).ok())
                .ok_or(Fail::Owner)?;
            let n = raw.parse::<u64>().map_err(|_| Fail::Owner)?;
            require(n > 0 && n != u64::MAX && raw == n.to_string())?;
        } else {
            // --prepare is executed by the selected binary, too. Its exact
            // preflight arguments have already been parsed by service::run.
            require(
                program == OWNER
                    && (rest == b"--service\0--bus-socket\0/run/dbus/system_bus_socket\0"
                        || rest == RETIRE_ARGS
                        || rest.starts_with(b"--prepare\0")),
            )?;
        }
        let proof = Self {
            dir,
            id: identity(&meta),
            birth,
            image,
            exe,
            command,
            verification,
        };
        proof.current()?;
        Ok(proof)
    }

    fn cmdline(dir: &Path) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        File::open(dir.join("cmdline"))
            .and_then(|f| f.take(1025).read_to_end(&mut data))
            .map_err(|_| Fail::Owner)?;
        require(data.len() <= 1024 && data.last() == Some(&0))?;
        Ok(data)
    }

    fn birth(dir: &Path) -> Result<u64> {
        // Field 22 of proc stat. The command field itself can contain ')'
        // and spaces, so never count tokens across that field.
        let mut data = String::new();
        File::open(dir.join("stat"))
            .and_then(|f| f.take(4097).read_to_string(&mut data))
            .map_err(|_| Fail::Owner)?;
        require(data.len() <= 4096)?;
        data.rsplit_once(") ")
            .and_then(|(_, rest)| rest.split_ascii_whitespace().nth(19))
            .and_then(|n| n.parse::<u64>().ok())
            .filter(|value| *value != 0)
            .ok_or(Fail::Owner)
    }

    fn current(&self) -> Result<()> {
        let meta = self.dir.symlink_metadata().map_err(|_| Fail::Owner)?;
        require(
            meta.uid() == 0
                && identity(&meta) == self.id
                && Self::birth(&self.dir)? == self.birth
                && file_stamp(&self.image.metadata().map_err(|_| Fail::Owner)?) == self.exe
                && self.mapping(self.dir.join("exe").metadata())?
                && Self::cmdline(&self.dir)? == self.command
                && identity(&self.dir.symlink_metadata().map_err(|_| Fail::Owner)?) == self.id,
        )
    }

    fn mapping(&self, result: std::io::Result<Metadata>) -> Result<bool> {
        // The unprivileged unit is explicitly admitted only by the MM1
        // preparation below. Preflight and our own image always need the
        // direct mapping. An observable mismatch is terminal in either phase.
        match (&self.verification, result) {
            (Verification::Direct, Ok(meta)) => Ok(file_stamp(&meta) == self.exe),
            (
                Verification::SealedMm {
                    record,
                    receipt,
                    expected,
                },
                result,
            ) => {
                match result {
                    Ok(meta) => require(file_stamp(&meta) == self.exe)?,
                    Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => (),
                    Err(_) => return Err(Fail::Owner),
                }
                Ok(self.seal(receipt, record) == *expected)
            }
            _ => Err(Fail::Owner),
        }
    }

    fn seal(&self, receipt: &str, record: &Selection) -> String {
        let Stamp(dev, ino, secs, ns) = self.exe;
        // The canonical record includes bus ID, MM unique name and PID,
        // both generations, client, and the previous daemon proof. Root
        // ownership of the MM process, bus peer and image is mandatory.
        digest(
            format!(
                "MM1 {receipt} 0 {} {} {} {dev} {ino} {secs} {ns} {}\n{}",
                self.id.0,
                self.id.1,
                self.birth,
                digest(&self.command),
                record.encode()
            )
            .as_bytes(),
        )
    }
}

pub(super) struct Proof {
    inputs: Inputs,
    mm: Process,
    owner: Process,
    pub(super) receipt: String,
}

// MM maps absence, a locked SIM and unavailable evidence to the same
// missing binding. Its R1 guard only admits two complete live bindings.
// Never infer physical absence from a missing object or from path numbers.
fn pair_scope(receipt: &str, record: &Selection, lines: &authority::Lines) -> Result<String> {
    const IDLE: u32 = authority::VOICE_AVAILABLE
        | authority::SMS_AVAILABLE
        | authority::USSD_AVAILABLE
        | authority::RELEASE_AFTER_ANSWER;
    require(lines.len() == 2 && !record.generation.contains(&0))?;
    let mut scope = format!("R1-pair {receipt}\n");
    for (index, expected) in record.generation.iter().enumerate() {
        let slot = index as u32 + 1;
        // The common authority decoder checks unique SIMs, typed paths,
        // unique slots and positive generations before reaching this point.
        let (modem, (sim, _, generation, flags)) = lines
            .iter()
            .find(|(_, (_, s, _, _))| *s == slot)
            .ok_or(Fail::Stale)?;
        require(expected == generation && *flags == IDLE)?;
        scope.push_str(&format!("{slot} {generation} {modem} {sim}\n"));
    }
    Ok(digest(scope.as_bytes()))
}

type Preparation<'a> = (&'a Selection, &'a str, &'a str, &'a authority::Lines);

impl Proof {
    // The prepare unit execs this image at stop as well. Unlike the
    // capability-free owner there is no sealed /proc exception for it.
    pub(super) fn retiring(mm_pid: u32) -> Result<Self> {
        require(std::env::consts::ARCH == "aarch64")?;
        let proof = Self::open(
            Path::new("/"),
            mm_pid,
            std::process::id(),
            &UNITS,
            &POLICIES,
            None,
        )?;
        require(
            proof
                .owner
                .command
                .strip_prefix(OWNER.as_bytes())
                .and_then(|b| b.strip_prefix(b"\0"))
                == Some(RETIRE_ARGS),
        )?;
        Ok(proof)
    }

    pub(super) fn system(
        mm_pid: u32,
        args: &[String],
        prepared: Option<Preparation<'_>>,
    ) -> Result<Self> {
        require(std::env::consts::ARCH == "aarch64")?;
        require(
            args.first().map(String::as_str)
                == Some(if prepared.is_some() {
                    "--service"
                } else {
                    "--prepare"
                }),
        )?;
        let proof = Self::open(
            Path::new("/"),
            mm_pid,
            std::process::id(),
            &UNITS,
            &POLICIES,
            prepared,
        )?;
        require(proof.owner.command == format!("{OWNER}\0{}\0", args.join("\0")).as_bytes())?;
        Ok(proof)
    }

    fn open(
        root: &Path,
        mm_pid: u32,
        owner_pid: u32,
        units: &[(&str, &str)],
        policies: &[(&str, &str)],
        prepared: Option<Preparation<'_>>,
    ) -> Result<Self> {
        require(mm_pid != owner_pid)?;
        let mut inputs = Inputs::new(root);
        let receipt = receipt::verify(&mut inputs)?;
        inputs.policies(units, policies)?;
        let mm = Process::open(
            &inputs,
            mm_pid,
            MM,
            if let Some((record, hash, seal, lines)) = prepared {
                if record.pid != mm_pid || hash != receipt {
                    return Err(Fail::Reconcile);
                }
                Verification::SealedMm {
                    record: Box::new(record.clone()),
                    receipt: pair_scope(&receipt, record, lines)?,
                    expected: seal.to_owned(),
                }
            } else {
                Verification::Direct
            },
        )?;
        let owner = Process::open(&inputs, owner_pid, OWNER, Verification::Direct)?;
        let proof = Self {
            inputs,
            mm,
            owner,
            receipt,
        };
        proof.current()?;
        Ok(proof)
    }

    pub(super) fn prepare(&self, record: &Selection, lines: &authority::Lines) -> Result<String> {
        require(self.mm.verification == Verification::Direct)?;
        let scope = pair_scope(&self.receipt, record, lines)?;
        self.current()?;
        Ok(record.preparation(&self.receipt, &self.mm.seal(&scope, record)))
    }

    pub(super) fn confirm_pair(&self, lines: &authority::Lines) -> Result<()> {
        let Verification::SealedMm {
            record, receipt, ..
        } = &self.mm.verification
        else {
            return Err(Fail::Policy);
        };
        require(pair_scope(&self.receipt, record, lines)? == *receipt)
    }

    pub(super) fn current(&self) -> Result<()> {
        self.inputs.current()?;
        self.mm.current()?;
        self.owner.current()
    }
}
