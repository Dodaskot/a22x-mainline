// SPDX-License-Identifier: GPL-2.0-or-later
//! One invocation, one verified action. Never discover roots or services.
use a22x_selector::standalone::{Action, execute};
use std::io::{self, Write};
use std::os::fd::RawFd;
use std::process::ExitCode;

fn descriptor(raw: &std::ffi::OsStr) -> a22x_selector::Result<RawFd> {
    let Some(value) = raw.to_str() else {
        return Err("descriptor");
    };
    let number: RawFd = value.parse().map_err(|_| "descriptor")?;
    if number <= 2 || number.to_string() != value {
        return Err("descriptor");
    }
    Ok(number)
}

fn run() -> a22x_selector::Result<Vec<u8>> {
    let args: Vec<_> = std::env::args_os().skip(1).take(4).collect();
    if args.len() == 1 && args[0] == "--version" {
        return Ok(concat!("a22x-selector ", env!("CARGO_PKG_VERSION"), "\n").into());
    }
    if args.len() == 1 && args[0] == "--help" {
        return Ok(b"a22x-selector (select|verify) ROOT_FD ADMISSION_FD\n".to_vec());
    }
    let [action, root, admission] = args.as_slice() else {
        return Err("usage");
    };
    let action = match action.to_str() {
        Some("select") => Action::Select,
        Some("verify") => Action::Verify,
        _ => return Err("usage"),
    };
    execute(action, descriptor(root)?, descriptor(admission)?)
}

fn main() -> ExitCode {
    match run() {
        Ok(result) => {
            if io::stdout().write_all(&result).is_ok() {
                ExitCode::SUCCESS
            } else {
                // Publication may have completed. A missing receipt is never permission to replay.
                ExitCode::from(74)
            }
        }
        Err(reason) => {
            let _ = writeln!(io::stderr(), "REFUSED {reason}");
            ExitCode::from(73)
        }
    }
}
