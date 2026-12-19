// SPDX-License-Identifier: GPL-2.0-or-later
use crate::{drop_in, expected_dropins, CONDITIONAL, DIRECTORY};
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

/// Correct output for every allowed unit fits in a single small pipe buffer.
pub const MAX_SHOW: usize = 4096;

pub struct Show<'a> {
    pub program: &'static str,
    pub args: [&'a str; 6],
}

pub struct Reply {
    pub success: bool,
    pub stdout: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LayoutError {
    Arguments,
    UnknownUnit,
    Manager,
    Refused,
}

/// Query exactly once. Validate all three independent keys, not their order.
/// Shell command substitution in the original condition removed trailing LFs
/// only. All other bytes, including spaces in DropInPaths, remain significant.
pub fn check_layout(
    name: &str,
    run: impl FnOnce(Show<'_>) -> io::Result<Reply>,
) -> Result<(), LayoutError> {
    check_layout_in(name, run, Path::new("/"), 0)
}

/// The same with type-wide drop-ins read under `root`, owned by `owner`
/// (the system: "/" and root). Only after the reply passed every other
/// check, and only paths drop_in::split returned.
pub fn check_layout_in(
    name: &str,
    run: impl FnOnce(Show<'_>) -> io::Result<Reply>,
    root: &Path,
    owner: u32,
) -> Result<(), LayoutError> {
    if !CONDITIONAL.contains(&name) {
        return Err(LayoutError::UnknownUnit);
    }
    let reply = run(Show {
        program: "/usr/bin/systemctl",
        args: [
            "show",
            "--no-pager",
            "-pLoadState",
            "-pFragmentPath",
            "-pDropInPaths",
            name,
        ],
    })
    .map_err(|_| LayoutError::Manager)?;
    if !reply.success {
        return Err(LayoutError::Manager);
    }
    if reply.stdout.len() > MAX_SHOW {
        return Err(LayoutError::Refused);
    }
    let text = std::str::from_utf8(&reply.stdout).map_err(|_| LayoutError::Refused)?;
    let fragment = format!("FragmentPath=/{DIRECTORY}{name}");
    let expected = ["LoadState=loaded", &fragment];
    let own = expected_dropins(name);
    let ours: Vec<&str> = own.split(' ').filter(|p| !p.is_empty()).collect();
    let mut shared = Vec::new();
    let mut seen = [false; 3];
    for line in text.trim_end_matches('\n').split('\n') {
        let i = match line.strip_prefix("DropInPaths=") {
            Some(paths) => {
                shared = drop_in::split_joined(paths, &ours).ok_or(LayoutError::Refused)?;
                2
            }
            None => expected
                .iter()
                .position(|&s| s == line)
                .ok_or(LayoutError::Refused)?,
        };
        if seen[i] {
            return Err(LayoutError::Refused);
        }
        seen[i] = true;
    }
    if !seen.into_iter().all(|v| v) {
        return Err(LayoutError::Refused);
    }
    if !shared.iter().all(|path| shared_file(root, owner, path)) {
        return Err(LayoutError::Refused);
    }
    Ok(())
}

/// A type-wide drop-in as drop_in requires it: every directory from the
/// root down is the owner's and not writable by group or other, the file
/// is opened without following a link and is a regular file of the owner
/// with one link and no group or other write bit; at most MAX_BYTES are
/// read, and the text sets only the reviewed keys.
fn shared_file(root: &Path, owner: u32, path: &str) -> bool {
    let Some(relative) = path.strip_prefix('/') else {
        return false;
    };
    if !drop_in::shared_service(path) {
        return false;
    }
    let trusted = |dir: &Path| {
        dir.symlink_metadata()
            .is_ok_and(|m| m.is_dir() && m.uid() == owner && m.mode() & 0o022 == 0)
    };
    let mut dir = root.to_path_buf();
    if !trusted(&dir) {
        return false;
    }
    let mut parts = relative.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            break;
        }
        dir.push(part);
        if !trusted(&dir) {
            return false;
        }
    }
    let Ok(file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC)
        .open(root.join(relative))
    else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.uid() != owner
        || meta.mode() & 0o022 != 0
        || meta.len() > drop_in::MAX_BYTES
    {
        return false;
    }
    let mut data = Vec::new();
    (&file)
        .take(drop_in::MAX_BYTES + 1)
        .read_to_end(&mut data)
        .is_ok_and(|n| n as u64 == meta.len())
        && drop_in::inert_settings(&data)
}

/// Accept exactly one unit name after argv[0]. Invalid arguments never start
/// systemctl. All failures map to ExecCondition exit status 1 in the binary.
pub fn exec_condition(
    args: impl IntoIterator<Item = OsString>,
    run: impl FnOnce(Show<'_>) -> io::Result<Reply>,
) -> Result<(), LayoutError> {
    let mut args = args.into_iter();
    let unit = args.next().ok_or(LayoutError::Arguments)?;
    if args.next().is_some() {
        return Err(LayoutError::Arguments);
    }
    check_layout(unit.to_str().ok_or(LayoutError::Arguments)?, run)
}
