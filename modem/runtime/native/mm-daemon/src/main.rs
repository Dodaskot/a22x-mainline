//! Single MM name owner. This first qualification profile binds only to
//! an isolated bus and a private copy of the input ABI under its directory.
#![forbid(unsafe_code)]
mod bus;
#[allow(dead_code)]
#[path = "../../src/bin/shared/contract.rs"]
mod contract;
#[path = "../../src/bin/shared/mm_properties.rs"]
mod mm_properties;
#[path = "../../src/bin/private_bus/mm_signatures.rs"]
mod mm_signatures;
#[allow(dead_code)]
#[path = "../../src/bin/shared/ownership.rs"]
mod ownership;
mod service;
mod source;

use bus::{MM, OFONO};
use dbus::blocking::Connection;
use service::Manager;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, Instant};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn run(args: &[String]) -> Result<()> {
    if args == ["--version"] {
        println!("a22x-modemd {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args == ["--help"] {
        println!("a22x-modemd --private-socket PATH --t-first UINT");
        return Ok(());
    }
    let [profile, socket, key, millis] = args else {
        return Err("arguments".into());
    };
    if profile != "--private-socket" || key != "--t-first" {
        return Err("arguments".into());
    }
    let first = millis.parse::<u32>()?;
    if first == 0 || millis != &first.to_string() {
        return Err("invalid run".into());
    }
    let uid = std::fs::metadata("/proc/self")?.uid();
    let address = ownership::private_address(socket)?;
    let socket = Path::new(socket);
    let root = socket.parent().ok_or("missing directory")?;
    for path in [root, socket] {
        if path.symlink_metadata()?.uid() != uid {
            return Err("unexpected owner".into());
        }
    }
    let connection = Connection::new_address(&address)?;
    ownership::check(&connection, &[MM, OFONO], None)?;
    let mut source = source::Source::staging(root, uid, first).map_err(|_| "source")?;
    let input = source.sample().map_err(|_| "invalid epoch")?;
    let mut manager = Manager::new(&connection, uid)?;
    manager.update(input, false)?;
    // Acquire the well-known name only after the initial validated image.
    ownership::claim(&connection, &[MM], None)?;
    println!("READY");
    let period = Duration::from_millis(150);
    let mut next = Instant::now() + period;
    loop {
        let request = connection.channel().blocking_pop_message(
            next.saturating_duration_since(Instant::now())
                .max(Duration::from_millis(1)),
        )?;
        if Instant::now() >= next || request.as_ref().is_some_and(Manager::sensitive) {
            manager.update(source.sample().map_err(|_| "source epoch ended")?, true)?;
            next = Instant::now() + period;
        }
        if let Some(message) = request {
            manager.accept(message)?
        }
        connection.channel().flush();
    }
}

fn main() {
    let args: Option<Vec<_>> = std::env::args_os()
        .skip(1)
        .take(5)
        .map(|s| s.into_string().ok())
        .collect();
    if args.as_deref().is_none_or(|args| run(args).is_err()) {
        eprintln!("a22x-modemd: service unavailable");
        std::process::exit(73)
    }
}
