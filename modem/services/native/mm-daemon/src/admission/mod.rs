//! Admission of a single, previously selected MM implementation. PID 1,
//! dbus-daemon and the selected files are checked before claiming the name.
//! No call here starts a unit or activates the stock telephony services.
use crate::{
    bus::{DBUS, DBUS_PATH, MM, OFONO, PROPS},
    ownership as strict,
};
use dbus::{
    arg::Variant,
    blocking::{stdintf::org_freedesktop_dbus::RequestNameReply, Connection},
    Message, MessageType,
};
use std::path::Path;
use std::time::Duration;

#[allow(dead_code, unused_imports)]
#[path = "../../../src/bin/ofono_owner/activation.rs"]
mod activation;
#[path = "../../../src/bin/shared/drop_in.rs"]
mod drop_in;
mod paired;
#[path = "../../../src/bin/shared/pinned.rs"]
mod pinned;
#[path = "files.rs"]
pub mod service;

const SYSTEMD: &str = "org.freedesktop.systemd1";
const ROOT: &str = "/org/freedesktop/systemd1";
const UNIT: &str = "org.freedesktop.systemd1.Unit";
const SERVICE: &str = "org.freedesktop.systemd1.Service";
const WAIT: Duration = Duration::from_secs(2);
/// systemd's DropInPaths name files of the running system; a type-wide
/// drop-in there (drop_in rule) is read from it, owned by root.
const SYSTEM_ROOT: &str = "/";

#[derive(Debug, Clone, Copy)]
pub enum Fail {
    Policy,
    Usage,
    Owner,
    Conflict,
    Reconcile,
    /// The system's layout or a distribution input refuses this service,
    /// read completely and consistently: a missing or foreign input, a
    /// pinned file with other bytes, a unit that PID 1 loaded differently.
    /// Only an administrator or a package changes it, never a restart.
    /// Anything that may still be moving stays `Policy`.
    Layout,
}
impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("admission denied")
    }
}
impl std::error::Error for Fail {}
type Result<T> = std::result::Result<T, Fail>;

mod authority {
    use super::{Connection, Fail, Result};
    pub(super) use super::{DBUS, DBUS_PATH, WAIT};
    pub(super) fn uid(bus: &Connection, name: &str) -> Result<u32> {
        let (uid,): (u32,) = bus
            .with_proxy(DBUS, DBUS_PATH, WAIT)
            .method_call(DBUS, "GetConnectionUnixUser", (name,))
            .map_err(|_| Fail::Owner)?;
        Ok(uid)
    }
}

fn require(condition: bool) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(Fail::Policy)
    }
}
/// `require` for a fact of the layout, already read without a race.
fn layout(condition: bool) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(Fail::Layout)
    }
}
fn owner(bus: &Connection, name: &str) -> Result<String> {
    let (value,): (String,) = bus
        .with_proxy(DBUS, DBUS_PATH, WAIT)
        .method_call(DBUS, "GetNameOwner", (name,))
        .map_err(|_| Fail::Owner)?;
    require(value.starts_with(':'))?;
    Ok(value)
}
fn pid(bus: &Connection, name: &str) -> Result<u32> {
    let (value,): (u32,) = bus
        .with_proxy(DBUS, DBUS_PATH, WAIT)
        .method_call(DBUS, "GetConnectionUnixProcessID", (name,))
        .map_err(|_| Fail::Owner)?;
    Ok(value)
}
fn ensure_unowned(bus: &Connection, name: &str) -> Result<()> {
    let (owned,): (bool,) = bus
        .with_proxy(DBUS, DBUS_PATH, WAIT)
        .method_call(DBUS, "NameHasOwner", (name,))
        .map_err(|_| Fail::Owner)?;
    require(!owned)
}

type Exec = (String, Vec<String>, bool, u64, u64, u64, u64, u32, i32, i32);

fn unit(bus: &Connection, manager: &str, pid: u32) -> Result<()> {
    let (path,): (dbus::Path<'static>,) = pinned::proxy(bus, manager, ROOT)
        .method_call(
            "org.freedesktop.systemd1.Manager",
            "GetUnit",
            ("a22x-modemd.service",),
        )
        .map_err(|_| Fail::Owner)?;
    let control = pinned::proxy(bus, manager, &path);
    // What PID 1 loaded changes only with a daemon-reload of other files.
    for (iface, key, want) in [
        (UNIT, "LoadState", "loaded"),
        (UNIT, "FragmentPath", service::UNIT),
        (SERVICE, "Type", "dbus"),
        (SERVICE, "BusName", MM),
        (SERVICE, "Restart", "on-failure"),
    ] {
        let (Variant(value),): (Variant<String>,) = control
            .method_call(PROPS, "Get", (iface, key))
            .map_err(|_| Fail::Owner)?;
        layout(value == want)?;
    }
    let (Variant(paths),): (Variant<Vec<String>>,) = control
        .method_call(PROPS, "Get", (UNIT, "DropInPaths"))
        .map_err(|_| Fail::Owner)?;
    // A foreign drop-in is the administrator's; reading a shared one is not.
    layout(drop_in::split(&paths, &[service::DROP]).is_some())?;
    activation::own_drop_ins(&paths, &[service::DROP], Path::new(SYSTEM_ROOT), 0)?;
    let (Variant(actual),): (Variant<u32>,) = control
        .method_call(PROPS, "Get", (SERVICE, "MainPID"))
        .map_err(|_| Fail::Owner)?;
    require(actual == pid)?;
    let (Variant(state),): (Variant<String>,) = control
        .method_call(PROPS, "Get", (UNIT, "ActiveState"))
        .map_err(|_| Fail::Owner)?;
    require(matches!(state.as_str(), "activating" | "active"))?;
    let (Variant(commands),): (Variant<Vec<Exec>>,) = control
        .method_call(PROPS, "Get", (SERVICE, "ExecStart"))
        .map_err(|_| Fail::Owner)?;
    let [cmd] = commands.as_slice() else {
        return Err(Fail::Layout);
    };
    let launcher = a22x_release_pins::MANAGER_LAUNCH;
    layout(!cmd.2 && cmd.0 == launcher && cmd.1 == [launcher])
}

// The last step of the old writer must already have been skipped by
// systemd. The manager is addressed by unique name with NO_AUTO_START.
// This check only queries state and can never mask, start or stop a unit.
fn writer(bus: &Connection, manager: &str) -> Result<()> {
    let (path,): (dbus::Path<'static>,) = pinned::proxy(bus, manager, ROOT)
        .method_call(
            "org.freedesktop.systemd1.Manager",
            "GetUnit",
            ("a22x-sms-store.service",),
        )
        .map_err(|_| Fail::Owner)?;
    require(&*path == "/org/freedesktop/systemd1/unit/a22x_2dsms_2dstore_2eservice")?;
    let control = pinned::proxy(bus, manager, &path);
    for (name, want) in [
        ("LoadState", "loaded"),
        ("FragmentPath", service::WRITER),
        ("ActiveState", "inactive"),
        ("SubState", "dead"),
    ] {
        let (Variant(value),): (Variant<String>,) = control
            .method_call(PROPS, "Get", (UNIT, name))
            .map_err(|_| Fail::Owner)?;
        require(value == want)?;
    }
    let (Variant(drops),): (Variant<Vec<String>>,) = control
        .method_call(PROPS, "Get", (UNIT, "DropInPaths"))
        .map_err(|_| Fail::Owner)?;
    activation::own_drop_ins(&drops, &[], Path::new(SYSTEM_ROOT), 0)?;
    for name in ["MainPID", "ControlPID"] {
        let (Variant(pid),): (Variant<u32>,) = control
            .method_call(PROPS, "Get", (SERVICE, name))
            .map_err(|_| Fail::Owner)?;
        require(pid == 0)?;
    }
    let (Variant((job, path)),): (Variant<(u32, dbus::Path<'static>)>,) = control
        .method_call(PROPS, "Get", (UNIT, "Job"))
        .map_err(|_| Fail::Owner)?;
    require(job == 0 && &*path == "/")?;
    let (Variant(result),): (Variant<bool>,) = control
        .method_call(PROPS, "Get", (UNIT, "ConditionResult"))
        .map_err(|_| Fail::Owner)?;
    require(!result)?;
    type Condition = (String, bool, bool, String, i32);
    let (Variant(conditions),): (Variant<Vec<Condition>>,) = control
        .method_call(PROPS, "Get", (UNIT, "Conditions"))
        .map_err(|_| Fail::Owner)?;
    require(
        conditions
            == [(
                "ConditionPathExists".into(),
                false,
                true,
                service::MARKER.into(),
                -1,
            )],
    )
}

pub struct Admission {
    pub profile: service::Profile,
    manager: String,
    pid: u32,
    seal: Option<activation::Seal>,
    pair: Option<paired::Pair>,
}

impl Admission {
    /// Real files below a synthetic root, without systemd and an adapter.
    #[cfg(all(test, feature = "service", not(feature = "guest")))]
    pub(crate) fn bench() -> Self {
        Self {
            profile: service::bench_profile(),
            manager: String::new(),
            pid: std::process::id(),
            seal: None,
            pair: None,
        }
    }

    /// The same, and the data interface has not appeared yet.
    #[cfg(all(test, feature = "service", not(feature = "guest")))]
    pub(crate) fn bench_without_link() -> Self {
        let mut this = Self::bench();
        this.profile.wait_for_link();
        this
    }

    pub fn open(bus: &Connection, root: &Path, socket: &str, uid: u32) -> Result<Self> {
        let mut profile = service::Profile::load(root, uid)?;
        crate::stage("bus");
        activation::bind(socket, uid)?;
        for name in [SYSTEMD, MM, OFONO] {
            let rule=format!("type='signal',sender='{DBUS}',interface='{DBUS}',path='{DBUS_PATH}',member='NameOwnerChanged',arg0='{name}'");
            bus.add_match_no_cb(&rule).map_err(|_| Fail::Owner)?;
        }
        crate::stage("peer");
        let manager = owner(bus, SYSTEMD)?;
        require(
            authority::uid(bus, &manager)? == uid
                && authority::uid(bus, &bus.unique_name())? == uid,
        )?;
        require(if socket == service::SYSTEM {
            pid(bus, &manager)? == 1
        } else {
            pid(bus, &manager)? > 1
        })?;
        let actual = pid(bus, &bus.unique_name())?;
        require(actual == std::process::id())?;
        ensure_unowned(bus, MM)?;
        ensure_unowned(bus, OFONO)?;
        crate::stage("activation");
        let seal = activation::activation(bus)?;
        if profile.paired && seal.is_none() {
            profile.confirm_no_descriptor()?;
        }
        crate::stage("unit");
        unit(bus, &manager, actual)?;
        crate::stage("writer");
        writer(bus, &manager)?;
        profile.acquire_writer()?;
        let adm = Self {
            pair: profile.paired.then(paired::Pair::new),
            profile,
            manager,
            pid: actual,
            seal,
        };
        if let Some(pair) = &adm.pair {
            pair.initial(bus, &adm)?;
        }
        Ok(adm)
    }
    pub fn claim(&self, bus: &Connection) -> Result<()> {
        self.profile.confirm()?;
        ensure_unowned(bus, MM)?;
        ensure_unowned(bus, OFONO)?;
        require(owner(bus, SYSTEMD)? == self.manager)?;
        unit(bus, &self.manager, self.pid)?;
        writer(bus, &self.manager)?;
        if let Some(pair) = &self.pair {
            pair.initial(bus, self)?;
            ensure_unowned(bus, OFONO)?;
        }
        require(activation::activation(bus)? == self.seal)?;
        require(
            bus.request_name(MM, false, false, true)
                .map_err(|_| Fail::Owner)?
                == RequestNameReply::PrimaryOwner,
        )?;
        self.verify(bus)
    }
    pub fn verify(&self, bus: &Connection) -> Result<()> {
        self.profile.confirm()?;
        require(
            owner(bus, MM)? == bus.unique_name().as_ref() && owner(bus, SYSTEMD)? == self.manager,
        )?;
        require(activation::activation(bus)? == self.seal)
    }
    /// Local part of `verify` for the running service. The bus delivers a
    /// NameOwnerChanged for MM, systemd and oFono before any later message,
    /// and `watch` ends the service or the adapter's permission on it.
    /// Repeating those questions to the bus and to systemd for every step
    /// took over 100 ms and expired the 100 ms window of kernel requests.
    pub fn current(&self, bus: &Connection) -> Result<()> {
        require(bus.channel().is_connected())?;
        self.profile.confirm()
    }
    pub fn confirm_idle(&self) -> Result<()> {
        self.profile.confirm()
    }
    /// The adapter released its name. MM itself continues.
    pub fn adapter_lost(&self) -> bool {
        self.pair.as_ref().is_some_and(paired::Pair::adapter_lost)
    }
    pub fn adapter(&self) -> bool {
        self.pair.as_ref().is_some_and(paired::Pair::adapter)
    }
    pub fn waiting_for_pair(&self) -> bool {
        self.pair.as_ref().is_some_and(paired::Pair::waiting)
    }
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub fn adapter_missed(&self) {
        if let Some(pair) = &self.pair {
            pair.missed();
        }
    }
    /// One card is in the phone and the other slot is empty. The adapter
    /// binds itself to two lines only, so there is nothing to wait for.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub fn one_card(&self) -> bool {
        self.pair.as_ref().is_some_and(paired::Pair::one_card)
    }
    /// MM may act on the modem: the startup window is over.
    #[cfg(not(feature = "guest"))]
    pub(crate) fn operational(&self) -> bool {
        !self.waiting_for_pair()
    }
    pub fn observed(&self, sender: &str, generation: [u64; 2]) {
        if let Some(pair) = &self.pair {
            pair.observe(sender, generation);
        }
    }
    pub fn permit_write(&self, bus: &Connection, sender: Option<(&str, [u64; 2])>) -> bool {
        match &self.pair {
            Some(pair) => self.current(bus).is_ok() && pair.permit(sender),
            None => sender.is_none(),
        }
    }
    pub fn verify_writer(&self, bus: &Connection) -> Result<()> {
        self.current(bus)
    }
    pub fn watch(
        &self,
        bus: &Connection,
        msg: &Message,
        generations: impl FnOnce() -> [u64; 2],
    ) -> Result<()> {
        if msg.msg_type() != MessageType::Signal
            || msg.sender().as_deref() != Some(DBUS)
            || msg.path().as_deref() != Some(DBUS_PATH)
            || msg.interface().as_deref() != Some(DBUS)
            || msg.member().as_deref() != Some("NameOwnerChanged")
        {
            return Ok(());
        }
        let (name, old, now) = msg
            .read3::<String, String, String>()
            .map_err(|_| Fail::Owner)?;
        require(match name.as_str() {
            MM => now == bus.unique_name().as_ref(),
            SYSTEMD => now == self.manager,
            OFONO => {
                // A separate oFono is a different D-Bus service and does
                // not reach this modem. It cannot take MM down.
                if let Some(pair) = &self.pair {
                    pair.changed(bus, self, old, now, generations());
                }
                true
            }
            _ => true,
        })
    }
}
