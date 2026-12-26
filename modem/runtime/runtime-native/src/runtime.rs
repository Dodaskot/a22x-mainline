// SPDX-License-Identifier: GPL-2.0-or-later
//! One explicit native release. A failed operation is final for this process.
#![forbid(unsafe_code)]
use a22x_bus_snapshot_native::OwnershipWatch;
use a22x_provider_native::{Systemctl, unit_fields};
use a22x_runtime_native::{Result, SELECTOR, Snapshot, System, need};
use a22x_selector::{
    Dir,
    native_r::{Action, Admission, Phase, Record, Runtime},
};
use std::cell::Cell;
use std::fs::{File, Metadata};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitCode};

mod again;
mod ofono;
mod selection_window;

const PROGRAM: &str = "/run/a22x/libexec/a22x-runtime";
const KICK: &str = "/run/a22x-selected/lib/a22x-modem/a22x-sim2-kick";
const MM: &str = a22x_mm_launch_native::ENTRY;
const CONTEXT: &str = a22x_mm_launch_native::ROOT;
const OWNER: &str = "/run/a22x-selected/libexec/a22x-ofono/a22x-ofono-owner";
const BUS: &str = "/run/dbus/system_bus_socket";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Operation {
    Prepare,
    Selection(Action),
    Module,
    Kick,
    OfonoPrepare,
    OfonoRetire,
}

fn parse(args: &[&str]) -> Result<Operation> {
    match args {
        [PROGRAM, "prepare"] => Ok(Operation::Prepare),
        [PROGRAM, "check-module"] => Ok(Operation::Module),
        [PROGRAM, "sim2-kick"] => Ok(Operation::Kick),
        [PROGRAM, "ofono-prepare"] => Ok(Operation::OfonoPrepare),
        [PROGRAM, "ofono-retire"] => Ok(Operation::OfonoRetire),
        [PROGRAM, one] => Action::parse(&[one]).map(Operation::Selection),
        _ => Err("runtime-arguments"),
    }
}

struct Gate<'a> {
    system: &'a System,
    previous: Cell<Option<Phase>>,
    owners: selection_window::Window<OwnershipWatch>,
}

fn transition(prior: Option<Phase>, phase: Phase) -> Result<()> {
    need(
        matches!(
            (prior, phase),
            (None, Phase::Review) | (Some(Phase::Review), Phase::Publish)
        ),
        "selection-phase",
    )
}
impl Admission for Gate<'_> {
    fn check(&self, phase: Phase, record: &Record<'_>) -> Result<[u8; 32]> {
        self.owners.capture(|watch| {
            transition(self.previous.replace(Some(phase)), phase)?;
            let approved = a22x_release_pins::parse(&self.system.platform.catalog)?
                .select(record.source, record.manifest)?;
            need(approved == *record, "selection-record")?;
            let snapshot = Snapshot::capture(self.system)?;
            let view = snapshot.view();
            let proof = view.before_selection(record.mm_launch, record.ready)?;
            Ok((watch.confirm(view.bus)?, proof))
        })
    }
}

fn identity(left: &Metadata, right: &Metadata) -> bool {
    left.dev() == right.dev()
        && left.ino() == right.ino()
        && left.len() == right.len()
        && left.ctime() == right.ctime()
        && left.ctime_nsec() == right.ctime_nsec()
}

fn manager() -> Result<[String; 2]> {
    unit_fields(
        &mut Systemctl,
        "a22x-modemd.service",
        &["MainPID", "ActiveState"],
    )
    .map_err(|_| "manager-unit")
}

fn matches_argv(raw: &[u8]) -> bool {
    let parts: Vec<_> = raw.split(|&v| v == 0).collect();
    let [path, mode, run, value, empty] = parts.as_slice() else {
        return false;
    };
    if *path != MM.as_bytes() || *mode != b"--service" || *run != b"--run-ns" || !empty.is_empty() {
        return false;
    }
    std::str::from_utf8(value)
        .is_ok_and(|v| v.parse::<u64>().is_ok_and(|n| n > 0 && n.to_string() == v))
}

fn status(system: &System, receipt: &[u8]) -> Result<Vec<u8>> {
    let [pid, state] = manager()?;
    need(
        matches!(
            state.as_str(),
            "active"
                | "inactive"
                | "failed"
                | "activating"
                | "deactivating"
                | "reloading"
                | "maintenance"
                | "refreshing"
        ),
        "manager-state",
    )?;
    let n = pid.parse::<u32>().map_err(|_| "manager-pid")?;
    need(n.to_string() == pid, "manager-pid")?;
    let mut matched = false;
    if n > 1 && state == "active" {
        let path = format!("/proc/{n}/exe");
        let before = std::fs::metadata(&path).map_err(|_| "manager-exe")?;
        let mut raw = Vec::new();
        File::open(format!("/proc/{n}/cmdline"))
            .map_err(|_| "manager-cmdline")?
            .take(512)
            .read_to_end(&mut raw)
            .map_err(|_| "manager-cmdline")?;
        let actual = system
            .root
            .open(&MM[1..])?
            .metadata()
            .map_err(|_| "manager-entry")?;
        let after = std::fs::metadata(&path).map_err(|_| "manager-exe")?;
        matched = matches_argv(&raw) && identity(&before, &actual) && identity(&before, &after);
    }
    let loaded = system.module().is_ok();
    need(manager()? == [pid, state.clone()], "manager-changed")?;
    let prefix = receipt.strip_suffix(b"}\n").ok_or("selection-json")?;
    let mut result = prefix.to_vec();
    writeln!(
        result,
        ",\"n086_loaded\":{loaded},\"daemon_state\":\"{state}\",\"daemon_path_matches\":{matched}}}"
    )
    .map_err(|_| "runtime-report")?;
    Ok(result)
}

fn transfer_owner(fd: File, args: &[&str]) -> Result<Vec<u8>> {
    let _ = Command::new(format!("/proc/self/fd/{}", fd.as_raw_fd()))
        .arg0(OWNER)
        .args(args)
        .env_clear()
        .env("A22X_RUNTIME", CONTEXT)
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LANG", "C")
        .exec();
    Err("runtime-exec")
}

fn dispatch_selected(
    program: &str,
    fd: i32,
    args: &[&str],
    launch_owner: impl FnOnce() -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    need(fd > 2, "bad-program-fd")?;
    match program {
        OWNER => launch_owner(),
        // R1 already assigns secondary startup to MM. The legacy timer's
        // restart would invalidate the live pair or interrupt its admission.
        // Report the selected role only, even when MM is still waiting.
        KICK if args.is_empty() => Ok(
            b"event=sim2-startup-role mode=native-r role=mm-secondary-start restart=none network=unchecked\n"
                .to_vec(),
        ),
        _ => Err("selected-program-role"),
    }
}

/// Keep the same executable pinned while querying the live MM owner.
/// A lost connection can leave the outcome unknown. No exec is retried.
fn selected_program(
    system: &System,
    runtime: &Runtime<'_>,
    action: Option<ofono::Action>,
    plan: impl FnOnce() -> Result<Vec<String>>,
) -> Result<Vec<u8>> {
    let program = if action.is_some() { OWNER } else { KICK };
    need(
        std::env::var_os("A22X_RUNTIME").as_deref() == Some(std::ffi::OsStr::new(CONTEXT)),
        "selected-program-origin",
    )?;
    system.module()?;
    let path = &program[1..];
    let held = system.root.open(path)?;
    let before = held.metadata().map_err(|_| "selected-program-stat")?;
    let receipt = runtime.inspect_selected()?;
    let gate = action
        .map(|op| ofono::Gate::begin(system, op))
        .transpose()?;
    let args = plan()?;
    if gate.is_some() {
        need(runtime.inspect_selected()? == receipt, "selection-changed")?;
        system.module()?;
    }
    let verify = || {
        let after = system
            .root
            .open(path)?
            .metadata()
            .map_err(|_| "selected-program-stat")?;
        need(
            identity(&before, &after) && before.mode() == 0o100755,
            "selected-program-replaced",
        )?;
        system.platform.recheck(&system.root)
    };
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    if let Some(gate) = gate {
        gate.finish(system, &args, verify)?;
    } else {
        verify()?;
    }
    dispatch_selected(program, held.as_raw_fd(), &args, || {
        transfer_owner(held, &args)
    })
}

fn prepare_args(mut argv: Vec<String>) -> Result<Vec<String>> {
    let [
        path,
        action,
        socket,
        bus,
        mm,
        name,
        pid_key,
        pid,
        client_key,
        client,
    ] = &argv[..]
    else {
        return Err("prepare-argument-count");
    };
    let decimal = |text: &str, low| {
        text.parse::<u32>()
            .is_ok_and(|n| n >= low && n < u32::MAX && n.to_string() == text)
    };
    need(
        path == OWNER
            && action == "--prepare"
            && socket == "--bus-socket"
            && bus == BUS
            && mm == "--mm-owner"
            && name.strip_prefix(":1.").is_some_and(|id| decimal(id, 0))
            && pid_key == "--mm-pid"
            && decimal(pid, 2)
            && client_key == "--client-uid"
            && decimal(client, 1),
        "prepare-arguments",
    )?;
    argv.remove(0);
    Ok(argv)
}

fn run(operation: Operation) -> Result<Vec<u8>> {
    let system = System::open(SELECTOR)?;
    if operation == Operation::Selection(Action::Select) {
        let count = a22x_runtime_native::leftovers::retire(Path::new("/"), 0)?;
        if count != 0 {
            eprintln!("a22x runtime: {count} unfinished operations set aside");
        }
    }
    // Provision runs before dbus.service. Only the R1 select transaction
    // needs a continuous watch while validating and staging the release.
    let selecting = operation == Operation::Selection(Action::Select);
    let dir = Dir::open(Path::new("/"), 0)?;
    let gate = Gate {
        system: &system,
        previous: Cell::new(None),
        owners: selection_window::Window::begin(selecting, OwnershipWatch::begin)?,
    };
    let runtime = Runtime {
        root: &dir,
        pins: system.platform.pins,
        media: system.platform.media,
        admission: &gate,
    };
    let mut out = Vec::new();
    match operation {
        Operation::Prepare => {
            let root = a22x_provision_native::Root::open(Path::new("/"), 0)?;
            root.prepare(true, &mut a22x_provision_native::SystemGroup::new())?;
        }
        Operation::Module => {
            system.module()?;
            runtime.inspect_selected()?;
        }
        Operation::Selection(action) => {
            let raw = runtime.execute(action)?;
            if action == Action::Select {
                need(
                    gate.previous.get() == Some(Phase::Publish),
                    "incomplete-selection",
                )?;
            } else if action == Action::Status {
                out = status(&system, &raw)?;
            } else {
                out = raw;
            }
        }
        Operation::Kick => out = selected_program(&system, &runtime, None, || Ok(Vec::new()))?,
        Operation::OfonoPrepare => {
            out = selected_program(&system, &runtime, Some(ofono::Action::Prepare), || {
                prepare_args(a22x_ofono_prepare_native::capture()?.argv())
            })?;
        }
        Operation::OfonoRetire => {
            out = selected_program(&system, &runtime, Some(ofono::Action::Retire), || {
                // The owner will independently compare its durable record to
                // both generations, the bus owner and its outstanding operations.
                a22x_ofono_prepare_native::retirement()?;
                Ok(["--retire", "--bus-socket", BUS, "--acknowledge-quiescent"]
                    .map(str::to_owned)
                    .to_vec())
            })?;
        }
    }
    system.platform.recheck(&system.root)?;
    if selecting {
        gate.owners.finish(OwnershipWatch::finish)?;
    }
    Ok(out)
}

fn cli() -> Result<()> {
    let args: Vec<_> = std::env::args_os().collect();
    let args: Vec<_> = args
        .iter()
        .map(|a| a.to_str().ok_or("bad-argument"))
        .collect::<Result<_>>()?;
    let operation = parse(&args)?;
    let result = again::persist(&mut again::Boot::new(), again::Kind::of(operation), || {
        run(operation)
    })?;
    if !result.is_empty() {
        std::io::stdout()
            .write_all(&result)
            .map_err(|_| "report-io")?;
    }
    Ok(())
}

fn main() -> ExitCode {
    match cli() {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            eprintln!("a22x runtime refused ({reason})");
            ExitCode::from(73)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_timer_reports_only_the_mm_role_without_exec() {
        assert_eq!(parse(&[PROGRAM, "sim2-kick"]), Ok(Operation::Kick));
        let event = dispatch_selected(KICK, 3, &[], || panic!("timer executed a process")).unwrap();
        assert_eq!(
            event.as_slice(),
            b"event=sim2-startup-role mode=native-r role=mm-secondary-start restart=none network=unchecked\n"
        );
    }

    #[test]
    fn invalid_descriptor_or_alternate_kick_cannot_dispatch() {
        let forbidden = || -> Result<Vec<u8>> { panic!("unexpected exec") };
        for fd in [-1, 0, 1, 2] {
            for path in [KICK, OWNER] {
                assert_eq!(
                    dispatch_selected(path, fd, &[], forbidden),
                    Err("bad-program-fd")
                );
            }
        }
        for option in ["--prepare", "--retire", "try-restart", "boot"] {
            assert!(parse(&[PROGRAM, "sim2-kick", option]).is_err());
            assert_eq!(
                dispatch_selected(KICK, 3, &[option], forbidden),
                Err("selected-program-role")
            );
        }
        for path in ["", "a22x-sim2-kick", "/usr/bin/python3"] {
            assert!(dispatch_selected(path, 3, &[], forbidden).is_err());
        }
    }

    #[test]
    fn owner_failure_never_becomes_a_timer_report() {
        for action in ["--prepare", "--retire"] {
            let result = dispatch_selected(OWNER, 3, &[action], || Err("runtime-exec"));
            assert_eq!(result, Err("runtime-exec"));
        }
    }

    #[test]
    fn exact_entry_and_action_only() {
        for value in [
            "prepare",
            "select",
            "verify",
            "status",
            "check-module",
            "sim2-kick",
            "ofono-prepare",
            "ofono-retire",
        ] {
            assert!(parse(&[PROGRAM, value]).is_ok());
            assert!(parse(&[PROGRAM, value, "boot"]).is_err());
            assert!(parse(&["runtime", value]).is_err());
        }
        for args in [
            vec![],
            vec![PROGRAM],
            vec![PROGRAM, "mm-exec"],
            vec![PROGRAM, "--retire"],
            vec![PROGRAM, "ofono-retire", "--acknowledge-quiescent"],
            vec![PROGRAM, "ofono-discard"],
            vec![PROGRAM, "--root", "/"],
            vec![PROGRAM, "fallback"],
        ] {
            assert!(parse(&args).is_err());
        }
    }
    #[test]
    fn no_caller_supplied_or_alternate_owner_arguments() {
        let expected = [
            OWNER,
            "--prepare",
            "--bus-socket",
            BUS,
            "--mm-owner",
            ":1.19",
            "--mm-pid",
            "123",
            "--client-uid",
            "1100",
        ];
        let argv = || expected.map(str::to_string).to_vec();
        assert_eq!(prepare_args(argv()).unwrap(), expected[1..]);
        for (i, bad) in [
            (0, "/tmp/owner"),
            (1, "--service"),
            (2, "--address"),
            (3, "/tmp/dbus"),
            (4, "--pid"),
            (5, "org.freedesktop.ModemManager1"),
            (5, ":1.01"),
            (6, "--pid"),
            (7, "1"),
            (7, "00"),
            (7, "4\0"),
            (8, "--uid"),
            (9, "-1"),
            (9, "0"),
            (9, "4294967295"),
        ] {
            let mut args = argv();
            args[i] = bad.to_string();
            assert!(prepare_args(args).is_err());
        }
        let mut extra = argv();
        extra.push("--service".into());
        assert!(prepare_args(extra).is_err());
        assert!(parse(&[PROGRAM, "ofono-prepare", "--client-uid", "1000"]).is_err());
    }
    #[test]
    fn gate_requires_exact_order() {
        for a in [None, Some(Phase::Review), Some(Phase::Publish)] {
            assert_eq!(transition(a, Phase::Review).is_ok(), a.is_none());
            assert_eq!(
                transition(a, Phase::Publish).is_ok(),
                a == Some(Phase::Review)
            );
        }
    }
    #[test]
    fn an_argument_containing_the_path_is_not_the_daemon() {
        let args = |v: &str| format!("{MM}\0--service\0--run-ns\0{v}\0");
        assert!(matches_argv(args("41333789012").as_bytes()));
        for invalid in [
            "",
            "0",
            "01",
            "-1",
            "1\0x",
            "1 ",
            "+1",
            "18446744073709551616",
        ] {
            assert!(!matches_argv(args(invalid).as_bytes()));
        }
        assert!(!matches_argv(format!("other\0{}", args("3")).as_bytes()));
        assert!(!matches_argv(args("1").trim_end_matches('\0').as_bytes()));
    }
}
