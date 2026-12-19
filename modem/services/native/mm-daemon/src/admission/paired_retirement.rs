//! Evidence kept from the supervised claim, available only to that
//! preparation's ExecStop process. MM never creates or updates either file.
use super::*;
use std::fs::{File, Metadata, OpenOptions};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

const PREPARE: &str = "a22x-ofono-prepare.service";
const PREPARE_UNIT: &str = "/run/systemd/system/a22x-ofono-prepare.service";
const PREPARE_PATH: &str = "/org/freedesktop/systemd1/unit/a22x_2dofono_2dprepare_2eservice";
const PREPARE_SHA: &str = "ae90b5dc7c3dbd7bb3b712b927041b55cb364a13fd61d3efe9b97dd99b365898";
const RUNTIME: &str = "/run/a22x/libexec/a22x-runtime";
const READ_ONLY: i32 = libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Invocation([u8; 16]);

impl Invocation {
    fn parse(bytes: Vec<u8>) -> Result<Self> {
        let value = bytes.try_into().map_err(|_| Fail::Owner)?;
        require(value != [0; 16])?;
        Ok(Self(value))
    }
    fn ticket(self) -> String {
        format!(
            "run/a22x-ofono-prepare.{:032x}",
            u128::from_be_bytes(self.0)
        )
    }
}

#[derive(PartialEq, Eq)]
struct Identity(u64, u64, i64, i64, u64);
impl Identity {
    fn read(m: Metadata) -> Result<Self> {
        require(m.mode() == 0o100600 && m.uid() == 0 && m.gid() == 0 && m.nlink() == 1)?;
        Ok(Self(m.dev(), m.ino(), m.ctime(), m.ctime_nsec(), m.len()))
    }
}

struct Held {
    path: PathBuf,
    file: File,
    id: Identity,
}
impl Held {
    fn capture(path: PathBuf, ticket: bool) -> Result<Self> {
        let id = Identity::read(path.symlink_metadata().map_err(|_| Fail::Policy)?)?;
        require(if ticket {
            id.4 == 0
        } else {
            (1..=320).contains(&id.4)
        })?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(READ_ONLY)
            .open(&path)
            .map_err(|_| Fail::Policy)?;
        let held = Self { path, file, id };
        held.confirm()?;
        Ok(held)
    }
    fn confirm(&self) -> Result<()> {
        require(
            Identity::read(self.file.metadata().map_err(|_| Fail::Policy)?)? == self.id
                && Identity::read(self.path.symlink_metadata().map_err(|_| Fail::Policy)?)?
                    == self.id,
        )
    }
}

fn prepare_stamp(adm: &Admission) -> Result<service::Stamp> {
    let root = &adm.profile.root;
    for dir in ["run", "run/systemd", "run/systemd/system"] {
        service::directory(&root.join(dir), 0, false)?;
    }
    let path = root.join(&PREPARE_UNIT[1..]);
    let stamp = service::stamp(&path)?;
    let body = service::read(&path, 0, false, 8192)?;
    require(crate::sha::digest(body.as_bytes()) == PREPARE_SHA && stamp == service::stamp(&path)?)?;
    Ok(stamp)
}

fn field<T: dbus::arg::Arg + for<'a> dbus::arg::Get<'a>>(
    bus: &Connection,
    adm: &Admission,
    path: &str,
    iface: &str,
    key: &str,
) -> Result<T> {
    let (Variant(value),): (Variant<T>,) = pinned::proxy(bus, &adm.manager, path)
        .method_call(PROPS, "Get", (iface, key))
        .map_err(|_| Fail::Owner)?;
    Ok(value)
}

fn lifecycle(bus: &Connection, adm: &Admission, path: &str, main: u32, control: u32) -> Result<()> {
    require(
        !field::<bool>(bus, adm, path, UNIT, "NeedDaemonReload")?
            && field::<u32>(bus, adm, path, SERVICE, "MainPID")? == main
            && field::<u32>(bus, adm, path, SERVICE, "ControlPID")? == control
            && field::<String>(bus, adm, path, SERVICE, "Result")? == "success",
    )
}

#[derive(PartialEq, Eq)]
struct Cycle {
    manager: Invocation,
    prepare: Invocation,
}
impl Cycle {
    fn read(bus: &Connection, adm: &Admission, stop: Option<u32>) -> Result<Self> {
        let mm = get_unit(bus, &adm.manager, "a22x-modemd.service")?.ok_or(Fail::Owner)?;
        require(
            &*mm == "/org/freedesktop/systemd1/unit/a22x_2dmodemd_2eservice"
                && field::<String>(bus, adm, &mm, UNIT, "ActiveState")? == "active"
                && field::<String>(bus, adm, &mm, UNIT, "SubState")? == "running",
        )?;
        lifecycle(bus, adm, &mm, adm.pid, 0)?;
        let manager = Invocation::parse(field(bus, adm, &mm, UNIT, "InvocationID")?)?;
        let path = get_unit(bus, &adm.manager, PREPARE)?.ok_or(Fail::Owner)?;
        require(&*path == PREPARE_PATH)?;
        let (state, sub) = if stop.is_some() {
            ("deactivating", "stop")
        } else {
            ("active", "exited")
        };
        check_fields(
            bus,
            &adm.manager,
            &path,
            &[
                (UNIT, "LoadState", "loaded"),
                (UNIT, "FragmentPath", PREPARE_UNIT),
                (UNIT, "ActiveState", state),
                (UNIT, "SubState", sub),
                (SERVICE, "Type", "oneshot"),
                (SERVICE, "Restart", "no"),
                (SERVICE, "User", "root"),
                (SERVICE, "Group", "root"),
            ],
        )?;
        lifecycle(bus, adm, &path, 0, stop.unwrap_or(0))?;
        require(field::<bool>(bus, adm, &path, SERVICE, "RemainAfterExit")?)?;
        for (key, arg) in [("ExecStart", "ofono-prepare"), ("ExecStop", "ofono-retire")] {
            let commands: Vec<Exec> = field(bus, adm, &path, SERVICE, key)?;
            let [cmd] = commands.as_slice() else {
                return Err(Fail::Policy);
            };
            require(!cmd.2 && cmd.0 == RUNTIME && cmd.1 == [RUNTIME, arg])?;
        }
        let prepare = Invocation::parse(field(bus, adm, &path, UNIT, "InvocationID")?)?;
        require(prepare != manager)?;
        Ok(Self { manager, prepare })
    }
}

// A different process running the same ELF has no standing. Check the
// approved unit and ControlPID before inspecting this narrowly scoped argv.
pub(super) fn stopping_client(bus: &Connection, adm: &Admission, sender: &str) -> Result<u32> {
    require(
        sender.starts_with(':')
            && sender != &*bus.unique_name()
            && authority::uid(bus, sender)? == 0
            && current(bus)?.is_none(),
    )?;
    let process = pid(bus, sender)?;
    require(
        process > 1
            && process != adm.pid
            && field::<u32>(bus, adm, PREPARE_PATH, SERVICE, "ControlPID")? == process
            && field::<String>(bus, adm, PREPARE_PATH, UNIT, "ActiveState")? == "deactivating"
            && field::<String>(bus, adm, PREPARE_PATH, UNIT, "SubState")? == "stop",
    )?;
    let (path,): (dbus::Path<'static>,) = pinned::proxy(bus, &adm.manager, ROOT)
        .method_call(MANAGER, "GetUnitByPID", (process,))
        .map_err(|_| Fail::Owner)?;
    require(&*path == PREPARE_PATH)?;
    let root = &adm.profile.root;
    let proc = root.join(format!("proc/{process}"));
    let expected = root
        .join(&OWNER_ELF[1..])
        .symlink_metadata()
        .map_err(|_| Fail::Owner)?;
    let exe = proc.join("exe").metadata().map_err(|_| Fail::Owner)?;
    require(expected.is_file() && (exe.dev(), exe.ino()) == (expected.dev(), expected.ino()))?;
    let argv = format!(
        "{OWNER_ELF}\0--retire\0--bus-socket\0{}\0--acknowledge-quiescent\0",
        service::SYSTEM
    );
    let mut actual = Vec::with_capacity(argv.len() + 1);
    OpenOptions::new()
        .read(true)
        .custom_flags(READ_ONLY)
        .open(proc.join("cmdline"))
        .map_err(|_| Fail::Owner)?
        .take(argv.len() as u64 + 1)
        .read_to_end(&mut actual)
        .map_err(|_| Fail::Owner)?;
    require(actual == argv.as_bytes() && pid(bus, sender)? == process)?;
    Ok(process)
}

fn clean_exit(code: i32, status: i32) -> bool {
    matches!(
        (code, status),
        (libc::CLD_EXITED, 0) | (libc::CLD_KILLED, libc::SIGTERM)
    )
}

fn stopped(bus: &Connection, adm: &Admission, process: u32) -> Result<()> {
    let path = native_unit(bus, adm, false)?;
    let (job, job_path): (u32, dbus::Path<'static>) = field(bus, adm, &path, UNIT, "Job")?;
    require(
        job == 0
            && &*job_path == "/"
            && field::<String>(bus, adm, &path, UNIT, "SubState")? == "dead",
    )?;
    lifecycle(bus, adm, &path, 0, 0)?;
    require(
        field::<u32>(bus, adm, &path, SERVICE, "ExecMainPID")? == process
            && clean_exit(
                field(bus, adm, &path, SERVICE, "ExecMainCode")?,
                field(bus, adm, &path, SERVICE, "ExecMainStatus")?,
            ),
    )
}

pub(super) struct Origin {
    active: Held,
    ticket: Held,
    cycle: Cycle,
    unit: service::Stamp,
    record: Record,
    adapter: u32,
}

impl Origin {
    pub(super) fn capture(
        bus: &Connection,
        adm: &Admission,
        adapter: u32,
        record: Record,
    ) -> Result<Self> {
        require(
            cfg!(all(feature = "service", not(feature = "guest")))
                && adm.profile.uid == 0
                && adm.profile.root == Path::new("/")
                && adm.profile.paired,
        )?;
        let unit = prepare_stamp(adm)?;
        require(pid(bus, &adm.manager)? == 1)?;
        let cycle = Cycle::read(bus, adm, None)?;
        let ticket = Held::capture(adm.profile.root.join(cycle.manager.ticket()), true)?;
        let active = Held::capture(adm.profile.root.join(ACTIVE), false)?;
        let origin = Self {
            active,
            ticket,
            cycle,
            unit,
            record,
            adapter,
        };
        origin.files(bus, adm, record.generation)?;
        Ok(origin)
    }

    fn files(&self, bus: &Connection, adm: &Admission, initial: [u64; 2]) -> Result<()> {
        self.ticket.confirm()?;
        self.active.confirm()?;
        require(prepare_stamp(adm)? == self.unit && guard(bus, adm, initial)? == self.record)?;
        self.active.confirm()?;
        self.ticket.confirm()
    }

    pub(super) fn confirm(
        &self,
        bus: &Connection,
        adm: &Admission,
        sender: &str,
        process: u32,
        initial: [u64; 2],
    ) -> Result<()> {
        require(process != self.adapter && pid(bus, &adm.manager)? == 1)?;
        self.files(bus, adm, initial)?;
        adm.verify(bus)?;
        stock(bus, adm)?;
        unit(bus, &adm.manager, adm.pid)?;
        stopped(bus, adm, self.adapter)?;
        require(Cycle::read(bus, adm, Some(process))? == self.cycle)?;
        adm.profile.no_pending_effects()?;
        self.files(bus, adm, initial)?;
        require(stopping_client(bus, adm, sender)? == process)?;
        adm.verify(bus)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_nonzero_invocations_and_only_normal_unit_exit() {
        for bytes in [vec![0; 16], vec![1; 15], vec![1; 17], vec![]] {
            assert!(Invocation::parse(bytes).is_err());
        }
        let id = Invocation::parse(vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 0xab])
            .unwrap();
        assert_eq!(
            id.ticket(),
            "run/a22x-ofono-prepare.000102030405060708090a0b0c0d0eab"
        );
        for code in 0..=4 {
            for status in 0..=16 {
                assert_eq!(
                    clean_exit(code, status),
                    matches!((code, status), (1, 0) | (2, 15))
                );
            }
        }
    }
}
