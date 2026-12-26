// SPDX-License-Identifier: GPL-2.0-or-later
//! One program for the small system jobs that used to be shell scripts in
//! BOOT. It is called by its own name with a job, or through a link or bind
//! mount under the name a hook directory expects.
#![deny(unsafe_op_in_unsafe_fn)]

mod charger;
mod device;
mod files;
mod firewall;
mod hooks;
mod jobs;
mod ofono;
mod powerd;
mod proximity;
mod registers;
mod session;
mod shared;
mod sleep;
mod usb;
mod wowlan;

use files::Files;
use std::path::Path;
use std::process::ExitCode;

pub type Result<T> = std::result::Result<T, String>;

const USAGE: &str = "usage: a22x-system device-check
       a22x-system sleep boot|on|off|status
       a22x-system charger start|stop
       a22x-system restart-marker normal|recovery|download|clear|leave
       a22x-system registers spm|modem|dpm
       a22x-system firewall
       a22x-system ofono-keep
       a22x-system usb-network
       a22x-system shared-state prepare|save
       a22x-system powerd-conf
       a22x-system power-key";

fn run(name: &str, args: &[&str]) -> Result<()> {
    let files = Files::system();
    match (name, args) {
        ("pre-suspend", []) => hooks::before_sleep(&files),
        ("post-resume", []) => hooks::after_sleep(&files),
        (session::GENERATOR, _) => {
            println!(
                "{}",
                session::environment(std::env::var("XDG_DATA_DIRS").ok())
            );
            Ok(())
        }
        (_, ["device-check"]) => device::check(&files),
        (_, ["sleep", job]) => sleep::run(&files, job),
        (_, ["charger", job]) => charger::run(&files, job, jobs::queued, jobs::restart),
        (_, ["restart-marker", job]) => registers::marker(job, jobs::queued),
        (_, ["registers", set]) => registers::print(set),
        (_, ["firewall"]) => firewall::run(),
        (_, ["ofono-keep"]) => ofono::keep(&files),
        (_, ["usb-network"]) => usb::serve(),
        (_, ["powerd-conf"]) => powerd::conf(&files),
        // One unit of BOOT runs this early in every start.
        (_, ["power-key"]) => {
            let level = proximity::level(&files);
            powerd::power_key(&files).and(level)
        }
        (_, ["shared-state", "prepare"]) => shared::prepare(&files, shared::bind).map_err(|e| format!("shared modem state: {e}")),
        (_, ["shared-state", "save"]) => shared::save(&files).map_err(|e| format!("shared modem state: {e}")),
        _ => Err(USAGE.into()),
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().collect();
    let name = args
        .first()
        .and_then(|path| Path::new(path).file_name()?.to_str())
        .unwrap_or_default();
    let rest: Vec<_> = args.iter().skip(1).map(String::as_str).collect();
    match run(name, &rest) {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            eprintln!("a22x-system: {reason}");
            ExitCode::from(if reason == USAGE { 2 } else { 1 })
        }
    }
}
