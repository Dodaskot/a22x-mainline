// SPDX-License-Identifier: GPL-2.0-or-later
use crate::{Bus, Inventory, Name, Result, Stock, Transcript, require};
mod r1;
pub use r1::*;

// Pinned artifacts in portable/runtime.py + mm_dispatch.py at 688d79f.
// The collector is responsible for descriptor identity, owner, mode and
// reading exactly the validated bytes, including independent loaded policy.
pub const MM_UNIT: &str = "2c94f76cb85b6cff01702f6c805af5ec6ddaad7abe0f98077d4c10be56c92abf";
pub const INBOX_UNIT: &str = "d3d2455471d3ced1e677c16ad5eab07d7a1a8fae8fb7a6d0243026d70e8c13ac";
pub const MM_DROP_IN: &str = "67c3caa5aea512e2a4454089f30097f8484a3fb30dd67303e8b44e9b21ced35c";
pub const STORE_UNIT: &str = "a19d8edfe85d8ccacf35133cb1e2db8e1e4a73a4c03c6f8cc44bc557d48687fe";
pub const WRITER: &str = "d5edb52c83ad27ca546744f95c875a03f30a655a9eb48d69e48f39bdd7fae9b4";
pub const DISPATCH: &str = "b335fb4bacd9ace46e7f9b9660881f5d2ec2f5f9ad261ec1e9aa4daef12b24cc";
pub const GENERATION: &str = "2f21737f4b241e344e87b00b92ddc456241b1ee9c22744c9c02404a502f94ad9";
pub const MM_POLICY: &str = "55584a2cb107c689d16b88a53c337d725855c4243c2f437ad4df127f11a95a49";
pub const OFONO_UNIT: &str = "a7e3f9d1ed89380321acb77e8384a6acbf090a567cd88f0fa39db82633bb5641";
pub const PYTHON_OFONO_UNIT: &str =
    "e199151cde5b165ad60373f748ba09c658646483031a2e53f6551acd5aa29764";
pub const OFONO_READY: &str = "34d85c232d8f8ccca7b31f1c306b6d1e1882699bdf9ae42fb3d01de71c5d913c";
pub const MM_NAME: &str = "org.freedesktop.ModemManager1";
pub const EXEC_PREFIX: &str = "{ path=/usr/bin/python3 ; argv[]=/usr/bin/python3 -IB /run/a22x/libexec/a22x-runtime.py mm-exec ; ignore_errors=no ; ";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Unit<'a> {
    pub id: &'a str,
    pub load: &'a str,
    pub fragment: &'a str,
    pub drop_ins: &'a str,
    pub active: &'a str,
    pub main_pid: u32,
    pub control_pid: u32,
    pub restarts: u32,
}
impl Unit<'_> {
    /// `drop_ins` are our own only: a collector removes the distribution's
    /// type-wide drop-ins after verifying each file (crate::drop_in).
    fn exact(self, name: &str, drop_ins: &str) -> bool {
        self.id == name
            && self.load == "loaded"
            && self.fragment.strip_prefix("/run/systemd/system/") == Some(name)
            && self.drop_ins == drop_ins
            && self.restarts == 0
    }
    pub(crate) fn stopped(self) -> bool {
        matches!(self.active, "inactive" | "failed")
            && self.main_pid == 0
            && self.control_pid == 0
            && self.restarts == 0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Manager<'a> {
    pub unit: Unit<'a>,
    pub kind: &'a str,
    pub bus_name: &'a str,
    pub restart: &'a str,
    pub exec_start: &'a str,
    pub unit_hash: &'a str,
    pub drop_in_hash: &'a str,
    pub dispatch_hash: &'a str,
    pub generation_hash: &'a str,
    pub policy_hash: &'a str,
    pub boot_policy_hash: &'a str,
    pub installed_policy_count: u8,
}

impl Manager<'_> {
    fn service(self, prefix: &str) -> Result<()> {
        require(
            self.unit.exact(
                "a22x-modemd.service",
                "/run/systemd/system/a22x-modemd.service.d/00-a22x-boot-layout.conf",
            ) && self.kind == "dbus"
                && self.bus_name == MM_NAME
                && self.restart == "no",
            "wrong-mm-service",
        )?;
        let e = self.exec_start;
        require(
            e.starts_with(prefix)
                && e.ends_with(" }")
                && e.matches("argv[]=").count() == 1
                && e.matches("path=").count() == 1
                && !e.contains(['\n', '\0']),
            "wrong-mm-exec",
        )
    }

    fn verify(self, out: &mut Transcript) -> Result<bool> {
        self.service(EXEC_PREFIX)?;
        require(
            matches!(self.unit_hash, MM_UNIT | INBOX_UNIT) && self.drop_in_hash == MM_DROP_IN,
            "wrong-mm-unit",
        )?;
        require(self.dispatch_hash == DISPATCH, "wrong-mm-dispatch")?;
        self.policy()?;
        out.field(self.unit_hash);
        Ok(self.unit_hash == INBOX_UNIT)
    }

    fn policy(self) -> Result<()> {
        require(self.generation_hash == GENERATION, "wrong-mm-generation")?;
        require(
            self.policy_hash == MM_POLICY
                && self.boot_policy_hash == MM_POLICY
                && self.installed_policy_count == 1,
            "wrong-mm-policy",
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Adapter<'a> {
    pub unit: Unit<'a>,
    pub kind: &'a str,
    pub bus_name: &'a str,
    pub restart: &'a str,
    pub unit_hash: &'a str,
    pub ready_hash: &'a str,
    pub python: Unit<'a>,
    pub python_hash: &'a str,
}

impl Adapter<'_> {
    fn verify(self) -> Result<()> {
        require(
            self.unit.exact("a22x-ofono-native.service", "")
                && self.kind == "exec"
                && self.bus_name.is_empty()
                && self.restart == "no"
                && self.unit_hash == OFONO_UNIT
                && self.python_hash == PYTHON_OFONO_UNIT
                && self.python.exact(
                    "a22x-ofono.service",
                    "/run/systemd/system/a22x-ofono.service.d/00-a22x-boot-layout.conf",
                ),
            "wrong-ofono-unit",
        )?;
        require(self.ready_hash == OFONO_READY, "wrong-ofono-ready")?;
        require(self.python.stopped(), "competing-a22x-ofono.service")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Condition<'a> {
    pub kind: &'a str,
    pub trigger: bool,
    pub negate: bool,
    pub parameter: &'a str,
    pub result: i32,
}

pub const SKIPPED: Condition<'static> = Condition {
    kind: "ConditionPathExists",
    trigger: false,
    negate: true,
    parameter: "/run/a22x-selected/mm.inbox.native",
    result: -1,
};

/// Exact PID 1 job observed while the selector still holds up UAPI. This
/// never authorizes the MM launcher or a handover to bypass the skip proof.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WaitingStore(u32);

impl WaitingStore {
    pub fn checked(
        job: (u32, &str),
        id: u32,
        unit: (&str, &str),
        kind: &str,
        state: &str,
    ) -> Result<Self> {
        let waiting = Self(id);
        require(
            waiting.matches(job)
                && unit
                    == (
                        "a22x-sms-store.service",
                        "/org/freedesktop/systemd1/unit/a22x_2dsms_2dstore_2eservice",
                    )
                && kind == "start"
                && state == "waiting",
            "store-job-pending",
        )?;
        Ok(waiting)
    }

    fn matches(self, job: (u32, &str)) -> bool {
        self.0 != 0
            && self.0 == job.0
            && job.1 == format!("/org/freedesktop/systemd1/job/{}", self.0)
    }
}

/// PID 1's independent condition result. An inactive unit by itself cannot
/// establish that the legacy SMS writer was actually skipped at MM exec.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Store<'a> {
    pub unit: Unit<'a>,
    pub sub_state: &'a str,
    pub unit_hash: &'a str,
    pub writer_hash: &'a str,
    pub job: (u32, &'a str),
    pub waiting_start: Option<WaitingStore>,
    pub condition_result: Option<bool>,
    pub conditions: &'a [Condition<'a>],
}
impl Store<'_> {
    fn verify(self, skip_required: bool) -> Result<()> {
        self.verify_at(skip_required, None)
    }

    fn verify_at(self, skip_required: bool, selection: Option<&mut Transcript>) -> Result<()> {
        require(
            // The writer program comes from this BOOT like every other one;
            // its bytes are no longer pinned (W07/W10).
            self.unit.exact("a22x-sms-store.service", "")
                && self.unit_hash == STORE_UNIT
                && !self.writer_hash.is_empty(),
            "wrong-store-unit",
        )?;
        require(
            self.unit.stopped() && self.unit.active == "inactive" && self.sub_state == "dead",
            "store-already-active",
        )?;
        if let Some(waiting) = self.waiting_start {
            let out = selection.ok_or("store-job-pending")?;
            require(
                !skip_required
                    && waiting.matches(self.job)
                    && self.condition_result.is_some()
                    && self.conditions
                        == [Condition {
                            result: 0,
                            ..SKIPPED
                        }],
                "store-job-pending",
            )?;
            out.field("r1-store-waiting-start");
            out.field(self.job.1);
            out.number(u64::from(self.condition_result == Some(true)));
        } else {
            require(self.job == (0, "/"), "store-job-pending")?;
        }
        if skip_required {
            require(
                self.condition_result == Some(false) && self.conditions == [SKIPPED],
                "store-not-skipped",
            )?;
        }
        Ok(())
    }
}

/// A verified negative is different from a missing observation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Mark {
    #[default]
    Unknown,
    Absent,
    Present,
}

/// Collector checks pending.* in the MM journal and *every* inbox entry.
/// Unknown includes a missing parent proof, a raced read or unsafe metadata.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Guards {
    pub mm_pending: Mark,
    pub inbox_entry: Mark,
    pub confirming: Mark,
    pub archive_pending: Mark,
    pub prepared: Mark,
    pub active: Mark,
}
impl Guards {
    pub(crate) fn check(self, prepared: Mark, active: Mark) -> Result<()> {
        require(
            self.mm_pending == Mark::Absent && self.inbox_entry == Mark::Absent,
            "mm-transition-pending",
        )?;
        require(
            self.confirming == Mark::Absent && self.archive_pending == Mark::Absent,
            "store-transition-pending",
        )?;
        require(
            self.prepared == prepared && self.active == active,
            "ofono-transition-pending",
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Host<'a> {
    pub inventory: Inventory,
    pub bus: Bus<'a>,
    pub stock: Stock<'a>,
    pub manager: Manager<'a>,
    pub adapter: Adapter<'a>,
    pub store: Store<'a>,
    pub guards: Guards,
    pub mm_owner: Name<'a>,
    pub ofono_owner: Name<'a>,
}

/// Separate proposed inbox unit. Its exact bytes include Restart=no,
/// RestartPreventExitStatus=73 and a single native ExecStart, no arguments.
pub const LAUNCH_UNIT: &str = "c881d485ff4720c28d090b255e5d7e8ae4b1b4b4b7afee15668e08c1b2686d78";
pub const LAUNCHER: &str = "/run/a22x/libexec/a22x-mm-launch";
const LAUNCH_PREFIX: &str = "{ path=/run/a22x/libexec/a22x-mm-launch ; argv[]=/run/a22x/libexec/a22x-mm-launch ; ignore_errors=no ; ";

impl Host<'_> {
    /// Dedicated pre-exec check. The independently pinned BOOT launcher is
    /// compared with the measured dispatch_hash. generation_hash identifies
    /// the reference reader contract ported to Rust. No source is executed.
    /// Existing handover and old BOOT entry points reject this unit.
    pub fn native_start(
        self,
        pid: u32,
        launcher_pin: &str,
        prevent_exit: &[u32],
    ) -> Result<crate::Digest> {
        let mut out = Transcript::new("a22x-mm-native-launch-v1");
        self.inventory.verify(&mut out)?;
        self.bus.verify(&mut out)?;
        self.stock.verify(&mut out)?;
        self.manager.service(LAUNCH_PREFIX)?;
        self.manager.policy()?;
        require(
            self.manager.unit_hash == LAUNCH_UNIT
                && self.manager.drop_in_hash == MM_DROP_IN
                && prevent_exit == [73],
            "wrong-mm-unit",
        )?;
        require(
            crate::pin(launcher_pin)
                && launcher_pin != DISPATCH
                && launcher_pin != GENERATION
                && self.manager.dispatch_hash == launcher_pin,
            "wrong-native-launcher",
        )?;
        let u = self.manager.unit;
        require(
            pid > 1
                && pid != self.bus.daemon_pid
                && u.main_pid == pid
                && u.active == "activating"
                && u.control_pid == 0,
            "wrong-mm-pid",
        )?;
        self.adapter.verify()?;
        require(self.adapter.unit.stopped(), "ofono-still-running")?;
        self.store.verify(true)?;
        self.guards.check(Mark::Absent, Mark::Absent)?;
        self.free()?;
        out.field(LAUNCH_UNIT);
        out.field(launcher_pin);
        out.number(pid.into());
        out.end()
    }

    pub(crate) fn verify(
        self,
        out: &mut Transcript,
        need_inbox: Option<bool>,
        skipped: bool,
    ) -> Result<()> {
        self.inventory.verify(out)?;
        self.bus.verify(out)?;
        self.stock.verify(out)?;
        let inbox = self.manager.verify(out)?;
        require(need_inbox.is_none_or(|v| v == inbox), "wrong-mm-profile")?;
        self.adapter.verify()?;
        self.store.verify(skipped)?;
        Ok(())
    }
    pub(crate) fn free(self) -> Result<()> {
        require(
            self.mm_owner == Name::Free,
            "occupied-org.freedesktop.ModemManager1",
        )?;
        require(self.ofono_owner == Name::Free, "occupied-org.ofono")
    }
}
