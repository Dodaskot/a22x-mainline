// SPDX-License-Identifier: GPL-2.0-or-later
//! One read-only query to the system manager. No shell, bus library, device
//! discovery, fallback command or configuration by environment variable.
#![forbid(unsafe_code)]
use a22x_layout_native::{exec_condition, LayoutError, Reply, Show, MAX_SHOW};
use std::ffi::OsString;
use std::io::{self, Read};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

fn systemctl(show: Show<'_>) -> io::Result<Reply> {
    let mut child = Command::new(show.program)
        .args(show.args)
        .env_clear()
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    // Valid replies fit in one page. An oversized writer cannot keep an
    // early BOOT unit waiting forever. Never repeat the query on failure.
    let start = Instant::now();
    let status = loop {
        let failure = match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < Duration::from_secs(5) => {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            Ok(None) => io::ErrorKind::TimedOut.into(),
            Err(error) => error,
        };
        let _ = child.kill();
        let _ = child.wait();
        return Err(failure);
    };
    let mut stdout = Vec::new();
    if status.success() {
        child
            .stdout
            .take()
            .ok_or(io::ErrorKind::BrokenPipe)?
            .take((MAX_SHOW + 1) as u64)
            .read_to_end(&mut stdout)?;
    }
    Ok(Reply {
        success: status.success(),
        stdout,
    })
}

fn main() -> ExitCode {
    run(std::env::args_os().skip(1), systemctl)
}

fn run(
    args: impl Iterator<Item = OsString>,
    runner: impl FnOnce(Show<'_>) -> io::Result<Reply>,
) -> ExitCode {
    let mut args = args.peekable();
    let name = args.peek().cloned();
    match exec_condition(args, runner) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            if error == LayoutError::Refused {
                if let Some(name) = name {
                    eprintln!("A22x refused unit layout for {}", name.to_string_lossy());
                }
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn condition_exit_codes_without_starting_the_manager() {
        let args = || std::iter::once(OsString::from("a22x-sram.service"));
        let accepted = run(args(), |_| {
            Ok(Reply {
                success: true,
                stdout: concat!(
                "LoadState=loaded\n",
                "FragmentPath=/run/systemd/system/a22x-sram.service\n",
                "DropInPaths=/run/systemd/system/a22x-sram.service.d/00-a22x-boot-layout.conf\n"
            )
                .as_bytes()
                .to_vec(),
            })
        });
        assert_eq!(accepted, ExitCode::SUCCESS);
        assert_eq!(
            run(args(), |_| Ok(Reply {
                success: true,
                stdout: vec![]
            })),
            ExitCode::FAILURE
        );
        assert_eq!(
            run(args(), |_| Err(io::ErrorKind::TimedOut.into())),
            ExitCode::FAILURE
        );
        assert_eq!(
            run(std::iter::empty(), |_| panic!("missing unit")),
            ExitCode::FAILURE
        );
        println!("CONDITION\texit-codes\t4");
    }
}
