// SPDX-License-Identifier: GPL-2.0-or-later
//! Exclude coexisting MM/oFono owners before either start. No global
//! arguments or process metadata are logged or kept after the check.
use super::{Mark, Result, need};
use std::fs;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::{Duration, Instant};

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

/// What a rival could say of itself is looked for in this much of the
/// arguments. The kernel allows no more to a program by default.
const WHOLE: u64 = 2 << 20;
/// A process which is just starting, ending or naming itself has this long.
const SETTLE: Duration = Duration::from_millis(1000);

/// The arguments of one process, as far as they could be read. The last one
/// may lack its end: a program which writes its own title leaves none.
fn conflict(exe: &[u8], cmd: &[u8]) -> bool {
    if exact(exe) {
        return true;
    }
    let mut args = cmd.split(|c| *c == 0);
    let first = args.next().unwrap_or_default();
    if exact(first) {
        return true;
    }
    if !interpreter(exe) && !interpreter(first) {
        return false;
    }
    let mut dispatch = false;
    for arg in args {
        if exact(arg) {
            return true;
        }
        if arg.ends_with(b"/a22x-runtime.py") {
            dispatch = true;
        }
        if dispatch && arg == b"mm-exec" {
            return true;
        }
    }
    false
}

/// One look at a process.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Look {
    Owner,
    Other,
    /// No owner in what can be seen, but it is changing: ask again.
    Changing,
}

// A program can have a different argv[0] from /proc/.../exe. Retain the
// original alias check without reading unrelated applications' arguments.
fn command(exe: &[u8], mut input: impl Read) -> std::io::Result<Look> {
    if exact(exe) {
        return Ok(Look::Owner);
    }
    let mut prefix = Vec::new();
    let mut b = [0];
    // Byte by byte: the process may exec or rename itself in between, and the
    // text then ends early. That says nothing about it, so it is asked again.
    while prefix.last() != Some(&0) && prefix.len() < 16384 && input.read(&mut b)? == 1 {
        prefix.push(b[0]);
    }
    let name = prefix.strip_suffix(&[0]).unwrap_or(&prefix);
    let mut look = if prefix.is_empty() || prefix.ends_with(&[0]) {
        Look::Other
    } else {
        Look::Changing
    };
    if exact(name) {
        return Ok(Look::Owner);
    }
    if interpreter(exe) || interpreter(name) {
        input.take(WHOLE).read_to_end(&mut prefix)?;
        if conflict(exe, &prefix) {
            return Ok(Look::Owner);
        }
        if !prefix.is_empty() && !prefix.ends_with(&[0]) {
            look = Look::Changing;
        }
    }
    Ok(look)
}

/// It has ended, or is about to: every read of it fails so.
fn ended(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH)
}

fn owner(dir: &Path) -> Result<Look> {
    let or = |reason| {
        move |e: std::io::Error| {
            if ended(&e) {
                Ok(Look::Changing)
            } else {
                Err(reason)
            }
        }
    };
    let comm = match fs::read(dir.join("comm")) {
        Ok(comm) => comm,
        Err(e) => return or("provider-comm")(e),
    };
    let name = comm.strip_suffix(b"\n").unwrap_or(&comm);
    if exact(name) {
        return Ok(Look::Owner);
    }
    let cmd = match fs::File::open(dir.join("cmdline")) {
        Ok(cmd) => cmd,
        Err(e) => return or("provider-command")(e),
    };
    match fs::read_link(dir.join("exe")) {
        Ok(exe) => command(exe.as_os_str().as_bytes(), cmd).or_else(or("provider-command")),
        // A kernel thread or a zombie has no program and no arguments. With
        // arguments it is just starting or ending.
        Err(e) if ended(&e) => {
            let mut text = Vec::new();
            match cmd.take(WHOLE).read_to_end(&mut text) {
                Ok(0) => Ok(Look::Other),
                Ok(_) if conflict(b"", &text) => Ok(Look::Owner),
                Ok(_) => Ok(Look::Changing),
                Err(e) => or("provider-command")(e),
            }
        }
        Err(_) => Err("provider-exe"),
    }
}

/// `wait` pauses before another look, and says whether there is time for it.
/// Returns also how many processes went on changing until the end. In none of
/// them there was an owner to be seen, so they do not keep the modem off: the
/// names on the bus and the units are watched on their own.
fn scan(proc: &Path, me: u32, mut wait: impl FnMut() -> bool) -> Result<(Mark, usize)> {
    let mut pid1 = false;
    let mut mine = false;
    let mut open = Vec::new();
    for item in fs::read_dir(proc).map_err(|_| "provider-inventory")? {
        let item = item.map_err(|_| "provider-inventory")?;
        let Some(pid) = item
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == me {
            mine = true;
            continue;
        }
        pid1 |= pid == 1;
        open.push(item.path());
    }
    need(mine && pid1, "incomplete-provider-inventory")?;
    loop {
        let mut left = Vec::new();
        let mut fault = None;
        for dir in open {
            let look = owner(&dir);
            match look {
                Ok(Look::Owner) => return Ok((Mark::Present, 0)),
                Ok(Look::Other) => {}
                _ if matches!(fs::symlink_metadata(&dir), Err(ref e) if ended(e)) => {}
                look => {
                    fault = fault.or(look.err());
                    left.push(dir);
                }
            }
        }
        if left.is_empty() || !wait() {
            return fault.map_or(Ok((Mark::Absent, left.len())), Err);
        }
        open = left;
    }
}

pub(super) fn competition() -> Result<Mark> {
    let limit = Instant::now() + SETTLE;
    let (mark, changing) = scan(Path::new("/proc"), std::process::id(), || {
        std::thread::sleep(Duration::from_millis(20));
        Instant::now() < limit
    })?;
    if changing != 0 {
        eprintln!("a22x runtime: {changing} other processes go on changing their names");
    }
    Ok(mark)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn normal_process_arguments_are_never_consumed() {
        let mut input = b"/bin/other\0ModemManager\0".as_slice();
        assert_eq!(command(b"/bin/other", &mut input).unwrap(), Look::Other);
        assert_eq!(input, b"ModemManager\0");
        let mut named = b"/usr/bin/ofonod\0ignored".as_slice();
        assert_eq!(command(b"/usr/bin/other", &mut named).unwrap(), Look::Owner);
        assert_eq!(named, b"ignored");
        let mut direct = b"unread".as_slice();
        assert_eq!(
            command(b"/bin/ModemManager", &mut direct).unwrap(),
            Look::Owner
        );
        assert_eq!(direct, b"unread");
        for (exe, args) in [
            (
                &b"/bin/other"[..],
                &b"/bin/python3\0-IB\0/run/a22x-modemd.py\0"[..],
            ),
            (b"/bin/python3.13", b"alias\0/run/a22x-ofono.py\0"),
            // The end of the text is the end of its last argument.
            (b"/bin/python3.13", b"alias\0/run/a22x-ofono.py"),
            (b"/bin/other", b"/usr/sbin/ModemManager"),
        ] {
            assert_eq!(command(exe, args).unwrap(), Look::Owner);
        }
    }
    /// Live 25.12.2026: one such process at 13 s, and the phone had no modem
    /// service until it was started again.
    #[test]
    fn a_text_without_an_end_is_asked_again_and_no_refusal() {
        for text in [&b"(systemd)"[..], b"short", &[b'x'; 40000]] {
            assert_eq!(command(b"/bin/other", text).unwrap(), Look::Changing);
        }
        let mut long = b"python3\0-c\0".to_vec();
        long.extend([b'x'; 40000]);
        assert_eq!(command(b"/bin/python3", &long[..]).unwrap(), Look::Changing);
        long.push(0);
        assert_eq!(command(b"/bin/python3", &long[..]).unwrap(), Look::Other);
        long.extend(b"/run/a22x-modemd.py\0");
        assert_eq!(command(b"/bin/python3", &long[..]).unwrap(), Look::Owner);
        assert_eq!(command(b"/bin/other", &b""[..]).unwrap(), Look::Other);
    }
    #[test]
    fn rejects_direct_and_delayed_owners_without_substring_matches() {
        for name in PROVIDERS {
            assert!(conflict(name, b""));
            let mut args = b"/usr/bin/python3\0-IB\0/run/a22x/".to_vec();
            args.extend_from_slice(name);
            assert!(conflict(b"/usr/bin/python3.13", &args));
            args.push(0);
            assert!(conflict(b"/usr/bin/python3.13", &args));
        }
        assert!(conflict(
            b"python3",
            b"python3\0/x/a22x-runtime.py\0mm-exec\0"
        ));
        assert!(conflict(b"/sbin/ofonod (deleted)", b""));
        for (exe, args) in [
            (
                &b"/usr/bin/systemctl"[..],
                &b"systemctl\0show\0ModemManager.service\0"[..],
            ),
            (b"/usr/bin/python3", b"python3\0/dir/a22x-modemd.py.bak\0"),
            (
                b"/usr/bin/python3",
                b"python3\0/x/a22x-runtime.py\0status\0",
            ),
        ] {
            assert!(!conflict(exe, args));
        }
    }

    struct Proc(std::path::PathBuf);
    impl Proc {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!("a22x-proc-{}-{tag}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let p = Self(root);
            p.put(
                1,
                "systemd",
                Some("/usr/lib/systemd/systemd"),
                b"/sbin/init\0",
            );
            p.put(9, "me", Some("/me"), b"me\0");
            p.put(2, "kthreadd", None, b"");
            p
        }
        fn put(&self, pid: u32, comm: &str, exe: Option<&str>, cmd: &[u8]) {
            let dir = self.0.join(pid.to_string());
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("comm"), format!("{comm}\n")).unwrap();
            fs::write(dir.join("cmdline"), cmd).unwrap();
            if let Some(exe) = exe {
                symlink(exe, dir.join("exe")).unwrap();
            }
        }
        /// The scan, with `turn` before every further look.
        fn scan(&self, mut turn: impl FnMut(u32) -> bool) -> (Result<(Mark, usize)>, u32) {
            let mut n = 0;
            let result = scan(&self.0, 9, || {
                n += 1;
                turn(n)
            });
            (result, n)
        }
    }
    impl Drop for Proc {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    const NONE: Result<(Mark, usize)> = Ok((Mark::Absent, 0));

    #[test]
    fn a_process_which_settles_or_ends_meanwhile_is_no_rival() {
        let p = Proc::new("settles");
        assert_eq!(p.scan(|_| panic!()), (NONE, 0));
        // It names itself, and has done so at the third look.
        p.put(
            50,
            "(sd-pam)",
            Some("/usr/lib/systemd/systemd"),
            b"(sd-pam)",
        );
        let done = p.scan(|n| {
            if n == 3 {
                p.put(
                    50,
                    "(sd-pam)",
                    Some("/usr/lib/systemd/systemd"),
                    b"(sd-pam)\0",
                );
            }
            true
        });
        assert_eq!(done, (NONE, 3));
        // It execs: no program for a moment. And one which is just ending.
        for text in [&b"sh\0-c\0x\0"[..], b"sh"] {
            p.put(50, "sh", None, text);
            let done = p.scan(|_| {
                fs::remove_dir_all(p.0.join("50")).unwrap();
                true
            });
            assert_eq!(done, (NONE, 1));
        }
        for part in ["comm", "cmdline"] {
            p.put(50, "sh", Some("/bin/sh"), b"sh\0");
            fs::remove_file(p.0.join("50").join(part)).unwrap();
            let done = p.scan(|_| {
                p.put(50, "sh", Some("/bin/sh"), b"sh\0");
                true
            });
            assert_eq!(done, (NONE, 1), "{part}");
        }
    }

    #[test]
    fn a_process_which_changes_for_ever_does_not_keep_the_modem_off() {
        let p = Proc::new("changes");
        p.put(50, "title", Some("/bin/title"), b"title 0");
        let done = p.scan(|n| {
            p.put(
                50,
                "title",
                Some("/bin/title"),
                format!("title {n}").as_bytes(),
            );
            n < 20
        });
        assert_eq!(done, (Ok((Mark::Absent, 1)), 20));
        // What cannot be read at all, for another reason, is still a refusal.
        fs::remove_file(p.0.join("50/comm")).unwrap();
        fs::create_dir(p.0.join("50/comm")).unwrap();
        assert_eq!(p.scan(|n| n < 3), (Err("provider-comm"), 3));
    }

    #[test]
    fn a_rival_is_found_at_once_and_also_behind_a_change() {
        let p = Proc::new("rival");
        // Never by an unsettled look of another process.
        p.put(40, "title", Some("/bin/title"), b"title");
        for (comm, exe, text) in [
            ("ModemManager", Some("/x"), &b"x\0"[..]),
            ("x", Some("/usr/sbin/ModemManager"), b"x"),
            ("x", Some("/x"), b"/usr/sbin/ofonod"),
            ("x", None, b"/usr/sbin/ofonod\0"),
            ("x", None, b"/usr/bin/python3\0/run/a22x-modemd.py"),
        ] {
            p.put(50, comm, exe, text);
            assert_eq!(p.scan(|_| true), (Ok((Mark::Present, 0)), 0), "{comm}");
        }
        // It was still another program at the first look.
        p.put(50, "sh", Some("/bin/sh"), b"sh");
        let done = p.scan(|n| {
            if n == 2 {
                p.put(
                    50,
                    "ModemManager",
                    Some("/usr/sbin/ModemManager"),
                    b"ModemManager\0",
                );
            }
            true
        });
        assert_eq!(done, (Ok((Mark::Present, 0)), 2));
        fs::remove_dir_all(p.0.join("1")).unwrap();
        assert_eq!(p.scan(|_| true).0, Err("incomplete-provider-inventory"));
    }

    /// Real processes of this machine which exec again and again, with a long
    /// and a short name in turn.
    #[test]
    fn real_processes_in_the_middle_of_an_exec_are_no_refusal() {
        const LOOP: &str = r#"n=x; [ ${#0} -gt 9 ] || n=$(printf '%0900d' 0); exec -a "$n" bash -c "$1" "$n" "$1""#;
        let mut all: Vec<_> = (0..4)
            .map(|_| {
                std::process::Command::new("bash")
                    .args(["-c", LOOP, "x", LOOP])
                    .spawn()
                    .unwrap()
            })
            .collect();
        let results: Vec<_> = (0..400).map(|_| competition()).collect();
        for child in &mut all {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        let bad: Vec<_> = results.iter().filter(|r| **r != Ok(Mark::Absent)).collect();
        assert!(bad.is_empty(), "{} of 400: {:?}", bad.len(), bad[0]);
    }
}
