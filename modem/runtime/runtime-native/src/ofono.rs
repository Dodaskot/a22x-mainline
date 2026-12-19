// SPDX-License-Identifier: GPL-2.0-or-later
//! R1 MM accepts one oFono owner per lifetime. Losing the name moves it
//! to Retiring, never back to Waiting. The volatile ticket is spent even if
//! exec or the owner subsequently fails. Only another MM invocation gets
//! another ticket. The owner alone validates generations and owns active.v1.
use super::{BUS, Result, System, need};
use a22x_admission_native::{Guards, Mark};
use a22x_platform_native::Identity;
use a22x_provider_native::{Systemctl, unit_fields};
use std::fs::{File, OpenOptions, symlink_metadata};
use std::io::ErrorKind;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

const UNIT: &str = "a22x-modemd.service";
const ACTIVE: &str = "var/lib/a22x-ofono-native/active.v1";
const FIELDS: [&str; 10] = [
    "Id",
    "LoadState",
    "ActiveState",
    "SubState",
    "MainPID",
    "ControlPID",
    "InvocationID",
    "NRestarts",
    "NeedDaemonReload",
    "Result",
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Prepare,
    Retire,
}

impl Action {
    fn guards(self, observed: Guards) -> Result<()> {
        use Mark::{Absent, Present};
        let expected = Guards {
            mm_pending: Absent,
            inbox_entry: Absent,
            confirming: Absent,
            archive_pending: Absent,
            prepared: Absent,
            active: if self == Self::Prepare {
                Absent
            } else {
                Present
            },
        };
        need(observed == expected, "ofono-transition-guards")
    }
}

#[derive(PartialEq, Eq)]
struct Manager {
    pid: String,
    invocation: String,
}

impl Manager {
    fn parse(fields: [String; 10]) -> Result<Self> {
        let [
            id,
            loaded,
            active,
            sub,
            pid,
            control,
            invocation,
            restarts,
            reload,
            result,
        ] = fields;
        need(
            id == UNIT
                && loaded == "loaded"
                && active == "active"
                && sub == "running"
                && control == "0"
                && restarts.parse::<u32>().is_ok()
                && reload == "no"
                && result == "success"
                && pid
                    .parse::<u32>()
                    .is_ok_and(|v| (2..u32::MAX).contains(&v) && pid == v.to_string())
                && invocation.len() == 32
                && invocation.bytes().any(|b| b != b'0')
                && invocation
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "ofono-mm-invocation",
        )?;
        Ok(Self { pid, invocation })
    }
    fn ticket(&self) -> String {
        format!("a22x-ofono-prepare.{}", self.invocation)
    }
}

/// Keep both files open through the second check. A positive marker lookup
/// alone does not establish a regular, private file or its continued identity.
struct Pinned {
    _held: File,
    identity: Identity,
}

impl Pinned {
    fn inspect(file: File, ticket: bool) -> Result<Self> {
        let m = file.metadata().map_err(|_| "ofono-record-stat")?;
        need(
            m.uid() == 0
                && m.gid() == 0
                && m.nlink() == 1
                && m.mode() == 0o100600
                && if ticket {
                    m.len() == 0
                } else {
                    (1..=320).contains(&m.len())
                },
            "ofono-record-metadata",
        )?;
        Ok(Self {
            _held: file,
            identity: Identity::from(&m),
        })
    }
}

struct Records {
    active: Pinned,
    ticket: Pinned,
}

impl Records {
    fn ids(&self) -> (Identity, Identity) {
        (self.active.identity, self.ticket.identity)
    }
}

pub(super) struct Gate {
    action: Action,
    manager: Manager,
    run: File,
    records: Option<Records>,
}

fn under_run(run: &File, manager: &Manager) -> String {
    format!("/proc/self/fd/{}/{}", run.as_raw_fd(), manager.ticket())
}

fn active_records(system: &System, manager: &Manager) -> Result<Records> {
    let path = format!("run/{}", manager.ticket());
    Ok(Records {
        active: Pinned::inspect(system.root.open(ACTIVE)?, false)?,
        ticket: Pinned::inspect(system.root.open(&path)?, true)?,
    })
}

fn same_run(first: &File, current: &File) -> Result<()> {
    let first = first.metadata().map_err(|_| "ofono-run-stat")?;
    let current = current.metadata().map_err(|_| "ofono-run-stat")?;
    // /run may change while observing PID1. Only its inode must stay put.
    need(
        first.dev() == current.dev() && first.ino() == current.ino(),
        "ofono-run-changed",
    )
}

fn reserve(system: &System, run: &File, manager: &Manager) -> Result<()> {
    // Bind creation to the verified /run descriptor. Never truncate,
    // overwrite or unlink an earlier reservation, including after failure.
    let created = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(under_run(run, manager))
        .map_err(|_| "ofono-prepare-spent")?;
    let pinned = Pinned::inspect(created, true)?;
    let named = Pinned::inspect(
        system.root.open(&format!("run/{}", manager.ticket()))?,
        true,
    )?;
    need(pinned.identity == named.identity, "ofono-ticket-changed")
}

impl Gate {
    pub(super) fn begin(system: &System, action: Action) -> Result<Self> {
        let fields = unit_fields(&mut Systemctl, UNIT, &FIELDS).map_err(|_| "ofono-mm-unit")?;
        let manager = Manager::parse(fields)?;
        let run = system.root.open_dir("run")?;
        action.guards(a22x_guard_snapshot_native::capture()?)?;
        let records = match action {
            Action::Prepare => {
                need(
                    symlink_metadata(under_run(&run, &manager))
                        .is_err_and(|e| e.kind() == ErrorKind::NotFound),
                    "ofono-prepare-spent",
                )?;
                None
            }
            Action::Retire => Some(active_records(system, &manager)?),
        };
        Ok(Self {
            action,
            manager,
            run,
            records,
        })
    }

    pub(super) fn finish(
        self,
        system: &System,
        argv: &[&str],
        verify: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let other = Self::begin(system, self.action)?;
        same_run(&self.run, &other.run)?;
        let window = |gate: &Self| gate.records.as_ref().map(Records::ids);
        verify()?;
        authorize(
            self.action,
            &self.manager,
            &other.manager,
            window(&self),
            window(&other),
            argv,
            || reserve(system, &self.run, &self.manager),
        )?;
        self.action.guards(a22x_guard_snapshot_native::capture()?)
    }
}

fn authorize<T: Eq>(
    action: Action,
    first: &Manager,
    last: &Manager,
    before: Option<T>,
    after: Option<T>,
    argv: &[&str],
    reserve: impl FnOnce() -> Result<()>,
) -> Result<()> {
    need(first == last && before == after, "ofono-lifetime-changed")?;
    match action {
        // prepare_args already checks the exact bus, unique name and client.
        // Tie its MM PID to both PID1 captures before spending the ticket.
        Action::Prepare => {
            let [
                "--prepare",
                "--bus-socket",
                BUS,
                "--mm-owner",
                _,
                "--mm-pid",
                pid,
                "--client-uid",
                _,
            ] = argv
            else {
                return Err("ofono-prepare-lifetime");
            };
            need(
                before.is_none() && *pid == first.pid,
                "ofono-prepare-lifetime",
            )?;
            reserve()
        }
        Action::Retire => need(
            before.is_some()
                && argv == ["--retire", "--bus-socket", BUS, "--acknowledge-quiescent"],
            "ofono-retire-lifetime",
        ),
    }
}

#[cfg(test)]
#[path = "ofono_tests.rs"]
mod tests;
