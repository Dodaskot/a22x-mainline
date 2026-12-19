// SPDX-License-Identifier: GPL-2.0-or-later
//! R1 admission evidence on one private connection, without claiming a name,
//! loading a unit, starting a service, consulting the environment or retrying.
//! A failed observation invalidates the entire capture, including the probe.
#![deny(unsafe_op_in_unsafe_fn)]
#![cfg(target_os = "linux")]
mod files;
mod wire;

use a22x_admission_native::{Bus, Daemon, Name, Owner, Result};
use dbus::channel::Channel;
use files::{Host, Linux, Node, Process};
use wire::{Identity, Session, Status, Wire};

const BAD: &str = "unverified-system-bus";
const BUSY: &str = "r1-names-busy";
const CHANGED: &str = "changed-system-bus";
const MANAGER_CHANGE: &str = "changed-systemd-owner";

/// A refused check names its place in the journal: the reason alone is
/// shared by many checks, and on another distribution one has to know which.
#[track_caller]
fn need(value: bool, error: &'static str) -> Result<()> {
    if !value {
        eprintln!(
            "a22x bus check refused ({error}) at {}",
            std::panic::Location::caller()
        );
    }
    value.then_some(()).ok_or(error)
}

struct Sample {
    identity: Identity,
    status: Status,
    process: Process,
}
impl Sample {
    fn owner(&self) -> Owner<'_> {
        Owner {
            name: &self.identity.owner,
            pid: self.identity.pid,
            uid: self.identity.uid,
        }
    }
    fn daemon(&self) -> Daemon<'_> {
        Daemon {
            load: &self.status.load,
            active: &self.status.active,
            // The unit's main process is the bus (dbus-daemon) or launches it
            // (dbus-broker); in both cases the bus is what it supervises.
            main_pid: if self.status.main_pid == self.identity.daemon
                || (self.process.broker && self.process.parent == self.status.main_pid)
            {
                self.identity.daemon
            } else {
                self.status.main_pid
            },
            kind: &self.status.kind,
            fragment: &self.status.fragment,
            // Only drop-ins from the package directory are accepted.
            drop_ins: self.status.drop_ins.first().map_or("", String::as_str),
            process: self.process.pid_dir,
            exe: self.process.exe,
        }
    }
}

/// A single sealed pre-selection or launcher observation. The source of
/// trusted_metadata is the file port, not a value supplied by the caller.
pub struct Snapshot {
    before: Sample,
    after: Sample,
}

/// Keep one private signal queue across both independent R1 snapshots.
/// A claim followed by a release can leave two identical Free snapshots.
/// No other consumer can read this channel, including during suspend.
#[must_use]
pub struct OwnershipWatch(Watch<Channel>);

struct Watch<L> {
    session: Session<L>,
    socket: Node,
    owner: Identity,
}

impl<L: Wire> Watch<L> {
    fn begin(host: &impl Host<Link = L>) -> Result<Self> {
        let socket = host.socket()?;
        need(socket.socket(), BAD)?;
        let mut session = Session::open(host.connect()?)?;
        let owner = session.identity()?;
        need(host.socket()? == socket, CHANGED)?;
        session.barrier(&owner.id)?;
        Ok(Self {
            session,
            socket,
            owner,
        })
    }

    fn confirm(mut self, host: &impl Host<Link = L>, evidence: Option<Bus<'_>>) -> Result<Self> {
        if let Some(bus) = evidence {
            need(
                bus.id == self.owner.id
                    && bus.daemon_pid == self.owner.daemon
                    && bus.systemd.iter().all(|peer| {
                        peer.name == self.owner.owner
                            && peer.pid == self.owner.pid
                            && peer.uid == self.owner.uid
                    }),
                CHANGED,
            )?;
        }
        // Resume drains the original queue, never reconnects or clears an
        // error. The barrier also sees signals still in transit on wake.
        self.session.resume()?;
        need(host.socket()? == self.socket, CHANGED)?;
        need(self.session.identity()? == self.owner, CHANGED)?;
        self.session.barrier(&self.owner.id)?;
        Ok(self)
    }
}

impl OwnershipWatch {
    pub fn begin() -> Result<Self> {
        Watch::begin(&Linux).map(Self)
    }

    /// Return the original subscription only on success. A failed
    /// observation cannot be retried on a partially drained channel.
    pub fn confirm(self, evidence: Bus<'_>) -> Result<Self> {
        self.0.confirm(&Linux, Some(evidence)).map(Self)
    }

    /// A late failure must not roll back an already published selection.
    pub fn finish(self) -> Result<()> {
        self.0.confirm(&Linux, None).map(drop)
    }
}

impl Snapshot {
    /// Use the fixed system address. An occupied R1 name is a terminal error.
    pub fn capture() -> Result<Self> {
        Self::capture_with(|_| Ok(())).map(|(snapshot, ())| snapshot)
    }

    /// The caller's trusted synchronous, read-only PID 1 probe shares the
    /// verified private connection. Use only bounded send_with_reply_and_block
    /// and NO_AUTO_START. Do not consume signals or change match rules.
    /// The connection is greeted explicitly, without Channel::register.
    pub fn capture_with<T>(probe: impl FnOnce(&Channel) -> Result<T>) -> Result<(Self, T)> {
        capture(&Linux, probe)
    }

    pub fn bus(&self) -> Bus<'_> {
        let a = &self.before;
        let b = &self.after;
        Bus {
            id: &a.identity.id,
            systemd: [a.owner(), b.owner()],
            daemon_pid: a.identity.daemon,
            daemon: [a.daemon(), b.daemon()],
            trusted_exe: a.process.binary.id,
            exe_size: a.process.binary.size,
            exe_stamp: a.process.binary.stamp,
            trusted_metadata: a.process.binary.trusted(),
            argv: &a.process.argv,
        }
    }

    pub fn mm_owner(&self) -> Name<'_> {
        self.before.identity.names[0].owner()
    }
    pub fn ofono_owner(&self) -> Name<'_> {
        self.before.identity.names[1].owner()
    }
    pub fn manager_activatable(&self) -> bool {
        self.before.identity.names[0].activatable
    }
    pub fn adapter_activatable(&self) -> bool {
        self.before.identity.names[1].activatable
    }
}

fn capture<H: Host, T>(
    host: &H,
    probe: impl FnOnce(&H::Link) -> Result<T>,
) -> Result<(Snapshot, T)> {
    let path = host.socket()?;
    need(path.socket(), BAD)?;
    let mut conn = Session::open(host.connect()?)?;
    let identity = conn.identity()?;
    let status = conn.status(&identity)?;
    let process = host.process(identity.daemon)?;
    process.verify()?;
    need(
        status.main_pid == identity.daemon || (process.broker && process.parent == status.main_pid),
        BAD,
    )?;
    let before = Sample {
        identity,
        status,
        process,
    };
    need(host.socket()? == path, CHANGED)?;
    conn.barrier(&before.identity.id)?;
    let result = probe(conn.link())?;
    conn.resume()?;
    let identity = conn.identity()?;
    need(identity.owner == before.identity.owner, MANAGER_CHANGE)?;
    need(
        identity == before.identity && host.socket()? == path,
        CHANGED,
    )?;
    let process = host.process(identity.daemon)?;
    process.verify()?;
    need(before.process == process, CHANGED)?;
    // Only the pinned unique destination can receive the second query.
    let status = conn.status(&identity)?;
    need(before.status == status && host.socket()? == path, CHANGED)?;
    conn.barrier(&identity.id)?;
    let after = Sample {
        identity,
        status,
        process,
    };
    Ok((Snapshot { before, after }, result))
}

#[cfg(test)]
mod tests;
