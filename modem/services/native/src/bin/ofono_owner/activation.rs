//! Strict activation rules for the trial and explicitly supervised owner.
//! The direct private socket profile continues to reject any activation.
use super::{authority, drop_in, pinned, service, strict, Fail, Result, MM, OFONO, PROPS};
use authority::{DBUS, DBUS_PATH, WAIT};
use dbus::arg::Variant;
use dbus::blocking::Connection;
use dbus::Path as BusPath;
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
pub(super) use strict::{private_address, Peer};

const MANAGER: &str = "org.freedesktop.systemd1";
const ROOT: &str = "/org/freedesktop/systemd1";
const IF_MANAGER: &str = "org.freedesktop.systemd1.Manager";
const UNIT: &str = "org.freedesktop.systemd1.Unit";
const SERVICE: &str = "org.freedesktop.systemd1.Service";
const STOCK: &str = "ModemManager.service";
const ALIAS: &str = "dbus-org.freedesktop.ModemManager1.service";
/// The administrator's mask, or the runtime mask BOOT places for this boot
/// only. The first that exists is the effective one (/etc overrides /run).
const MASKS: [&str; 2] = [
    "/etc/systemd/system/ModemManager.service",
    "/run/systemd/system/ModemManager.service",
];

/// The effective mask under ROOT; the runtime one when none exists yet.
fn mask_in(root: &Path) -> &'static str {
    MASKS
        .iter()
        .find(|m| root.join(&m[1..]).symlink_metadata().is_ok())
        .copied()
        .unwrap_or(MASKS[1])
}
const DESCRIPTOR: &str = "usr/share/dbus-1/system-services/org.freedesktop.ModemManager1.service";
const UNIT_DIRS: [&str; 12] = [
    "etc/systemd/system.control",
    "run/systemd/system.control",
    "run/systemd/transient",
    "run/systemd/generator.early",
    "etc/systemd/system",
    "etc/systemd/system.attached",
    "run/systemd/system",
    "run/systemd/system.attached",
    "run/systemd/generator",
    "usr/local/lib/systemd/system",
    "usr/lib/systemd/system",
    "run/systemd/generator.late",
];
const ACTIVATION_DIRS: [&str; 5] = [
    "etc/dbus-1/system-services",
    "run/dbus-1/system-services",
    "usr/local/share/dbus-1/system-services",
    "usr/share/dbus-1/system-services",
    "lib/dbus-1/system-services",
];

struct Origin {
    root: PathBuf,
    uid: u32,
    system: bool,
}
static ORIGIN: OnceLock<Origin> = OnceLock::new();

// A root-operated preflight checks /proc/<pid>/exe. The sandboxed service
// deliberately has an empty capability set and cannot dereference that link
// across user IDs. Match the exact bus, daemon process and executable which
// passed preflight, without requesting extra capabilities.
pub(super) type Seal = [u64; 7];
static SUPERVISED: OnceLock<Option<Seal>> = OnceLock::new();

pub(super) fn supervise(expected: Option<Seal>) -> Result<()> {
    SUPERVISED.set(expected).map_err(|_| Fail::Reconcile)
}

/// The two system bus implementations, read from /usr/bin only.
/// dbus-broker's driver reports its launcher's PID (the unit's main process).
const DAEMONS: [&str; 3] = [
    "usr/bin/dbus-daemon",
    "usr/bin/dbus-broker",
    "usr/bin/dbus-broker-launch",
];

pub(super) fn guarded_files(root: &Path) -> Vec<PathBuf> {
    let mut files = vec![root.join(&mask_in(root)[1..]), root.join(DESCRIPTOR)];
    // Whichever bus is installed; a distribution may carry both.
    files.extend(
        DAEMONS
            .iter()
            .map(|d| root.join(d))
            .filter(|p| p.symlink_metadata().is_ok()),
    );
    files
}

/// The fourth field of /proc/PID/stat; the name in brackets may hold spaces.
fn parent_of(stat: &[u8]) -> Option<u32> {
    let close = stat.iter().rposition(|b| *b == b')')?;
    let rest = std::str::from_utf8(stat.get(close + 1..)?).ok()?;
    let mut fields = rest.split_ascii_whitespace();
    fields.next()?;
    fields.next()?.parse().ok()
}

/// A unit file of the distribution's packages, not of the administrator.
fn vendor(path: &str) -> bool {
    ["/usr/lib/systemd/system/", "/lib/systemd/system/"]
        .iter()
        .any(|dir| {
            path.strip_prefix(dir)
                .is_some_and(|r| !r.is_empty() && !r.contains(".."))
        })
}

/// What the bus process is: dbus-broker (true) or dbus-daemon, and its parent.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Bus {
    broker: bool,
    parent: u32,
}

pub(super) fn bind(socket: &str, uid: u32) -> Result<()> {
    // authority::connect has already verified the sole system path or
    // an isolated, user-owned test socket in a private directory.
    let system = socket == service::SYSTEM;
    let root = if system {
        PathBuf::from("/")
    } else {
        Path::new(socket).parent().ok_or(Fail::Usage)?.to_owned()
    };
    ORIGIN
        .set(Origin { root, uid, system })
        .map_err(|_| Fail::Usage)
}

fn require(condition: bool) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(Fail::Conflict)
    }
}

/// Any distribution's activation file which hands the start over to the
/// masked systemd alias. Comments and the program's directory may differ.
fn manager_descriptor(raw: &[u8]) -> bool {
    let Ok(s) = std::str::from_utf8(raw) else {
        return false;
    };
    let mut rows = s
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    s.is_ascii()
        && rows.next() == Some("[D-BUS Service]")
        && rows.next() == Some("Name=org.freedesktop.ModemManager1")
        && rows.next().is_some_and(|line| {
            line.strip_prefix("Exec=/").is_some_and(|path| {
                path.rsplit('/').next() == Some("ModemManager")
                    && path
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"/-_.".contains(&c))
            })
        })
        && rows.next() == Some("User=root")
        && rows.next() == Some("SystemdService=dbus-org.freedesktop.ModemManager1.service")
        && rows.next().is_none()
}

/// An alias target naming the manager: its bare unit name or its path in
/// one of the unit directories, as an enabled package leaves it (Mobian).
pub(super) fn names_manager(target: &[u8]) -> bool {
    target == STOCK.as_bytes()
        || target
            .strip_prefix(b"/")
            .and_then(|t| t.strip_suffix(b"/ModemManager.service"))
            .is_some_and(|folder| UNIT_DIRS.iter().any(|d| d.as_bytes() == folder))
}

/// DropInPaths of a masked stock unit: each a `.conf` in
/// `<unit directory>/<name>.d`. systemd never starts a masked unit, so a
/// distribution's drop-in there (Mobian's mobile-tweaks.conf) is inert.
pub(super) fn inert_drop_ins(paths: &[String], names: &[&str]) -> bool {
    paths.iter().all(|path| {
        path.rsplit_once('/').is_some_and(|(dir, leaf)| {
            leaf.len() > ".conf".len()
                && leaf.ends_with(".conf")
                && dir.rsplit_once('/').is_some_and(|(folder, stem)| {
                    folder
                        .strip_prefix('/')
                        .is_some_and(|f| UNIT_DIRS.contains(&f))
                        && stem
                            .strip_suffix(".d")
                            .is_some_and(|unit| names.contains(&unit))
                })
        })
    })
}

/// A distribution's type-wide drop-in under `root` (drop_in rule): every
/// directory up to the root belongs to `uid` and is not writable by group
/// or other, the file is a regular file of `uid` with one link and no group
/// or other write bit (service::read), and it sets only reviewed keys.
pub(super) fn shared_drop_in(root: &Path, uid: u32, path: &str) -> Result<()> {
    require(drop_in::shared_service(path))?;
    let file = root.join(&path[1..]);
    for parent in file.ancestors().skip(1) {
        service::directory(parent, uid, false)?;
        if parent == root {
            break;
        }
    }
    let text = service::read(&file, uid, false, drop_in::MAX_BYTES)?;
    require(drop_in::inert_settings(text.as_bytes()))
}

/// DropInPaths of one of our units: our own exactly and in order, any
/// other only as a verified type-wide drop-in (Fedora's
/// 10-timeout-abort.conf, which systemd lists on every service).
pub(super) fn own_drop_ins(paths: &[String], ours: &[&str], root: &Path, uid: u32) -> Result<()> {
    for path in drop_in::split(paths, ours).ok_or(Fail::Conflict)? {
        shared_drop_in(root, uid, path)?;
    }
    Ok(())
}

/// A stock unit's DropInPaths without its verified type-wide drop-ins;
/// stock_view judges the rest.
pub(super) fn without_shared(drops: Vec<String>, root: &Path, uid: u32) -> Result<Vec<String>> {
    let (shared, own): (Vec<String>, Vec<String>) =
        drops.into_iter().partition(|p| drop_in::shared_service(p));
    for path in &shared {
        shared_drop_in(root, uid, path)?;
    }
    Ok(own)
}

/// systemd's view of the masked manager (inert drop-ins allowed), of an
/// absent alias, or of the enabled alias which follows the manager's mask.
fn stock_view(
    unit: &str,
    mask: &str,
    aliased: bool,
    load: &str,
    active: &str,
    fragment: &str,
    drops: &[String],
) -> bool {
    active == "inactive"
        && if unit == STOCK {
            load == "masked" && fragment == mask && inert_drop_ins(drops, &[STOCK])
        } else if aliased {
            matches!(load, "error" | "masked")
                && fragment == mask
                && inert_drop_ins(drops, &[STOCK, ALIAS])
        } else {
            load == "not-found" && fragment.is_empty() && drops.is_empty()
        }
}

fn identity(info: &fs::Metadata) -> (u64, u64) {
    (info.dev(), info.ino())
}

impl Origin {
    fn parents(&self, path: &Path) -> Result<()> {
        for parent in path.ancestors().skip(1) {
            service::directory(parent, self.uid, false)?;
            if parent == self.root {
                return Ok(());
            }
        }
        Err(Fail::Policy)
    }

    /// True when the alias is the enabled package's link to the manager.
    fn descriptor(&self) -> Result<bool> {
        for folder in ACTIVATION_DIRS {
            for name in [MM, OFONO] {
                let relative = format!("{folder}/{name}.service");
                let path = self.root.join(&relative);
                if relative == DESCRIPTOR {
                    self.parents(&path)?;
                    require(manager_descriptor(
                        service::read(&path, self.uid, false, 8192)?.as_bytes(),
                    ))?;
                } else {
                    require(service::missing(&path))?;
                }
            }
        }
        let mut masked = false;
        let mut aliased = false;
        for folder in UNIT_DIRS {
            let folder = self.root.join(folder);
            let alias = folder.join(ALIAS);
            if !service::missing(&alias) {
                // At most one entry: the package's single-link symlink of
                // this owner naming the manager, valid under its mask.
                require(!aliased)?;
                let meta = alias.symlink_metadata().map_err(|_| Fail::Conflict)?;
                require(
                    meta.is_symlink()
                        && meta.uid() == self.uid
                        && meta.nlink() == 1
                        && fs::read_link(&alias)
                            .is_ok_and(|t| names_manager(t.as_os_str().as_bytes())),
                )?;
                self.parents(&alias)?;
                aliased = true;
            }
            if !masked {
                let file = folder.join(STOCK);
                if service::missing(&file) {
                    continue;
                }
                require(file == self.root.join(&mask_in(&self.root)[1..]))?;
                let meta = file.symlink_metadata().map_err(|_| Fail::Conflict)?;
                require(
                    meta.is_symlink()
                        && meta.uid() == self.uid
                        && meta.nlink() == 1
                        && fs::read_link(&file).ok().as_deref() == Some(Path::new("/dev/null")),
                )?;
                self.parents(&file)?;
                masked = true;
            }
        }
        require(masked)?;
        Ok(aliased)
    }

    fn daemon(&self, pid: u32) -> Result<(Seal, Bus)> {
        require(pid > 1)?;
        let proc = self.root.join("proc").join(pid.to_string());
        let before = proc.metadata().map_err(|_| Fail::Conflict)?;
        let mut found = None;
        for (index, name) in DAEMONS.iter().enumerate() {
            let binary = self.root.join(name);
            let Ok(meta) = binary.symlink_metadata() else {
                continue;
            };
            self.parents(&binary)?;
            require(
                meta.is_file()
                    && meta.uid() == self.uid
                    && meta.mode() & 0o022 == 0
                    && meta.mode() & 0o111 != 0,
            )?;
            let seal = [
                u64::from(pid),
                before.dev(),
                before.ino(),
                meta.dev(),
                meta.ino(),
                meta.len(),
                u64::try_from(
                    i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec()),
                )
                .map_err(|_| Fail::Conflict)?,
            ];
            let this = if let Some(expected) = SUPERVISED.get() {
                *expected == Some(seal)
            } else {
                let exe = proc.join("exe").metadata().map_err(|_| Fail::Conflict)?;
                identity(&meta) == identity(&exe)
            };
            if this {
                found = Some((seal, index >= 1));
                break;
            }
        }
        let (seal, broker) = found.ok_or(Fail::Conflict)?;
        let mut data = Vec::new();
        fs::File::open(proc.join("cmdline"))
            .and_then(|f| f.take(1025).read_to_end(&mut data))
            .map_err(|_| Fail::Conflict)?;
        require(data.len() <= 1024 && data.last() == Some(&0))?;
        data.pop();
        let text = std::str::from_utf8(&data).map_err(|_| Fail::Conflict)?;
        let mut argv = text.split('\0');
        if broker {
            // Its launcher passes its own options; the unit is checked instead.
            require(matches!(
                argv.next(),
                Some(
                    "/usr/bin/dbus-broker"
                        | "dbus-broker"
                        | "/usr/bin/dbus-broker-launch"
                        | "dbus-broker-launch"
                )
            ))?;
        } else {
            // argv[0] is a name only (Ubuntu's unit passes "@dbus-daemon").
            require(matches!(
                argv.next(),
                Some("/usr/bin/dbus-daemon" | "dbus-daemon" | "@dbus-daemon")
            ))?;
            let mut flags = BTreeSet::new();
            for arg in argv {
                require(
                    matches!(
                        arg,
                        "--system"
                            | "--address=systemd:"
                            | "--systemd-activation"
                            | "--nofork"
                            | "--nopidfile"
                            | "--syslog-only"
                    ) && flags.insert(arg),
                )?;
            }
            require(
                ["--system", "--address=systemd:", "--systemd-activation"]
                    .iter()
                    .all(|arg| flags.contains(arg)),
            )?;
        }
        let mut stat = Vec::new();
        fs::File::open(proc.join("stat"))
            .and_then(|f| f.take(1024).read_to_end(&mut stat))
            .map_err(|_| Fail::Conflict)?;
        let parent = parent_of(&stat).ok_or(Fail::Conflict)?;
        require(identity(&before) == identity(&proc.metadata().map_err(|_| Fail::Conflict)?))?;
        Ok((seal, Bus { broker, parent }))
    }
}

struct Manager<'a> {
    bus: &'a Connection,
    owner: String,
}

impl Manager<'_> {
    fn unit(&self, name: &str) -> Result<Option<BusPath<'static>>> {
        let proxy = pinned::proxy(self.bus, &self.owner, ROOT);
        match proxy.method_call(IF_MANAGER, "GetUnit", (name,)) {
            Ok((path,)) => Ok(Some(path)),
            Err(e) if e.name() == Some("org.freedesktop.systemd1.NoSuchUnit") => Ok(None),
            Err(_) => Err(Fail::Conflict),
        }
    }

    /// dbus.service (or the alias of dbus-broker.service) as its package
    /// ships it. Its main process is the bus or, with dbus-broker, its parent.
    fn daemon(&self, pid: u32, bus: Bus) -> Result<()> {
        let path = self.unit("dbus.service")?.ok_or(Fail::Conflict)?;
        let unit = pinned::proxy(self.bus, &self.owner, &path);
        let text = |iface: &str, field: &str| -> Result<String> {
            let (Variant(v),): (Variant<String>,) = unit
                .method_call(PROPS, "Get", (iface, field))
                .map_err(|_| Fail::Conflict)?;
            Ok(v)
        };
        require(
            text(UNIT, "LoadState")? == "loaded"
                && text(UNIT, "ActiveState")? == "active"
                && vendor(&text(UNIT, "FragmentPath")?)
                && matches!(text(SERVICE, "Type")?.as_str(), "notify" | "notify-reload"),
        )?;
        let (Variant(paths),): (Variant<Vec<String>>,) = unit
            .method_call(PROPS, "Get", (UNIT, "DropInPaths"))
            .map_err(|_| Fail::Conflict)?;
        require(paths.iter().all(|p| vendor(p)))?;
        let (Variant(actual),): (Variant<u32>,) = unit
            .method_call(PROPS, "Get", (SERVICE, "MainPID"))
            .map_err(|_| Fail::Conflict)?;
        require(pid == actual || (bus.broker && bus.parent == actual && actual > 1))
    }

    fn stock(&self, origin: &Origin, aliased: bool) -> Result<()> {
        let mask = mask_in(&origin.root);
        let proxy = pinned::proxy(self.bus, &self.owner, ROOT);
        let (state,): (String,) = proxy
            .method_call(IF_MANAGER, "GetUnitFileState", (STOCK,))
            .map_err(|_| Fail::Conflict)?;
        require(matches!(state.as_str(), "masked" | "masked-runtime"))?;
        // A manager may have garbage-collected a masked inactive unit.
        // Never load or start a unit to inspect it.
        for name in [STOCK, ALIAS] {
            let Some(path) = self.unit(name)? else {
                continue;
            };
            let unit = pinned::proxy(self.bus, &self.owner, &path);
            let text = |field: &str| -> Result<String> {
                let (Variant(v),): (Variant<String>,) = unit
                    .method_call(PROPS, "Get", (UNIT, field))
                    .map_err(|_| Fail::Conflict)?;
                Ok(v)
            };
            let (Variant(drops),): (Variant<Vec<String>>,) = unit
                .method_call(PROPS, "Get", (UNIT, "DropInPaths"))
                .map_err(|_| Fail::Conflict)?;
            let drops = without_shared(drops, &origin.root, origin.uid)?;
            require(stock_view(
                name,
                mask,
                aliased,
                &text("LoadState")?,
                &text("ActiveState")?,
                &text("FragmentPath")?,
                &drops,
            ))?;
        }
        Ok(())
    }
}

fn proof(bus: &Connection, origin: &Origin) -> Result<Seal> {
    let aliased = origin.descriptor()?;
    let daemon = bus.with_proxy(DBUS, DBUS_PATH, WAIT);
    let (owner,): (String,) = daemon
        .method_call(DBUS, "GetNameOwner", (MANAGER,))
        .map_err(|_| Fail::Owner)?;
    require(owner.starts_with(':') && authority::uid(bus, &owner)? == origin.uid)?;
    let (manager_pid,): (u32,) = daemon
        .method_call(DBUS, "GetConnectionUnixProcessID", (owner.as_str(),))
        .map_err(|_| Fail::Conflict)?;
    require(if origin.system {
        manager_pid == 1
    } else {
        manager_pid > 1
    })?;
    let (pid,): (u32,) = daemon
        .method_call(DBUS, "GetConnectionUnixProcessID", (DBUS,))
        .map_err(|_| Fail::Conflict)?;
    let manager = Manager { bus, owner };
    manager.stock(origin, aliased)?;
    let (seal, process) = origin.daemon(pid)?;
    manager.daemon(pid, process)?;
    require(origin.daemon(pid)? == (seal, process))?;
    manager.daemon(pid, process)?;
    let (current,): (String,) = daemon
        .method_call(DBUS, "GetNameOwner", (MANAGER,))
        .map_err(|_| Fail::Owner)?;
    require(current == manager.owner)?;
    Ok(seal)
}

// A running owner has already acquired org.ofono. No other activatable
// oFono owner is allowed. Check MM activation again before every Invoke.
pub(super) fn activation(bus: &Connection) -> Result<Option<Seal>> {
    let daemon = bus.with_proxy(DBUS, DBUS_PATH, WAIT);
    let (names,): (Vec<String>,) = daemon
        .method_call(DBUS, "ListActivatableNames", ())
        .map_err(|_| Fail::Conflict)?;
    require(!names.iter().any(|name| name == OFONO))?;
    let current = if names.iter().any(|name| name == MM) {
        Some(proof(bus, ORIGIN.get().ok_or(Fail::Conflict)?)?)
    } else {
        None
    };
    if let Some(expected) = SUPERVISED.get() {
        require(current == *expected)?;
    }
    Ok(current)
}

pub(super) fn check(
    bus: &Connection,
    names: &[&str],
    peer: Option<&Peer<'_>>,
) -> Result<Option<Seal>> {
    require(names == [OFONO])?;
    let peer = peer.filter(|p| p.name == MM).ok_or(Fail::Conflict)?;
    if ORIGIN.get().is_none() {
        strict::check(bus, names, Some(peer)).map_err(|_| Fail::Conflict)?;
        return Ok(None);
    }
    strict::check(bus, names, None).map_err(|_| Fail::Conflict)?;
    peer.verify(bus).map_err(|_| Fail::Owner)?;
    activation(bus)
}

pub(super) fn claim(bus: &Connection, names: &[&str], peer: Option<&Peer<'_>>) -> Result<()> {
    check(bus, names, peer)?;
    strict::claim(bus, names, None).map_err(|_| Fail::Conflict)?;
    peer.ok_or(Fail::Conflict)?
        .verify(bus)
        .map_err(|_| Fail::Owner)
}

#[cfg(test)]
mod alias_tests {
    use super::*;
    use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
    use std::sync::atomic::{AtomicU32, Ordering};

    const DEBIAN: &str = include_str!("../../../tests/debian13-mm-activation.fixture");
    const RUN_MASK: &str = "/run/systemd/system/ModemManager.service";
    const TWEAKS: &str = "/usr/lib/systemd/system/ModemManager.service.d/mobile-tweaks.conf";

    /// Mobian: the package's vendor unit, its enabled alias in /etc, the
    /// Debian descriptor and (when `masked`) BOOT's runtime mask.
    fn mobian(alias: Option<&str>, masked: bool) -> Origin {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!(
            "a22x-owner-alias-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o755).create(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        let uid = root.metadata().unwrap().uid();
        let dir = |p: &str| {
            let d = root.join(p);
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o755)
                .create(&d)
                .unwrap();
            d
        };
        let vendor = dir("usr/lib/systemd/system").join(STOCK);
        fs::write(&vendor, "[Service]\nExecStart=/usr/sbin/ModemManager\n").unwrap();
        let wants = dir("etc/systemd/system/multi-user.target.wants");
        symlink(
            "/usr/lib/systemd/system/ModemManager.service",
            wants.join(STOCK),
        )
        .unwrap();
        if masked {
            symlink("/dev/null", dir("run/systemd/system").join(STOCK)).unwrap();
        }
        if let Some(target) = alias {
            symlink(target, dir("etc/systemd/system").join(ALIAS)).unwrap();
        }
        let descriptor = root.join(DESCRIPTOR);
        dir("usr/share/dbus-1/system-services");
        fs::write(&descriptor, DEBIAN).unwrap();
        fs::set_permissions(&descriptor, fs::Permissions::from_mode(0o644)).unwrap();
        Origin {
            root,
            uid,
            system: false,
        }
    }

    #[test]
    fn an_enabled_alias_naming_the_masked_manager_is_accepted() {
        assert!(matches!(mobian(None, true).descriptor(), Ok(false)));
        for target in [STOCK, "/usr/lib/systemd/system/ModemManager.service"] {
            let origin = mobian(Some(target), true);
            assert!(matches!(origin.descriptor(), Ok(true)));
            assert_eq!(mask_in(&origin.root), RUN_MASK);
        }
        for load in ["error", "masked"] {
            assert!(stock_view(
                ALIAS,
                RUN_MASK,
                true,
                load,
                "inactive",
                RUN_MASK,
                &[]
            ));
        }
        assert!(stock_view(
            ALIAS,
            RUN_MASK,
            false,
            "not-found",
            "inactive",
            "",
            &[]
        ));
    }

    #[test]
    fn an_alias_naming_the_manager_is_refused_otherwise() {
        // The manager is not masked.
        assert!(mobian(Some(STOCK), false).descriptor().is_err());
        for target in [
            "other.service",
            "/dev/null",
            "/usr/lib/systemd/system/other.service",
            "/lib/systemd/system/ModemManager.service",
            "../../../usr/lib/systemd/system/ModemManager.service",
            "/usr/lib/systemd/system/ModemManager.service/",
        ] {
            assert!(mobian(Some(target), true).descriptor().is_err(), "{target}");
        }
        // A hard link, a regular file, a second alias entry.
        let origin = mobian(Some(STOCK), true);
        let alias = origin.root.join("etc/systemd/system").join(ALIAS);
        fs::hard_link(&alias, origin.root.join("second")).unwrap();
        assert!(origin.descriptor().is_err());
        let origin = mobian(None, true);
        fs::write(origin.root.join("etc/systemd/system").join(ALIAS), STOCK).unwrap();
        assert!(origin.descriptor().is_err());
        let origin = mobian(Some(STOCK), true);
        symlink(
            STOCK,
            origin.root.join("usr/lib/systemd/system").join(ALIAS),
        )
        .unwrap();
        assert!(origin.descriptor().is_err());
        // Another owner's link: the origin of a different user.
        let mut origin = mobian(Some(STOCK), true);
        origin.uid ^= 1;
        assert!(origin.descriptor().is_err());
        // systemd's view must follow the manager's mask exactly.
        for (aliased, load, active, fragment) in [
            (true, "loaded", "inactive", RUN_MASK),
            (true, "not-found", "inactive", RUN_MASK),
            (true, "error", "active", RUN_MASK),
            (
                true,
                "error",
                "inactive",
                "/etc/systemd/system/ModemManager.service",
            ),
            (
                true,
                "error",
                "inactive",
                "/usr/lib/systemd/system/ModemManager.service",
            ),
            (true, "error", "inactive", ""),
            (false, "error", "inactive", RUN_MASK),
            (false, "masked", "inactive", RUN_MASK),
        ] {
            assert!(!stock_view(
                ALIAS,
                RUN_MASK,
                aliased,
                load,
                active,
                fragment,
                &[]
            ));
        }
    }

    #[test]
    fn vendor_drop_ins_are_inert_only_on_the_masked_manager() {
        let tweaks = [TWEAKS.to_owned()];
        assert!(stock_view(
            STOCK, RUN_MASK, false, "masked", "inactive", RUN_MASK, &tweaks
        ));
        assert!(stock_view(
            ALIAS, RUN_MASK, true, "error", "inactive", RUN_MASK, &tweaks
        ));
        assert!(!stock_view(
            ALIAS,
            RUN_MASK,
            false,
            "not-found",
            "inactive",
            "",
            &tweaks
        ));
        assert!(!stock_view(
            STOCK, RUN_MASK, false, "loaded", "inactive", RUN_MASK, &tweaks
        ));
        assert!(!stock_view(
            STOCK, RUN_MASK, false, "masked", "inactive", "/other", &tweaks
        ));
        for other in [
            "/override.conf",
            "/usr/lib/systemd/system/ofono.service.d/x.conf",
            "/usr/lib/systemd/system/ModemManager.service.d/x.txt",
            "/usr/lib/systemd/system/ModemManager.service.d/.conf",
            "/usr/lib/systemd/system/service.d/x.conf",
            "/tmp/ModemManager.service.d/x.conf",
            "usr/lib/systemd/system/ModemManager.service.d/x.conf",
        ] {
            let drops = [TWEAKS.to_owned(), other.to_owned()];
            assert!(
                !stock_view(STOCK, RUN_MASK, false, "masked", "inactive", RUN_MASK, &drops),
                "{other}"
            );
        }
    }

    const FEDORA: &str = "/usr/lib/systemd/system/service.d/10-timeout-abort.conf";
    const FEDORA_TEXT: &str = "# systemd package\n[Service]\nTimeoutStopFailureMode=abort\n";
    const OWN: &str = "/run/systemd/system/a22x-modemd.service.d/00-a22x-boot-layout.conf";

    fn put(origin: &Origin, path: &str, text: &[u8], mode: u32) -> PathBuf {
        let file = origin.root.join(&path[1..]);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(file.parent().unwrap())
            .unwrap();
        fs::write(&file, text).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        file
    }

    #[test]
    fn a_verified_type_wide_drop_in_is_ignored_on_our_and_stock_units() {
        let o = mobian(None, true);
        put(&o, FEDORA, FEDORA_TEXT.as_bytes(), 0o644);
        let list = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        for paths in [list(&[OWN, FEDORA]), list(&[FEDORA, OWN]), list(&[OWN])] {
            assert!(
                own_drop_ins(&paths, &[OWN], &o.root, o.uid).is_ok(),
                "{paths:?}"
            );
        }
        assert!(own_drop_ins(&list(&[FEDORA]), &[], &o.root, o.uid).is_ok());
        // The masked manager: Fedora's file and its own package's drop-in.
        let own = without_shared(list(&[FEDORA, TWEAKS]), &o.root, o.uid).unwrap();
        assert_eq!(own, [TWEAKS]);
        assert!(stock_view(
            STOCK, RUN_MASK, false, "masked", "inactive", RUN_MASK, &own
        ));
        for paths in [
            list(&[
                OWN,
                "/usr/lib/systemd/system/a22x-.service.d/10-timeout-abort.conf",
            ]),
            list(&[OWN, "/opt/service.d/10-timeout-abort.conf"]),
            list(&[OWN, OWN]),
            list(&[FEDORA]),
            list(&[]),
        ] {
            assert!(
                own_drop_ins(&paths, &[OWN], &o.root, o.uid).is_err(),
                "{paths:?}"
            );
        }
        // The prefix directory is not removed from a stock unit's list.
        let prefix = "/usr/lib/systemd/system/a22x-.service.d/x.conf";
        let own = without_shared(list(&[prefix]), &o.root, o.uid).unwrap();
        assert!(!stock_view(
            STOCK, RUN_MASK, false, "masked", "inactive", RUN_MASK, &own
        ));
    }

    #[test]
    fn an_unverified_type_wide_drop_in_still_refuses() {
        let mut long = FEDORA_TEXT.as_bytes().to_vec();
        long.resize(4097, b'#');
        for text in [
            &b"[Service]\nExecStartPre=/bin/true\n"[..],
            b"[Service]\nEnvironment=LD_PRELOAD=/x.so\n",
            b"[Service]\nUser=nobody\n",
            b"[Install]\nWantedBy=multi-user.target\n",
            b"[Service]\nTimeoutStopFailureMode=abort \\\nExecStartPre=/bin/true\n",
            b"[Service]\nTimeoutStopFailureMode=ab\xffort\n",
            &long,
        ] {
            let o = mobian(None, true);
            put(&o, FEDORA, text, 0o644);
            assert!(shared_drop_in(&o.root, o.uid, FEDORA).is_err());
            assert!(without_shared(vec![FEDORA.into()], &o.root, o.uid).is_err());
        }
        // Missing, group-writable, a symlink, a hard link, a writable directory.
        let o = mobian(None, true);
        assert!(shared_drop_in(&o.root, o.uid, FEDORA).is_err());
        put(&o, FEDORA, FEDORA_TEXT.as_bytes(), 0o664);
        assert!(shared_drop_in(&o.root, o.uid, FEDORA).is_err());
        let o = mobian(None, true);
        let real = put(
            &o,
            "/usr/lib/systemd/system/real.conf",
            FEDORA_TEXT.as_bytes(),
            0o644,
        );
        fs::create_dir(real.parent().unwrap().join("service.d")).unwrap();
        symlink("../real.conf", o.root.join(&FEDORA[1..])).unwrap();
        assert!(shared_drop_in(&o.root, o.uid, FEDORA).is_err());
        let o = mobian(None, true);
        let file = put(&o, FEDORA, FEDORA_TEXT.as_bytes(), 0o644);
        fs::hard_link(&file, o.root.join("copy.conf")).unwrap();
        assert!(shared_drop_in(&o.root, o.uid, FEDORA).is_err());
        let o = mobian(None, true);
        let file = put(&o, FEDORA, FEDORA_TEXT.as_bytes(), 0o644);
        let dir = file.parent().unwrap();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o775)).unwrap();
        assert!(shared_drop_in(&o.root, o.uid, FEDORA).is_err());
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(shared_drop_in(&o.root, o.uid, FEDORA).is_ok());
        assert!(shared_drop_in(&o.root, o.uid ^ 1, FEDORA).is_err());
        // The same file in a prefix directory or elsewhere.
        for path in [
            "/usr/lib/systemd/system/a22x-.service.d/10-timeout-abort.conf",
            "/opt/service.d/10-timeout-abort.conf",
        ] {
            put(&o, path, FEDORA_TEXT.as_bytes(), 0o644);
            assert!(shared_drop_in(&o.root, o.uid, path).is_err(), "{path}");
        }
    }
}
