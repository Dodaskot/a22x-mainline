// SPDX-License-Identifier: GPL-2.0-or-later
use crate::{Error, Result};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
const MAX_OUTPUT: usize = 1 << 20;

/// A validated show transaction. Only unit_records constructs a request.
/// This is also the injection point for a synthetic runner.
#[derive(Clone, Copy)]
pub struct Show<'a> {
    names: &'a [&'a str],
    fields: &'a [&'a str],
    timeout: Duration,
}
impl<'a> Show<'a> {
    pub fn names(self) -> &'a [&'a str] {
        self.names
    }
    pub fn fields(self) -> &'a [&'a str] {
        self.fields
    }
    pub fn timeout(self) -> Duration {
        self.timeout
    }
    pub fn argv(self) -> Vec<String> {
        ["/usr/bin/systemctl", "show", "--no-pager"]
            .into_iter()
            .map(String::from)
            .chain(
                self.fields
                    .iter()
                    .map(|field| format!("--property={field}")),
            )
            .chain(self.names.iter().map(|name| name.to_string()))
            .collect()
    }
}

pub struct Output {
    pub success: bool,
    pub stdout: Vec<u8>,
}
pub trait Units {
    fn run(&mut self, request: Show<'_>) -> Result<Output>;
}

/// Production implementation. It never uses a shell, a PATH lookup,
/// caller-provided D-Bus routing variables, an inherited pager or stdin.
pub struct Systemctl;
impl Units for Systemctl {
    fn run(&mut self, request: Show<'_>) -> Result<Output> {
        let argv = request.argv();
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .env_clear()
            .env("LC_ALL", "C")
            .env("SYSTEMD_COLORS", "0");
        run_bounded(cmd, request.timeout()).map_err(|_| "unavailable".into())
    }
}

fn run_bounded(mut cmd: Command, budget: Duration) -> io::Result<Output> {
    let deadline = Instant::now() + budget;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let result = collect(&mut child, deadline);
    if result.is_err() {
        // Reap only this query subprocess, including after a timeout.
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}
fn collect(child: &mut Child, deadline: Instant) -> io::Result<Output> {
    let mut pipe = child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
    let fd = pipe.as_raw_fd();
    // SAFETY: pipe owns a live, exclusively borrowed descriptor until this
    // function returns. F_GETFL takes no extra argument, F_SETFL takes int.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut stdout = Vec::new();
    let mut buf = [0u8; 8192];
    let mut eof = false;
    loop {
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if !eof {
            match pipe.read(&mut buf) {
                Ok(0) => eof = true,
                Ok(n) => {
                    if n > MAX_OUTPUT - stdout.len() {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    stdout.extend_from_slice(&buf[..n]);
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        if eof {
            if let Some(status) = child.try_wait()? {
                return Ok(Output {
                    success: status.success(),
                    stdout,
                });
            }
        }
        std::thread::sleep(
            Duration::from_millis(5).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

/// A complete transaction in query order. Each record must provide every
/// requested field exactly once. Preserve spaces and embedded '=' verbatim.
pub fn unit_records<const N: usize>(
    units: &mut impl Units,
    names: &[&str],
    fields: &[&str; N],
) -> Result<Vec<[String; N]>> {
    if names.is_empty()
        || names.iter().any(|name| {
            name.is_empty()
                || name.len() > 255
                || name.starts_with('-')
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_.:@-".contains(&c))
        })
    {
        return Err("unknown-unit".into());
    }
    if fields.is_empty()
        || fields.iter().enumerate().any(|(i, f)| {
            f.is_empty()
                || f.len() > 255
                || !f.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                || fields[..i].contains(f)
        })
    {
        return Err("incomplete-unit".into());
    }
    let seconds = 5 + 2 * (names.len() - 1).min(13);
    let request = Show {
        names,
        fields,
        timeout: Duration::from_secs(seconds.min(30) as u64),
    };
    let output = units.run(request)?;
    if output.stdout.len() > MAX_OUTPUT {
        return Err("unavailable".into());
    }
    let text = std::str::from_utf8(&output.stdout)
        .map_err(|_| "unavailable")?
        .trim_end_matches('\n');
    if !output.success || text.split("\n\n").count() != names.len() {
        return Err(Error::named("unknown-unit", names[0]));
    }
    text.split("\n\n")
        .map(|row| {
            // Python splitlines also recognizes standalone CR and Unicode
            // line separators. Row boundaries above are exactly two LFs.
            let clean = row.replace("\r\n", "\n").replace(
                [
                    '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
                ],
                "\n",
            );
            let mut values = [None; N];
            for line in clean.split_terminator('\n') {
                let (key, value) = line.split_once('=').ok_or("incomplete-unit")?;
                let i = fields
                    .iter()
                    .position(|&f| f == key)
                    .ok_or("incomplete-unit")?;
                if values[i].replace(value).is_some() {
                    return Err("incomplete-unit".into());
                }
            }
            if values.iter().any(Option::is_none) {
                return Err("incomplete-unit".into());
            }
            Ok(values.map(|value| value.unwrap().to_owned()))
        })
        .collect()
}
pub fn unit_fields<const N: usize>(
    units: &mut impl Units,
    name: &str,
    fields: &[&str; N],
) -> Result<[String; N]> {
    unit_records(units, &[name], fields)?
        .pop()
        .ok_or_else(|| "incomplete-unit".into())
}

#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_runner_reaps_its_own_synthetic_child() {
        let (cmd, _) = support::private_command();
        let err = run_bounded(cmd, Duration::from_millis(200)).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }
}
