//! The optional oFono adapter of a selected MM.
//!
//! The adapter is a client of this MM. It never touches the modem, so the
//! phone has to work before it arrives, without it, and after it is lost.
//! Admission decides only whether the adapter itself may use the private
//! authority interface. Its identity is verified in full once, when it
//! claims its name. Afterwards the NameOwnerChanged signals that MM already
//! watches end that permission, so no operation polls systemd.
use super::*;
use std::cell::{Cell, RefCell};
use std::os::unix::fs::MetadataExt;
use std::time::{Duration, Instant};
#[path = "paired_history.rs"]
mod history;
#[path = "paired_retirement.rs"]
mod retirement;
use history::{Frozen, Observed};
use retirement::Origin;

pub(super) const NATIVE_UNIT_BODY: &[u8] = include_bytes!("../../profile/a22x-ofono-r1.service.in");
pub(super) const POLICY_SHA: &str =
    "1d3becb1d9ee4c51b336e6b2fb0fe7131c99a6fb87f1b7aae97291b08ccc2bd1";
pub(super) const NATIVE_UNIT: &str = "/run/systemd/system/a22x-ofono.service";
pub(super) const OWNER_ELF: &str = "/run/a22x-selected/libexec/a22x-ofono/a22x-ofono-owner";
pub(super) const STOCK: [&str; 3] = [
    "ModemManager.service",
    "dbus-org.freedesktop.ModemManager1.service",
    "ofono.service",
];
pub(super) const UNIT_DIRS: [&str; 12] = [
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
pub(super) const ACTIVATION_DIRS: [&str; 5] = [
    "etc/dbus-1/system-services",
    "run/dbus-1/system-services",
    "usr/local/share/dbus-1/system-services",
    "usr/share/dbus-1/system-services",
    "lib/dbus-1/system-services",
];
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
const NATIVE: &str = "a22x-ofono.service";
const PREPARED: &str = "run/a22x-ofono-native/prepared.v1";
const ACTIVE: &str = "var/lib/a22x-ofono-native/active.v1";

fn get_unit(bus: &Connection, manager: &str, name: &str) -> Result<Option<dbus::Path<'static>>> {
    match pinned::proxy(bus, manager, ROOT).method_call(MANAGER, "GetUnit", (name,)) {
        Ok((path,)) => Ok(Some(path)),
        Err(e) if e.name() == Some("org.freedesktop.systemd1.NoSuchUnit") => Ok(None),
        Err(_) => Err(Fail::Owner),
    }
}
fn check_fields(
    bus: &Connection,
    manager: &str,
    path: &str,
    fields: &[(&str, &str, &str)],
) -> Result<()> {
    let c = pinned::proxy(bus, manager, path);
    for &(iface, key, expected) in fields {
        let (Variant(actual),): (Variant<String>,) = c
            .method_call(PROPS, "Get", (iface, key))
            .map_err(|_| Fail::Owner)?;
        require(actual == expected)?;
    }
    let (Variant(drops),): (Variant<Vec<String>>,) = c
        .method_call(PROPS, "Get", (UNIT, "DropInPaths"))
        .map_err(|_| Fail::Owner)?;
    activation::own_drop_ins(&drops, &[], Path::new(SYSTEM_ROOT), 0)
}

fn idle(bus: &Connection, manager: &str, name: &str, fragment: &str) -> Result<()> {
    let Some(path) = get_unit(bus, manager, name)? else {
        return Ok(());
    };
    check_fields(
        bus,
        manager,
        &path,
        &[
            (UNIT, "LoadState", "loaded"),
            (UNIT, "FragmentPath", fragment),
        ],
    )?;
    let c = pinned::proxy(bus, manager, &path);
    let (Variant(state),): (Variant<String>,) = c
        .method_call(PROPS, "Get", (UNIT, "ActiveState"))
        .map_err(|_| Fail::Owner)?;
    require(matches!(state.as_str(), "inactive" | "failed"))?;
    for key in ["MainPID", "ControlPID"] {
        let (Variant(pid),): (Variant<u32>,) = c
            .method_call(PROPS, "Get", (SERVICE, key))
            .map_err(|_| Fail::Owner)?;
        require(pid == 0)?;
    }
    let (Variant((job, path)),): (Variant<(u32, dbus::Path<'static>)>,) = c
        .method_call(PROPS, "Get", (UNIT, "Job"))
        .map_err(|_| Fail::Owner)?;
    require(job == 0 && &*path == "/")
}

/// The first visible definition of a stock unit, as pair_files found it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum StockFile {
    #[default]
    Absent,
    /// The /dev/null mask at this path.
    Masked(String),
    /// Only the MM alias: the enabled package's symlink at this path naming
    /// ModemManager.service (Mobian). Valid only while the manager is masked.
    NamesManager(String),
}

/// systemd's view of one stock unit against its file: absent; masked, with
/// its own package's drop-ins inert (systemd never starts a masked unit);
/// or the MM alias, which follows the manager's mask with load "error" (or
/// "masked").
fn stock_view(
    name: &str,
    file: &StockFile,
    manager: &StockFile,
    [load, active, fragment]: [&str; 3],
    drops: &[String],
) -> bool {
    use super::activation::inert_drop_ins;
    active == "inactive"
        && match file {
            StockFile::Absent => load == "not-found" && fragment.is_empty() && drops.is_empty(),
            StockFile::Masked(mask) => {
                load == "masked" && fragment == mask && inert_drop_ins(drops, &[name])
            }
            StockFile::NamesManager(_) => {
                name == STOCK[1]
                    && matches!(manager, StockFile::Masked(mask) if mask == fragment)
                    && matches!(load, "error" | "masked")
                    && inert_drop_ins(drops, &[STOCK[0], STOCK[1]])
            }
        }
}

fn stock(bus: &Connection, adm: &Admission) -> Result<()> {
    let manager = &adm.manager;
    let proxy = pinned::proxy(bus, manager, ROOT);
    let masks = &adm.profile.masks;
    for (name, file) in STOCK.into_iter().zip(masks) {
        let absent = *file == StockFile::Absent;
        let reply: std::result::Result<(String,), _> =
            proxy.method_call(MANAGER, "GetUnitFileState", (name,));
        match reply {
            Ok((s,)) => require(!absent && matches!(s.as_str(), "masked" | "masked-runtime"))?,
            Err(e)
                if absent
                    && matches!(
                        e.name(),
                        Some(
                            "org.freedesktop.DBus.Error.FileNotFound"
                                | "org.freedesktop.systemd1.NoSuchUnitFile"
                        )
                    ) => {}
            _ => return Err(Fail::Conflict),
        }
        if let Some(path) = get_unit(bus, manager, name)? {
            let c = pinned::proxy(bus, manager, &path);
            let text = |key: &str| -> Result<String> {
                let (Variant(v),): (Variant<String>,) = c
                    .method_call(PROPS, "Get", (UNIT, key))
                    .map_err(|_| Fail::Owner)?;
                Ok(v)
            };
            let (Variant(drops),): (Variant<Vec<String>>,) = c
                .method_call(PROPS, "Get", (UNIT, "DropInPaths"))
                .map_err(|_| Fail::Owner)?;
            let drops = activation::without_shared(drops, &adm.profile.root, adm.profile.uid)?;
            let view = [
                text("LoadState")?,
                text("ActiveState")?,
                text("FragmentPath")?,
            ];
            require(stock_view(
                name,
                file,
                &masks[0],
                view.each_ref().map(String::as_str),
                &drops,
            ))?;
        }
    }
    require(get_unit(bus, manager, "a22x-ofono-native.service")?.is_none())
}

fn native_unit(bus: &Connection, adm: &Admission, running: bool) -> Result<dbus::Path<'static>> {
    let path = get_unit(bus, &adm.manager, NATIVE)?.ok_or(Fail::Owner)?;
    require(&*path == "/org/freedesktop/systemd1/unit/a22x_2dofono_2eservice")?;
    check_fields(
        bus,
        &adm.manager,
        &path,
        &[
            (UNIT, "LoadState", "loaded"),
            (UNIT, "FragmentPath", NATIVE_UNIT),
            (SERVICE, "Type", "exec"),
            (SERVICE, "BusName", ""),
            (SERVICE, "Restart", "no"),
            (SERVICE, "User", "root"),
            (SERVICE, "Group", "root"),
        ],
    )?;
    let c = pinned::proxy(bus, &adm.manager, &path);
    let (Variant(state),): (Variant<String>,) = c
        .method_call(PROPS, "Get", (UNIT, "ActiveState"))
        .map_err(|_| Fail::Owner)?;
    require(if running {
        matches!(state.as_str(), "activating" | "active")
    } else {
        state == "inactive"
    })?;
    for (key, argv) in [
        (
            "ExecStart",
            [OWNER_ELF, "--service", "--bus-socket", service::SYSTEM].as_slice(),
        ),
        (
            "ExecStartPost",
            [a22x_release_pins::ADAPTER_READY, "${MAINPID}"].as_slice(),
        ),
    ] {
        let (Variant(commands),): (Variant<Vec<Exec>>,) = c
            .method_call(PROPS, "Get", (SERVICE, key))
            .map_err(|_| Fail::Owner)?;
        let [cmd] = commands.as_slice() else {
            return Err(Fail::Policy);
        };
        require(!cmd.2 && cmd.0 == argv[0] && cmd.1 == argv)?;
    }
    Ok(path)
}

fn native(bus: &Connection, adm: &Admission, expected_pid: u32) -> Result<()> {
    let path = native_unit(bus, adm, true)?;
    let (Variant(actual),): (Variant<u32>,) = pinned::proxy(bus, &adm.manager, &path)
        .method_call(PROPS, "Get", (SERVICE, "MainPID"))
        .map_err(|_| Fail::Owner)?;
    require(actual == expected_pid && actual > 1 && actual != adm.pid)?;
    // The test namespace supplies a synthetic proc tree below its own root.
    let exe = adm
        .profile
        .root
        .join(format!("proc/{actual}/exe"))
        .metadata()
        .map_err(|_| Fail::Owner)?;
    let checked = adm
        .profile
        .root
        .join(&OWNER_ELF[1..])
        .symlink_metadata()
        .map_err(|_| Fail::Owner)?;
    require((exe.dev(), exe.ino()) == (checked.dev(), checked.ino()))
}

// The record is owned, written, and retired exclusively by oFono. MM only
// binds it to this bus, this process and the two live admission generations.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Record {
    stamp: service::Stamp,
    client: u32,
    generation: [u64; 2],
}

fn guard(bus: &Connection, adm: &Admission, generation: [u64; 2]) -> Result<Record> {
    let p = &adm.profile;
    let active = p.root.join(ACTIVE);
    for dir in ["run", "var", "var/lib"] {
        service::directory(&p.root.join(dir), p.uid, false)?;
    }
    for dir in ["run/a22x-ofono-native", "var/lib/a22x-ofono-native"] {
        service::directory(&p.root.join(dir), p.uid, true)?;
    }
    require(!generation.contains(&0) && service::missing(&p.root.join(PREPARED)))?;
    let stamp = service::stamp(&active)?;
    let value = service::read(&active, p.uid, true, 320)?;
    let client = value
        .split_ascii_whitespace()
        .nth(4)
        .and_then(|v| v.parse::<u32>().ok())
        .ok_or(Fail::Policy)?;
    require(client > 0 && client != u32::MAX)?;
    p.client(client)?;
    let (id,): (String,) = bus
        .with_proxy(DBUS, DBUS_PATH, WAIT)
        .method_call(DBUS, "GetId", ())
        .map_err(|_| Fail::Owner)?;
    require(id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit()))?;
    let [a, b] = generation;
    let common = format!("{id} {} {} {client} {a} {b}", bus.unique_name(), adm.pid);
    let canonical = match adm.seal {
        None => format!("1 {common}\n"),
        Some([pid, pd, pi, bd, bi, size, stamp]) => {
            format!("2 {common} {pid} {pd} {pi} {bd} {bi} {size} {stamp}\n")
        }
    };
    require(value == canonical && service::stamp(&active)? == stamp)?;
    Ok(Record {
        stamp,
        client,
        generation,
    })
}

fn current(bus: &Connection) -> Result<Option<String>> {
    let daemon = bus.with_proxy(DBUS, DBUS_PATH, WAIT);
    let result: std::result::Result<(String,), _> =
        daemon.method_call(DBUS, "GetNameOwner", (OFONO,));
    match result {
        Ok((name,)) if name.starts_with(':') => Ok(Some(name)),
        Err(e) if e.name() == Some("org.freedesktop.DBus.Error.NameHasNoOwner") => Ok(None),
        _ => Err(Fail::Owner),
    }
}

/// Time reserved at startup for the adapter to bind to the first stable
/// pair of SIM snapshots. MM works on its own when it does not appear, and
/// one that appears later is still admitted. The binding takes 1.3 to 1.6 s.
/// Until it is over nothing may be written, so the first internet session,
/// calls and messages wait for a program which only old clients need.
const ADAPTER_WAIT: Duration = Duration::from_secs(4);

enum State {
    Waiting,
    Live {
        name: String,
        observation: Observed,
        origin: Option<Box<Origin>>,
    },
    Retiring {
        name: String,
        proof: Frozen<Box<Origin>>,
    },
}

impl State {
    fn withdraw(&mut self) {
        if let Self::Live {
            name,
            observation,
            origin,
            ..
        } = self
        {
            *self = Self::Retiring {
                name: name.clone(),
                proof: observation.freeze(origin.take()),
            };
        }
    }
}

pub(super) struct Pair(RefCell<State>, Cell<Option<Instant>>);
impl Pair {
    pub fn new() -> Self {
        Self(
            RefCell::new(State::Waiting),
            Cell::new(Instant::now().checked_add(ADAPTER_WAIT)),
        )
    }
    pub fn initial(&self, bus: &Connection, adm: &Admission) -> Result<()> {
        require(matches!(*self.0.borrow(), State::Waiting))?;
        stock(bus, adm)?;
        // After a crash the old adapter may still be stopping. It cannot
        // keep the modem offline. A later one is admitted as usual.
        if idle(bus, &adm.manager, NATIVE, NATIVE_UNIT).is_err() {
            self.1.set(None);
            crate::note("adapter not idle, MM starts without it");
            return Ok(());
        }
        // The adapter is stopped and its name is free. A ticket left by a
        // crash or an earlier boot refers to an MM that no longer exists.
        let root = &adm.profile.root;
        if !service::missing(&root.join(ACTIVE)) {
            adm.profile.retire(&root.join(ACTIVE))?;
            crate::note("stale adapter ticket set aside");
        }
        if !service::missing(&root.join(PREPARED)) {
            std::fs::remove_file(root.join(PREPARED)).map_err(|_| Fail::Policy)?;
        }
        Ok(())
    }
    pub fn changed(
        &self,
        bus: &Connection,
        adm: &Admission,
        old: String,
        new: String,
        generation: [u64; 2],
    ) {
        if new.is_empty() {
            let mut state = self.0.borrow_mut();
            if matches!(&*state, State::Live { name, .. } if *name == old) {
                state.withdraw();
                crate::note("adapter lost, MM continues");
            }
            return;
        }
        // Only the first owner of the name is admitted. A later or an
        // unverified one stays an ordinary client without the authority.
        if !old.is_empty() || !matches!(*self.0.borrow(), State::Waiting) {
            return;
        }
        match self.admit(bus, adm, &new, generation) {
            Ok(state) => *self.0.borrow_mut() = state,
            Err(_) => {
                self.1.set(None);
                crate::note("adapter not admitted, MM continues");
            }
        }
    }
    fn admit(
        &self,
        bus: &Connection,
        adm: &Admission,
        new: &str,
        generation: [u64; 2],
    ) -> Result<State> {
        adm.profile.confirm()?;
        require(
            current(bus)?.as_deref() == Some(new) && authority::uid(bus, new)? == adm.profile.uid,
        )?;
        let process = pid(bus, new)?;
        let record = guard(bus, adm, generation)?;
        stock(bus, adm)?;
        unit(bus, &adm.manager, adm.pid)?;
        native(bus, adm, process)?;
        // A missing preparation witness must not enable an alternative
        // retirement. Existing admissions can still use exact equality.
        let origin = Origin::capture(bus, adm, process, record)
            .ok()
            .map(Box::new);
        require(
            activation::activation(bus)? == adm.seal
                && owner(bus, SYSTEMD)? == adm.manager
                && owner(bus, MM)? == bus.unique_name().as_ref()
                && current(bus)?.as_deref() == Some(new),
        )?;
        adm.confirm_idle()?;
        Ok(State::Live {
            name: new.to_owned(),
            observation: Observed::admitted(generation),
            origin,
        })
    }
    /// The startup window in which the adapter may still bind itself.
    pub fn waiting(&self) -> bool {
        matches!(*self.0.borrow(), State::Waiting)
            && self.1.get().is_some_and(|limit| Instant::now() < limit)
    }
    /// The pair which the adapter was prepared for is gone. That adapter
    /// cannot bind any more. Its next start is admitted like a late one.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub fn missed(&self) {
        self.1.set(None);
    }
    /// End the window at once. True if it was still open.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub fn one_card(&self) -> bool {
        let open = self.waiting();
        if open {
            self.missed();
        }
        open
    }
    pub fn adapter(&self) -> bool {
        matches!(*self.0.borrow(), State::Live { .. })
    }
    pub fn adapter_lost(&self) -> bool {
        matches!(*self.0.borrow(), State::Retiring { .. })
    }
    pub fn observe(&self, sender: &str, generation: [u64; 2]) {
        if let State::Live {
            name, observation, ..
        } = &mut *self.0.borrow_mut()
        {
            if sender == name {
                observation.observe(generation);
            }
        }
    }
    pub fn permit(&self, sender: Option<(&str, [u64; 2])>) -> bool {
        match (&*self.0.borrow(), sender) {
            (
                State::Live {
                    name, observation, ..
                },
                Some((peer, generation)),
            ) => peer == name && observation.confirms(generation),
            (_, Some(_)) => false,
            (_, None) => !self.waiting(),
        }
    }
}

impl Admission {
    /// Only the one-shot ExecStop reader can take this frozen proof.
    /// No state transition out of Retiring is possible, even on failure.
    pub(crate) fn confirm_retirement(
        &self,
        bus: &Connection,
        sender: &str,
        initial: [u64; 2],
        last: [u64; 2],
    ) -> Result<()> {
        let pair = self.pair.as_ref().ok_or(Fail::Owner)?;
        let (proof, process) = {
            let mut state = pair.0.borrow_mut();
            let State::Retiring { name, proof } = &mut *state else {
                return Err(Fail::Owner);
            };
            require(sender != name && proof.matches(initial, last))?;
            let process = retirement::stopping_client(bus, self, sender)?;
            (proof.take(initial, last).ok_or(Fail::Owner)?, process)
        };
        proof.confirm(bus, self, sender, process, initial)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUN_MASK: &str = "/run/systemd/system/ModemManager.service";
    const TWEAKS: &str = "/usr/lib/systemd/system/ModemManager.service.d/mobile-tweaks.conf";

    #[test]
    fn an_enabled_alias_follows_only_the_masked_manager() {
        let manager = StockFile::Masked(RUN_MASK.into());
        let alias = StockFile::NamesManager(format!("/etc/systemd/system/{}", STOCK[1]));
        for load in ["error", "masked"] {
            assert!(stock_view(
                STOCK[1],
                &alias,
                &manager,
                [load, "inactive", RUN_MASK],
                &[]
            ));
        }
        for view in [
            ["loaded", "inactive", RUN_MASK],
            ["not-found", "inactive", RUN_MASK],
            ["error", "active", RUN_MASK],
            [
                "error",
                "inactive",
                "/etc/systemd/system/ModemManager.service",
            ],
            [
                "error",
                "inactive",
                "/usr/lib/systemd/system/ModemManager.service",
            ],
            ["error", "inactive", ""],
        ] {
            assert!(
                !stock_view(STOCK[1], &alias, &manager, view, &[]),
                "{view:?}"
            );
        }
        // The manager is not masked, or the state names another unit.
        let view = ["error", "inactive", RUN_MASK];
        assert!(!stock_view(STOCK[1], &alias, &StockFile::Absent, view, &[]));
        let other = StockFile::NamesManager(RUN_MASK.into());
        assert!(!stock_view(STOCK[1], &alias, &other, view, &[]));
        assert!(!stock_view(STOCK[2], &alias, &manager, view, &[]));
        assert!(!stock_view(STOCK[0], &alias, &manager, view, &[]));
    }

    #[test]
    fn vendor_drop_ins_are_inert_only_on_a_masked_stock_unit() {
        let manager = StockFile::Masked(RUN_MASK.into());
        let tweaks = [TWEAKS.to_owned()];
        let masked = ["masked", "inactive", RUN_MASK];
        assert!(stock_view(STOCK[0], &manager, &manager, masked, &tweaks));
        let alias = StockFile::NamesManager(format!("/etc/systemd/system/{}", STOCK[1]));
        assert!(stock_view(
            STOCK[1],
            &alias,
            &manager,
            ["error", "inactive", RUN_MASK],
            &tweaks
        ));
        let ofono = StockFile::Masked("/etc/systemd/system/ofono.service".into());
        let view = ["masked", "inactive", "/etc/systemd/system/ofono.service"];
        let own = ["/usr/lib/systemd/system/ofono.service.d/x.conf".to_owned()];
        assert!(stock_view(STOCK[2], &ofono, &manager, view, &own));
        assert!(!stock_view(STOCK[2], &ofono, &manager, view, &tweaks));
        // Not masked: the drop-in would change a startable unit.
        let absent = ["not-found", "inactive", ""];
        assert!(!stock_view(
            STOCK[0],
            &StockFile::Absent,
            &StockFile::Absent,
            absent,
            &tweaks
        ));
        for other in [
            "/override.conf",
            "/usr/lib/systemd/system/ModemManager.service.d/x.txt",
            "/usr/lib/systemd/system/service.d/x.conf",
            "/tmp/ModemManager.service.d/x.conf",
        ] {
            let drops = [TWEAKS.to_owned(), other.to_owned()];
            assert!(
                !stock_view(STOCK[0], &manager, &manager, masked, &drops),
                "{other}"
            );
        }
    }

    fn pair(state: State, limit: Option<Instant>) -> Pair {
        Pair(RefCell::new(state), Cell::new(limit))
    }
    fn live() -> State {
        State::Live {
            name: ":1.7".into(),
            observation: Observed::admitted([3, 4]),
            origin: None,
        }
    }

    #[test]
    fn mm_works_before_without_and_after_its_optional_adapter() {
        let soon = Instant::now().checked_add(Duration::from_secs(60));
        let adapter = Some((":1.7", [3, 4]));
        // Startup: the adapter binds first, for a bounded time only.
        let p = pair(State::Waiting, soon);
        assert!(p.waiting() && !p.permit(None) && !p.permit(adapter));
        let p = pair(State::Waiting, Some(Instant::now()));
        assert!(!p.waiting() && p.permit(None) && !p.permit(adapter));
        // Both work while it is present, for its confirmed SIM pair only.
        let p = pair(live(), soon);
        assert!(p.adapter() && p.permit(None) && p.permit(adapter));
        assert!(!p.permit(Some((":1.8", [3, 4]))) && !p.permit(Some((":1.7", [3, 5]))));
        // Its loss ends only its own permission, also after a SIM change.
        p.0.borrow_mut().withdraw();
        p.observe(":1.7", [3, 5]);
        assert!(p.adapter_lost() && !p.adapter() && !p.waiting());
        assert!(p.permit(None) && !p.permit(adapter));
    }
}

#[cfg(all(test, feature = "service", not(feature = "guest")))]
mod window_tests {
    use super::*;

    #[test]
    fn a_missed_adapter_ends_only_the_wait_and_may_come_later() {
        let pair = Pair::new();
        assert!(pair.waiting() && !pair.adapter() && !pair.adapter_lost());
        pair.missed();
        assert!(!pair.waiting() && !pair.adapter() && !pair.adapter_lost());
        // `changed` admits the first owner of the name in this state.
        assert!(matches!(*pair.0.borrow(), State::Waiting));
        // Within the 8.5 s in which the module keeps the first session.
        assert!(ADAPTER_WAIT >= Duration::from_secs(3) && ADAPTER_WAIT <= Duration::from_secs(5));
    }

    #[test]
    fn one_card_opens_the_modem_at_once_and_a_bound_adapter_stays() {
        let pair = Pair::new();
        assert!(!pair.permit(None));
        assert!(pair.one_card() && !pair.waiting() && pair.permit(None));
        // Said once only, and never to an adapter which is at work.
        assert!(!pair.one_card());
        let live = Pair(
            RefCell::new(State::Live {
                name: ":1.7".into(),
                observation: Observed::admitted([3, 4]),
                origin: None,
            }),
            Cell::new(Instant::now().checked_add(Duration::from_secs(60))),
        );
        assert!(!live.one_card() && live.adapter());
        assert!(live.permit(Some((":1.7", [3, 4]))));
    }
}
