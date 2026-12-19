//! Samsung A22 5G passive SIM collector. No commands or raw card data.
#![deny(unsafe_code)]
mod app;
use app::{Clock, Collector, Layout};
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::ExitCode;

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
        loop {
            let tick = collector.tick(&Clock::now()?)?;
            let _ = tick.wrote;
            std::thread::sleep(tick.delay);
        }
    }
    print!("{}", layout.public(&Clock::now()?, mode == "text"));
    Ok(())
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
