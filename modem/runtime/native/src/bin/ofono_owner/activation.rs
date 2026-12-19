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
const MASK: &str = "/etc/systemd/system/ModemManager.service";
const DESCRIPTOR: &str = "usr/share/dbus-1/system-services/org.freedesktop.ModemManager1.service";
const DEBIAN: &str = include_str!("../../../tests/debian13-mm-activation.fixture");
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

pub(super) fn guarded_files(root: &Path) -> [PathBuf; 3] {
    [
        root.join(&MASK[1..]),
        root.join(DESCRIPTOR),
        root.join("usr/bin/dbus-daemon"),
    ]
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

/// An alias target naming the manager: its bare unit name or its path in
/// one of the unit directories, as an enabled package leaves it (Mobian).
fn names_manager(target: &[u8]) -> bool {
    target == STOCK.as_bytes()
        || target
            .strip_prefix(b"/")
            .and_then(|t| t.strip_suffix(b"/ModemManager.service"))
            .is_some_and(|folder| UNIT_DIRS.iter().any(|d| d.as_bytes() == folder))
}

/// DropInPaths of a masked stock unit: each a `.conf` in
/// `<unit directory>/<name>.d`. systemd never starts a masked unit, so a
/// distribution's drop-in there (Mobian's mobile-tweaks.conf) is inert.
fn inert_drop_ins(paths: &[String], names: &[&str]) -> bool {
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
    aliased: bool,
    load: &str,
    active: &str,
    fragment: &str,
    drops: &[String],
) -> bool {
    active == "inactive"
        && if unit == STOCK {
            load == "masked" && fragment == MASK && inert_drop_ins(drops, &[STOCK])
        } else if aliased {
            matches!(load, "error" | "masked")
                && fragment == MASK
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
                    require(service::read(&path, self.uid, false, 8192)? == DEBIAN)?;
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
                require(file == self.root.join(&MASK[1..]))?;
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

    fn daemon(&self, pid: u32) -> Result<Seal> {
        require(pid > 1)?;
        let binary = self.root.join("usr/bin/dbus-daemon");
        self.parents(&binary)?;
        let meta = binary.symlink_metadata().map_err(|_| Fail::Conflict)?;
        require(
            meta.is_file()
                && meta.uid() == self.uid
                && meta.mode() & 0o022 == 0
                && meta.mode() & 0o111 != 0,
        )?;
        let proc = self.root.join("proc").join(pid.to_string());
        let before = proc.metadata().map_err(|_| Fail::Conflict)?;
        let seal = [
            u64::from(pid),
            before.dev(),
            before.ino(),
            meta.dev(),
            meta.ino(),
            meta.len(),
            u64::try_from(i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec()))
                .map_err(|_| Fail::Conflict)?,
        ];
        if let Some(expected) = SUPERVISED.get() {
            require(*expected == Some(seal))?;
        } else {
            let exe = proc.join("exe").metadata().map_err(|_| Fail::Conflict)?;
            require(identity(&meta) == identity(&exe))?;
        }
        let mut data = Vec::new();
        fs::File::open(proc.join("cmdline"))
            .and_then(|f| f.take(1025).read_to_end(&mut data))
            .map_err(|_| Fail::Conflict)?;
        require(data.len() <= 1024 && data.last() == Some(&0))?;
        data.pop();
        let text = std::str::from_utf8(&data).map_err(|_| Fail::Conflict)?;
        let mut argv = text.split('\0');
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
        require(identity(&before) == identity(&proc.metadata().map_err(|_| Fail::Conflict)?))?;
        Ok(seal)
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

    fn status(
        &self,
        origin: &Origin,
        path: &str,
        [load, active, fragment]: [&str; 3],
    ) -> Result<()> {
        let unit = pinned::proxy(self.bus, &self.owner, path);
        for (field, expected) in [
            ("LoadState", load),
            ("ActiveState", active),
            ("FragmentPath", fragment),
        ] {
            let (Variant(actual),): (Variant<String>,) = unit
                .method_call(PROPS, "Get", (UNIT, field))
                .map_err(|_| Fail::Conflict)?;
            require(actual == expected)?;
        }
        let (Variant(paths),): (Variant<Vec<String>>,) = unit
            .method_call(PROPS, "Get", (UNIT, "DropInPaths"))
            .map_err(|_| Fail::Conflict)?;
        // None, or only verified type-wide ones (Fedora's timeout-abort).
        own_drop_ins(&paths, &[], &origin.root, origin.uid)
    }

    fn daemon(&self, origin: &Origin, pid: u32) -> Result<()> {
        let path = self.unit("dbus.service")?.ok_or(Fail::Conflict)?;
        self.status(
            origin,
            &path,
            ["loaded", "active", "/usr/lib/systemd/system/dbus.service"],
        )?;
        let unit = pinned::proxy(self.bus, &self.owner, &path);
        let (Variant(actual),): (Variant<u32>,) = unit
            .method_call(PROPS, "Get", (SERVICE, "MainPID"))
            .map_err(|_| Fail::Conflict)?;
        let (Variant(kind),): (Variant<String>,) = unit
            .method_call(PROPS, "Get", (SERVICE, "Type"))
            .map_err(|_| Fail::Conflict)?;
        require(pid == actual && kind == "notify")
    }

    fn stock(&self, origin: &Origin, aliased: bool) -> Result<()> {
        let proxy = pinned::proxy(self.bus, &self.owner, ROOT);
        let (state,): (String,) = proxy
            .method_call(IF_MANAGER, "GetUnitFileState", (STOCK,))
            .map_err(|_| Fail::Conflict)?;
        require(state == "masked")?;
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
    manager.daemon(origin, pid)?;
    let seal = origin.daemon(pid)?;
    manager.daemon(origin, pid)?;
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

    const TWEAKS: &str = "/usr/lib/systemd/system/ModemManager.service.d/mobile-tweaks.conf";

    /// An enabled package: vendor unit, alias in /etc, the Debian
    /// descriptor and (when `masked`) the administrator's mask.
    fn enabled(alias: Option<&str>, masked: bool) -> Origin {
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
            symlink("/dev/null", root.join(&MASK[1..])).unwrap();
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
        assert_eq!(enabled(None, true).descriptor(), Ok(false));
        for target in [STOCK, "/usr/lib/systemd/system/ModemManager.service"] {
            assert_eq!(enabled(Some(target), true).descriptor(), Ok(true));
        }
        for load in ["error", "masked"] {
            assert!(stock_view(ALIAS, true, load, "inactive", MASK, &[]));
        }
        assert!(stock_view(ALIAS, false, "not-found", "inactive", "", &[]));
    }

    #[test]
    fn an_alias_naming_the_manager_is_refused_otherwise() {
        assert!(enabled(Some(STOCK), false).descriptor().is_err());
        for target in [
            "other.service",
            "/dev/null",
            "/usr/lib/systemd/system/other.service",
            "/lib/systemd/system/ModemManager.service",
            "../../../usr/lib/systemd/system/ModemManager.service",
            "/usr/lib/systemd/system/ModemManager.service/",
        ] {
            assert!(
                enabled(Some(target), true).descriptor().is_err(),
                "{target}"
            );
        }
        let origin = enabled(Some(STOCK), true);
        let alias = origin.root.join("etc/systemd/system").join(ALIAS);
        fs::hard_link(&alias, origin.root.join("second")).unwrap();
        assert!(origin.descriptor().is_err());
        let origin = enabled(None, true);
        fs::write(origin.root.join("etc/systemd/system").join(ALIAS), STOCK).unwrap();
        assert!(origin.descriptor().is_err());
        let origin = enabled(Some(STOCK), true);
        symlink(
            STOCK,
            origin.root.join("usr/lib/systemd/system").join(ALIAS),
        )
        .unwrap();
        assert!(origin.descriptor().is_err());
        let mut origin = enabled(Some(STOCK), true);
        origin.uid ^= 1;
        assert!(origin.descriptor().is_err());
        for (aliased, load, active, fragment) in [
            (true, "loaded", "inactive", MASK),
            (true, "not-found", "inactive", MASK),
            (true, "error", "active", MASK),
            (
                true,
                "error",
                "inactive",
                "/run/systemd/system/ModemManager.service",
            ),
            (
                true,
                "error",
                "inactive",
                "/usr/lib/systemd/system/ModemManager.service",
            ),
            (true, "error", "inactive", ""),
            (false, "error", "inactive", MASK),
            (false, "masked", "inactive", MASK),
        ] {
            assert!(!stock_view(ALIAS, aliased, load, active, fragment, &[]));
        }
    }

    #[test]
    fn vendor_drop_ins_are_inert_only_on_the_masked_manager() {
        let tweaks = [TWEAKS.to_owned()];
        assert!(stock_view(
            STOCK, false, "masked", "inactive", MASK, &tweaks
        ));
        assert!(stock_view(ALIAS, true, "error", "inactive", MASK, &tweaks));
        assert!(!stock_view(
            ALIAS,
            false,
            "not-found",
            "inactive",
            "",
            &tweaks
        ));
        assert!(!stock_view(
            STOCK, false, "loaded", "inactive", MASK, &tweaks
        ));
        for other in [
            "/override.conf",
            "/usr/lib/systemd/system/ofono.service.d/x.conf",
            "/usr/lib/systemd/system/ModemManager.service.d/x.txt",
            "/usr/lib/systemd/system/ModemManager.service.d/.conf",
            "/usr/lib/systemd/system/service.d/x.conf",
            "/tmp/ModemManager.service.d/x.conf",
        ] {
            let drops = [TWEAKS.to_owned(), other.to_owned()];
            assert!(
                !stock_view(STOCK, false, "masked", "inactive", MASK, &drops),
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
        let o = enabled(None, true);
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
        assert!(stock_view(STOCK, false, "masked", "inactive", MASK, &own));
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
        assert!(!stock_view(STOCK, false, "masked", "inactive", MASK, &own));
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
            let o = enabled(None, true);
            put(&o, FEDORA, text, 0o644);
            assert!(shared_drop_in(&o.root, o.uid, FEDORA).is_err());
            assert!(without_shared(vec![FEDORA.into()], &o.root, o.uid).is_err());
        }
        // Missing, group-writable, a symlink, a hard link, a writable directory.
        let o = enabled(None, true);
        assert!(shared_drop_in(&o.root, o.uid, FEDORA).is_err());
        put(&o, FEDORA, FEDORA_TEXT.as_bytes(), 0o664);
        assert!(shared_drop_in(&o.root, o.uid, FEDORA).is_err());
        let o = enabled(None, true);
        let real = put(
            &o,
            "/usr/lib/systemd/system/real.conf",
            FEDORA_TEXT.as_bytes(),
            0o644,
        );
        fs::create_dir(real.parent().unwrap().join("service.d")).unwrap();
        symlink("../real.conf", o.root.join(&FEDORA[1..])).unwrap();
        assert!(shared_drop_in(&o.root, o.uid, FEDORA).is_err());
        let o = enabled(None, true);
        let file = put(&o, FEDORA, FEDORA_TEXT.as_bytes(), 0o644);
        fs::hard_link(&file, o.root.join("copy.conf")).unwrap();
        assert!(shared_drop_in(&o.root, o.uid, FEDORA).is_err());
        let o = enabled(None, true);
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
