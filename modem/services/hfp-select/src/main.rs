// SPDX-License-Identifier: GPL-2.0-or-later
//! Unprivileged selector. Only bridge control bytes may go over the inherited pipes.

mod graph;
mod json;
mod printable;
mod runtime;

use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let Ok(exe) = std::env::current_exe() else {
        return ExitCode::FAILURE;
    };
    // SAFETY: geteuid has no arguments or preconditions.
    let uid = unsafe { libc::geteuid() };
    runtime::run(
        uid,
        std::env::args_os().len(),
        Path::new("/usr/bin/pw-dump"),
        Path::new("/usr/bin/pw-record"),
        &exe.with_file_name("a22x-hfp-bridge"),
    )
}

#[cfg(test)]
mod tests;
