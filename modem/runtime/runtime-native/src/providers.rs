// SPDX-License-Identifier: GPL-2.0-or-later
//! Exclude coexisting MM/oFono owners before either start. No global
//! arguments or process metadata are logged or kept after the check.
use super::{Mark, Result, need};
use std::fs;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

const PROVIDERS: &[&[u8]] = &[
    b"ModemManager",
    b"ofonod",
    b"a22x-modemd",
    b"a22x-modemd.py",
    b"a22x-ofono",
    b"a22x-ofono.py",
    b"a22x-ofono-owner",
    b"a22x-mm-launch",
    b"a22x-sms-writer",
    b"mm_dispatch.py",
];

fn exact(name: &[u8]) -> bool {
    let last = name.rsplit(|c| *c == b'/').next().unwrap_or_default();
    let last = last.strip_suffix(b" (deleted)").unwrap_or(last);
    PROVIDERS.contains(&last)
}

fn interpreter(value: &[u8]) -> bool {
    value
        .rsplit(|&b| b == b'/')
        .next()
        .is_some_and(|s| s.starts_with(b"python"))
}

fn conflict(exe: &[u8], cmd: &[u8]) -> Result<bool> {
    if exact(exe) {
        return Ok(true);
    }
    need(
        cmd.len() <= 16384 && (cmd.is_empty() || cmd.ends_with(&[0])),
        "provider-arguments",
    )?;
    let mut args = cmd.split(|c| *c == 0);
    let first = args.next().unwrap_or_default();
    if exact(first) {
        return Ok(true);
    }
    if !interpreter(exe) && !interpreter(first) {
        return Ok(false);
    }
    let mut dispatch = false;
    for arg in args {
        if exact(arg) {
            return Ok(true);
        }
        if arg.ends_with(b"/a22x-runtime.py") {
            dispatch = true;
        }
        if dispatch && arg == b"mm-exec" {
            return Ok(true);
        }
    }
    Ok(false)
}

// A program can have a different argv[0] from /proc/.../exe. Retain the
// original alias check without reading unrelated applications' arguments.
fn command(exe: &[u8], mut input: impl Read) -> Result<bool> {
    if exact(exe) {
        return Ok(true);
    }
    let mut prefix = Vec::new();
    let mut b = [0];
    loop {
        match input.read(&mut b).map_err(|_| "provider-command")? {
            0 if prefix.is_empty() => return Ok(false),
            1 if prefix.len() < 16384 => prefix.push(b[0]),
            _ => return Err("provider-arguments"),
        }
        if b[0] == 0 {
            break;
        }
    }
    let name = &prefix[..prefix.len() - 1];
    if exact(name) {
        return Ok(true);
    }
    if !interpreter(exe) && !interpreter(name) {
        return Ok(false);
    }
    input
        .take(16385 - prefix.len() as u64)
        .read_to_end(&mut prefix)
        .map_err(|_| "provider-command")?;
    conflict(exe, &prefix)
}

fn owner(dir: &Path) -> Result<bool> {
    let comm = fs::read(dir.join("comm")).map_err(|_| "provider-comm")?;
    let name = comm.strip_suffix(b"\n").unwrap_or(&comm);
    if exact(name) {
        return Ok(true);
    }
    let mut cmd = fs::File::open(dir.join("cmdline")).map_err(|_| "provider-command")?;
    match fs::read_link(dir.join("exe")) {
        Ok(exe) => command(exe.as_os_str().as_bytes(), cmd),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // A kernel thread or zombie needs no interpreter check. An
            // unreadable process or an unexpected nonempty argv fails shut.
            need(
                cmd.read(&mut [0]).map_err(|_| "provider-command")? == 0,
                "provider-exe",
            )?;
            Ok(false)
        }
        Err(_) => Err("provider-exe"),
    }
}

pub(super) fn competition() -> Result<Mark> {
    let mut pid1 = false;
    let mut mine = false;
    for item in fs::read_dir("/proc").map_err(|_| "provider-inventory")? {
        let item = item.map_err(|_| "provider-inventory")?;
        let Some(pid) = item
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == std::process::id() {
            mine = true;
            continue;
        }
        pid1 |= pid == 1;
        let dir = item.path();
        match owner(&dir) {
            Ok(true) => return Ok(Mark::Present),
            Ok(false) => {}
            Err(reason) => {
                if !matches!(fs::symlink_metadata(&dir),Err(ref e) if e.kind()==std::io::ErrorKind::NotFound)
                {
                    return Err(reason);
                }
            }
        }
    }
    need(mine && pid1, "incomplete-provider-inventory")?;
    Ok(Mark::Absent)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normal_process_arguments_are_never_consumed() {
        let mut input = b"/bin/other\0ModemManager\0".as_slice();
        assert!(!command(b"/bin/other", &mut input).unwrap());
        assert_eq!(input, b"ModemManager\0");
        let mut named = b"/usr/bin/ofonod\0ignored".as_slice();
        assert!(command(b"/usr/bin/other", &mut named).unwrap());
        assert_eq!(named, b"ignored");
        let mut direct = b"unread".as_slice();
        assert!(command(b"/bin/ModemManager", &mut direct).unwrap());
        assert_eq!(direct, b"unread");
        assert!(
            command(
                b"/bin/other",
                b"/bin/python3\0-IB\0/run/a22x-modemd.py\0".as_slice()
            )
            .unwrap()
        );
        assert!(
            command(
                b"/bin/python3.13",
                b"alias\0/run/a22x-ofono.py\0".as_slice()
            )
            .unwrap()
        );
        assert!(command(b"/bin/other", b"short".as_slice()).is_err());
        assert!(command(b"/bin/other", &[b'x'; 16385][..]).is_err());
    }
    #[test]
    fn rejects_direct_and_delayed_owners_without_substring_matches() {
        for name in PROVIDERS {
            assert!(conflict(name, b"").unwrap());
            let mut args = b"/usr/bin/python3\0-IB\0/run/a22x/".to_vec();
            args.extend_from_slice(name);
            args.push(0);
            assert!(conflict(b"/usr/bin/python3.13", &args).unwrap());
        }
        assert!(conflict(b"python3", b"python3\0/x/a22x-runtime.py\0mm-exec\0").unwrap());
        assert!(conflict(b"/sbin/ofonod (deleted)", b"").unwrap());
        assert!(
            !conflict(
                b"/usr/bin/systemctl",
                b"systemctl\0show\0ModemManager.service\0"
            )
            .unwrap()
        );
        assert!(!conflict(b"/usr/bin/python3", b"python3\0/dir/a22x-modemd.py.bak\0").unwrap());
        assert!(
            !conflict(
                b"/usr/bin/python3",
                b"python3\0/x/a22x-runtime.py\0status\0"
            )
            .unwrap()
        );
        assert!(conflict(b"python3", b"truncated").is_err());
        assert!(conflict(b"python3", &[0; 16385]).is_err());
    }
}
