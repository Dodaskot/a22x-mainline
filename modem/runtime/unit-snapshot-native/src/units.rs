// SPDX-License-Identifier: GPL-2.0-or-later
use crate::bus::{Bus, Peer, SERVICE, UNIT};
use crate::{DROP_IN, MM, OFONO, STORE, WRITER_PATH, ensure};
use a22x_admission_native::{
    Condition, LAUNCHER, MM_NAME, R1_LAYOUT, R1_OWNER, R1_READY, Result, SKIPPED, Unit,
    WaitingStore, drop_in,
};
use dbus::Path;

pub(super) type Argv = &'static [&'static [&'static str]];
pub(super) type Command<F> = (String, Vec<String>, F, u64, u64, u64, u64, u32, i32, i32);
pub(super) type TestRow = (String, bool, bool, String, i32);

struct Spec {
    id: &'static str,
    kind: &'static str,
    name: &'static str,
    restart: &'static str,
    prevent: &'static [i32],
    drop_ins: &'static [&'static str],
    start: Argv,
    post: Argv,
    condition: Argv,
}

const MANAGER: Spec = Spec {
    id: MM,
    kind: "dbus",
    name: MM_NAME,
    restart: "on-failure",
    // R1_MM_PREVENT_EXIT, as PID 1 reports it.
    prevent: &[78],
    drop_ins: &[DROP_IN],
    start: &[&[LAUNCHER]],
    post: &[],
    condition: R1_LAYOUT,
};
const ADAPTER: Spec = Spec {
    id: OFONO,
    kind: "exec",
    name: "",
    restart: "no",
    prevent: &[],
    drop_ins: &[],
    start: R1_OWNER,
    post: R1_READY,
    condition: &[],
};
const STORAGE: Spec = Spec {
    id: STORE,
    kind: "exec",
    name: "",
    restart: "always",
    prevent: &[73],
    drop_ins: &[],
    start: &[&[WRITER_PATH]],
    post: &[],
    condition: &[],
};

#[derive(Eq, PartialEq)]
pub(super) struct Commands {
    pub argv: Argv,
    // Keep PID, start/stop timestamps and exit status in the second-pass
    // comparison, including the condition and the post-start helper.
    records: Vec<Command<bool>>,
}

#[derive(Eq, PartialEq)]
pub(super) struct Entry {
    id: String,
    load: String,
    fragment: String,
    /// Our own drop-ins only, as the admission view compares them.
    drop_ins: String,
    /// Type-wide service drop-ins systemd also lists; the snapshot checks
    /// each file before any view is handed out.
    pub shared: Vec<String>,
    active: String,
    main_pid: u32,
    control_pid: u32,
    restarts: u32,
    pub kind: String,
    pub bus_name: String,
    pub restart: String,
    pub prevent: Vec<u32>,
    pub start: Commands,
    pub exec_start: String,
    pub post: Commands,
    pub condition: Commands,
}

impl Entry {
    pub fn unit(&self) -> Unit<'_> {
        Unit {
            id: &self.id,
            load: &self.load,
            fragment: &self.fragment,
            drop_ins: &self.drop_ins,
            active: &self.active,
            main_pid: self.main_pid,
            control_pid: self.control_pid,
            restarts: self.restarts,
        }
    }
}

#[derive(Eq, PartialEq)]
pub(super) struct Services {
    pub mm: Entry,
    pub ofono: Entry,
    pub store: Entry,
    pub sub_state: String,
    pub job: (u32, Path<'static>),
    pub waiting_start: Option<WaitingStore>,
    pub condition_result: bool,
    pub conditions: [Condition<'static>; 1],
}

struct Target<'a> {
    bus: &'a Bus<'a>,
    peer: &'a Peer,
    path: Path<'static>,
}

impl<'a> Target<'a> {
    fn open(bus: &'a Bus<'a>, peer: &'a Peer, id: &str) -> Result<Self> {
        Ok(Self {
            bus,
            peer,
            path: bus.unit(peer, id)?,
        })
    }

    fn get<T: dbus::arg::Arg + for<'b> dbus::arg::Get<'b>>(
        &self,
        interface: &str,
        name: &str,
    ) -> Result<T> {
        self.bus.property(self.peer, &self.path, interface, name)
    }

    // Only intern values after comparing the full arrays in both systemd
    // representations. The Ex properties also reveal prefixes other than '-'.
    fn commands(&self, name: &str, expected: Argv) -> Result<Commands> {
        let plain: Vec<Command<bool>> = self.get(SERVICE, name)?;
        let extended: Vec<Command<Vec<String>>> = self.get(SERVICE, &format!("{name}Ex"))?;
        ensure(
            plain.len() == expected.len() && extended.len() == expected.len(),
            "unit-command-count",
        )?;
        for ((cmd, ext), argv) in plain.iter().zip(&extended).zip(expected) {
            ensure(
                cmd.0 == argv[0]
                    && cmd.1 == *argv
                    && !cmd.2
                    && ext.0 == cmd.0
                    && ext.1 == cmd.1
                    && ext.2.is_empty(),
                "unit-command",
            )?;
            ensure(
                (cmd.3, cmd.4, cmd.5, cmd.6, cmd.7, cmd.8, cmd.9)
                    == (ext.3, ext.4, ext.5, ext.6, ext.7, ext.8, ext.9),
                "unit-command-changed",
            )?;
        }
        Ok(Commands {
            argv: expected,
            records: plain,
        })
    }

    fn read(&self, spec: &Spec) -> Result<Entry> {
        let id: String = self.get(UNIT, "Id")?;
        let load: String = self.get(UNIT, "LoadState")?;
        let fragment: String = self.get(UNIT, "FragmentPath")?;
        let paths: Vec<String> = self.get(UNIT, "DropInPaths")?;
        let reload: bool = self.get(UNIT, "NeedDaemonReload")?;
        let shared = drop_in::split(&paths, spec.drop_ins);
        ensure(
            id == spec.id
                && load == "loaded"
                && fragment == format!("/run/systemd/system/{id}")
                && shared.is_some()
                && !reload,
            "unit-definition",
        )?;
        let shared = shared
            .unwrap_or_default()
            .into_iter()
            .map(String::from)
            .collect();
        let active: String = self.get(UNIT, "ActiveState")?;
        let main_pid: u32 = self.get(SERVICE, "MainPID")?;
        let control_pid: u32 = self.get(SERVICE, "ControlPID")?;
        let restarts: u32 = self.get(SERVICE, "NRestarts")?;
        ensure(
            control_pid == 0
                && (restarts == 0 || id == MM)
                && ((matches!(active.as_str(), "inactive" | "failed") && main_pid == 0)
                    || (id == MM && active == "activating" && main_pid > 1)),
            "unit-running",
        )?;
        let kind: String = self.get(SERVICE, "Type")?;
        let bus_name: String = self.get(SERVICE, "BusName")?;
        let restart: String = self.get(SERVICE, "Restart")?;
        ensure(
            kind == spec.kind && bus_name == spec.name && restart == spec.restart,
            "unit-type",
        )?;
        let (codes, signals): (Vec<i32>, Vec<i32>) =
            self.get(SERVICE, "RestartPreventExitStatus")?;
        ensure(
            codes == spec.prevent && signals.is_empty(),
            "unit-prevent-exit",
        )?;
        let prevent = codes.into_iter().map(|n| n as u32).collect();
        let start = self.commands("ExecStart", spec.start)?;
        let [cmd] = start.records.as_slice() else {
            return Err("unit-command-count");
        };
        let exec_start = format!(
            "{{ path={} ; argv[]={} ; ignore_errors=no ; status={} }}",
            cmd.0,
            cmd.1.join(" "),
            cmd.9
        );
        let post = self.commands("ExecStartPost", spec.post)?;
        let condition = self.commands("ExecCondition", spec.condition)?;
        for name in ["ExecStartPre", "ExecReload", "ExecStop", "ExecStopPost"] {
            self.commands(name, &[])?;
        }
        Ok(Entry {
            id,
            load,
            fragment,
            drop_ins: spec.drop_ins.join(" "),
            shared,
            active,
            main_pid,
            control_pid,
            restarts,
            kind,
            bus_name,
            restart,
            prevent,
            start,
            exec_start,
            post,
            condition,
        })
    }
}

impl Services {
    /// Every type-wide drop-in listed on any of the three units, once.
    pub fn shared(&self) -> std::collections::BTreeSet<&str> {
        [&self.mm, &self.ofono, &self.store]
            .into_iter()
            .flat_map(|e| e.shared.iter().map(String::as_str))
            .collect()
    }

    pub fn read(bus: &Bus<'_>, peer: &Peer) -> Result<Self> {
        let mm = Target::open(bus, peer, MM)?.read(&MANAGER)?;
        let ofono = Target::open(bus, peer, OFONO)?.read(&ADAPTER)?;
        let sms = Target::open(bus, peer, STORE)?;
        let store = sms.read(&STORAGE)?;
        let sub_state: String = sms.get(UNIT, "SubState")?;
        let job: (u32, Path<'static>) = sms.get(UNIT, "Job")?;
        ensure(sub_state == "dead", "unit-store-busy")?;
        let waiting_start = if job.0 == 0 && &*job.1 == "/" {
            None
        } else {
            // Only before selection. Do not query arbitrary object paths or
            // list all jobs in PID 1's boot transaction.
            const JOB: &str = "org.freedesktop.systemd1.Job";
            let path = format!("/org/freedesktop/systemd1/job/{}", job.0);
            ensure(
                mm.main_pid == 0 && job.0 != 0 && *job.1 == path,
                "unit-store-busy",
            )?;
            let id: u32 = bus.property(peer, &path, JOB, "Id")?;
            let unit: (String, Path<'static>) = bus.property(peer, &path, JOB, "Unit")?;
            let kind: String = bus.property(peer, &path, JOB, "JobType")?;
            let state: String = bus.property(peer, &path, JOB, "State")?;
            Some(WaitingStore::checked(
                (job.0, &job.1),
                id,
                (&unit.0, &unit.1),
                &kind,
                &state,
            )?)
        };
        let condition_result: bool = sms.get(UNIT, "ConditionResult")?;
        let rows: Vec<TestRow> = sms.get(UNIT, "Conditions")?;
        let [row] = rows.as_slice() else {
            return Err("unit-conditions");
        };
        ensure(
            row.0 == SKIPPED.kind
                && row.1 == SKIPPED.trigger
                && row.2 == SKIPPED.negate
                && row.3 == SKIPPED.parameter
                && (-1..=1).contains(&row.4),
            "unit-conditions",
        )?;
        let conditions = [Condition {
            result: row.4,
            ..SKIPPED
        }];
        if waiting_start.is_some() {
            ensure(row.4 == 0, "unit-store-busy")?;
        }
        if mm.main_pid != 0 {
            ensure(
                !condition_result && conditions == [SKIPPED],
                "unit-store-not-skipped",
            )?;
        }
        Ok(Self {
            mm,
            ofono,
            store,
            sub_state,
            job,
            waiting_start,
            condition_result,
            conditions,
        })
    }
}
