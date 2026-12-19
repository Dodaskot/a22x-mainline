//! Explicit service selection. The same guard is used on a private
//! test bus in its own scratch root, and on the fixed system endpoint.
//! No path under the real root can be selected by a private-bus caller.
use super::*;
use authority::{DBUS, DBUS_PATH, WAIT};
use dbus::arg::Variant;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

#[path = "native_r.rs"]
mod native_r;
#[path = "retirement.rs"]
mod retirement;

pub(super) const SYSTEM: &str = "/run/dbus/system_bus_socket";
const SYSTEMD: &str = "org.freedesktop.systemd1";
const MANAGER_PATH: &str = "/org/freedesktop/systemd1";
const SELECTED: &str = "run/a22x-selected";
const RUN: &str = "run/a22x-ofono-native";
const STATE: &str = "var/lib/a22x-ofono-native";
const PREPARED: &str = "prepared.v1";
const ACTIVE: &str = "active.v1";

fn canonical(field: &str) -> Result<u32> {
    field
        .parse::<u32>()
        .ok()
        .filter(|v| *v != u32::MAX && field == v.to_string())
        .ok_or(Fail::Policy)
}

pub(super) fn directory(path: &Path, uid: u32, private: bool) -> Result<()> {
    let meta = path.symlink_metadata().map_err(|_| Fail::Policy)?;
    if !meta.is_dir()
        || meta.uid() != uid
        || meta.mode() & 0o022 != 0
        || private && meta.mode() & 0o777 != 0o700
    {
        return Err(Fail::Policy);
    }
    Ok(())
}

pub(super) fn read(path: &Path, uid: u32, private: bool, max: u64) -> Result<String> {
    let meta = path.symlink_metadata().map_err(|_| Fail::Policy)?;
    if !meta.is_file()
        || meta.uid() != uid
        || meta.nlink() != 1
        || meta.mode() & 0o022 != 0
        || private && meta.mode() & 0o777 != 0o600
        || meta.len() > max
    {
        return Err(Fail::Policy);
    }
    let file = File::open(path).map_err(|_| Fail::Store)?;
    let opened = file.metadata().map_err(|_| Fail::Store)?;
    if opened.dev() != meta.dev() || opened.ino() != meta.ino() {
        return Err(Fail::Policy);
    }
    let mut text = String::new();
    file.take(max + 1)
        .read_to_string(&mut text)
        .map_err(|_| Fail::Store)?;
    if text.len() as u64 != meta.len() {
        return Err(Fail::Policy);
    }
    Ok(text)
}

pub(super) fn missing(path: &Path) -> bool {
    path.symlink_metadata()
        .is_err_and(|e| e.kind() == ErrorKind::NotFound)
}

fn insert(path: &Path, data: &str) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|_| Fail::Store)?;
    file.write_all(data.as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(|_| Fail::Store)?;
    sync_parent(path)
}

fn discard(path: &Path) -> Result<()> {
    fs::remove_file(path).map_err(|_| Fail::Store)?;
    sync_parent(path)
}

fn sync_parent(path: &Path) -> Result<()> {
    File::open(path.parent().ok_or(Fail::Store)?)
        .and_then(|d| d.sync_all())
        .map_err(|_| Fail::Store)
}

// The service drops its name if an administrator changes policy, the
// selected profile or the state record. Nothing is cached from account
// records except their file identity. An idle service has no new timer.
#[derive(PartialEq, Eq)]
struct Stamp(u64, u64, i64, i64);
fn stamp(path: &Path) -> Result<Stamp> {
    let meta = path.symlink_metadata().map_err(|_| Fail::Policy)?;
    Ok(Stamp(
        meta.dev(),
        meta.ino(),
        meta.ctime(),
        meta.ctime_nsec(),
    ))
}

pub(super) struct Admission {
    record: Selection,
    files: Vec<(PathBuf, Stamp)>,
    native: Option<native_r::Proof>,
    prepared: PathBuf,
}
impl Admission {
    fn new(paths: &Paths, record: &Selection, native: Option<native_r::Proof>) -> Result<Self> {
        let mut files = vec![
            paths.root.join("etc/passwd"),
            paths.root.join("etc/group"),
            paths.root.join(SELECTED).join("ofono.enabled"),
            paths.root.join(SELECTED).join("ofono.native"),
            paths.active.clone(),
        ];
        if record.daemon.is_some() {
            files.extend(ownership::guarded_files(&paths.root));
        }
        let files = files
            .into_iter()
            .map(|path| stamp(&path).map(|id| (path, id)))
            .collect::<Result<_>>()?;
        let grant = Self {
            record: record.clone(),
            files,
            native,
            prepared: paths.prepared.clone(),
        };
        paths.allow(record.client)?;
        for (marker, _) in &grant.files[2..4] {
            if read(marker, paths.uid, false, 2)? != "1\n" {
                return Err(Fail::Policy);
            }
        }
        if Selection::decode(&paths.active, paths.uid)? != *record {
            return Err(Fail::Reconcile);
        }
        grant.current()?;
        Ok(grant)
    }

    pub(super) fn current(&self) -> Result<()> {
        if let Some(proof) = &self.native {
            if !missing(&self.prepared) {
                return Err(Fail::Reconcile);
            }
            proof.current()?;
        }
        for (path, expected) in &self.files {
            if stamp(path)? != *expected {
                return Err(Fail::Policy);
            }
        }
        Ok(())
    }

    pub(super) fn admit(&self, bus: &Connection, local: u32, radios: &Radios) -> Result<()> {
        self.record.admit(bus, local, radios)?;
        if let Some(proof) = &self.native {
            proof.confirm_pair(&self.record.admission_pair(bus)?)?;
        }
        self.before_action(bus)
    }

    pub(super) fn before_action(&self, bus: &Connection) -> Result<()> {
        if let Some(proof) = &self.native {
            proof.manager(bus, self.record.pid, true)?;
            self.record.peer(bus)?;
        }
        self.current()
    }

    pub(super) fn paired(&self) -> bool {
        self.native.is_some()
    }
}

struct Paths {
    root: PathBuf,
    uid: u32,
    prepared: PathBuf,
    active: PathBuf,
    _lock: File,
}

impl Paths {
    // The optional ofono-owner target requires Rust 1.89 for File::try_lock.
    #[allow(clippy::incompatible_msrv)]
    fn new(socket: &str, uid: u32, prepare: bool) -> Result<Self> {
        // connect() has checked socket ownership, parent and spelling.
        let root = if socket == SYSTEM {
            PathBuf::from("/")
        } else {
            Path::new(socket).parent().ok_or(Fail::Policy)?.to_owned()
        };
        for part in ["", "run", "etc", "var", "var/lib", SELECTED] {
            directory(&root.join(part), uid, false)?;
        }
        for marker in ["ofono.enabled", "ofono.native"] {
            if read(&root.join(SELECTED).join(marker), uid, false, 2)? != "1\n" {
                return Err(Fail::Policy);
            }
        }
        for part in [STATE, RUN] {
            let path = root.join(part);
            if prepare && missing(&path) {
                DirBuilder::new()
                    .mode(0o700)
                    .create(&path)
                    .map_err(|_| Fail::Store)?;
                sync_parent(&path)?;
            }
            directory(&path, uid, true)?;
        }
        let lock = File::open(root.join(STATE)).map_err(|_| Fail::Store)?;
        lock.try_lock().map_err(|_| Fail::Reconcile)?;
        let prepared = root.join(RUN).join(PREPARED);
        let active = root.join(STATE).join(ACTIVE);
        Ok(Self {
            root,
            uid,
            prepared,
            active,
            _lock: lock,
        })
    }

    fn allow(&self, user: u32) -> Result<()> {
        // Local accounts only. External or ambiguous NSS identities need
        // a separate demonstrable policy. Never log the account records.
        if user == 0 {
            return Err(Fail::Policy);
        }
        let passwd = read(&self.root.join("etc/passwd"), self.uid, false, 1 << 20)?;
        let groups = read(&self.root.join("etc/group"), self.uid, false, 1 << 20)?;
        let mut matched = None;
        for row in passwd.lines() {
            let fields: Vec<_> = row.split(':').collect();
            if fields.len() != 7 || fields[0].is_empty() || fields[0].contains(',') {
                return Err(Fail::Policy);
            }
            if canonical(fields[2])? == user
                && matched
                    .replace((fields[0], canonical(fields[3])?))
                    .is_some()
            {
                return Err(Fail::Policy);
            }
        }
        let (selected, primary) = matched.ok_or(Fail::Policy)?;
        if passwd
            .lines()
            .filter(|line| line.split(':').next() == Some(selected))
            .count()
            != 1
        {
            return Err(Fail::Policy);
        }
        let mut allowed = false;
        let mut names = std::collections::BTreeSet::new();
        for row in groups.lines() {
            let fields: Vec<_> = row.split(':').collect();
            if fields.len() != 4 || !names.insert(fields[0]) {
                return Err(Fail::Policy);
            }
            if matches!(fields[0], "a22x-phone" | "wheel" | "sudo")
                && (canonical(fields[2])? == primary
                    || fields[3].split(',').any(|name| name == selected))
            {
                allowed = true;
            }
        }
        if allowed {
            Ok(())
        } else {
            Err(Fail::Policy)
        }
    }
}

fn manager(bus: &Connection, local: u32, pid: u32) -> Result<String> {
    let daemon = bus.with_proxy(DBUS, DBUS_PATH, WAIT);
    let (owner,): (String,) = daemon
        .method_call(DBUS, "GetNameOwner", (SYSTEMD,))
        .map_err(|_| Fail::Owner)?;
    if !owner.starts_with(':') || authority::uid(bus, &owner)? != local {
        return Err(Fail::Owner);
    }
    let endpoint = crate::pinned::proxy(bus, &owner, MANAGER_PATH);
    let (path,): (ObjectPath,) = endpoint
        .method_call(
            "org.freedesktop.systemd1.Manager",
            "GetUnit",
            ("a22x-modemd.service",),
        )
        .map_err(|_| Fail::Owner)?;
    let unit = crate::pinned::proxy(bus, &owner, &path);
    let (Variant(actual),): (Variant<u32>,) = unit
        .method_call(
            PROPS,
            "Get",
            ("org.freedesktop.systemd1.Service", "MainPID"),
        )
        .map_err(|_| Fail::Owner)?;
    let (Variant(state),): (Variant<String>,) = unit
        .method_call(
            PROPS,
            "Get",
            ("org.freedesktop.systemd1.Unit", "ActiveState"),
        )
        .map_err(|_| Fail::Owner)?;
    if actual != pid || state != "active" {
        return Err(Fail::Owner);
    }
    let (id,): (String,) = daemon
        .method_call(DBUS, "GetId", ())
        .map_err(|_| Fail::Owner)?;
    if id.len() != 32 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(Fail::Shape);
    }
    Ok(id)
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Selection {
    bus: String,
    owner: String,
    pid: u32,
    client: u32,
    generation: [u64; 2],
    daemon: Option<ownership::Seal>,
}

impl Selection {
    fn admission_pair(&self, bus: &Connection) -> Result<authority::Lines> {
        // Only the paired native profile has this restriction. Incomplete
        // MM evidence is not proof of an empty physical slot.
        if self.generation.contains(&0) {
            return Err(Fail::Policy);
        }
        self.peer(bus)?;
        let peer = Peer::new(MM, &self.owner, &self.pid.to_string()).map_err(|_| Fail::Owner)?;
        let lines = idle_snapshot(bus, &peer)?;
        if lines.len() != 2 {
            return Err(Fail::Reconcile);
        }
        Ok(lines)
    }

    fn peer(&self, bus: &Connection) -> Result<()> {
        let peer = Peer::new(MM, &self.owner, &self.pid.to_string()).map_err(|_| Fail::Owner)?;
        peer.verify(bus).map_err(|_| Fail::Owner)?;
        if authority::uid(bus, &self.owner)? != 0 {
            return Err(Fail::Owner);
        }
        Ok(())
    }
    pub(super) fn admit(&self, bus: &Connection, local: u32, radios: &Radios) -> Result<()> {
        let mut current = [0; 2];
        for radio in radios.values() {
            current[usize::from(radio.key.slot.number() - 1)] = radio.key.generation;
        }
        if current != self.generation
            || quiet(bus, local, &self.owner, self.pid, self.client)? != *self
        {
            return Err(Fail::Reconcile);
        }
        Ok(())
    }
    fn encode(&self) -> String {
        let common = format!(
            "{} {} {} {} {} {}",
            self.bus, self.owner, self.pid, self.client, self.generation[0], self.generation[1]
        );
        match self.daemon {
            None => format!("1 {common}\n"),
            Some([pid, pd, pi, bd, bi, size, stamp]) => {
                format!("2 {common} {pid} {pd} {pi} {bd} {bi} {size} {stamp}\n")
            }
        }
    }
    fn decode(path: &Path, local: u32) -> Result<Self> {
        let text = read(path, local, true, 320)?;
        Self::parse(&text)
    }

    fn parse(text: &str) -> Result<Self> {
        let parts: Vec<_> = text.split_ascii_whitespace().collect();
        let [version, bus, owner, pid, client, a, b, extra @ ..] = parts.as_slice() else {
            return Err(Fail::Reconcile);
        };
        let daemon = match (*version, extra) {
            ("1", []) => None,
            ("2", [_, _, _, _, _, _, _]) => {
                let mut seal = [0; 7];
                for (field, slot) in extra.iter().zip(seal.iter_mut()) {
                    *slot = field.parse().map_err(|_| Fail::Reconcile)?;
                }
                Some(seal)
            }
            _ => return Err(Fail::Reconcile),
        };
        let row = Self {
            daemon,
            bus: bus.to_string(),
            owner: owner.to_string(),
            pid: canonical(pid)?,
            client: canonical(client)?,
            generation: [
                a.parse().map_err(|_| Fail::Reconcile)?,
                b.parse().map_err(|_| Fail::Reconcile)?,
            ],
        };
        if text != row.encode() {
            return Err(Fail::Reconcile);
        }
        Ok(row)
    }

    // Keep active.v1, retirement and reconciliation byte-compatible. Only
    // the one-shot preparation carries the R1 receipt, never the active guard.
    fn preparation(&self, receipt: &str, seal: &str) -> String {
        format!("R1 {receipt}\nMM1 {seal}\n{}", self.encode())
    }
    fn prepared(text: &str) -> Result<(Self, &str, &str)> {
        fn row<'a>(input: &'a str, label: &str) -> Result<(&'a str, &'a str)> {
            let (line, rest) = input.split_once('\n').ok_or(Fail::Reconcile)?;
            let hash = line
                .strip_prefix(label)
                .filter(|s| {
                    s.len() == 64
                        && s.bytes().any(|b| b != b'0')
                        && s.bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                })
                .ok_or(Fail::Reconcile)?;
            Ok((hash, rest))
        }
        let (receipt, rest) = row(text, "R1 ")?;
        let (seal, body) = row(rest, "MM1 ")?;
        Ok((Self::parse(body)?, receipt, seal))
    }
}

pub(super) fn quiet(
    bus: &Connection,
    local: u32,
    owner: &str,
    pid: u32,
    client: u32,
) -> Result<Selection> {
    quiet_observation(bus, local, owner, pid, client).map(|state| state.selection)
}

#[derive(PartialEq, Eq)]
struct Observation {
    selection: Selection,
    lines: authority::Lines,
    children: authority::Children,
}

fn quiet_observation(
    bus: &Connection,
    local: u32,
    owner: &str,
    pid: u32,
    client: u32,
) -> Result<Observation> {
    let peer = Peer::new(MM, owner, &pid.to_string()).map_err(|_| Fail::Owner)?;
    let daemon = ownership::check(bus, &[OFONO], Some(&peer)).map_err(|e| {
        if !READ_ONLY && e == Fail::Owner {
            Fail::Owner
        } else {
            Fail::Conflict
        }
    })?;
    peer.verify(bus).map_err(|_| Fail::Owner)?;
    if authority::uid(bus, &bus.unique_name())? != local || authority::uid(bus, owner)? != local {
        return Err(Fail::Owner);
    }
    let id = manager(bus, local, pid)?;
    let (lines, children) = idle_state(bus, &peer)?;
    let mut generation = [0, 0];
    for (_, slot, token, _) in lines.values() {
        generation[(*slot - 1) as usize] = *token;
    }
    peer.verify(bus).map_err(|_| Fail::Owner)?;
    let selection = Selection {
        daemon,
        bus: id,
        owner: owner.to_owned(),
        pid,
        client,
        generation,
    };
    Ok(Observation {
        selection,
        lines,
        children,
    })
}

fn idle_snapshot(bus: &Connection, peer: &Peer<'_>) -> Result<authority::Lines> {
    idle_state(bus, peer).map(|(lines, _)| lines)
}

fn idle_state(
    bus: &Connection,
    peer: &Peer<'_>,
) -> Result<(authority::Lines, authority::Children)> {
    let first = authority::snapshot(bus, peer)?;
    let proof = inspection::inspect(bus, peer, &first.0, &first.1)?;
    if proof.slots == 0
        || proof.slots != proof.sms
        || proof.slots != proof.voice
        || proof.slots != proof.release
        || proof.slots != proof.ussd
    {
        return Err(Fail::Policy);
    }
    if proof.pending != 0
        || proof.unbound_calls != 0
        || proof.voice_work != 0
        || proof.sms_work != 0
        || proof.ussd_work != 0
        || proof.uncertain != 0
    {
        return Err(Fail::Reconcile);
    }
    if first != authority::snapshot(bus, peer)? {
        return Err(Fail::Stale);
    }
    Ok(first)
}

// Do not retire a different activation after waiting for systemd and two
// matching MM snapshots. Recreating the same bytes is not the same guard.
#[derive(PartialEq, Eq)]
struct Active {
    identity: Stamp,
    selection: Selection,
}

impl Active {
    fn read(paths: &Paths, native: bool) -> Result<Self> {
        if !missing(&paths.prepared) {
            return Err(Fail::Reconcile);
        }
        let identity = stamp(&paths.active)?;
        let selection = Selection::decode(&paths.active, paths.uid)?;
        if !missing(&paths.prepared)
            || stamp(&paths.active)? != identity
            || (native && (selection.generation.contains(&0) || selection.client == 0))
        {
            return Err(Fail::Reconcile);
        }
        Ok(Self {
            identity,
            selection,
        })
    }
}

pub(super) fn run(args: &[String]) -> Result<()> {
    let [mode, endpoint, socket, rest @ ..] = args else {
        return Err(Fail::Usage);
    };
    if endpoint != "--bus-socket" {
        return Err(Fail::Usage);
    }
    let action = match (mode.as_str(), rest) {
        ("--prepare", [a, owner, b, pid, c, client])
            if a == "--mm-owner" && b == "--mm-pid" && c == "--client-uid" =>
        {
            Some((owner, canonical(pid)?, canonical(client)?))
        }
        ("--service", []) | ("--discard-preparation", []) => None,
        ("--retire", [ack]) if ack == "--acknowledge-quiescent" => None,
        _ => return Err(Fail::Usage),
    };
    let (connection, local) = authority::connect(socket)?;
    ownership::bind(socket, local)?;
    let paths = Paths::new(socket, local, action.is_some())?;
    if mode == "--retire" {
        retirement::check(&connection, &paths, socket == SYSTEM)?;
        discard(&paths.active)?;
        println!("RETIRED");
        return Ok(());
    }
    if !missing(&paths.active) {
        return Err(Fail::Reconcile);
    }
    if let Some((owner, pid, client)) = action {
        if !missing(&paths.prepared) {
            return Err(Fail::Reconcile);
        }
        paths.allow(client)?;
        let native = (socket == SYSTEM)
            .then(|| native_r::Proof::system(pid, args, None))
            .transpose()?;
        let record = quiet(&connection, local, owner, pid, client)?;
        let data = if let Some(proof) = native {
            proof.manager(&connection, pid, false)?;
            let lines = record.admission_pair(&connection)?;
            proof.prepare(&record, &lines)?
        } else {
            record.encode()
        };
        insert(&paths.prepared, &data)?;
        println!("PREPARED");
        return Ok(());
    }
    let data = read(&paths.prepared, local, true, 457)?;
    let (selected, receipt) = if socket == SYSTEM {
        let (record, hash, seal) = Selection::prepared(&data)?;
        (record, Some((hash, seal)))
    } else {
        (Selection::parse(&data)?, None)
    };
    if mode == "--discard-preparation" {
        discard(&paths.prepared)?;
        println!("DISCARDED");
        return Ok(());
    }
    paths.allow(selected.client)?;
    let native = if let Some((hash, seal)) = receipt {
        let lines = selected.admission_pair(&connection)?;
        Some(native_r::Proof::system(
            selected.pid,
            args,
            Some((&selected, hash, seal, &lines)),
        )?)
    } else {
        None
    };
    ownership::supervise(selected.daemon)?;
    if quiet(
        &connection,
        local,
        &selected.owner,
        selected.pid,
        selected.client,
    )? != selected
    {
        return Err(Fail::Reconcile);
    }
    let peer =
        Peer::new(MM, &selected.owner, &selected.pid.to_string()).map_err(|_| Fail::Owner)?;
    if let Some(proof) = &native {
        proof.manager(&connection, selected.pid, true)?;
        proof.confirm_pair(&selected.admission_pair(&connection)?)?;
        if read(&paths.prepared, local, true, 457)? != data {
            return Err(Fail::Reconcile);
        }
        proof.current()?;
    }
    // A durable record precedes publication. Losing the connection or the
    // process can never implicitly clear the guard or authorize a fallback.
    insert(&paths.active, &selected.encode())?;
    discard(&paths.prepared)?;
    let result = start(
        connection,
        peer,
        gate::Policy::supervised(
            local,
            selected.client,
            Admission::new(&paths, &selected, native)?,
        ),
    );
    drop(paths);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    // The ordinary and private-bus path cannot ask for a different pair.
    fn confirm_retirement(
        read_active: impl FnMut() -> Result<Active>,
        mut idle: impl FnMut(&Selection) -> Result<Selection>,
    ) -> Result<()> {
        retirement::confirm(
            false,
            read_active,
            |record| {
                Ok(Observation {
                    selection: idle(record)?,
                    lines: authority::Lines::default(),
                    children: authority::Children::default(),
                })
            },
            |_, _| panic!("private peers cannot authorize rollover"),
        )
    }

    fn active() -> Active {
        Active {
            identity: Stamp(5, 200, 80, 4),
            selection: Selection {
                bus: "a".repeat(32),
                owner: ":1.31".into(),
                pid: 700,
                client: 23456,
                generation: [3, 5],
                daemon: None,
            },
        }
    }

    #[test]
    fn ordinary_retirement_requires_the_same_activation_and_both_original_generations() {
        let unchanged = || Ok(active());
        assert_eq!(confirm_retirement(unchanged, |r| Ok(r.clone())), Ok(()));
        for generation in [[4, 5], [3, 6], [4, 6], [0, 5], [3, 0]] {
            let result = confirm_retirement(unchanged, |r| {
                Ok(Selection {
                    generation,
                    ..r.clone()
                })
            });
            assert_eq!(result, Err(Fail::Reconcile));
        }
        let changed = confirm_retirement(unchanged, |r| {
            Ok(Selection {
                owner: ":1.32".into(),
                ..r.clone()
            })
        });
        assert_eq!(changed, Err(Fail::Reconcile));
        let mut idle_calls = 0;
        let unresolved = confirm_retirement(unchanged, |_| {
            idle_calls += 1;
            Err(Fail::Reconcile)
        });
        assert_eq!((unresolved, idle_calls), (Err(Fail::Reconcile), 1));
    }

    #[test]
    fn retirement_never_consumes_a_guard_recreated_during_idle_checks() {
        for replacement in [Stamp(5, 201, 80, 4), Stamp(5, 200, 80, 5)] {
            let mut rows = [
                active(),
                Active {
                    identity: replacement,
                    ..active()
                },
            ]
            .into_iter();
            let result = confirm_retirement(|| Ok(rows.next().unwrap()), |r| Ok(r.clone()));
            assert_eq!(result, Err(Fail::Reconcile));
            assert!(rows.next().is_none());
        }
    }
}
