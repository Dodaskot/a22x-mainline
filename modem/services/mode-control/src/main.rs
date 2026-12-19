// SPDX-License-Identifier: GPL-2.0-or-later
#![forbid(unsafe_code)]
use std::process::ExitCode;

fn main() -> ExitCode {
    if std::env::args_os().len() == 1 {
        a22x_mode_control::serve()
    } else {
        ExitCode::FAILURE
    }
}
