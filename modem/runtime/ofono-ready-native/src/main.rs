// SPDX-License-Identifier: GPL-2.0-or-later
//! One-shot ExecStartPost. Nothing here may activate, stop or repair a service.
mod files;
#[cfg(test)]
mod tests;

use dbus::{
    arg::{Arg, Get},
    channel::Channel,
    Message, MessageType,
};
use files::{record, Files};
use std::{
    env,
    ffi::OsString,
    path::Path,
    process::ExitCode,
    thread,
    time::{Duration, Instant},
};

const ADDRESS: &str = "unix:path=/run/dbus/system_bus_socket";
const DBUS: &str = "org.freedesktop.DBus";
const PATH: &str = "/org/freedesktop/DBus";
const MM: &str = "org.freedesktop.ModemManager1";
const OFONO: &str = "org.ofono";
const TIMEOUT: Duration = Duration::from_millis(1500);
const LIMIT: Duration = Duration::from_secs(27);
const STEP: Duration = Duration::from_millis(50);

fn pid(arg: &str) -> Option<u32> {
    if arg.len() > 10 || arg.starts_with('0') || !arg.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    arg.parse().ok().filter(|n| *n > 1 && *n < u32::MAX)
}

fn unique(name: &str) -> bool {
    name.strip_prefix(":1.")
        .is_some_and(|s| s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<u32>().is_ok())
}

fn connect() -> Option<impl FnMut(Message, Duration) -> Option<Message>> {
    let mut channel = Channel::open_private(ADDRESS).ok()?;
    channel.register().ok()?;
    Some(move |request, timeout| channel.send_with_reply_and_block(request, timeout).ok())
}

struct Bus<F>(F);
impl<F: FnMut(Message, Duration) -> Option<Message>> Bus<F> {
    fn query<T: Arg + for<'a> Get<'a>>(
        &mut self,
        method: &'static str,
        name: Option<&str>,
    ) -> Option<T> {
        let mut request = Message::new_method_call(DBUS, PATH, DBUS, method).ok()?;
        request.set_auto_start(false);
        if let Some(name) = name {
            request = request.append1(name);
        }
        let answer = (self.0)(request, TIMEOUT)?;
        if answer.msg_type() != MessageType::MethodReturn
            || answer.sender().as_deref() != Some(DBUS)
        {
            return None;
        }
        let value = answer.read1::<T>().ok()?;
        (!answer.iter_init().next()).then_some(value)
    }

    fn peer(&mut self, name: &'static str, expected: Option<&str>, pid: u32) -> Option<String> {
        let owner: String = self.query("GetNameOwner", Some(name))?;
        if !unique(&owner)
            || expected.is_some_and(|v| v != owner)
            || self.query::<u32>("GetConnectionUnixProcessID", Some(&owner))? != pid
            || self.query::<u32>("GetConnectionUnixUser", Some(&owner))? != 0
        {
            return None;
        }
        Some(owner)
    }
}

trait Clock {
    fn elapsed(&self) -> Duration;
    fn sleep(&mut self, duration: Duration);
    /// An adapter that has ended will never own the name.
    fn alive(&self, _pid: u32) -> bool {
        true
    }
}
impl Clock for Instant {
    fn elapsed(&self) -> Duration {
        Instant::elapsed(self)
    }
    fn sleep(&mut self, duration: Duration) {
        thread::sleep(duration)
    }
    fn alive(&self, pid: u32) -> bool {
        Path::new("/proc").join(pid.to_string()).exists()
    }
}

fn run<F: FnMut(Message, Duration) -> Option<Message>>(
    mut args: impl Iterator<Item = OsString>,
    uid: u32,
    files: &Files<'_>,
    connect: impl FnOnce() -> Option<F>,
    clock: &mut impl Clock,
) -> Option<()> {
    let main = pid(args.next()?.to_str()?)?;
    if uid != 0 || args.next().is_some() {
        return None;
    }
    let selected = files.selected()?;
    let mut bus = Bus(connect()?);
    let deadline = clock.elapsed().checked_add(LIMIT)?;
    // Only the initial absence of org.ofono permits another observation.
    loop {
        let present = bus.query::<bool>("NameHasOwner", Some(OFONO))?;
        let remaining = deadline.checked_sub(clock.elapsed())?;
        if present {
            break;
        }
        if remaining.is_zero() || !clock.alive(main) {
            return None;
        }
        clock.sleep(STEP.min(remaining));
    }
    let peer = bus.peer(OFONO, None, main)?;
    let active = files.committed()?;
    let mm = record(&active.1)?;
    if main == mm.pid || peer == mm.owner || bus.query::<String>("GetId", None)? != mm.bus {
        return None;
    }
    if let Some(daemon) = mm.daemon {
        if bus.query::<u32>("GetConnectionUnixProcessID", Some(DBUS))? != daemon {
            return None;
        }
    }
    bus.peer(MM, Some(mm.owner), mm.pid)?;
    if files.selected()? != selected || files.committed()? != active {
        return None;
    }
    bus.peer(MM, Some(mm.owner), mm.pid)?;
    bus.peer(OFONO, Some(&peer), main)?;
    // Re-read names after resolving the final credentials.
    (bus.query::<String>("GetNameOwner", Some(MM))? == mm.owner
        && bus.query::<String>("GetNameOwner", Some(OFONO))? == peer
        && files.selected()? == selected
        && files.committed()? == active)
        .then_some(())
}

fn main() -> ExitCode {
    // SAFETY: Linux geteuid has no preconditions or failure result.
    let uid = unsafe { libc::geteuid() };
    let files = Files {
        root: Path::new("/"),
        uid: 0,
    };
    if run(
        env::args_os().skip(1),
        uid,
        &files,
        connect,
        &mut Instant::now(),
    )
    .is_some()
    {
        ExitCode::SUCCESS
    } else {
        eprintln!("A22x native oFono ownership not confirmed");
        ExitCode::FAILURE
    }
}
