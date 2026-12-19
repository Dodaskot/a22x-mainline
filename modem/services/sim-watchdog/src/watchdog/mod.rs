// SPDX-License-Identifier: GPL-2.0-or-later
//! One startup observation. Only a verified, idle pair can reach dispatch.

mod bus;
mod commands;

use commands::Tools;
use dbus::blocking::Connection;
use std::fs::File;
use std::io;
use std::path::Path;
use std::process::ExitCode;

type Result<T> = std::result::Result<T, Stop>;

// Keep diagnostics independent of bus replies, command output and paths.
#[derive(Debug)]
struct Stop(&'static str);

impl From<io::Error> for Stop {
    fn from(error: io::Error) -> Self {
        Self(match error.kind() {
            io::ErrorKind::AlreadyExists => "FileExistsError",
            io::ErrorKind::PermissionDenied => "PermissionError",
            io::ErrorKind::NotFound => "FileNotFoundError",
            _ => "OSError",
        })
    }
}

impl From<dbus::Error> for Stop {
    fn from(_: dbus::Error) -> Self {
        Self("Error")
    }
}

fn check(
    stamp: &Path,
    tools: Tools<'_>,
    connect: impl FnOnce() -> std::result::Result<Connection, dbus::Error>,
) -> Result<Option<&'static str>> {
    if stamp.try_exists()? || !bus::eligible(connect()?, &tools)? {
        return Ok(None);
    }
    if std::env::var("A22X_KICK_DRY").as_deref() == Ok("1") {
        return Ok(Some("SIM2 startup recovery eligible (dry run)"));
    }

    // Consume this boot's attempt atomically before handing off to PID 1.
    // Even a failed or timed-out dispatch must leave the empty stamp intact.
    File::create_new(stamp)?;
    tools.restart()?;
    Ok(Some("SIM2 startup recovery requested once"))
}

/// The installed executable supplies fixed paths and the system bus. Tests use
/// their own commands, private address and temporary per-boot directory.
pub(super) fn run(
    stamp: &Path,
    systemctl: &Path,
    journalctl: &Path,
    connect: impl FnOnce() -> std::result::Result<Connection, dbus::Error>,
) -> ExitCode {
    match check(
        stamp,
        Tools {
            systemctl,
            journalctl,
        },
        connect,
    ) {
        Ok(message) => {
            if let Some(message) = message {
                println!("{message}");
            }
            ExitCode::SUCCESS
        }
        Err(Stop(reason)) => {
            eprintln!("SIM2 check stopped: {reason}");
            ExitCode::FAILURE
        }
    }
}
