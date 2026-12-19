// SPDX-License-Identifier: GPL-2.0-or-later
//! Retain the writer lock across exec, under one systemd control group.
//! No message contents or private profile records are read.
use crate::{Dir, Fields, LOCK, RECEIPT, Result, SELECTED, digest, image, require};
use std::fs::File;
use std::io::{Seek, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

const WRITER_LOCK: &str = "a22x-sms-writer.lock";
const MARKER: &str = "mm.inbox.native";
const SCRIPT: &str = "lib/a22x-modem/sms_store.sh";
const RUNTIME: &str = "/run/a22x-selected";

fn legacy_bytes(run: &Dir) -> Result<Vec<u8>> {
    let selected = run.child(SELECTED)?;
    selected
        .absent(MARKER)
        .map_err(|_| "native-writer-selected")?;
    let raw = selected.read(RECEIPT, 2048, Some(0o644))?;
    require(
        run.read(LOCK, 64, Some(0o600))? == digest(&raw)?.as_bytes(),
        "selection-receipt",
    )?;
    let fields = Fields::read(&raw)?;
    require(
        !fields.has("mm_inbox_native")
            && fields.text("state")? == "selected"
            && fields.text("root")? == RUNTIME
            && matches!(
                fields.text("schema")?,
                "a22x-selection-v1" | "a22x-selection-v2"
            ),
        "invalid-writer-selection",
    )?;
    // The dependency already verified the full snapshot. Recheck the public
    // manifest against the pinned receipt, then execute only its verified bytes.
    let provider = image(&selected, fields.text("manifest_sha256")?, true)?;
    provider
        .files
        .into_iter()
        .find(|f| f.name == SCRIPT && f.mode == 0o755)
        .map(|f| f.data)
        .ok_or("missing-writer")
}

fn script(raw: &[u8]) -> Result<File> {
    // SAFETY: immutable NUL-terminated constant. memfd_create returns a fresh
    // owned descriptor on success; no existing file can be replaced.
    let fd = unsafe {
        libc::memfd_create(
            c"a22x-legacy-store".as_ptr(),
            libc::MFD_ALLOW_SEALING | libc::MFD_CLOEXEC,
        )
    };
    require(fd >= 0, "writer-memfd")?;
    // SAFETY: fd is exclusively owned by this invocation and transferred once.
    let mut file = unsafe { File::from_raw_fd(fd) };
    require(fd >= 3, "writer-memfd")?;
    file.write_all(raw).map_err(|_| "writer-stage")?;
    file.rewind().map_err(|_| "writer-stage")?;
    let seals = libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
    // SAFETY: fd remains owned by file and both calls use scalar arguments.
    require(
        unsafe { libc::fchmod(fd, 0o400) == 0 && libc::fcntl(fd, libc::F_ADD_SEALS, seals) == 0 },
        "writer-seal",
    )?;
    Ok(file)
}

fn inherit(file: &File) -> Result<()> {
    // SAFETY: the service retains both descriptors across exec. PID 1 also
    // stops the shell's descendants before admitting the next generation.
    let fd = file.as_raw_fd();
    require(
        fd >= 3 && unsafe { libc::fcntl(fd, libc::F_SETFD, 0) } == 0,
        "writer-inherit",
    )
}

/// Sole production entry. No root path, program or synthetic flags supplied
/// by callers. Unit ordering and KillMode=control-group are part of the ABI.
pub fn start() -> Result<()> {
    // SAFETY: credential and parent queries have no pointer arguments.
    require(
        unsafe { libc::getuid() == 0 && libc::geteuid() == 0 && libc::getppid() == 1 }
            && std::env::var("A22X_RUNTIME").as_deref() == Ok(RUNTIME),
        "writer-context",
    )?;
    let run = Dir::open(Path::new("/run"), 0)?;
    let lock = run.lock(WRITER_LOCK)?;
    require(
        lock.metadata().map_err(|_| "writer-lock")?.len() == 0,
        "writer-lock",
    )?;
    let file = script(&legacy_bytes(&run)?)?;
    inherit(&lock)?;
    inherit(&file)?;
    let _error = Command::new("/bin/sh")
        .arg(format!("/proc/self/fd/{}", file.as_raw_fd()))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("A22X_RUNTIME", RUNTIME)
        .exec();
    Err("writer-exec")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    #[test]
    fn only_the_checked_script_bytes_can_be_read() {
        let contents = b"synthetic inert test bytes";
        let mut file = script(contents).unwrap();
        let meta = file.metadata().unwrap();
        assert_eq!(meta.mode() & 0o7777, 0o400);
        assert_eq!(meta.nlink(), 0);
        assert!(file.write_all(b"changed").is_err());
        assert!(file.set_len(0).is_err());
        let mut result = Vec::new();
        file.read_to_end(&mut result).unwrap();
        assert_eq!(result, contents);
    }
}
