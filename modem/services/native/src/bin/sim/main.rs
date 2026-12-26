//! Samsung A22 5G passive SIM collector. No commands or raw card data.
#![deny(unsafe_code)]
mod app;
use app::{Clock, Collector, Layout};
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

fn execute() -> io::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).take(2).collect();
    let mode = match args.as_slice() {
        [] => "text",
        [help] if help == "-h" || help == "--help" => {
            println!("a22x-sim [--json | --collect]\nСтан SIM1 з модемного драйвера Samsung A22 5G\n  --json  вивести показання у JSON\n  --collect  оновлювати стан і історію від імені системної служби");
            return Ok(());
        }
        [version] if version == "--version" => {
            println!("a22x-sim 0.1.1");
            return Ok(());
        }
        [arg] if arg == "--json" => "json",
        [arg] if arg == "--collect" => "collect",
        _ => return Err(ErrorKind::InvalidInput.into()),
    };
    if mode == "collect" && std::fs::metadata("/proc/self")?.uid() != 0 {
        return Err(ErrorKind::PermissionDenied.into());
    }
    let layout = Layout::new(Path::new("/"), 0)?;
    if mode == "collect" {
        let mut collector = Collector::open(layout)?;
        let mut still = 0u32;
        loop {
            let tick = collector.tick(&Clock::now()?)?;
            let _ = tick.wrote;
            still = if tick.changed {
                0
            } else {
                still.saturating_add(1)
            };
            std::thread::sleep(pause(tick.delay, still));
        }
    }
    print!("{}", layout.public(&Clock::now()?, mode == "text"));
    Ok(())
}

/// The driver's reports stay as they are for hours on a settled phone; ten
/// reads a second were eleven wakeups a second. Three seconds after the last
/// change the collector reads once a second, which still publishes within
/// the 2.5 s the readers accept, and returns to its pace at the next change.
fn pause(delay: Duration, still: u32) -> Duration {
    const SETTLED: Duration = Duration::from_secs(1);
    if delay.saturating_mul(still) >= Duration::from_secs(3) {
        delay.max(SETTLED)
    } else {
        delay
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_settled_driver_is_read_once_a_second() {
        let fast = Duration::from_millis(100);
        assert_eq!(pause(fast, 0), fast);
        assert_eq!(pause(fast, 29), fast);
        assert_eq!(pause(fast, 30), Duration::from_secs(1));
        let slow = Duration::from_millis(250);
        assert_eq!(pause(slow, 11), slow);
        assert_eq!(pause(slow, 12), Duration::from_secs(1));
    }
}

fn main() -> ExitCode {
    match execute() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.kind() == ErrorKind::InvalidInput => {
            eprintln!("a22x-sim [--json]");
            ExitCode::from(2)
        }
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            eprintln!("Потрібні права системної служби.");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("a22x-sim {:?}", e.kind());
            ExitCode::FAILURE
        }
    }
}
