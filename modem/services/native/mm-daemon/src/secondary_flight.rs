// SPDX-License-Identifier: GPL-2.0-or-later
//! Passive D18 AutomaticSecond.awake observation for a single MM admission.
//! Every decision requires a fresh pair of matching reads. The caller owns
//! the trusted root, generation, suspend boundary and outstanding operations.
use a22x_radio_core::{
    flight::{airplane, WakeSwitches},
    DataChange, Power, Snapshot,
};
use std::fs::{self, Metadata, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

type Owner = (u32, u32);
type Id = (u64, u64);
const MAX_ENTRIES: usize = 64;
const MAX_ATTRIBUTE: u64 = 64;

fn id(m: &Metadata) -> Id {
    (m.dev(), m.ino())
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp(Id, i64, i64, i64, i64, u64);

fn stamp(m: &Metadata) -> Stamp {
    Stamp(
        id(m),
        m.ctime(),
        m.ctime_nsec(),
        m.mtime(),
        m.mtime_nsec(),
        m.len(),
    )
}

fn directory(m: &Metadata, owner: Owner) -> Option<Id> {
    (m.is_dir()
        && m.nlink() != 0
        && (m.uid(), m.gid()) == owner
        && m.mode() & 0o7022 == 0
        && m.mode() & 0o500 == 0o500)
        .then(|| id(m))
}

fn regular(m: &Metadata, owner: Owner, device: u64) -> Option<Stamp> {
    (m.is_file()
        && m.nlink() == 1
        && (m.uid(), m.gid()) == owner
        && m.dev() == device
        && m.mode() & 0o7133 == 0
        && m.mode() & 0o400 != 0)
        .then(|| stamp(m))
}

fn optional(path: &Path) -> Option<Option<Metadata>> {
    match path.symlink_metadata() {
        Ok(m) => Some(Some(m)),
        Err(e) if e.kind() == ErrorKind::NotFound => Some(None),
        Err(_) => None,
    }
}

fn marker(path: &Path, owner: Owner, device: u64) -> Option<Option<Stamp>> {
    let Some(m) = optional(path)? else {
        return Some(None);
    };
    let mark = regular(&m, owner, device)?;
    (m.len() == 0).then_some(Some(mark))
}

// sysfs advertises a page of capacity. Only EOF within the actual read
// bound establishes the attribute length. Never follow an attribute link.
fn attribute(path: &Path, owner: Owner, device: u64) -> Option<(Stamp, String)> {
    let mark = regular(&path.symlink_metadata().ok()?, owner, device)?;
    let fd = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .ok()?;
    if regular(&fd.metadata().ok()?, owner, device)? != mark {
        return None;
    }
    let mut raw = String::new();
    if (&fd)
        .take(MAX_ATTRIBUTE + 1)
        .read_to_string(&mut raw)
        .ok()? as u64
        > MAX_ATTRIBUTE
        || regular(&fd.metadata().ok()?, owner, device)? != mark
        || regular(&path.symlink_metadata().ok()?, owner, device)? != mark
    {
        return None;
    }
    Some((mark, raw))
}

// A class link is normally ../../devices/.../rfkillN. Interpret this one
// shape below the admitted sys tree without resolving arbitrary links.
fn target(sys: &Path, entry: &Path, m: &Metadata, owner: Owner, dev: u64) -> Option<PathBuf> {
    if m.dev() != dev {
        return None;
    }
    if !m.is_symlink() {
        directory(m, owner)?;
        return Some(entry.to_owned());
    }
    if (m.uid(), m.gid()) != owner || m.nlink() != 1 {
        return None;
    }
    let link = entry.read_link().ok()?;
    let tail = link.strip_prefix("../../devices").ok()?;
    if tail.file_name() != entry.file_name() || tail.components().count() > 32 {
        return None;
    }
    let mut resolved = sys.join("devices");
    for part in tail.components() {
        let Component::Normal(name) = part else {
            return None;
        };
        if directory(&resolved.symlink_metadata().ok()?, owner)?.0 != dev {
            return None;
        }
        resolved.push(name);
    }
    if directory(&resolved.symlink_metadata().ok()?, owner)?.0 != dev {
        return None;
    }
    Some(resolved)
}

#[derive(Clone, PartialEq, Eq)]
struct Radio {
    number: u32,
    entry: Stamp,
    target: Id,
    kind: (Stamp, String),
    soft: Option<(Stamp, bool)>,
}
fn soft(location: &Path, owner: Owner, dev: u64) -> Option<(Stamp, bool)> {
    let (mark, raw) = attribute(&location.join("soft"), owner, dev)?;
    Some((
        mark,
        match raw.trim() {
            "0" => false,
            "1" => true,
            _ => return None,
        },
    ))
}

/// A verified class link. The kernel never changes the device or the type
/// behind one link, and a new link has a new inode. Only the block is live.
struct Known {
    location: PathBuf,
    radio: Radio,
}
impl Known {
    /// None asks for the complete inspection.
    fn again(&self, entry: &Path, owner: Owner, dev: u64) -> Option<Radio> {
        let same = |m: Metadata| m.is_symlink() && stamp(&m) == self.radio.entry;
        let target = || {
            directory(&self.location.symlink_metadata().ok()?, owner)
                .filter(|id| *id == self.radio.target)
        };
        if !same(entry.symlink_metadata().ok()?) {
            return None;
        }
        target()?;
        let mut radio = self.radio.clone();
        if radio.soft.is_some() {
            radio.soft = Some(soft(&self.location, owner, dev)?);
            if !same(entry.symlink_metadata().ok()?) {
                return None;
            }
            target()?;
        }
        Some(radio)
    }
}

fn inspect(
    sys: &Path,
    entry: &Path,
    name: &str,
    owner: Owner,
    dev: u64,
    known: &mut Vec<Known>,
) -> Option<Radio> {
    let suffix = name.strip_prefix("rfkill")?;
    let number = suffix.parse::<u32>().ok()?;
    if number.to_string() != suffix {
        return None;
    }
    if let Some(at) = known.iter().position(|k| k.radio.number == number) {
        if let Some(radio) = known[at].again(entry, owner, dev) {
            return Some(radio);
        }
        known.swap_remove(at);
    }
    let m = entry.symlink_metadata().ok()?;
    let location = target(sys, entry, &m, owner, dev)?;
    let identity = directory(&location.symlink_metadata().ok()?, owner)?;
    let kind = attribute(&location.join("type"), owner, dev)?;
    let soft = match kind.1.trim() {
        "wlan" | "bluetooth" => Some(soft(&location, owner, dev)?),
        // WWAN and other rfkill classes do not contribute a soft block.
        other
            if !other.is_empty()
                && other
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()) =>
        {
            None
        }
        _ => return None,
    };
    if stamp(&entry.symlink_metadata().ok()?) != stamp(&m)
        || directory(&location.symlink_metadata().ok()?, owner)? != identity
    {
        return None;
    }
    let radio = Radio {
        number,
        entry: stamp(&m),
        target: identity,
        kind,
        soft,
    };
    if m.is_symlink() && known.len() < MAX_ENTRIES {
        known.push(Known {
            location,
            radio: radio.clone(),
        });
    }
    Some(radio)
}

#[derive(PartialEq, Eq)]
struct Scan {
    directory: Stamp,
    readings: Vec<Radio>,
}
fn rfkill(root: &Path, owner: Owner, known: &mut Vec<Known>) -> Option<Option<Scan>> {
    let sys = root.join("sys");
    let Some(m) = optional(&sys)? else {
        return Some(None);
    };
    let dev = directory(&m, owner)?.0;
    let class = sys.join("class");
    let Some(m) = optional(&class)? else {
        return Some(None);
    };
    if directory(&m, owner)?.0 != dev {
        return None;
    }
    let base = class.join("rfkill");
    let Some(m) = optional(&base)? else {
        return Some(None);
    };
    if directory(&m, owner)?.0 != dev {
        return None;
    }
    let mut readings = Vec::new();
    for (i, entry) in fs::read_dir(&base).ok()?.enumerate() {
        if i >= MAX_ENTRIES {
            return None;
        }
        let entry = entry.ok()?;
        let leaf = entry.file_name();
        let name = leaf.to_str()?;
        if name.starts_with("rfkill") {
            readings.push(inspect(&sys, &entry.path(), name, owner, dev, known)?);
        }
    }
    readings.sort_unstable_by_key(|r| r.number);
    if readings.windows(2).any(|p| p[0].number == p[1].number)
        || stamp(&base.symlink_metadata().ok()?) != stamp(&m)
    {
        return None;
    }
    Some(Some(Scan {
        directory: stamp(&m),
        readings,
    }))
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Scope {
    owner: Owner,
    root: Id,
    run: Id,
}

#[derive(PartialEq, Eq)]
struct Reading {
    scope: Scope,
    run: Stamp,
    radio_off: Option<Stamp>,
    data_off: Option<Stamp>,
    switches: Option<Scan>,
}
fn read(root: &Path, prior: Option<Scope>, known: &mut Vec<Known>) -> Option<Reading> {
    if !root.is_absolute() || root.components().any(|c| c == Component::ParentDir) {
        return None;
    }
    let m = root.symlink_metadata().ok()?;
    let owner = (m.uid(), m.gid());
    let root_id = directory(&m, owner)?;
    let run = root.join("run");
    let m = run.symlink_metadata().ok()?;
    let scope = Scope {
        root: root_id,
        run: directory(&m, owner)?,
        owner,
    };
    if prior.is_some_and(|p| p != scope) {
        return None;
    }
    let radio_off = marker(&run.join("a22x-radio-off"), owner, m.dev())?;
    let data_off = marker(&run.join("a22x-data-off"), owner, m.dev())?;
    let switches = rfkill(root, owner, known)?;
    if stamp(&run.symlink_metadata().ok()?) != stamp(&m)
        || directory(&root.symlink_metadata().ok()?, owner)? != root_id
    {
        return None;
    }
    Some(Reading {
        scope,
        run: stamp(&m),
        radio_off,
        data_off,
        switches,
    })
}

#[derive(Default)]
pub(crate) struct Wake {
    switches: WakeSwitches,
    scope: Option<Scope>,
    last_ns: u64,
    data_off: Option<bool>,
    known: Vec<Known>,
}
impl Wake {
    /// Return the block and wake decisions from the same verified pair.
    /// A controller needs at least one actual WLAN or Bluetooth switch.
    pub(crate) fn sample(&mut self, root: &Path, monotonic_ns: u64) -> Option<(bool, bool)> {
        self.pair(root, monotonic_ns, true, || {})
    }

    /// Only Some(true) is positive evidence, valid for the current turn.
    pub(super) fn observe(&mut self, root: &Path, monotonic_ns: u64) -> Option<bool> {
        self.observe_between(root, monotonic_ns, || {})
    }
    fn observe_between(
        &mut self,
        root: &Path,
        monotonic_ns: u64,
        between: impl FnOnce(),
    ) -> Option<bool> {
        self.pair(root, monotonic_ns, false, between)
            .map(|(_, awake)| awake)
    }
    fn pair(
        &mut self,
        root: &Path,
        monotonic_ns: u64,
        require_switch: bool,
        between: impl FnOnce(),
    ) -> Option<(bool, bool)> {
        if monotonic_ns < self.last_ns {
            return None;
        }
        self.last_ns = monotonic_ns;
        let obs = read(root, self.scope, &mut self.known)?;
        between();
        if read(root, Some(obs.scope), &mut self.known)? != obs {
            return None;
        }
        self.scope = Some(obs.scope);
        let data_off = obs.data_off.is_some();
        let radio = if obs.radio_off.is_some() {
            Power::Off
        } else {
            Power::On
        };
        // A missing class cannot establish a radio block. With data off
        // and no definitive radio-off marker, the transition is unknown.
        if obs.switches.is_none() && data_off && radio == Power::On {
            return None;
        }
        if require_switch
            && !obs
                .switches
                .as_ref()?
                .readings
                .iter()
                .any(|r| r.soft.is_some())
        {
            return None;
        }
        let blocked = airplane(
            obs.switches
                .iter()
                .flat_map(|scan| scan.readings.iter().map(|r| r.soft.map(|(_, v)| v))),
        );
        // The first observation is a baseline. No data transition is
        // manufactured for an already existing marker.
        let change = self.data_off.map_or(DataChange::None, |previous| {
            DataChange::requested(previous, !data_off)
        });
        self.data_off = Some(data_off);
        let awake = self.switches.observe(Snapshot {
            monotonic_ns,
            idle: false,
            radio,
            data_off,
            blocked,
            change,
        });
        Some((blocked, awake))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a22x_radio_core::{flight::PAIR_NS, Binding, Event, Slot, State, Update};
    use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
    use std::sync::atomic::{AtomicU64, Ordering};

    const SEC: u64 = 1_000_000_000;
    const DATA: &str = "run/a22x-data-off";
    const RADIO: &str = "run/a22x-radio-off";
    const CLASS: &str = "sys/class/rfkill";

    fn fixture() -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "a22x-secondary-flight-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        fs::create_dir(root.join("run")).unwrap();
        root
    }

    fn radio(root: &Path, number: u32, kind: &str, soft: Option<&str>) -> PathBuf {
        let path = root.join(CLASS).join(format!("rfkill{number}"));
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("type"), kind).unwrap();
        if let Some(value) = soft {
            fs::write(path.join("soft"), value).unwrap();
        }
        path
    }

    #[test]
    fn a_known_link_still_reports_every_block_removal_and_replacement() {
        let root = fixture();
        let class = root.join(CLASS);
        fs::create_dir_all(&class).unwrap();
        let device = |chip: &str, kind: &str, value: &str| {
            let path = root.join("sys/devices").join(chip).join("rfkill3");
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("type"), kind).unwrap();
            fs::write(path.join("soft"), value).unwrap();
            path
        };
        let link = class.join("rfkill3");
        let connect = |chip: &str| {
            symlink(format!("../../devices/{chip}/rfkill3"), &link).unwrap();
        };
        let wifi = device("wifi", "wlan\n", "0\n");
        device("modem", "wwan\n", "1\n");
        connect("wifi");
        let mut wake = Wake::default();
        let blocked = |wake: &mut Wake, at: u64| wake.sample(&root, at * SEC).map(|v| v.0);
        assert_eq!(blocked(&mut wake, 20), Some(false));
        assert_eq!(wake.known.len(), 1);
        fs::write(wifi.join("soft"), "1\n").unwrap();
        assert_eq!(blocked(&mut wake, 21), Some(true));
        fs::write(wifi.join("soft"), "0\n").unwrap();
        assert_eq!(blocked(&mut wake, 22), Some(false));
        // An unreadable value is no evidence, from the known link either.
        fs::write(wifi.join("soft"), "2\n").unwrap();
        assert_eq!(blocked(&mut wake, 23), None);
        fs::write(wifi.join("soft"), "1\n").unwrap();
        assert_eq!(blocked(&mut wake, 24), Some(true));
        // The same name now leads to another device of another type.
        fs::remove_file(&link).unwrap();
        assert_eq!(blocked(&mut wake, 25), None);
        connect("modem");
        assert_eq!(blocked(&mut wake, 26), None);
        fs::remove_file(&link).unwrap();
        connect("wifi");
        assert_eq!(blocked(&mut wake, 27), Some(true));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn controller_requires_a_positive_switch_observation_for_both_results() {
        let root = fixture();
        let mut wake = Wake::default();
        assert_eq!(wake.sample(&root, SEC), None);
        fs::create_dir_all(root.join(CLASS)).unwrap();
        assert_eq!(wake.sample(&root, SEC), None);
        radio(&root, 2, "wwan\n", None);
        assert_eq!(wake.sample(&root, SEC), None);
        let wifi = radio(&root, 1, "wlan\n", None);
        assert_eq!(wake.sample(&root, SEC), None);
        fs::write(wifi.join("soft"), "1\n").unwrap();
        assert_eq!(wake.sample(&root, 2 * SEC), Some((true, true)));
        radio(&root, 0, "bluetooth\n", Some("0\n"));
        assert_eq!(wake.sample(&root, 3 * SEC), Some((false, true)));
        fs::write(root.join(RADIO), []).unwrap();
        assert_eq!(wake.sample(&root, 4 * SEC), Some((false, false)));
        assert_eq!(wake.sample(&root, 3 * SEC), None);
    }

    #[test]
    fn data_only_and_missing_or_empty_class() {
        let root = fixture();
        let mut wake = Wake::default();
        assert_eq!(wake.observe(&root, 0), Some(true));
        fs::write(root.join(DATA), []).unwrap();
        assert_eq!(wake.observe(&root, SEC), None);
        fs::create_dir_all(root.join(CLASS)).unwrap();
        assert_eq!(wake.observe(&root, SEC), Some(true));
        radio(&root, 8, "wwan\n", None);
        assert_eq!(wake.observe(&root, SEC), Some(true));

        let root = fixture();
        fs::write(root.join(RADIO), []).unwrap();
        let mut wake = Wake::default();
        assert_eq!(wake.observe(&root, 12 * SEC), Some(false));
        fs::write(root.join(DATA), []).unwrap();
        assert_eq!(wake.observe(&root, 13 * SEC), Some(false));
        radio(&root, 3, "bluetooth\n", Some("0\n"));
        assert_eq!(wake.observe(&root, 14 * SEC), Some(false));
    }

    #[test]
    fn both_orders_pair_strictly_and_do_not_expire() {
        for delay in [0, PAIR_NS - 1, PAIR_NS, PAIR_NS + 1, 3600 * SEC] {
            for data_first in [true, false] {
                let root = fixture();
                let soft = radio(&root, 1, "wlan\n", Some("0\n")).join("soft");
                let mut wake = Wake::default();
                assert_eq!(wake.observe(&root, 20 * SEC), Some(true));
                let edge = |data: bool| {
                    if data {
                        fs::write(root.join(DATA), []).unwrap();
                    } else {
                        fs::write(&soft, "1\n").unwrap();
                    }
                };
                edge(data_first);
                assert_eq!(wake.observe(&root, 30 * SEC), Some(true));
                edge(!data_first);
                let paired = delay < PAIR_NS;
                assert_eq!(wake.observe(&root, 30 * SEC + delay), Some(!paired));
                assert_eq!(wake.observe(&root, 9000 * SEC), Some(!paired));
                fs::write(&soft, "0\n").unwrap();
                assert_eq!(wake.observe(&root, 9001 * SEC), Some(true));
            }
        }
    }

    #[test]
    fn startup_is_a_baseline_and_only_all_eligible_radios_count() {
        let root = fixture();
        radio(&root, 12, "bluetooth\n", Some("1\n"));
        let soft = radio(&root, 1, "wlan\n", Some("1\n")).join("soft");
        radio(&root, 0, "wwan\n", Some("0\n"));
        let mut wake = Wake::default();
        assert_eq!(wake.observe(&root, 10 * SEC), Some(true));
        fs::write(root.join(DATA), []).unwrap();
        assert_eq!(wake.observe(&root, 11 * SEC), Some(true));
        assert_eq!(Wake::default().observe(&root, PAIR_NS - 1), Some(false));
        assert_eq!(Wake::default().observe(&root, PAIR_NS), Some(true));
        fs::write(&soft, "0\n").unwrap();
        assert_eq!(Wake::default().observe(&root, SEC), Some(true));
        assert_eq!(wake.observe(&root, 12 * SEC), Some(true));
        fs::write(&soft, "1\n").unwrap();
        assert_eq!(wake.observe(&root, 13 * SEC), Some(false));
    }

    #[test]
    fn normal_class_link_is_scoped_to_the_admitted_sys_tree() {
        let root = fixture();
        let target = root.join("sys/devices/virtual/rfkill/rfkill9");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("type"), "bluetooth\n").unwrap();
        fs::write(target.join("soft"), "1\n").unwrap();
        fs::write(root.join(DATA), []).unwrap();
        fs::create_dir_all(root.join(CLASS)).unwrap();
        symlink(
            "../../devices/virtual/rfkill/rfkill9",
            root.join(CLASS).join("rfkill9"),
        )
        .unwrap();
        assert_eq!(Wake::default().observe(&root, SEC), Some(false));
        fs::write(target.join("soft"), "0\n").unwrap();
        assert_eq!(Wake::default().observe(&root, SEC), Some(true));
        symlink(
            "../../devices/virtual/rfkill/rfkill9",
            root.join(CLASS).join("rfkill8"),
        )
        .unwrap();
        assert_eq!(Wake::default().observe(&root, SEC), None);
    }

    #[test]
    fn reject_untrusted_marker_objects_and_directories() {
        for kind in 0..6 {
            let root = fixture();
            let path = root.join(DATA);
            match kind {
                0 => fs::write(path, "unexpected").unwrap(),
                1 => fs::create_dir(path).unwrap(),
                2 => symlink("a22x-radio-off", path).unwrap(),
                3 => {
                    fs::write(&path, []).unwrap();
                    fs::hard_link(&path, root.join("another")).unwrap();
                }
                4 => {
                    fs::write(&path, []).unwrap();
                    fs::set_permissions(path, fs::Permissions::from_mode(0o666)).unwrap();
                }
                _ => fs::set_permissions(root.join("run"), fs::Permissions::from_mode(0o777))
                    .unwrap(),
            }
            assert_eq!(Wake::default().observe(&root, SEC), None);
        }
        let root = fixture();
        symlink("a22x-data-off", root.join(RADIO)).unwrap();
        assert_eq!(Wake::default().observe(&root, SEC), None);
    }

    #[test]
    fn malformed_rfkill_is_never_permission() {
        for bad in [None, Some(""), Some("2"), Some("10"), Some("1\n0\n")] {
            let root = fixture();
            radio(&root, 0, "wlan", bad);
            assert_eq!(Wake::default().observe(&root, SEC), None);
        }
        let root = fixture();
        let entry = radio(&root, 0, "wlan", None);
        fs::write(entry.join("value"), "0\n").unwrap();
        symlink("value", entry.join("soft")).unwrap();
        assert_eq!(Wake::default().observe(&root, SEC), None);

        let root = fixture();
        let entry = radio(&root, 0, "wlan", Some("0\n"));
        fs::write(entry.join("type"), [b'a'; MAX_ATTRIBUTE as usize + 1]).unwrap();
        assert_eq!(Wake::default().observe(&root, SEC), None);

        let root = fixture();
        fs::create_dir_all(root.join(CLASS)).unwrap();
        for index in 0..=MAX_ENTRIES {
            fs::create_dir(root.join(CLASS).join(format!("entry{index}"))).unwrap();
        }
        assert_eq!(Wake::default().observe(&root, SEC), None);
    }

    #[test]
    fn reject_redirected_parents_and_class_traversal() {
        let root = fixture();
        fs::create_dir_all(root.join("sys/real/rfkill")).unwrap();
        symlink("real", root.join("sys/class")).unwrap();
        assert_eq!(Wake::default().observe(&root, SEC), None);

        let root = fixture();
        fs::create_dir_all(root.join(CLASS)).unwrap();
        fs::create_dir(root.join("sys/devices")).unwrap();
        let alt = root.join("sys/alt/rfkill0");
        fs::create_dir_all(&alt).unwrap();
        fs::write(alt.join("type"), "wwan\n").unwrap();
        symlink(
            "../../devices/../alt/rfkill0",
            root.join(CLASS).join("rfkill0"),
        )
        .unwrap();
        assert_eq!(Wake::default().observe(&root, SEC), None);
    }

    #[test]
    fn stale_clock_rebound_root_and_torn_observation_yield_unknown() {
        let root = fixture();
        let soft = radio(&root, 0, "wlan", Some("0")).join("soft");
        let mut wake = Wake::default();
        assert_eq!(wake.observe(&root, 20 * SEC), Some(true));
        assert_eq!(wake.observe(&root, 20 * SEC - 1), None);
        assert_eq!(wake.observe(&fixture(), 20 * SEC), None);
        assert_eq!(
            wake.observe_between(&root, 21 * SEC, || fs::write(&soft, "1").unwrap()),
            None
        );
        assert_eq!(
            wake.observe_between(&root, 22 * SEC, || fs::write(root.join(DATA), []).unwrap()),
            None
        );
        assert_eq!(wake.observe(&root, 21 * SEC), None);
        assert_eq!(wake.observe(&root, 31 * SEC), Some(false));
    }

    #[test]
    fn passive_and_primary_switches_agree_with_d18_for_every_three_step_trace() {
        let owner = Binding {
            slot: Slot::One,
            generation: 1,
        };
        for delay in [0, PAIR_NS - 1, PAIR_NS, PAIR_NS + 1] {
            for trace in 0u16..512 {
                let mut state = State::default();
                let mut passive = WakeSwitches::default();
                let mut previous = None;
                let mut last_blocked = false;
                let mut blocked_at = -100 * SEC as i64;
                let mut off_at = 0i64;
                for i in 0..3 {
                    let bits = trace >> (3 * i);
                    let data_off = bits & 1 != 0;
                    let sample = Snapshot {
                        idle: false,
                        monotonic_ns: 20 * SEC + i * delay,
                        radio: if bits & 2 != 0 { Power::Off } else { Power::On },
                        blocked: bits & 4 != 0,
                        data_off,
                        change: previous
                            .map_or(DataChange::None, |p| DataChange::requested(p, !data_off)),
                    };
                    // D18 5129, 5170, 5188, 8342 and 8375. A pre-existing
                    // switch does not count as a newly applied disable.
                    if (i == 0 && data_off && sample.blocked)
                        || (i > 0 && sample.blocked != last_blocked)
                    {
                        blocked_at = sample.monotonic_ns as i64;
                    }
                    if data_off && previous == Some(false) {
                        off_at = sample.monotonic_ns as i64;
                    }
                    let awake = !(bits & 2 != 0
                        || data_off
                            && sample.blocked
                            && (off_at - blocked_at).abs() < 6 * SEC as i64);
                    last_blocked = sample.blocked;
                    previous = Some(data_off);
                    assert_eq!(passive.observe(sample), awake);
                    assert_eq!(
                        state.observe(owner, sample.monotonic_ns, Event::Sample(sample)),
                        Ok(Update::Observed {
                            awake,
                            resumed: false
                        })
                    );
                }
            }
        }
    }
}
