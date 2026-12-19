//! Test driver for private synthetic file trees. Never installed.
#![deny(unsafe_code)]
#[path = "../src/bin/sim/app.rs"]
mod app;
use app::{Clock, Collector, Layout};
use std::io::{self, BufRead, Write as _};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

fn clock(ns: u64) -> Clock {
    Clock {
        ns,
        utc: format!(
            "2026-01-02T03:04:{:02}.{:03}+00:00",
            ns / 1_000_000_000 % 60,
            ns / 1_000_000 % 1000
        ),
    }
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    assert_eq!(args.len(), 1);
    let root = PathBuf::from(&args[0]);
    let uid = std::fs::metadata("/proc/self")?.uid();
    assert_eq!(root.canonicalize()?, root);
    assert_eq!(root.parent(), Some(std::path::Path::new("/tmp")));
    assert!(root
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("a22x-sim-lab-"));
    let identity = root.symlink_metadata()?;
    assert_eq!(identity.uid(), uid);
    assert_eq!(identity.mode() & 0o777, 0o700);
    for relative in [
        "proc/sys/kernel/random",
        "run/a22x-sim",
        "var/lib/a22x-sim",
        "sys/kernel/debug",
    ] {
        let dir = root.join(relative);
        assert_eq!(dir.canonicalize()?, dir);
    }
    let layout = || Layout::new(&root, uid);
    let mut collector: Option<Collector> = None;
    println!("READY");
    let input = io::stdin();
    for row in input.lock().lines() {
        let line = row?;
        let (mode, value) = line.split_once(' ').unwrap();
        let ns = value.parse::<u64>().unwrap();
        match mode {
            "sample" => {
                let mut owner = match collector.take() {
                    Some(owner) => owner,
                    None => Collector::open(layout()?)?,
                };
                let tick = owner.tick(&clock(ns))?;
                println!("{} {}", u8::from(tick.wrote), tick.delay.as_millis());
                collector = Some(owner);
            }
            "bench" | "paced" => {
                if collector.is_none() {
                    collector = Some(Collector::open(layout()?)?);
                }
                let owner = collector.as_mut().unwrap();
                let mut writes = 0usize;
                for i in 0..ns {
                    let time = if mode == "paced" {
                        Clock::now()?
                    } else {
                        clock(i * 100_000_000)
                    };
                    let tick = owner.tick(&time)?;
                    writes += usize::from(tick.wrote);
                    if mode == "paced" {
                        std::thread::sleep(tick.delay);
                    }
                }
                println!("{writes}");
            }
            "close" => {
                collector = None;
                println!("CLOSED");
            }
            "json" => print!("{}", layout()?.public(&clock(ns), false)),
            "text" => {
                for byte in layout()?.public(&clock(ns), true).as_bytes() {
                    print!("{byte:02x}");
                }
                println!();
            }
            "quit" => return Ok(()),
            _ => panic!("test command rejected"),
        }
        io::stdout().flush()?;
    }
    Ok(())
}
