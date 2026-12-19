// SPDX-License-Identifier: GPL-2.0-or-later
//! Separate non-shipping test executable. No production paths or audio tools.
#[path = "../src/graph.rs"]
mod graph;
#[path = "../src/json.rs"]
mod json;
#[path = "../src/printable.rs"]
mod printable;
#[path = "../src/runtime.rs"]
mod runtime;

use std::path::Path;
use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some("--synthetic") {
        let case = args.next().expect("synthetic case");
        return runtime::run(
            if case == "root" { 0 } else { 1 },
            if case == "args" { 2 } else { 1 },
            Path::new("./dump"),
            Path::new("./record"),
            Path::new("./bridge"),
        );
    }
    let result = Command::new("python3")
        .args(["-I", "-S", "-B", "tests/handoff.py"])
        .arg(std::env::current_exe().unwrap())
        .arg(std::env::consts::ARCH)
        .status()
        .unwrap();
    assert!(result.success());
    ExitCode::SUCCESS
}
