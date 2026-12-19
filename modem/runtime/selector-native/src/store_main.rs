// SPDX-License-Identifier: GPL-2.0-or-later
//! One-shot handoff to the legacy writer. The selected script stays unchanged.
use std::io::Write;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).take(2).collect();
    if args.len() == 1 && args[0] == "--version" {
        let _ = writeln!(
            std::io::stdout(),
            "a22x-sms-writer {}",
            env!("CARGO_PKG_VERSION")
        );
        return ExitCode::SUCCESS;
    }
    let result = if args.is_empty() {
        a22x_selector::store::start()
    } else {
        Err("usage")
    };
    let _ = writeln!(
        std::io::stderr(),
        "REFUSED {}",
        result.err().unwrap_or("writer-exec")
    );
    ExitCode::from(73)
}
