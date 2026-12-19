// SPDX-License-Identifier: GPL-2.0-or-later
//! CLI only for synthetic parity fixtures, excluded from default builds.
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

fn run() -> a22x_selector::Result<Vec<u8>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() == 1 && args[0] == "--version" {
        return Ok(concat!("selector-fixture ", env!("CARGO_PKG_VERSION"), "\n").into());
    }
    let [action, root, pin] = args.as_slice() else {
        return Err("usage");
    };
    #[cfg(feature = "measure")]
    let measure = matches!(action.to_str(), Some("measure-select" | "measure-verify"));
    let verify = match action.to_str() {
        #[cfg(feature = "measure")]
        Some("measure-select") => false,
        #[cfg(feature = "measure")]
        Some("measure-verify") => true,
        Some("select") => false,
        Some("verify") => true,
        _ => return Err("usage"),
    };
    let result =
        a22x_selector::fixture(Path::new(root), pin.to_str().ok_or("invalid-pin")?, verify)?;
    #[cfg(feature = "measure")]
    if measure {
        report()?;
    }
    Ok(result)
}

#[cfg(feature = "measure")]
fn report() -> a22x_selector::Result<()> {
    // wait4's high water mark can include the caller before exec. Read the
    // process' own current memory accounting after consuming the fixture.
    let text = std::fs::read_to_string("/proc/self/status").map_err(|_| "missing-self-status")?;
    let kib = |field: &str| {
        text.lines()
            .find_map(|s| s.strip_prefix(field))
            .and_then(|s| s.trim().strip_suffix(" kB"))
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or("missing-memory-field")
    };
    eprintln!("{} {} {}", kib("VmHWM:")?, kib("VmRSS:")?, kib("RssAnon:")?);
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(data) => {
            if io::stdout().write_all(&data).is_ok() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(reason) => {
            eprintln!("REFUSED {reason}");
            ExitCode::FAILURE
        }
    }
}
