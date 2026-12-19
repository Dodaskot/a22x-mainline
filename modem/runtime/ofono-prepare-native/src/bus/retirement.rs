// SPDX-License-Identifier: GPL-2.0-or-later
//! End of a completed R1 service lifetime. Only the adapter's own Job
//! must be empty. A queued shutdown of MM is compatible with ExecStop.
use super::{Bus, Exec, Identity, Port, SERVICE, UNIT, UNIT_PATH};
use crate::{need, Result, BAD, BUSY, CHANGED, OWNER, SOCKET};
use dbus::arg::{Arg, Get};
use dbus::Path;

const NAME: &str = "a22x-ofono.service";
const PATH: &str = "/org/freedesktop/systemd1/unit/a22x_2dofono_2eservice";
const FRAGMENT: &str = "/run/systemd/system/a22x-ofono.service";
const READY: &str = "/run/a22x/libexec/a22x-ofono-ready";

#[derive(PartialEq, Eq)]
struct Stopped {
    pid: u32,
    code: i32,
    status: i32,
    started: u64,
    active: u64,
    stopping: u64,
    exited: u64,
    inactive: u64,
    owner: Exec,
    ready: Exec,
}

impl<P: Port> Bus<P> {
    fn adapter<T: Arg + for<'a> Get<'a>>(
        &mut self,
        id: &Identity,
        interface: &str,
        key: &str,
    ) -> Result<T> {
        self.property(&id.manager, PATH, interface, key)
    }

    // The extended command also exposes prefixes that are invisible in
    // the legacy bool-only representation. Keep the entire execution
    // record so a different invocation cannot pass the second sample.
    fn commands(&mut self, id: &Identity, name: &str, expected: &[&str]) -> Result<Option<Exec>> {
        let old: Vec<Exec> = self.adapter(id, SERVICE, name)?;
        let ex: Vec<Exec<Vec<String>>> = self.adapter(id, SERVICE, &format!("{name}Ex"))?;
        if expected.is_empty() {
            need(old.is_empty() && ex.is_empty(), BAD)?;
            return Ok(None);
        }
        let [a]: [Exec; 1] = old.try_into().map_err(|_| BAD)?;
        let [b] = ex.as_slice() else { return Err(BAD) };
        need(
            a.0 == expected[0]
                && a.1 == expected
                && !a.2
                && a.0 == b.0
                && a.1 == b.1
                && b.2.is_empty()
                && (a.3, a.4, a.5, a.6, a.7, a.8, a.9) == (b.3, b.4, b.5, b.6, b.7, b.8, b.9),
            BAD,
        )?;
        Ok(Some(a))
    }

    fn stopped(&mut self, id: &Identity) -> Result<Stopped> {
        self.unit(&id.manager, NAME, PATH)?;
        for (iface, key, expected) in [
            (UNIT, "Id", NAME),
            (UNIT, "LoadState", "loaded"),
            (UNIT, "FragmentPath", FRAGMENT),
            (UNIT, "ActiveState", "inactive"),
            (UNIT, "SubState", "dead"),
            (SERVICE, "Type", "exec"),
            (SERVICE, "User", "root"),
            (SERVICE, "Group", "root"),
            (SERVICE, "BusName", ""),
            (SERVICE, "Restart", "no"),
            (SERVICE, "Result", "success"),
        ] {
            need(self.adapter::<String>(id, iface, key)? == expected, BAD)?;
        }
        need(
            self.adapter::<Vec<String>>(id, UNIT, "Names")? == [NAME],
            BAD,
        )?;
        let drop_ins: Vec<String> = self.adapter(id, UNIT, "DropInPaths")?;
        self.drop_ins(&drop_ins, &[])?;
        need(
            !self.adapter::<bool>(id, UNIT, "NeedDaemonReload")?
                && !self.adapter::<bool>(id, UNIT, "Transient")?,
            BAD,
        )?;
        for key in ["MainPID", "ControlPID", "NRestarts"] {
            need(self.adapter::<u32>(id, SERVICE, key)? == 0, BUSY)?;
        }
        for key in ["RestartPreventExitStatus", "SuccessExitStatus"] {
            let (codes, signals): (Vec<i32>, Vec<i32>) = self.adapter(id, SERVICE, key)?;
            need(codes.is_empty() && signals.is_empty(), BAD)?;
        }
        let owner = self
            .commands(
                id,
                "ExecStart",
                &[OWNER, "--service", "--bus-socket", SOCKET],
            )?
            .ok_or(BAD)?;
        let ready = self
            .commands(id, "ExecStartPost", &[READY, "${MAINPID}"])?
            .ok_or(BAD)?;
        for key in [
            "ExecCondition",
            "ExecStartPre",
            "ExecReload",
            "ExecStop",
            "ExecStopPost",
        ] {
            self.commands(id, key, &[])?;
        }
        need(
            self.adapter::<i32>(id, SERVICE, "KillSignal")? == libc::SIGTERM,
            BAD,
        )?;
        let state = Stopped {
            pid: self.adapter(id, SERVICE, "ExecMainPID")?,
            code: self.adapter(id, SERVICE, "ExecMainCode")?,
            status: self.adapter(id, SERVICE, "ExecMainStatus")?,
            started: self.adapter(id, SERVICE, "ExecMainStartTimestampMonotonic")?,
            active: self.adapter(id, UNIT, "ActiveEnterTimestampMonotonic")?,
            stopping: self.adapter(id, UNIT, "ActiveExitTimestampMonotonic")?,
            exited: self.adapter(id, SERVICE, "ExecMainExitTimestampMonotonic")?,
            inactive: self.adapter(id, UNIT, "InactiveEnterTimestampMonotonic")?,
            owner,
            ready,
        };
        need(
            state.pid > 1
                && state.pid != u32::MAX
                && state.pid != id.pid
                && state.started > 0
                && state.started <= state.active
                && state.active <= state.exited
                && state.exited <= state.inactive
                && state.active <= state.stopping
                && state.stopping <= state.inactive,
            BAD,
        )?;
        // ExecMain* is mandatory. A zero command record cannot replace it.
        // Reject any additional conflicting facts, including an
        // unsuccessful post-start helper.
        let main = &state.owner;
        let post = &state.ready;
        need(
            (main.7 == 0 || main.7 == state.pid)
                && ((main.8, main.9) == (0, 0) || (main.8, main.9) == (state.code, state.status))
                && (post.7 == 0
                    || (post.7 > 1
                        && post.7 != u32::MAX
                        && post.7 != id.pid
                        && post.7 != state.pid))
                && matches!((post.8, post.9), (0, 0) | (libc::CLD_EXITED, 0)),
            BAD,
        )?;
        // A bare SIGTERM result is also possible after a foreign termination.
        // Require systemd's stop transition before it observed the death.
        // The sender PID itself is not exposed by these properties.
        match (state.code, state.status) {
            (libc::CLD_EXITED, 0) => (),
            (libc::CLD_KILLED, libc::SIGTERM) if state.stopping < state.exited => (),
            _ => return Err(BAD),
        }
        let (job, path): (u32, Path<'static>) = self.adapter(id, UNIT, "Job")?;
        need(job == 0 && &*path == "/", BUSY)?;
        Ok(state)
    }

    pub(crate) fn verify_stop(&mut self, id: &Identity) -> Result<()> {
        let mut sample = || -> Result<_> {
            self.service(id)?;
            need(
                !self.property::<bool>(&id.manager, UNIT_PATH, UNIT, "NeedDaemonReload")?,
                BAD,
            )?;
            let pair = self.quiet_pair(id)?;
            Ok((pair, self.stopped(id)?))
        };
        let first = sample()?;
        need(sample()? == first, CHANGED)
    }
}
