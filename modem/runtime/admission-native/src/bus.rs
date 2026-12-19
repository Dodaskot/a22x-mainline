// SPDX-License-Identifier: GPL-2.0-or-later
use crate::{Result, Transcript, require};

pub const DEBIAN_MM: &str = "6f31e0d8a0ee5d95fc6f4d2efa54321ee7bddc034fda8d3128ed06c97ad5ead9";
pub const DEBIAN_FILE: &str =
    "/usr/share/dbus-1/system-services/org.freedesktop.ModemManager1.service";
pub const STOCK_MM: &str = "ModemManager.service";
pub const MM_ALIAS: &str = "dbus-org.freedesktop.ModemManager1.service";
pub const STOCK_OFONO: &str = "ofono.service";
const DIRECTORIES: [&str; 12] = [
    "/etc/systemd/system.control",
    "/run/systemd/system.control",
    "/run/systemd/transient",
    "/run/systemd/generator.early",
    "/etc/systemd/system",
    "/etc/systemd/system.attached",
    "/run/systemd/system",
    "/run/systemd/system.attached",
    "/run/systemd/generator",
    "/usr/local/lib/systemd/system",
    "/usr/lib/systemd/system",
    "/run/systemd/generator.late",
];

/// The owner is the unique connection observed before and after the query.
/// A well-known name or a PID alone is insufficient.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Owner<'a> {
    pub name: &'a str,
    pub pid: u32,
    pub uid: u32,
}
impl Owner<'_> {
    pub(crate) fn check(self, pid: u32, out: &mut Transcript) -> Result<()> {
        let n = self.name.strip_prefix(":1.").ok_or("bad-unique-name")?;
        require(
            !n.is_empty()
                && n.len() <= 10
                && (n == "0" || !n.starts_with('0'))
                && n.bytes().all(|b| b.is_ascii_digit())
                && n.parse::<u32>().is_ok(),
            "bad-unique-name",
        )?;
        require(
            self.uid == 0 && self.pid == pid && pid != 0,
            "wrong-service-owner",
        )?;
        out.field(self.name);
        out.number(pid.into());
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Name<'a> {
    Unknown,
    Free,
    Taken(Owner<'a>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FileId {
    pub dev: u64,
    pub ino: u64,
}
impl FileId {
    fn bind(self, out: &mut Transcript) -> Result<()> {
        require(self.ino != 0, "missing-file-id")?;
        out.number(self.dev);
        out.number(self.ino);
        Ok(())
    }
}

/// Raw non-secret fields of the dbus.service observation, captured twice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Daemon<'a> {
    pub load: &'a str,
    pub active: &'a str,
    pub main_pid: u32,
    pub kind: &'a str,
    pub fragment: &'a str,
    pub drop_ins: &'a str,
    pub process: FileId,
    pub exe: FileId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Bus<'a> {
    pub id: &'a str,
    pub systemd: [Owner<'a>; 2],
    pub daemon_pid: u32,
    pub daemon: [Daemon<'a>; 2],
    pub trusted_exe: FileId,
    pub exe_size: u64,
    pub exe_stamp: u64,
    /// Root-owned regular executable, trusted parents, mode and link count.
    pub trusted_metadata: bool,
    pub argv: &'a [u8],
}

fn flags(argv: &[u8]) -> Result<u8> {
    let error = "unverified-system-bus";
    require(argv.len() <= 1024, error)?;
    let args = argv.strip_suffix(&[0]).ok_or(error)?;
    let mut args = args.split(|b| *b == 0);
    match args.next() {
        // argv[0] is a name only (Ubuntu's unit passes "@dbus-daemon");
        // the program itself is compared by its executable.
        Some(b"/usr/bin/dbus-daemon" | b"dbus-daemon" | b"@dbus-daemon") => {}
        // dbus-broker: its launcher's options; the unit is checked instead.
        Some(
            b"/usr/bin/dbus-broker"
            | b"dbus-broker"
            | b"/usr/bin/dbus-broker-launch"
            | b"dbus-broker-launch",
        ) => return Ok(64),
        _ => return Err(error),
    }
    let mut flags = 0;
    for arg in args {
        let bit = match arg {
            b"--system" => 1,
            b"--address=systemd:" => 2,
            b"--systemd-activation" => 4,
            b"--nofork" => 8,
            b"--nopidfile" => 16,
            b"--syslog-only" => 32,
            _ => return Err(error),
        };
        require(flags & bit == 0, error)?;
        flags |= bit;
    }
    require(flags & 7 == 7, error)?;
    Ok(flags)
}

/// A unit file of the distribution's packages, not of the administrator.
fn vendor(path: &str) -> bool {
    ["/usr/lib/systemd/system/", "/lib/systemd/system/"]
        .iter()
        .any(|dir| {
            path.strip_prefix(dir)
                .is_some_and(|rest| !rest.is_empty() && !rest.contains(".."))
        })
}

impl Bus<'_> {
    pub(crate) fn verify(self, out: &mut Transcript) -> Result<()> {
        let error = "unverified-system-bus";
        require(
            self.id.len() == 32
                && self.id.bytes().all(|b| b.is_ascii_hexdigit())
                && self.id.bytes().any(|b| b != b'0'),
            error,
        )?;
        out.field(self.id);
        require(self.systemd[0] == self.systemd[1], "changed-systemd-owner")?;
        self.systemd[0].check(1, out)?;
        let d = self.daemon[0];
        require(
            self.daemon_pid > 1
                && d == self.daemon[1]
                && d.main_pid == self.daemon_pid
                && d.load == "loaded"
                && d.active == "active"
                // dbus-broker on newer systemd: notify-reload.
                && matches!(d.kind, "notify" | "notify-reload")
                && vendor(d.fragment)
                && (d.drop_ins.is_empty() || vendor(d.drop_ins))
                && self.trusted_metadata
                && d.exe == self.trusted_exe,
            error,
        )?;
        out.number(self.daemon_pid.into());
        d.process.bind(out)?;
        d.exe.bind(out)?;
        require(self.exe_size > 0 && self.exe_stamp > 0, error)?;
        out.number(self.exe_size);
        out.number(self.exe_stamp);
        out.field([flags(self.argv)?]);
        Ok(())
    }
    pub(crate) fn service(self, owner: Owner<'_>, pid: u32, out: &mut Transcript) -> Result<()> {
        require(
            pid > 1 && pid != self.daemon_pid && owner.name != self.systemd[0].name,
            "conflicting-service-owner",
        )?;
        owner.check(pid, out)
    }
}

/// Only a previously verified single-link root-owned /dev/null symlink
/// under trusted parents may be represented as Masked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileState<'a> {
    Unknown,
    Absent,
    Masked(&'a str),
    /// Only for the MM alias: a previously verified single-link root-owned
    /// symlink at this path whose target names ModemManager.service, as an
    /// enabled distribution package leaves it (Mobian). Valid only while the
    /// manager itself is Masked; systemd then resolves it to that mask.
    NamesManager(&'a str),
    Other,
}

/// systemd's DropInPaths of a masked stock unit: each path a `.conf` in
/// `<unit directory>/<stock name>.d`. systemd never starts a masked unit,
/// so the files are inert. An unmasked stock unit has none.
fn inert_drop_ins(paths: &str, names: &[&str]) -> bool {
    paths.is_empty()
        || paths.split(' ').all(|path| {
            path.rsplit_once('/').is_some_and(|(dir, leaf)| {
                leaf.len() > ".conf".len()
                    && leaf.ends_with(".conf")
                    && dir.rsplit_once('/').is_some_and(|(folder, stem)| {
                        DIRECTORIES.contains(&folder)
                            && stem
                                .strip_suffix(".d")
                                .is_some_and(|unit| names.contains(&unit))
                    })
            })
        })
}
/// `drop_ins` exclude the type-wide drop-ins a collector verified
/// (crate::drop_in); any other path is judged here.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StockUnit<'a> {
    pub file: FileState<'a>,
    pub id: &'a str,
    pub load: &'a str,
    pub active: &'a str,
    pub fragment: &'a str,
    pub drop_ins: &'a str,
}

/// The distribution's own provider units. Only these may carry drop-ins,
/// and only while masked; R1's own units never do.
const STOCK_NAMES: [&str; 3] = [STOCK_MM, MM_ALIAS, STOCK_OFONO];

impl StockUnit<'_> {
    pub(crate) fn verify(self, name: &str, out: &mut Transcript) -> Result<()> {
        let reason = "competing-stock-unit";
        require(self.id == name && self.active == "inactive", reason)?;
        match self.file {
            FileState::Absent => require(
                self.load == "not-found" && self.fragment.is_empty() && self.drop_ins.is_empty(),
                reason,
            )?,
            FileState::Masked(path) => {
                let (folder, unit) = path.rsplit_once('/').ok_or(reason)?;
                require(
                    self.load == "masked"
                        && self.fragment == path
                        && unit == name
                        && DIRECTORIES.contains(&folder)
                        && (self.drop_ins.is_empty()
                            || STOCK_NAMES.contains(&name)
                                && inert_drop_ins(self.drop_ins, &[name])),
                    reason,
                )?;
            }
            _ => return Err(reason),
        }
        out.field(self.fragment);
        Ok(())
    }

    /// The MM alias: as any stock unit, or the enabled distribution alias
    /// which follows the masked manager. systemd reports it inactive with
    /// load "error" (or "masked") and the manager's mask as its fragment.
    /// The transcript field is that fragment: never "" (absent) and never
    /// a path ending in the alias's own name (masked).
    fn verify_alias(self, manager: &StockUnit<'_>, out: &mut Transcript) -> Result<()> {
        let FileState::NamesManager(path) = self.file else {
            return self.verify(MM_ALIAS, out);
        };
        let reason = "competing-stock-unit";
        let FileState::Masked(mask) = manager.file else {
            return Err(reason);
        };
        let (folder, unit) = path.rsplit_once('/').ok_or(reason)?;
        require(
            self.id == MM_ALIAS
                && self.active == "inactive"
                && matches!(self.load, "error" | "masked")
                && self.fragment == mask
                && manager.fragment == mask
                && unit == MM_ALIAS
                && DIRECTORIES.contains(&folder)
                && inert_drop_ins(self.drop_ins, &[STOCK_MM, MM_ALIAS]),
            reason,
        )?;
        out.field(self.fragment);
        Ok(())
    }
}

/// Descriptor is independently observed in the full activation search path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Activation<'a> {
    Unknown,
    Absent,
    Single { path: &'a str, sha256: &'a str },
    Multiple,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Stock<'a> {
    pub manager: StockUnit<'a>,
    pub alias: StockUnit<'a>,
    pub adapter: StockUnit<'a>,
    pub manager_descriptor: Activation<'a>,
    pub adapter_descriptor: Activation<'a>,
    pub manager_activatable: Option<bool>,
    pub adapter_activatable: Option<bool>,
}

impl Stock<'_> {
    pub(crate) fn verify(self, out: &mut Transcript) -> Result<()> {
        self.manager.verify(STOCK_MM, out)?;
        self.alias.verify_alias(&self.manager, out)?;
        self.adapter.verify(STOCK_OFONO, out)?;
        require(
            self.adapter_descriptor == Activation::Absent
                && self.adapter_activatable == Some(false),
            "activatable-org.ofono",
        )?;
        let active = match self.manager_descriptor {
            Activation::Absent => false,
            Activation::Single {
                path: DEBIAN_FILE,
                sha256: DEBIAN_MM,
            } => {
                // The supervised native adapter additionally requires the
                // exact Debian mask and no competing alias on disk. The
                // enabled package's alias names that masked manager.
                require(
                    matches!(
                        self.manager.file,
                        FileState::Masked(
                            "/etc/systemd/system/ModemManager.service"
                                | "/run/systemd/system/ModemManager.service"
                        )
                    ) && matches!(
                        self.alias.file,
                        FileState::Absent | FileState::NamesManager(_)
                    ),
                    "stock-activation-ModemManager.service",
                )?;
                true
            }
            _ => return Err("unknown-stock-activation"),
        };
        require(
            self.manager_activatable == Some(active),
            "unexpected-activation",
        )?;
        out.field([active as u8]);
        Ok(())
    }
}
