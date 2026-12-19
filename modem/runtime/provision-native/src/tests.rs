// SPDX-License-Identifier: GPL-2.0-or-later
//! Synthetic roots only. No account lookup, external commands or live bus.
use super::*;
use std::collections::VecDeque;
use std::fs::{self, File, Permissions};
use std::os::unix::fs::{symlink, DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const DESCRIPTOR: &[u8] = include_bytes!("../../native/tests/debian13-mm-activation.fixture");
const SERVICE_DIR: &str = "usr/share/dbus-1/system-services";
const SYSTEM: &str = "etc/systemd/system";
const UNITS: [&str; 12] = [
    "etc/systemd/system.control",
    "run/systemd/system.control",
    "run/systemd/transient",
    "run/systemd/generator.early",
    SYSTEM,
    "etc/systemd/system.attached",
    "run/systemd/system",
    "run/systemd/system.attached",
    "run/systemd/generator",
    "usr/local/lib/systemd/system",
    "usr/lib/systemd/system",
    "run/systemd/generator.late",
];
const ACTIVATION: [&str; 5] = [
    "etc/dbus-1/system-services",
    "run/dbus-1/system-services",
    "usr/local/share/dbus-1/system-services",
    SERVICE_DIR,
    "lib/dbus-1/system-services",
];

struct Fixture {
    path: PathBuf,
    root: Root,
}

fn put(path: &Path, data: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
    chmod(path, 0o644);
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

fn stamp(path: &Path) -> (u64, u64, i64, i64, u32, u64) {
    let m = path.symlink_metadata().unwrap();
    (
        m.dev(),
        m.ino(),
        m.ctime(),
        m.ctime_nsec(),
        m.mode() & 0o7777,
        m.nlink(),
    )
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "a22x-provision-{}-{}-{id}",
            std::env::consts::ARCH,
            std::process::id()
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let owner = path.metadata().unwrap().uid();
        let root = Root::open(&path, owner).unwrap();
        Self { path, root }
    }

    fn boot() -> Self {
        let f = Self::new();
        f.put(ATTEMPTS, b"1\n");
        for (name, data) in POLICIES {
            f.put(&format!("{POLICY_SOURCE}/{name}"), data);
        }
        f
    }

    fn put(&self, relative: &str, data: &[u8]) -> PathBuf {
        let path = self.path.join(relative);
        put(&path, data);
        path
    }

    fn link(&self, relative: &str, value: &str) -> PathBuf {
        let path = self.path.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        symlink(value, &path).unwrap();
        path
    }

    fn mask(&self, unit: &str) -> PathBuf {
        self.link(&format!("{SYSTEM}/{unit}"), "/dev/null")
    }

    fn descriptor(&self) -> PathBuf {
        self.put(&format!("{SERVICE_DIR}/{MM}.service"), DESCRIPTOR)
    }

    fn installed(&self, index: usize) -> PathBuf {
        self.path.join(POLICY_DIR).join(POLICIES[index].0)
    }
}

struct Model {
    lookups: VecDeque<Result<bool>>,
    declare: Result<()>,
    events: Vec<&'static str>,
    on_lookup: Option<Box<dyn FnOnce()>>,
}

impl Model {
    fn new(lookups: &[Result<bool>]) -> Self {
        Self {
            lookups: lookups.iter().copied().collect(),
            declare: Ok(()),
            events: vec![],
            on_lookup: None,
        }
    }

    fn present() -> Self {
        Self::new(&[Ok(true)])
    }
}

impl Group for Model {
    fn present(&mut self) -> Result<bool> {
        self.events.push("lookup");
        if let Some(callback) = self.on_lookup.take() {
            callback();
        }
        self.lookups.pop_front().expect("unexpected group lookup")
    }

    fn declare_phone(&mut self, timeout: Duration) -> Result<()> {
        assert_eq!(timeout, Duration::from_secs(15));
        self.events.push("declare");
        self.declare
    }
}

#[test]
fn existing_group_skips_declaration_even_when_no_file_is_available() {
    let f = Fixture::new();
    let mut group = Model::present();
    f.root.ensure_group(&mut group).unwrap();
    assert_eq!(group.events, ["lookup"]);
    let mut group = Model::new(&[Err("lookup-unknown")]);
    assert_eq!(f.root.ensure_group(&mut group), Err("lookup-unknown"));
    assert_eq!(group.events, ["lookup"]);
}

#[test]
fn qualified_group_model_issues_only_once_then_requires_an_independent_lookup() {
    for (second, expected) in [
        (Ok(true), Ok(())),
        (Ok(false), Err("missing-group")),
        (Err("lookup-unknown"), Err("lookup-unknown")),
    ] {
        let mut group = Model::new(&[Ok(false), second]);
        let result = group_check(&mut group, true, 0, || Ok(b"g a22x-phone -\n".to_vec()));
        assert_eq!(result, expected);
        assert_eq!(group.events, ["lookup", "declare", "lookup"]);
    }
    let mut group = Model::new(&[Ok(false)]);
    group.declare = Err("unknown-outcome");
    assert_eq!(
        group_check(&mut group, true, 0, || Ok(GROUP_LINE.to_vec())),
        Err("unknown-outcome")
    );
    assert_eq!(group.events, ["lookup", "declare"]);
}

#[test]
fn missing_group_requires_exact_declaration_system_root_and_owner() {
    assert_eq!(
        GROUP_LINE,
        include_bytes!("../../portable/policy/a22x-modem.conf")
    );
    for (system, owner) in [(false, 0), (true, 1), (false, u32::MAX)] {
        let mut group = Model::new(&[Ok(false)]);
        assert_eq!(
            group_check(&mut group, system, owner, || panic!("forbidden read")),
            Err("unqualified-group")
        );
        assert_eq!(group.events, ["lookup"]);
    }
    for raw in [
        b"g a22x-phone -".as_slice(),
        b"g a22x-phone -\n\n",
        b"g other -\n",
        b"",
    ] {
        let mut group = Model::new(&[Ok(false)]);
        assert_eq!(
            group_check(&mut group, true, 0, || Ok(raw.to_vec())),
            Err("unqualified-group")
        );
        assert_eq!(group.events, ["lookup"]);
    }
    let f = Fixture::boot();
    f.put(SYSUSERS, GROUP_LINE);
    let mut group = Model::new(&[Ok(false)]);
    assert_eq!(f.root.prepare(true, &mut group), Err("unqualified-group"));
    assert!(!f.path.join("etc").exists());
    assert_eq!(group.events, ["lookup"]);
}

#[test]
fn attempts_exhaust_all_single_bytes_with_and_without_newline() {
    let f = Fixture::new();
    // The starter makes it on a newly installed system.
    assert_eq!(f.root.check_counter(), Ok(()));
    assert!(!f.path.join(ATTEMPTS).exists());
    for first in 0..=u8::MAX {
        for data in [vec![first], vec![first, b'\n']] {
            let path = f.put(ATTEMPTS, &data);
            let before = stamp(&path);
            let expected = if (b'0'..=b'2').contains(&first) {
                Ok(())
            } else {
                Err("attempt-limit-or-unknown")
            };
            assert_eq!(f.root.check_counter(), expected);
            assert_eq!(stamp(&path), before);
            assert_eq!(fs::read(path).unwrap(), data);
        }
    }
    for bad in [b"".as_slice(), b"00\n", b"1\r\n"] {
        f.put(ATTEMPTS, bad);
        assert_eq!(f.root.check_counter(), Err("bad-size"));
    }
    for bad in [b"01", b"00", b" 1", b"0 ", b"1\r", b"2\0"] {
        f.put(ATTEMPTS, bad);
        assert_eq!(f.root.check_counter(), Err("attempt-limit-or-unknown"));
    }
}

#[test]
fn unsafe_owner_modes_links_and_types_are_never_read_as_policy() {
    let f = Fixture::boot();
    assert_eq!(
        Root::open(&f.path, f.root.owner ^ 1).unwrap_err(),
        "untrusted-directory"
    );
    let fd = File::open(&f.path).unwrap();
    let root = Root::from_open(fd, f.root.owner).unwrap();
    root.check_counter().unwrap();
    let path = f.path.join(ATTEMPTS);
    for mode in [0o4644, 0o2644, 0o664, 0o646] {
        chmod(&path, mode);
        assert_eq!(root.check_counter(), Err("untrusted-file"));
        chmod(&path, 0o600);
        chmod(path.parent().unwrap(), mode | 0o111);
        assert_eq!(root.check_counter(), Err("untrusted-directory"));
        chmod(path.parent().unwrap(), 0o700);
    }
    fs::hard_link(&path, f.path.join("alias")).unwrap();
    assert_eq!(root.check_counter(), Err("aliased-file"));
    let f = Fixture::new();
    f.link(ATTEMPTS, "dangling");
    assert!(f.root.check_counter().is_err());
    let f = Fixture::new();
    fs::create_dir_all(f.path.join(ATTEMPTS)).unwrap();
    assert_eq!(f.root.check_counter(), Err("untrusted-file"));
    let f = Fixture::new();
    f.link("var/lib", "elsewhere");
    assert!(f.root.check_counter().is_err());
}

#[test]
fn effective_mask_precedence_and_exact_paths() {
    for (i, folder) in UNITS.iter().enumerate() {
        let f = Fixture::new();
        for unit in [MM_UNIT, MM_ALIAS, OFONO_UNIT] {
            f.link(&format!("{folder}/{unit}"), "/dev/null");
            if let Some(lower) = UNITS.get(i + 1) {
                f.put(&format!("{lower}/{unit}"), b"lower precedence");
            }
            assert_eq!(f.root.unit_mask(unit).unwrap(), format!("/{folder}/{unit}"));
        }
    }
    for folder in UNITS {
        let f = Fixture::new();
        f.put(&format!("{folder}/{MM_ALIAS}"), b"competing unit");
        assert_eq!(
            f.root.stock_files(MM),
            Err("stock-unit-dbus-org.freedesktop.ModemManager1.service")
        );
    }
}

#[test]
fn only_single_exact_null_symlinks_are_valid_masks() {
    for value in [
        "../dev/null",
        "/dev/null/",
        "/dev/null-extra",
        MM_UNIT,
        "/usr/lib/systemd/system/ModemManager.service",
    ] {
        let f = Fixture::new();
        f.link(&format!("{SYSTEM}/{MM_UNIT}"), value);
        assert_eq!(
            f.root.stock_files(MM),
            Err("stock-unit-ModemManager.service")
        );
    }
    let f = Fixture::new();
    fs::hard_link(f.mask(MM_UNIT), f.path.join("second")).unwrap();
    assert_eq!(
        f.root.stock_files(MM),
        Err("stock-unit-ModemManager.service")
    );
    let f = Fixture::new();
    f.mask(MM_ALIAS);
    chmod(&f.path.join(SYSTEM), 0o777);
    assert_eq!(f.root.stock_files(MM), Err("untrusted-directory"));
    assert_eq!(f.root.unit_mask("../other"), Err("invalid-unit"));
    assert_eq!(f.root.stock_files("other"), Err("invalid-provider"));
}

#[test]
fn stock_adapter_distinguishes_absent_alias_and_provider_without_alias() {
    let f = Fixture::new();
    assert_eq!(
        stock_files(&f.path, MM, f.root.owner).unwrap(),
        StockFiles {
            activation: None,
            primary: String::new(),
            alias: Some(Alias::Mask(String::new())),
        }
    );
    assert_eq!(
        f.root.stock_files(OFONO).unwrap(),
        StockFiles {
            activation: None,
            primary: String::new(),
            alias: None,
        }
    );
    f.descriptor();
    assert_eq!(
        f.root.stock_files(MM),
        Err("stock-activation-ModemManager.service")
    );
    f.mask(MM_UNIT);
    let primary = format!("/{SYSTEM}/{MM_UNIT}");
    assert_eq!(
        f.root.stock_files(MM).unwrap(),
        StockFiles {
            activation: Some(MM_ALIAS),
            primary: primary.clone(),
            alias: Some(Alias::Mask(String::new())),
        }
    );
    f.mask(MM_ALIAS);
    assert_eq!(
        f.root.stock_files(MM).unwrap(),
        StockFiles {
            activation: Some(MM_ALIAS),
            primary,
            alias: Some(Alias::Mask(format!("/{SYSTEM}/{MM_ALIAS}"))),
        }
    );
    f.mask(OFONO_UNIT);
    assert_eq!(
        f.root.stock_files(OFONO).unwrap(),
        StockFiles {
            activation: None,
            primary: format!("/{SYSTEM}/{OFONO_UNIT}"),
            alias: None,
        }
    );
}

const RUN: &str = "run/systemd/system";
const ALIAS_REFUSED: Result<StockFiles> =
    Err("stock-unit-dbus-org.freedesktop.ModemManager1.service");

impl Fixture {
    /// An enabled distribution package (Mobian): vendor unit, wants link
    /// and alias in /etc, with BOOT's runtime mask of the manager in /run.
    fn enabled(&self, alias: &str, masked: bool) -> PathBuf {
        let vendor = format!("usr/lib/systemd/system/{MM_UNIT}");
        self.put(&vendor, b"[Service]\nExecStart=/usr/sbin/ModemManager\n");
        self.link(
            &format!("{SYSTEM}/multi-user.target.wants/{MM_UNIT}"),
            &format!("/{vendor}"),
        );
        if masked {
            self.link(&format!("{RUN}/{MM_UNIT}"), "/dev/null");
        }
        self.link(&format!("{SYSTEM}/{MM_ALIAS}"), alias)
    }
}

#[test]
fn an_enabled_alias_naming_the_masked_manager_is_accepted() {
    for target in [
        MM_UNIT,
        "/usr/lib/systemd/system/ModemManager.service",
        "/usr/local/lib/systemd/system/ModemManager.service",
        "/etc/systemd/system/ModemManager.service",
    ] {
        let f = Fixture::new();
        f.enabled(target, true);
        let expected = StockFiles {
            activation: None,
            primary: format!("/{RUN}/{MM_UNIT}"),
            alias: Some(Alias::NamesManager(format!("/{SYSTEM}/{MM_ALIAS}"))),
        };
        assert_eq!(f.root.stock_files(MM).unwrap(), expected);
        f.descriptor();
        assert_eq!(
            f.root.stock_files(MM).unwrap(),
            StockFiles {
                activation: Some(MM_ALIAS),
                ..expected
            }
        );
        // A plain mask check of the alias still sees no mask there.
        assert_eq!(f.root.unit_mask(MM_ALIAS), Err(ALIAS_REFUSED.unwrap_err()));
    }
    // Only the first effective entry counts, as for a mask.
    let f = Fixture::new();
    f.link(&format!("{RUN}/{MM_UNIT}"), "/dev/null");
    f.link(&format!("{RUN}/{MM_ALIAS}"), MM_UNIT);
    f.put(&format!("usr/lib/systemd/system/{MM_ALIAS}"), b"lower");
    assert_eq!(
        f.root.stock_files(MM).unwrap().alias,
        Some(Alias::NamesManager(format!("/{RUN}/{MM_ALIAS}")))
    );
}

#[test]
fn an_alias_naming_the_manager_needs_the_mask_and_the_exact_link() {
    // The manager itself is not masked: the alias would start it.
    let f = Fixture::new();
    f.enabled(MM_UNIT, false);
    assert_eq!(
        f.root.stock_files(MM),
        Err("stock-unit-ModemManager.service")
    );
    // No manager unit at all: nothing masks what the alias names.
    let f = Fixture::new();
    f.link(&format!("{SYSTEM}/{MM_ALIAS}"), MM_UNIT);
    assert_eq!(f.root.stock_files(MM), ALIAS_REFUSED);
    f.descriptor();
    assert_eq!(f.root.stock_files(MM), ALIAS_REFUSED);
    for target in [
        "other.service",
        "ModemManager.socket",
        "/usr/lib/systemd/system/other.service",
        "/lib/systemd/system/ModemManager.service",
        "/usr/lib/systemd/user/ModemManager.service",
        "usr/lib/systemd/system/ModemManager.service",
        "../../../usr/lib/systemd/system/ModemManager.service",
        "/usr/lib/systemd/system/../system/ModemManager.service",
        "/usr/lib/systemd//system/ModemManager.service",
        "/usr/lib/systemd/system/ModemManager.service/",
        "/usr/lib/systemd/system/ModemManager.service.d",
        "/usr/lib/systemd/system/dbus-org.freedesktop.ModemManager1.service",
    ] {
        let f = Fixture::new();
        f.enabled(target, true);
        assert_eq!(f.root.stock_files(MM), ALIAS_REFUSED, "{target}");
    }
    // A second name of the same link is no alias of the package.
    let f = Fixture::new();
    let alias = f.enabled(MM_UNIT, true);
    fs::hard_link(alias, f.path.join("second")).unwrap();
    assert_eq!(f.root.stock_files(MM), ALIAS_REFUSED);
    // Not a symlink: a regular file or a directory in the alias's place.
    let f = Fixture::new();
    f.link(&format!("{RUN}/{MM_UNIT}"), "/dev/null");
    f.put(&format!("{SYSTEM}/{MM_ALIAS}"), b"ModemManager.service");
    assert_eq!(f.root.stock_files(MM), ALIAS_REFUSED);
    let f = Fixture::new();
    f.link(&format!("{RUN}/{MM_UNIT}"), "/dev/null");
    fs::create_dir_all(f.path.join(format!("{SYSTEM}/{MM_ALIAS}"))).unwrap();
    assert_eq!(f.root.stock_files(MM), ALIAS_REFUSED);
    // oFono has no alias; its unit naming itself stays a conflict.
    let f = Fixture::new();
    f.link(
        &format!("{SYSTEM}/{OFONO_UNIT}"),
        "/usr/lib/systemd/system/ofono.service",
    );
    assert_eq!(f.root.stock_files(OFONO), Err("stock-unit-ofono.service"));
}

#[test]
fn every_unit_directory_spelling_names_the_manager() {
    for folder in UNITS {
        assert!(names_manager(format!("/{folder}/{MM_UNIT}").as_bytes()));
        assert!(!names_manager(format!("{folder}/{MM_UNIT}").as_bytes()));
        assert!(!names_manager(format!("/{folder}/{MM_ALIAS}").as_bytes()));
    }
    assert!(names_manager(MM_UNIT.as_bytes()));
    assert!(!names_manager(b"/ModemManager.service"));
    assert!(!names_manager(b"/dev/null"));
}

#[test]
fn reject_alternative_duplicate_and_ofono_activation_even_with_masks() {
    for directory in ACTIVATION {
        let f = Fixture::new();
        f.mask(OFONO_UNIT);
        f.put(&format!("{directory}/{OFONO}.service"), DESCRIPTOR);
        assert_eq!(
            f.root.stock_files(OFONO),
            Err("stock-activation-ofono.service")
        );
        if directory != SERVICE_DIR {
            f.mask(MM_UNIT);
            f.put(&format!("{directory}/{MM}.service"), DESCRIPTOR);
            assert_eq!(
                f.root.stock_files(MM),
                Err("stock-activation-ModemManager.service")
            );
            f.descriptor();
            assert_eq!(
                f.root.stock_files(MM),
                Err("stock-activation-ModemManager.service")
            );
        }
    }
}

#[test]
fn merged_usr_is_probed_inside_the_supplied_root_only() {
    for target in ["usr/lib", "/usr/lib"] {
        let f = Fixture::new();
        f.link("lib", target);
        f.mask(MM_UNIT);
        f.descriptor();
        assert_eq!(f.root.stock_files(MM).unwrap().activation, Some(MM_ALIAS));
        f.put(
            &format!("usr/lib/dbus-1/system-services/{MM}.service"),
            DESCRIPTOR,
        );
        assert_eq!(
            f.root.stock_files(MM),
            Err("stock-activation-ModemManager.service")
        );
    }
    let f = Fixture::new();
    f.link("lib", "../other");
    assert_eq!(f.root.stock_files(MM), Err("untrusted-directory"));
}

#[test]
fn wrong_descriptors_side_links_and_size_limits_refuse() {
    let f = Fixture::new();
    f.mask(MM_UNIT);
    let path = f.descriptor();
    for data in [b"".as_slice(), &[b'x'; 8193]] {
        put(&path, data);
        assert_eq!(f.root.stock_files(MM), Err("bad-size"));
    }
    for data in [
        DESCRIPTOR[..460].to_vec(),
        [DESCRIPTOR, b"Exec=/bin/false\n".as_slice()].concat(),
        vec![b'x'; 8192],
    ] {
        put(&path, &data);
        assert_eq!(
            f.root.stock_files(MM),
            Err("stock-activation-ModemManager.service")
        );
    }
    f.descriptor();
    fs::hard_link(&path, f.path.join("second")).unwrap();
    assert_eq!(f.root.stock_files(MM), Err("aliased-file"));
    let f = Fixture::new();
    f.mask(MM_UNIT);
    f.link(&format!("{SERVICE_DIR}/{MM}.service"), "dangling");
    assert!(f.root.stock_files(MM).is_err());
}

#[test]
fn fresh_publish_is_atomic_idempotent_and_preserves_unrelated_state() {
    let f = Fixture::boot();
    let preserved = [
        f.path.join(ATTEMPTS),
        f.put("etc/a22x/runtime.json", b"existing preference"),
        f.put("var/lib/a22x-modem/approval", b"unchanged"),
        f.put("etc/group", b"synthetic unchanged bytes"),
    ];
    let before = preserved
        .clone()
        .map(|path| (stamp(&path), fs::read(path).unwrap()));
    let etc = f.path.join("etc");
    chmod(&etc, 0o750);
    f.root.prepare(false, &mut Model::present()).unwrap();
    assert_eq!(stamp(&etc).4, 0o750);
    for folder in ["etc/dbus-1", POLICY_DIR] {
        assert_eq!(stamp(&f.path.join(folder)).4, 0o755);
    }
    let first = stamp(&f.installed(0));
    assert_eq!(first.4, 0o644);
    assert_eq!(first.5, 1);
    assert_eq!(fs::read(f.installed(0)).unwrap(), POLICIES[0].1);
    assert!(!f.installed(1).exists());
    f.root.prepare(false, &mut Model::present()).unwrap();
    assert_eq!(first, stamp(&f.installed(0)));
    f.root.prepare(true, &mut Model::present()).unwrap();
    assert_eq!(first, stamp(&f.installed(0)));
    let second = stamp(&f.installed(1));
    assert_eq!(second.4, 0o644);
    assert_eq!(second.5, 1);
    assert_eq!(fs::read(f.installed(1)).unwrap(), POLICIES[1].1);
    f.root.prepare(true, &mut Model::present()).unwrap();
    assert_eq!(second, stamp(&f.installed(1)));
    assert_eq!(fs::read_dir(f.path.join(POLICY_DIR)).unwrap().count(), 2);
    assert_eq!(
        preserved.map(|path| (stamp(&path), fs::read(path).unwrap())),
        before
    );
}

#[test]
fn only_one_identical_installed_copy_can_be_reused() {
    let f = Fixture::boot();
    let vendor = f.put(&format!("{VENDOR_DIR}/{}", POLICIES[0].0), POLICIES[0].1);
    chmod(&vendor, 0o640);
    let before = stamp(&vendor);
    f.root.prepare(false, &mut Model::present()).unwrap();
    assert!(!f.installed(0).exists());
    assert!(f.path.join(POLICY_DIR).is_dir());
    put(&f.installed(0), POLICIES[0].1);
    let mut group = Model::new(&[]);
    assert_eq!(
        f.root.prepare(false, &mut group),
        Err("different-bus-policy")
    );
    assert_eq!(stamp(&vendor), before);
    assert!(group.events.is_empty());
}

#[test]
fn disabled_ofono_does_not_inspect_or_publish_its_files() {
    let f = Fixture::boot();
    let unit = f.put(&format!("{SYSTEM}/{OFONO_UNIT}"), b"existing service");
    f.put(&format!("{POLICY_SOURCE}/{}", POLICIES[1].0), b"changed");
    f.root.prepare(false, &mut Model::present()).unwrap();
    assert!(!f.installed(1).exists());
    assert_eq!(
        f.root.prepare(true, &mut Model::new(&[])),
        Err("stock-unit-ofono.service")
    );
    assert_eq!(fs::read(unit).unwrap(), b"existing service");
}

#[test]
fn an_older_own_rule_in_etc_is_replaced_whole() {
    let f = Fixture::boot();
    let local = f.put(
        &format!("{POLICY_DIR}/{}", POLICIES[1].0),
        b"older BOOT rules",
    );
    f.root.prepare(true, &mut Model::present()).unwrap();
    assert_eq!(fs::read(&local).unwrap(), POLICIES[1].1);
    assert_eq!(fs::read(f.installed(0)).unwrap(), POLICIES[0].1);
    assert_eq!(
        fs::metadata(&local).unwrap().permissions().mode() & 0o7777,
        0o644
    );
    // Nothing else is left in the directory.
    assert_eq!(fs::read_dir(f.path.join(POLICY_DIR)).unwrap().count(), 2);
    // The second run finds both current and changes nothing.
    let before = stamp(&local);
    f.root.prepare(true, &mut Model::present()).unwrap();
    assert_eq!(stamp(&local), before);
}

#[test]
fn all_conflicts_precede_group_lookup_and_first_publication() {
    for directory in [POLICY_SOURCE, VENDOR_DIR] {
        let f = Fixture::boot();
        let other = f.put(
            &format!("{directory}/{}", POLICIES[1].0),
            b"local preexisting rules",
        );
        let before = stamp(&other);
        assert_eq!(
            f.root.prepare(true, &mut Model::new(&[])),
            Err("different-bus-policy")
        );
        assert_eq!(stamp(&other), before);
        assert_eq!(fs::read(other).unwrap(), b"local preexisting rules");
        assert!(!f.installed(0).exists());
    }
    let f = Fixture::boot();
    let service = f.put("usr/lib/systemd/system/ModemManager.service", b"existing");
    assert_eq!(
        f.root.prepare(true, &mut Model::new(&[])),
        Err("stock-unit-ModemManager.service")
    );
    assert_eq!(fs::read(&service).unwrap(), b"existing");
    assert!(!f.path.join("etc").exists());
    f.put(ATTEMPTS, b"3");
    assert_eq!(
        f.root.prepare(false, &mut Model::new(&[])),
        Err("attempt-limit-or-unknown")
    );
}

#[test]
fn changed_boot_is_not_trusted_even_if_already_installed() {
    let f = Fixture::boot();
    let mut changed = POLICIES[0].1.to_vec();
    changed[0] ^= 1;
    f.put(&format!("{POLICY_SOURCE}/{}", POLICIES[0].0), &changed);
    put(&f.installed(0), &changed);
    assert_eq!(
        f.root.prepare(true, &mut Model::new(&[])),
        Err("different-bus-policy")
    );
    assert_eq!(fs::read(f.installed(0)).unwrap(), changed);
    assert!(!f.installed(1).exists());
}

#[test]
fn if_group_backend_yields_control_revalidate_before_any_installation() {
    for (relative, error) in [
        (
            format!("{VENDOR_DIR}/{}", POLICIES[1].0),
            "different-bus-policy",
        ),
        (
            format!("{POLICY_DIR}/{}", POLICIES[1].0),
            "different-bus-policy",
        ),
        (
            format!("{POLICY_SOURCE}/{}", POLICIES[1].0),
            "different-bus-policy",
        ),
        (
            format!("{SYSTEM}/{MM_UNIT}"),
            "stock-unit-ModemManager.service",
        ),
        (ATTEMPTS.to_string(), "attempt-limit-or-unknown"),
    ] {
        let f = Fixture::boot();
        let changed = f.path.join(relative);
        let mut group = Model::present();
        group.on_lookup = Some(Box::new(move || put(&changed, b"3")));
        assert_eq!(f.root.prepare(true, &mut group), Err(error));
        assert_eq!(group.events, ["lookup"]);
        assert!(!f.installed(0).exists());
    }
}

#[test]
fn final_link_refuses_race_including_a_dangling_symlink() {
    for dangling in [false, true] {
        let f = Fixture::boot();
        assert_eq!(f.root.plan(true).unwrap(), [Some(false), Some(false)]);
        let dir = f.root.directory(POLICY_DIR, true).unwrap();
        let existing = f.installed(0);
        if dangling {
            symlink("other", &existing).unwrap();
        } else {
            put(&existing, b"other owner");
        }
        let before = stamp(&existing);
        let (name, data) = POLICIES[0];
        assert_eq!(
            f.root.publish(&dir, name, data, false),
            Err("different-bus-policy")
        );
        assert_eq!(stamp(&existing), before);
        if dangling {
            assert_eq!(fs::read_link(existing).unwrap(), Path::new("other"));
        } else {
            assert_eq!(fs::read(existing).unwrap(), b"other owner");
        }
        assert_eq!(fs::read_dir(f.path.join(POLICY_DIR)).unwrap().count(), 1);
    }
}

#[test]
fn detached_destination_cannot_receive_publication() {
    let f = Fixture::boot();
    let dir = f.root.directory(POLICY_DIR, true).unwrap();
    let detached = f.path.join("moved");
    fs::rename(f.path.join(POLICY_DIR), &detached).unwrap();
    fs::create_dir(f.path.join(POLICY_DIR)).unwrap();
    let (name, data) = POLICIES[0];
    assert_eq!(f.root.publish(&dir, name, data, false), Err("changed-file"));
    assert_eq!(fs::read_dir(detached).unwrap().count(), 0);
    assert!(!f.installed(0).exists());
}

#[test]
fn symlinked_policy_parent_and_leaf_never_create_or_change_targets() {
    let f = Fixture::boot();
    let protected = f.put("other/held", b"unchanged");
    f.link("etc", "other");
    assert!(f.root.prepare(true, &mut Model::new(&[])).is_err());
    assert_eq!(fs::read(protected).unwrap(), b"unchanged");
    assert!(!f.path.join("other/dbus-1").exists());
    let f = Fixture::boot();
    let link = f.link(&format!("{POLICY_DIR}/{}", POLICIES[0].0), "dangling");
    assert!(f.root.prepare(false, &mut Model::new(&[])).is_err());
    assert_eq!(fs::read_link(link).unwrap(), Path::new("dangling"));
}
