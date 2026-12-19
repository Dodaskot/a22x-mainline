// SPDX-License-Identifier: GPL-2.0-or-later
//! Native R1. Separate from every legacy policy and from the .9/.6 fixture.
use super::*;
use crate::{Digest, StockUnit};

/// portable/units/a22x-modemd-r1.service.in with a bounded automatic restart.
pub const R1_MM_UNIT: &str = "c856d605b3065e2092df14bfe721938163734453259738f6abfeb47845e5fe9f";
/// The unit's RestartPreventExitStatus=: the daemon's EX_CONFIG, a refusal
/// by the system's layout that no restart can change. Every other failure
/// restarts with a delay growing from RestartSec= to RestartMaxDelaySec=.
pub const R1_MM_PREVENT_EXIT: &[u32] = &[78];
pub const R1_DROP_IN: &str = "821e14786ad410d7e1818dedfb8b244b837f84656fae29beabb14c12466ea055";
pub const R1_OFONO_UNIT: &str = "527a163f4c22279ab91b3eecc85ea98f94907e52ed0ab3d0d5bbc094fc1177a3";
pub const R1_OFONO_ALIAS: &str = "dbus-org.ofono.service";
pub const R1_LEGACY: &str = "a22x-ofono-native.service";
pub const R1_LAYOUT: &[&[&str]] = &[&["/run/a22x/libexec/a22x-layout", "a22x-modemd.service"]];
pub const R1_OWNER: &[&[&str]] = &[&[
    "/run/a22x-selected/libexec/a22x-ofono/a22x-ofono-owner",
    "--service",
    "--bus-socket",
    "/run/dbus/system_bus_socket",
]];
pub const R1_READY: &[&[&str]] = &[&["/run/a22x/libexec/a22x-ofono-ready", "${MAINPID}"]];

/// PID 1's effective argv arrays, without dropping duplicate entries or
/// expanding the PID variable by hand. The unit bytes are also pinned.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct R1Adapter<'a> {
    pub unit: Unit<'a>,
    pub kind: &'a str,
    pub bus_name: &'a str,
    pub restart: &'a str,
    pub unit_hash: &'a str,
    pub ready_hash: &'a str,
    pub start: &'a [&'a [&'a str]],
    pub post: &'a [&'a [&'a str]],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct R1Host<'a> {
    pub inventory: Inventory,
    pub bus: Bus<'a>,
    pub stock: Stock<'a>,
    pub legacy: StockUnit<'a>,
    pub adapter_alias: StockUnit<'a>,
    /// Complete process inventory, excluding only the proven launcher PID
    /// at native_start. Missing or partial scans must report Unknown.
    pub direct_competitor: Mark,
    /// Another alias, drop-in, D-Bus service or launcher beyond the verified set.
    pub extra_provider: Mark,
    pub manager: Manager<'a>,
    pub condition: &'a [&'a [&'a str]],
    pub prevent_exit: &'a [u32],
    pub adapter: R1Adapter<'a>,
    pub store: Store<'a>,
    pub guards: Guards,
    pub mm_owner: Name<'a>,
    pub ofono_owner: Name<'a>,
}

impl R1Host<'_> {
    /// Independent, comparable snapshots before staging and publication.
    /// No new prepared.v1, active.v1, or skipped result is expected yet.
    pub fn before_selection(self, launcher_pin: &str, ready_pin: &str) -> Result<Digest> {
        self.verify(None, launcher_pin, ready_pin)
    }

    /// The fixed MM launcher owns the starting PID. Both well-known names
    /// remain free. A real negative result from the store condition is required.
    pub fn native_start(self, pid: u32, launcher_pin: &str, ready_pin: &str) -> Result<Digest> {
        self.verify(Some(pid), launcher_pin, ready_pin)
    }

    fn verify(self, pid: Option<u32>, launcher: &str, ready: &str) -> Result<Digest> {
        let mut out = Transcript::new("a22x-r1-before-mm-v1");
        self.inventory.verify(&mut out)?;
        self.bus.verify(&mut out)?;
        self.stock.verify(&mut out)?;
        self.legacy.verify(R1_LEGACY, &mut out)?;
        self.adapter_alias.verify(R1_OFONO_ALIAS, &mut out)?;
        require(
            self.direct_competitor == Mark::Absent && self.extra_provider == Mark::Absent,
            "r1-unverified-provider",
        )?;
        require(
            self.mm_owner == Name::Free && self.ofono_owner == Name::Free,
            "r1-names-busy",
        )?;
        self.guards.check(Mark::Absent, Mark::Absent)?;
        // The shared checks describe the older units, which never restart.
        // An automatic restart of this one is an ordinary start.
        let mut m = self.manager;
        require(m.restart == "on-failure", "r1-mm-unit")?;
        m.restart = "no";
        m.unit.restarts = 0;
        m.service(LAUNCH_PREFIX)?;
        m.policy()?;
        require(
            m.unit_hash == R1_MM_UNIT
                && m.drop_in_hash == R1_DROP_IN
                && self.prevent_exit == R1_MM_PREVENT_EXIT
                && self.condition == R1_LAYOUT,
            "r1-mm-unit",
        )?;
        let a = self.adapter;
        require(
            a.unit.exact("a22x-ofono.service", "")
                && a.unit.stopped()
                && a.kind == "exec"
                && a.bus_name.is_empty()
                && a.restart == "no"
                && a.unit_hash == R1_OFONO_UNIT
                && a.start == R1_OWNER
                && a.post == R1_READY,
            "r1-ofono-unit",
        )?;
        require(
            launcher != ready
                && [launcher, ready]
                    .into_iter()
                    .all(|s| crate::pin(s) && ![DISPATCH, GENERATION, OFONO_READY].contains(&s))
                && m.dispatch_hash == launcher
                && a.ready_hash == ready,
            "r1-launch-tools",
        )?;
        if let Some(pid) = pid {
            self.store.verify(true)?;
            require(
                pid > 1
                    && pid != self.bus.daemon_pid
                    && m.unit.main_pid == pid
                    && m.unit.active == "activating"
                    && m.unit.control_pid == 0,
                "r1-mm-pid",
            )?;
        } else {
            self.store.verify_at(false, Some(&mut out))?;
            require(m.unit.stopped(), "r1-mm-running")?;
        }
        out.number(pid.unwrap_or(0).into());
        for v in [
            launcher,
            ready,
            m.unit_hash,
            m.drop_in_hash,
            m.policy_hash,
            m.generation_hash,
            a.unit_hash,
            self.store.unit_hash,
            self.store.writer_hash,
        ] {
            out.field(v);
        }
        out.end()
    }
}
