// SPDX-License-Identifier: GPL-2.0-or-later
#![forbid(unsafe_code)]

mod watchdog;

use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    if let Some(subcommand) = args.next() {
        return if subcommand == "--preferred-modes" && args.next().is_none() {
            a22x_mode_control::serve()
        } else {
            ExitCode::FAILURE
        };
    }
    watchdog::run(
        "/run/a22x-sim2-kick.done".as_ref(),
        "/usr/bin/systemctl".as_ref(),
        "/usr/bin/journalctl".as_ref(),
        dbus::blocking::Connection::new_system,
    )
}
