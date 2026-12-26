//! These ignored tests use only a private tmpfs in a networkless namespace.
//! Neither telephone service is launched. The synthetic ELFs have headers
//! and labels only, and the synthetic proc entries live below a fresh root.
use super::super::{Admission, Paths, Selection};
use super::*;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::sync::atomic::{AtomicU32, Ordering};

#[path = "test_manager.rs"]
mod test_manager;
#[path = "test_pairs.rs"]
mod test_pairs;

const PID: u32 = 132;
const OWN: u32 = 159;
const SELECT: &str = "/run/a22x-selected/selection.json";
const MANIFEST: &str = "/run/a22x-selected/runtime.json";
const MM_COMPONENT: &str = "/run/a22x-selected/libexec/a22x-mm/component.json";
const OF_COMPONENT: &str = "/run/a22x-selected/libexec/a22x-ofono/component.json";
const VERSION: &str = "0.3.0+r.1";

fn lines(generation: [u64; 2]) -> authority::Lines {
    [(1u32, 42, 7, generation[0]), (2, 17, 9, generation[1])]
        .into_iter()
        .filter(|(_, _, _, g)| *g != 0)
        .map(|(slot, modem, sim, token)| {
            (
                format!("/org/freedesktop/ModemManager1/Modem/{modem}").into(),
                (
                    format!("/org/freedesktop/ModemManager1/SIM/{sim}").into(),
                    slot,
                    token,
                    71,
                ),
            )
        })
        .collect()
}

fn scratch() -> PathBuf {
    assert_eq!(
        std::env::var("DBUS_SYSTEM_BUS_ADDRESS").unwrap(),
        "unix:path=/disabled"
    );
    assert_eq!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
        "unix:path=/disabled"
    );
    assert!(Path::new("/run").read_dir().unwrap().next().is_none());
    assert_eq!(Path::new("/tmp").metadata().unwrap().uid(), 0);
    static SERIAL: AtomicU32 = AtomicU32::new(0);
    let path = PathBuf::from(format!(
        "/tmp/a22x-v5-bus-r1{}-{}",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path
}

fn write(root: &Path, file: &str, data: impl AsRef<[u8]>, mode: u32) -> String {
    let path = root.join(&file[1..]);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, data.as_ref()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
    digest(data.as_ref())
}

fn fake(root: &Path, name: &str) -> (String, usize) {
    padded(root, name, 0)
}
fn padded(root: &Path, name: &str, size: usize) -> (String, usize) {
    let mut buffer = vec![0u8; 64];
    buffer[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    buffer[16..20].copy_from_slice(&[3, 0, 183, 0]);
    buffer.extend_from_slice(name.as_bytes());
    buffer.resize(size.max(buffer.len()), 0);
    (write(root, name, &buffer, 0o755), buffer.len())
}

struct Lab {
    root: PathBuf,
    hash: String,
    units: Vec<(&'static str, String)>,
    policies: Vec<(&'static str, String)>,
}
impl Lab {
    fn new(source: Source) -> Self {
        Self::sized(source, 0)
    }
    /// The manager padded to at least `size` bytes.
    fn sized(source: Source, size: usize) -> Self {
        let root = scratch();
        let mut files = Vec::new();
        for rel in receipt::HELPERS {
            let (sha, size) = fake(&root, &format!("/{SELECTED}/{rel}"));
            files.push(format!(r#""{rel}":{{"sha256":"{sha}","size":{size}}}"#));
        }
        let manifest=write(&root,MANIFEST,format!("{{\"files\":{{{}}},\"requires\":{{\"mode\":\"native-r\"}},\"schema\":\"a22x-userspace-r1\",\"version\":\"{VERSION}\"}}\n",files.join(",")),0o644);
        let lock = digest(include_bytes!("../../../../Cargo.lock"));
        let git = "bc58756dc6811d53a54b3941f1560847520a5214";
        let (m, m_size) = padded(&root, MM, size);
        let (o, o_size) = fake(&root, OWNER);
        let mm = write(
            &root,
            MM_COMPONENT,
            receipt::descriptor(false, &digest(b"fixture-mm-lock"), git, &m, m_size),
            0o644,
        );
        let of = write(
            &root,
            OF_COMPONENT,
            receipt::descriptor(true, &lock, git, &o, o_size),
            0o644,
        );
        let (launch, _) = fake(&root, pins::MANAGER_LAUNCH);
        let (ready, _) = fake(&root, pins::ADAPTER_READY);
        let row = format!("{VERSION} {manifest} {mm} {of} {m} {o} {launch} {ready}\n");
        let mut pins = format!("R1 boot {row}");
        if source == Source::Package {
            pins.push_str(&format!("R1 package {row}"));
        }
        write(&root, pins::PATH, &pins, 0o644);
        let receipt = receipt::selection(Record {
            source,
            version: VERSION,
            manifest: &manifest,
            mm: &mm,
            ofono: &of,
            mm_elf: &m,
            ofono_elf: &o,
            mm_launch: &launch,
            ready: &ready,
        });
        let hash = write(&root, SELECT, receipt, 0o644);
        write(&root, LOCK, &hash, 0o600);
        for marker in [
            "mm.native",
            "mm.inbox.native",
            "mm.data.native",
            "ofono.enabled",
            "ofono.native",
        ] {
            write(&root, &format!("/{SELECTED}/{marker}"), b"1\n", 0o644);
        }
        for name in ["a22x-volte", "a22x-volte2"] {
            write(
                &root,
                &format!("/{SELECTED}/lib/{name}/media-stock.json"),
                "{}\n",
                0o600,
            );
        }
        let mut units = Vec::new();
        for (path, _) in UNITS {
            units.push((path, write(&root, path, path, 0o644)));
        }
        let mut policies = Vec::new();
        for (name, _) in POLICIES {
            let sha = write(
                &root,
                &format!("/run/a22x/share/dbus-1/system.d/{name}"),
                name,
                0o644,
            );
            write(&root, &format!("/etc/dbus-1/system.d/{name}"), name, 0o644);
            policies.push((name, sha));
        }
        for (pid, exe, args) in [
            (PID, MM, "--service\0--run-ns\x0012345\0"),
            (
                OWN,
                OWNER,
                "--service\0--bus-socket\0/run/dbus/system_bus_socket\0",
            ),
        ] {
            write(
                &root,
                &format!("/proc/{pid}/stat"),
                format!("{pid} (simulated ) task) S {}8765 0\n", "0 ".repeat(18)),
                0o444,
            );
            write(
                &root,
                &format!("/proc/{pid}/cmdline"),
                format!("{exe}\0{args}"),
                0o444,
            );
            symlink(root.join(&exe[1..]), root.join(format!("proc/{pid}/exe"))).unwrap();
        }
        Self {
            root,
            hash,
            units,
            policies,
        }
    }
    fn path(&self, name: &str) -> PathBuf {
        self.root.join(&name[1..])
    }
    fn open(&self) -> Result<Proof> {
        self.admission(None)
    }
    fn admission(&self, prepared: Option<(&Selection, &str, &str)>) -> Result<Proof> {
        let snapshot = prepared.map(|(record, _, _)| lines(record.generation));
        self.admit_with(
            prepared
                .zip(snapshot.as_ref())
                .map(|((r, h, s), l)| (r, h, s, l)),
        )
    }
    fn admit_with(&self, prepared: Option<Preparation<'_>>) -> Result<Proof> {
        let units: Vec<_> = self.units.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let policies: Vec<_> = self
            .policies
            .iter()
            .map(|(k, v)| (*k, v.as_str()))
            .collect();
        Proof::open(&self.root, PID, OWN, &units, &policies, prepared)
    }
}

#[test]
#[ignore = "isolated tmpfs"]
fn both_sources_exact_receipt_and_private_profile() {
    for source in [Source::Boot, Source::Package] {
        let lab = Lab::new(source);
        let proof = lab.open().unwrap();
        assert_eq!(proof.receipt, lab.hash);
        // Changing preferences for a future boot cannot change this owner.
        write(&lab.root, "/etc/a22x/runtime.json", "next-boot\n", 0o600);
        proof.current().unwrap();
        lab.open().unwrap();
        let record = Selection {
            bus: "a".repeat(32),
            owner: ":1.8".to_string(),
            pid: PID,
            client: 23456,
            generation: [1, 2],
            daemon: None,
        };
        let prep = proof.prepare(&record, &lines(record.generation)).unwrap();
        let (decoded, hash, seal) = Selection::prepared(&prep).unwrap();
        assert!(decoded == record);
        assert_eq!(hash, proof.receipt);
        lab.admission(Some((&decoded, hash, seal)))
            .unwrap()
            .current()
            .unwrap();
        assert_eq!(
            record.encode(),
            format!("1 {} :1.8 132 23456 1 2\n", "a".repeat(32))
        );
        assert!(Selection::parse(&prep).is_err());
        assert!(Selection::prepared(&record.encode()).is_err());
        assert!(Selection::prepared(&prep.replace("R1 ", "R0 ")).is_err());
        let hash = write(
            &lab.root,
            SELECT,
            fs::read_to_string(lab.path(SELECT))
                .unwrap()
                .replace("\"ofono\":true", "\"ofono\":false"),
            0o644,
        );
        write(&lab.root, LOCK, hash, 0o600);
        assert!(proof.current().is_err() && lab.open().is_err());
    }
}

#[test]
#[ignore = "isolated tmpfs"]
fn the_manager_may_have_exactly_the_size_limit() {
    let limit = MAX_ELF as usize;
    assert!(Lab::sized(Source::Boot, limit).open().is_ok());
    assert!(Lab::sized(Source::Boot, limit + 1).open().is_err());
}

#[test]
#[ignore = "isolated tmpfs"]
fn substituted_receipt_and_tools_are_rejected() {
    for path in [
        SELECT,
        LOCK,
        pins::PATH,
        MANIFEST,
        MM_COMPONENT,
        OF_COMPONENT,
        MM,
        OWNER,
        pins::MANAGER_LAUNCH,
        pins::ADAPTER_READY,
        MM_UNIT,
        MM_DROP,
        OWNER_UNIT,
        "/run/a22x-selected/mm.native",
        "/run/a22x-selected/mm.data.native",
        "/run/a22x-selected/mm.inbox.native",
        "/run/a22x-selected/ofono.native",
        "/run/a22x-selected/ofono.enabled",
        "/run/a22x-selected/lib/a22x-modem/a22x-voice",
        "/etc/dbus-1/system.d/a22x-modemd.conf",
        "/etc/dbus-1/system.d/a22x-ofono.conf",
        "/run/a22x/share/dbus-1/system.d/a22x-ofono.conf",
    ] {
        let lab = Lab::new(Source::Boot);
        let proof = lab.open().unwrap();
        let target = lab.path(path);
        let mut contents = fs::read(&target).unwrap();
        contents[0] ^= 1;
        fs::rename(&target, lab.root.join("old")).unwrap();
        write(
            &lab.root,
            path,
            contents,
            lab.root.join("old").metadata().unwrap().mode() & 0o777,
        );
        assert!(proof.current().is_err(), "{path}");
        assert!(lab.open().is_err(), "{path}");
    }
}

#[test]
#[ignore = "isolated tmpfs"]
fn reject_extra_entry_wrong_mode_link_and_unpinned_origin() {
    for name in [
        "/run/a22x-selected/mm.mode.read",
        "/run/a22x-selected/mm.cs.multi",
        "/run/a22x-selected/libexec/a22x-mm/other",
        "/usr/share/dbus-1/system.d/a22x-ofono.conf",
    ] {
        let lab = Lab::new(Source::Package);
        let p = lab.open().unwrap();
        write(&lab.root, name, "1\n", 0o644);
        assert!(p.current().is_err() && lab.open().is_err());
    }
    let lab = Lab::new(Source::Package);
    let boot = fs::read_to_string(lab.path(pins::PATH))
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .to_owned();
    write(&lab.root, pins::PATH, format!("{boot}\n"), 0o644);
    assert!(lab.open().is_err());
    let lab = Lab::new(Source::Boot);
    let proof = lab.open().unwrap();
    fs::set_permissions(lab.path(LOCK), fs::Permissions::from_mode(0o644)).unwrap();
    assert!(proof.current().is_err() && lab.open().is_err());
    let lab = Lab::new(Source::Boot);
    fs::hard_link(lab.path(OWNER), lab.root.join("duplicate")).unwrap();
    assert!(lab.open().is_err());
    let lab = Lab::new(Source::Boot);
    let locked = lab.path(LOCK);
    let copy = lab.root.join("copy");
    fs::rename(&locked, &copy).unwrap();
    symlink(copy, locked).unwrap();
    assert!(lab.open().is_err());
}

#[test]
#[ignore = "isolated tmpfs"]
fn pid_reuse_process_change_and_argv_are_denied() {
    for (pid, other) in [(PID, OWNER), (OWN, MM)] {
        let lab = Lab::new(Source::Boot);
        let proof = lab.open().unwrap();
        let dir = lab.root.join(format!("proc/{pid}"));
        let tmp = lab.root.join("other");
        symlink(lab.path(other), &tmp).unwrap();
        fs::rename(tmp, dir.join("exe")).unwrap();
        assert!(proof.current().is_err() && lab.open().is_err());
        let lab = Lab::new(Source::Package);
        let proof = lab.open().unwrap();
        let dir = lab.root.join(format!("proc/{pid}"));
        let old = lab.root.join("previous");
        fs::rename(&dir, &old).unwrap();
        fs::create_dir(&dir).unwrap();
        fs::copy(old.join("cmdline"), dir.join("cmdline")).unwrap();
        fs::copy(old.join("stat"), dir.join("stat")).unwrap();
        symlink(fs::read_link(old.join("exe")).unwrap(), dir.join("exe")).unwrap();
        assert!(proof.current().is_err());
        let lab = Lab::new(Source::Boot);
        let proof = lab.open().unwrap();
        let file = lab.root.join(format!("proc/{pid}/stat"));
        let stat = fs::read_to_string(&file).unwrap().replace("8765", "8766");
        fs::rename(&file, lab.root.join("old-stat")).unwrap();
        fs::write(file, stat).unwrap();
        assert!(proof.current().is_err());
    }
    for ns in ["", "0001", "0", "18446744073709551615", "1\0more"] {
        let lab = Lab::new(Source::Boot);
        let proof = lab.open().unwrap();
        fs::rename(
            lab.root.join(format!("proc/{PID}/cmdline")),
            lab.root.join("old-cmdline"),
        )
        .unwrap();
        write(
            &lab.root,
            &format!("/proc/{PID}/cmdline"),
            format!("{MM}\0--service\0--run-ns\0{ns}\0"),
            0o444,
        );
        assert!(proof.current().is_err() && lab.open().is_err());
    }
}

#[test]
fn selector_r1_reference_receipts() {
    // Independent a22x-selector fixture hashes for the same pinned manifest,
    // synthetic descriptors and executable pins, and two different sources.
    for (source, expected) in [
        (
            Source::Boot,
            "524d1a81dd013d11a4a12eea35495437b42ccf552af83d1230a517eb0fdefa5c",
        ),
        (
            Source::Package,
            "e96d5b7c52e7645fd936a79d75e22230aaa892d3fe10ef99d86f9ce0e84666ea",
        ),
    ] {
        let row = receipt::selection(Record {
            source,
            version: VERSION,
            manifest: "ad2c98bbc5b53c0b969cb8fce1710227c50e04950edaae07ab4539ea8b834c72",
            mm: &"1".repeat(64),
            ofono: &"2".repeat(64),
            mm_elf: &"3".repeat(64),
            ofono_elf: &"4".repeat(64),
            mm_launch: &"5".repeat(64),
            ready: &"6".repeat(64),
        });
        assert_eq!(digest(row.as_bytes()), expected);
    }
}

#[test]
#[ignore = "isolated tmpfs and private procfs"]
fn proc_identity_from_this_test_process_only() {
    let _lab = scratch();
    let dir = PathBuf::from(format!("/proc/{}", std::process::id()));
    let mut pinned = Process {
        id: identity(&dir.symlink_metadata().unwrap()),
        birth: Process::birth(&dir).unwrap(),
        exe: file_stamp(&dir.join("exe").metadata().unwrap()),
        image: File::open(dir.join("exe")).unwrap(),
        verification: Verification::Direct,
        command: Process::cmdline(&dir).unwrap(),
        dir,
    };
    if file_stamp(&pinned.image.metadata().unwrap()) != pinned.exe {
        // QEMU user-mode can virtualize opening the guest process's exe
        // while stat still observes the emulator. Only the test can know
        // both controlled files. The production check must reject a mix.
        assert!(pinned.current().is_err());
        assert_eq!(std::env::consts::ARCH, "aarch64");
        assert!(
            file_stamp(&pinned.image.metadata().unwrap())
                == file_stamp(&fs::metadata("/fixture/test").unwrap())
        );
        let emulator = File::open("/usr/bin/qemu-aarch64").unwrap();
        assert!(file_stamp(&emulator.metadata().unwrap()) == pinned.exe);
        println!("QEMU guest exe FD differs from observed emulator inode, rejected");
        pinned.image = emulator;
    }
    pinned.current().unwrap();
    pinned.exe.1 ^= 1;
    assert!(pinned.current().is_err());
    pinned.exe.1 ^= 1;
    pinned.command.push(1);
    assert!(pinned.current().is_err());
}

#[test]
#[ignore = "isolated tmpfs"]
fn publication_retains_original_active_record_and_refuses_new_preparation() {
    for generation in [[0, 0], [1, 0], [0, 2], [1, 2]] {
        let lab = Lab::new(Source::Boot);
        fs::create_dir_all(lab.root.join("var/lib")).unwrap();
        write(
            &lab.root,
            "/etc/passwd",
            "fixture:x:23456:23456::/tmp:/bin/false\n",
            0o644,
        );
        write(&lab.root, "/etc/group", "a22x-phone:x:23456:\n", 0o644);
        let paths = Paths::new(lab.root.join("bus").to_str().unwrap(), 0, true).unwrap();
        assert!(paths.active.starts_with(&lab.root) && paths.prepared.starts_with(&lab.root));
        let old = Selection {
            bus: "a".repeat(32),
            owner: ":1.8".to_string(),
            pid: PID,
            client: 23456,
            generation,
            daemon: None,
        };
        let prep = lab.open().unwrap().prepare(&old, &lines(generation));
        if generation.contains(&0) {
            assert!(prep.is_err());
            assert!(missing(&paths.active) && missing(&paths.prepared));
            continue;
        }
        write(
            &lab.root,
            "/var/lib/a22x-ofono-native/active.v1",
            old.encode(),
            0o600,
        );
        let grant = Admission::new(&paths, &old, Some(lab.open().unwrap())).unwrap();
        grant.current().unwrap();
        write(
            &lab.root,
            "/run/a22x-ofono-native/prepared.v1",
            prep.unwrap(),
            0o600,
        );
        assert!(grant.current().is_err());
        assert_eq!(fs::read_to_string(&paths.active).unwrap(), old.encode());
        assert!(Admission::new(&paths, &old, Some(lab.open().unwrap())).is_err());
    }
}

#[test]
#[ignore = "isolated tmpfs"]
fn prepared_seal_binds_both_generations_process_and_exact_file() {
    let lab = Lab::new(Source::Boot);
    let direct = lab.open().unwrap();
    let original = Selection {
        bus: "a".repeat(32),
        owner: ":1.8".to_string(),
        pid: PID,
        client: 23456,
        generation: [1, 2],
        daemon: Some([10, 11, 12, 13, 14, 15, 16]),
    };
    let data = direct
        .prepare(&original, &lines(original.generation))
        .unwrap();
    let (active, receipt, seal) = Selection::prepared(&data).unwrap();
    assert!(active == original && data.len() <= 457);
    let bound = lab.admission(Some((&active, receipt, seal))).unwrap();
    assert!(bound.prepare(&active, &lines(active.generation)).is_err());
    let denied = || Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
    assert!(direct.mm.mapping(denied()).is_err());
    assert!(direct.owner.mapping(denied()).is_err());
    assert!(bound.owner.mapping(denied()).is_err());
    assert!(bound.mm.mapping(denied()).unwrap());
    assert!(bound
        .mm
        .mapping(Err(std::io::Error::from(std::io::ErrorKind::NotFound)))
        .is_err());
    assert!(bound.mm.mapping(lab.path(OWNER).metadata()).is_err());
    let mut stale = lab.admission(Some((&active, receipt, seal))).unwrap();
    stale.mm.birth += 1;
    assert!(!stale.mm.mapping(denied()).unwrap());
    assert!(lab
        .admission(Some((&active, receipt, &"1".repeat(64))))
        .is_err());
    assert!(lab
        .admission(Some((&active, &"2".repeat(64), seal)))
        .is_err());
    for modified in [
        Selection {
            pid: PID + 1,
            ..active.clone()
        },
        Selection {
            generation: [2, 2],
            ..active.clone()
        },
        Selection {
            generation: [1, 3],
            ..active.clone()
        },
        Selection {
            owner: ":1.9".to_string(),
            ..active.clone()
        },
        Selection {
            client: 23457,
            ..active.clone()
        },
        Selection {
            daemon: None,
            ..active.clone()
        },
    ] {
        assert!(lab.admission(Some((&modified, receipt, seal))).is_err());
    }
    let previous = lab.root.join("proc").join(PID.to_string()).join("cmdline");
    fs::rename(previous, lab.root.join("old-command")).unwrap();
    write(
        &lab.root,
        &format!("/proc/{PID}/cmdline"),
        format!("{MM}\0--service\0--run-ns\x0012346\0"),
        0o444,
    );
    assert!(bound.current().is_err());
    assert!(lab.admission(Some((&active, receipt, seal))).is_err());
    let new = lab
        .open()
        .unwrap()
        .prepare(&active, &lines(active.generation))
        .unwrap();
    let (_, hash, next) = Selection::prepared(&new).unwrap();
    let proof = lab.admission(Some((&active, hash, next))).unwrap();
    let same = fs::read(lab.path(MM)).unwrap();
    fs::rename(lab.path(MM), lab.root.join("old-image")).unwrap();
    write(&lab.root, MM, same, 0o755);
    assert!(proof.current().is_err());
    assert!(lab.admission(Some((&active, hash, next))).is_err());
}
