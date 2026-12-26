// SPDX-License-Identifier: GPL-2.0-or-later
//! Standalone, private trees only. No path is taken from the service root.
use super::*;
use a22x_admission_native::sha256;
use a22x_mm_launch_native::{
    prepare, Authority, Body, Boundary, Context, Directory, LAUNCHER, ROOT,
};
use a22x_release_pins::{self as pins, Source};
use a22x_selector::native_r::{self, Release, Role};
use std::fmt::Write as _;
use std::fs::{self as disk, Permissions};
use std::io::Write;
use std::os::unix::fs::{
    symlink, DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt, PermissionsExt,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

#[allow(dead_code)]
#[path = "../../admission-native/tests/support/mod.rs"]
mod support;

const MM: &str = "run/a22x-selected/libexec/a22x-mm/a22x-modemd";
const JOURNAL: &str = "var/lib/a22x-mm-native";
const INBOX: &str = "var/lib/a22x-mm-native/inbox.v1";
const SELECTED: &str = "run/a22x-selected";
const CATALOG: &str = "run/a22x/native-r.pins";

fn hex(bytes: &[u8]) -> String {
    let mut s = String::new();
    for b in sha256(bytes.to_vec()) {
        write!(s, "{b:02x}").unwrap();
    }
    s
}
fn number(b: &mut [u8], at: usize, n: u64) {
    b[at..at + 8].copy_from_slice(&n.to_le_bytes());
}

// Inert ARM64 metadata, adapted to the selector's synthetic envelope.
// Entry bytes are zero. No fixture is ever passed to any program loader.
fn inert(name: &str, tag: u8) -> Vec<u8> {
    let mut b = vec![0; 1024];
    b[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    b[16..24].copy_from_slice(&[3, 0, 183, 0, 1, 0, 0, 0]);
    b[52..58].copy_from_slice(&[64, 0, 56, 0, 3, 0]);
    number(&mut b, 24, 960);
    number(&mut b, 32, 64);
    let ld = b"/lib/ld-linux-aarch64.so.1\0";
    b[240..240 + ld.len()].copy_from_slice(ld);
    for (i, (kind, offset, n)) in [(1, 0, 1024), (3, 240, ld.len() as u64), (2, 320, 256)]
        .into_iter()
        .enumerate()
    {
        let at = 64 + i * 56;
        for (off, value) in [
            (0, kind | (5 << 32)),
            (8, offset),
            (16, offset),
            (32, n),
            (40, n),
        ] {
            number(&mut b, at + off, value);
        }
    }
    let libs: &[&str] = match name {
        "bin/a22x-sim" | "libexec/a22x-hfp/hfp-select" => &["libc.so.6", "libgcc_s.so.1"],
        "lib/a22x-modem/a22x-voice" => {
            &["libc.so.6", "libdbus-1.so.3", "libgcc_s.so.1", "libm.so.6"]
        }
        "libexec/a22x-hfp/a22x-hfp-bridge" => &[
            "ld-linux-aarch64.so.1",
            "libasound.so.2",
            "libc.so.6",
            "libm.so.6",
            "libpipewire-0.3.so.0",
            "libsamplerate.so.0",
        ],
        _ => &["libc.so.6", "libdbus-1.so.3", "libgcc_s.so.1"],
    };
    let mut index = 1;
    let mut tag_at = 320;
    for lib in libs {
        number(&mut b, tag_at, 1);
        number(&mut b, tag_at + 8, index as u64);
        b[672 + index..672 + index + lib.len()].copy_from_slice(lib.as_bytes());
        index += lib.len() + 1;
        tag_at += 16;
    }
    for (i, n) in [5, 672, 10, index as u64].into_iter().enumerate() {
        number(&mut b, tag_at + 8 * i, n);
    }
    b[1023] = tag;
    b
}

fn mode(path: &Path, bits: u32) {
    disk::set_permissions(path, Permissions::from_mode(bits)).unwrap();
}
fn mkdir(path: &Path, bits: u32) {
    disk::DirBuilder::new().mode(bits).create(path).unwrap();
    mode(path, bits);
}
fn put(path: &Path, data: &[u8], bits: u32) {
    let mut f = File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    f.write_all(data).unwrap();
    f.set_permissions(Permissions::from_mode(bits)).unwrap();
}

struct Lab {
    path: PathBuf,
    catalog: Vec<u8>,
    receipt: Vec<u8>,
}
impl Lab {
    fn new(source: Source) -> Self {
        Self::sized(source, 0)
    }
    /// The manager padded to at least `size` bytes.
    fn sized(source: Source, size: usize) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("r1-files-{}-{id}", std::process::id()));
        mkdir(&path, 0o700);
        for key in ["run", "run/a22x", SELECTED, "var", "var/lib"] {
            mkdir(&path.join(key), 0o755);
        }
        let dst = path.join(SELECTED);
        for key in [
            "bin",
            "lib",
            "lib/a22x-modem",
            "lib/a22x-volte",
            "lib/a22x-volte2",
            "libexec",
            "libexec/a22x-hfp",
            "libexec/a22x-mm",
            "libexec/a22x-ofono",
        ] {
            mkdir(&dst.join(key), 0o755);
        }
        let version = "0.3.0+r.1";
        let runtime = native_r::manifest(version, |key| {
            let bytes = inert(key, 1);
            put(&dst.join(key), &bytes, 0o755);
            Ok(bytes)
        })
        .unwrap();
        put(&dst.join("runtime.json"), &runtime, 0o644);
        let mut components = vec![];
        for (i, role) in [Role::Manager, Role::Adapter].into_iter().enumerate() {
            let mut elf = inert(role.entry(), 10 + i as u8);
            if i == 0 {
                elf.resize(size.max(elf.len()), 0);
            }
            let descriptor = role.encode(&elf, &"1".repeat(64), &"2".repeat(40)).unwrap();
            put(&dst.join(role.entry()), &elf, 0o755);
            put(&dst.join(role.descriptor()), &descriptor, 0o644);
            components.push((hex(&descriptor), hex(&elf)));
        }
        let manifest = hex(&runtime);
        let row = format!(
            "{version} {manifest} {} {} {} {} {} {}\n",
            components[0].0,
            components[1].0,
            components[0].1,
            components[1].1,
            support::PIN,
            support::OTHER
        );
        let mut records = format!("R1 boot {row}");
        if source == Source::Package {
            write!(records, "R1 package {row}").unwrap();
        }
        let catalog = records.into_bytes();
        let approved = pins::parse(&catalog)
            .unwrap()
            .select(source, &manifest)
            .unwrap();
        let receipt = Release::from(approved).receipt(source).unwrap();
        put(&dst.join("selection.json"), &receipt, 0o644);
        put(
            &path.join("run/a22x-selector.lock"),
            hex(&receipt).as_bytes(),
            0o600,
        );
        put(&path.join(CATALOG), &catalog, 0o644);
        for key in native_r::MARKERS {
            put(&dst.join(key), b"1\n", 0o644);
        }
        put(
            &dst.join("lib/a22x-volte/media-stock.json"),
            b"synthetic A",
            0o600,
        );
        put(
            &dst.join("lib/a22x-volte2/media-stock.json"),
            b"synthetic B",
            0o600,
        );
        Self {
            path,
            catalog,
            receipt,
        }
    }
    fn boot() -> Self {
        Self::new(Source::Boot)
    }
    fn folder(&self) -> Folder {
        let file = File::options()
            .read(true)
            .custom_flags(a22x_mm_launch_native::DIR_FLAGS)
            .open(&self.path)
            .unwrap();
        let meta = file.metadata().unwrap();
        assert_eq!(meta.mode() & 0o7777, 0o700);
        Folder::root(file, Owner(meta.uid(), meta.gid())).unwrap()
    }
    fn collect(&self, file: Option<&File>) -> Result<Snapshot> {
        Snapshot::collect(
            &self.folder(),
            file,
            &self.authority(),
            &self.receipt,
            || {},
        )
    }
    fn archive(&self, key: &str) {
        // Keep the original synthetic object as independent evidence.
        let original = self.path.join(key);
        let backup = self.path.join("previous");
        assert!(!backup.exists());
        disk::rename(original, backup).unwrap();
    }
    fn changed(&self, key: &str, data: &[u8], bits: u32) {
        self.archive(key);
        put(&self.path.join(key), data, bits);
    }
    fn authority(&self) -> Authority {
        Authority {
            pins: sha256(self.catalog.clone()),
            media: [
                sha256(b"synthetic A".to_vec()),
                sha256(b"synthetic B".to_vec()),
            ],
        }
    }
}

#[test]
fn no_system_capture_from_tests() {
    assert_eq!(
        Snapshot::capture(
            None,
            &Authority {
                pins: [0; 32],
                media: [[0; 32]; 2]
            },
            &[]
        )
        .err(),
        Some("snapshot-live-disabled")
    );
}

#[test]
fn complete_capture_feeds_launch_admission_on_both_sources() {
    for source in [Source::Boot, Source::Package] {
        let lab = Lab::new(source);
        let a = lab.collect(None).unwrap();
        let held = a.executable().unwrap();
        let b = lab.collect(Some(&held)).unwrap();
        let original = held.metadata().unwrap();
        let duplicate = b.executable().unwrap().metadata().unwrap();
        assert_eq!(
            (original.dev(), original.ino()),
            (duplicate.dev(), duplicate.ino())
        );
        let mut head = [0; 4];
        held.read_exact_at(&mut head, 0).unwrap();
        assert_eq!(&head, b"\x7fELF");
        // Exercise movement of the snapshot and independent ownership of
        // all its bytes before lending them to the launch verifier.
        drop(a);
        drop(held);
        let moved = Box::new(b);
        let view = moved.image();
        assert_eq!(view.files.len(), 20);
        assert_eq!(
            view.files
                .iter()
                .filter(|e| matches!(e.body, Body::PrivateProfile { .. }))
                .count(),
            2
        );
        let boundary = Boundary {
            ordinal: 1,
            context: Context {
                pid: support::MM.pid,
                uid: 0,
                euid: 0,
                root: "/",
                run_is_mount: true,
                runtime: ROOT,
                argv: &[LAUNCHER],
            },
            host: support::r1(true),
            journal: moved.journal(),
            image: view,
        };
        assert!(prepare(lab.authority(), &boundary).is_ok());
        let mut wrong = lab.authority();
        wrong.pins[0] ^= 1;
        assert!(prepare(wrong, &boundary).is_err());
    }
}

#[test]
fn old_descriptor_cannot_follow_a_same_byte_replacement() {
    let lab = Lab::boot();
    let a = lab.collect(None).unwrap();
    let held = a.executable().unwrap();
    let bytes = disk::read(lab.path.join(MM)).unwrap();
    lab.changed(MM, &bytes, 0o755);
    let next = lab.collect(None).unwrap().executable().unwrap();
    assert_ne!(
        held.metadata().unwrap().ino(),
        next.metadata().unwrap().ino()
    );
    assert_eq!(
        lab.collect(Some(&held)).err(),
        Some("snapshot-retained-elf")
    );
    assert!(a.executable().is_err());
    let unchecked = File::open(lab.path.join(MM)).unwrap();
    assert!(lab.collect(Some(&unchecked)).is_err());
    let writable = File::options()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(lab.path.join(MM))
        .unwrap();
    assert!(lab.collect(Some(&writable)).is_err());
}

#[test]
fn wrong_kind_link_or_writable_ancestor_never_produces_an_image() {
    for (key, bits) in [
        ("run", 0o777),
        ("var", 0o775),
        ("var/lib", 0o777),
        ("run/a22x", 0o700),
        (SELECTED, 0o700),
        ("run/a22x-selected/libexec/a22x-mm", 0o777),
        (MM, 0o6755),
        (CATALOG, 0o666),
        ("run/a22x-selector.lock", 0o644),
        ("run/a22x-selected/lib/a22x-volte/media-stock.json", 0o644),
        ("run/a22x-selected/mm.native", 0o600),
    ] {
        let lab = Lab::boot();
        mode(&lab.path.join(key), bits);
        assert!(lab.collect(None).is_err(), "mode {key}");
    }
    for (key, target) in [
        ("run", "previous"),
        ("var/lib", "../previous"),
        (SELECTED, "../previous"),
        (CATALOG, "../../previous"),
        ("run/a22x-selector.lock", "../previous"),
        ("run/a22x-selected/libexec/a22x-mm", "../../../previous"),
        (MM, "../../../../previous"),
    ] {
        let lab = Lab::boot();
        lab.archive(key);
        symlink(target, lab.path.join(key)).unwrap();
        assert!(lab.collect(None).is_err(), "link {key}");
    }
    let lab = Lab::boot();
    disk::hard_link(lab.path.join(MM), lab.path.join("second-name")).unwrap();
    assert_eq!(lab.collect(None).err(), Some("snapshot-file-mode"));
    let lab = Lab::boot();
    lab.archive(MM);
    mkdir(&lab.path.join(MM), 0o755);
    assert!(lab.collect(None).is_err());
}

#[test]
fn extra_missing_and_malformed_members_block_the_exact_tree() {
    for key in [
        "mm.cs.multi",
        "libexec/a22x-mm/other",
        "lib/a22x-modem/extra",
    ] {
        let lab = Lab::boot();
        put(&lab.path.join(SELECTED).join(key), b"1\n", 0o644);
        assert!(lab.collect(None).is_err(), "extra {key}");
    }
    let lab = Lab::boot();
    mkdir(&lab.path.join(SELECTED).join("empty"), 0o755);
    assert!(lab.collect(None).is_err());
    let lab = Lab::boot();
    lab.archive("run/a22x-selected/libexec/a22x-ofono/component.json");
    assert!(lab.collect(None).is_err());
    for name in native_r::MARKERS {
        let lab = Lab::boot();
        lab.changed(&format!("{SELECTED}/{name}"), b"1 ", 0o644);
        assert_eq!(lab.collect(None).err(), Some("snapshot-marker"));
    }
    let lab = Lab::boot();
    lab.changed(CATALOG, b"R1 boot bad\n", 0o644);
    assert!(lab.collect(None).is_err());
    let lab = Lab::boot();
    lab.changed("run/a22x-selector.lock", support::PIN.as_bytes(), 0o600);
    assert_eq!(lab.collect(None).err(), Some("wrong-selected-bytes"));
    let lab = Lab::boot();
    let f = File::options().write(true).open(lab.path.join(MM)).unwrap();
    f.set_len((6 << 20) + 1).unwrap();
    assert_eq!(lab.collect(None).err(), Some("snapshot-file-size"));
    Lab::sized(Source::Boot, 6 << 20).collect(None).unwrap();
}

#[test]
fn every_elf_and_both_descriptors_are_rechecked() {
    for key in native_r::HELPERS.lines().chain([
        Role::Manager.entry(),
        Role::Adapter.entry(),
        Role::Manager.descriptor(),
        Role::Adapter.descriptor(),
        "runtime.json",
    ]) {
        let lab = Lab::boot();
        let path = lab.path.join(SELECTED).join(key);
        let file = File::options().write(true).open(path).unwrap();
        let last = file.metadata().unwrap().len() - 1;
        file.write_all_at(&[0xee], last).unwrap();
        assert!(lab.collect(None).is_err(), "unchanged length {key}");
    }
    let lab = Lab::boot();
    let path = lab.path.join(MM);
    let file = File::options().write(true).open(&path).unwrap();
    file.write_all_at(b"x", 240).unwrap();
    // The full independent qualification still refuses the altered loader.
    let bytes = disk::read(&path).unwrap();
    assert_eq!(
        Role::Manager
            .encode(&bytes, &"1".repeat(64), &"2".repeat(40))
            .err(),
        Some("native-interpreter")
    );
    // A changed file after verification also fails under the approved hash.
    assert_eq!(lab.collect(None).err(), Some("wrong-component-elf"));
}

#[test]
fn journal_reports_only_proven_negatives_and_never_opens_pending_files() {
    let lab = Lab::boot();
    let missing = lab.collect(None).unwrap();
    assert!(matches!(missing.journal().root, Directory::Absent));
    assert!(matches!(missing.journal().inbox, Directory::Absent));
    mkdir(&lab.path.join(JOURNAL), 0o700);
    put(
        &lab.path.join(JOURNAL).join("complete.v1"),
        b"closed",
        0o000,
    );
    let closed = lab.collect(None).unwrap();
    assert!(matches!(
        closed.journal().root,
        Directory::Present { names: [], .. }
    ));
    mkdir(&lab.path.join(INBOX), 0o700);
    let empty = lab.collect(None).unwrap();
    let Directory::Present { names, .. } = empty.journal().root else {
        panic!("missing root")
    };
    assert_eq!(names, [b"inbox.v1".as_slice()]);
    assert!(matches!(
        empty.journal().inbox,
        Directory::Present { names: [], .. }
    ));
    put(&lab.path.join(INBOX).join("unreviewed"), &[], 0o000);
    assert!(lab.collect(None).is_err());
    let lab = Lab::boot();
    mkdir(&lab.path.join(JOURNAL), 0o700);
    put(&lab.path.join(JOURNAL).join("pending."), &[], 0o000);
    assert_eq!(lab.collect(None).err(), Some("mm-transition-pending"));
}

#[test]
fn unsafe_unknown_or_aliased_journal_is_not_absence() {
    let lab = Lab::boot();
    mkdir(&lab.path.join(JOURNAL), 0o755);
    assert!(lab.collect(None).is_err());
    let lab = Lab::boot();
    symlink("missing", lab.path.join(JOURNAL)).unwrap();
    assert!(lab.collect(None).is_err());
    let lab = Lab::boot();
    mkdir(&lab.path.join(JOURNAL), 0o700);
    symlink(".", lab.path.join(INBOX)).unwrap();
    assert!(lab.collect(None).is_err());
    let lab = Lab::boot();
    mkdir(&lab.path.join(JOURNAL), 0o700);
    for i in 0..257 {
        put(&lab.path.join(JOURNAL).join(format!("old-{i}")), &[], 0o000);
    }
    assert_eq!(lab.collect(None).err(), Some("snapshot-too-many-entries"));
}

#[test]
fn detection_survives_changes_between_the_two_metadata_sweeps() {
    for variant in 0..8 {
        let lab = Lab::boot();
        if variant == 1 || variant == 2 {
            mkdir(&lab.path.join(JOURNAL), 0o700);
        }
        if variant == 2 {
            mkdir(&lab.path.join(INBOX), 0o700);
        }
        let root = lab.folder();
        let change = || match variant {
            0 => mkdir(&lab.path.join(JOURNAL), 0o700),
            1 => put(&lab.path.join(JOURNAL).join("pending.x"), &[], 0o000),
            2 => put(&lab.path.join(INBOX).join("x"), &[], 0o000),
            3 => mode(&lab.path.join(MM), 0o700),
            4 => mode(&lab.path.join(CATALOG), 0o600),
            5 => mode(&lab.path.join("run/a22x-selector.lock"), 0o700),
            6 => put(&lab.path.join(SELECTED).join("late"), b"1", 0o644),
            _ => mode(&lab.path.join("var/lib"), 0o777),
        };
        assert!(
            Snapshot::collect(&root, None, &lab.authority(), &lab.receipt, change).is_err(),
            "race {variant}"
        );
    }
}

#[test]
fn trust_begins_at_the_owned_root_and_mount() {
    let lab = Lab::boot();
    let root = lab.folder();
    let run = root.child("run", Some(0o755)).unwrap();
    // Only the synthetic tree shares a single filesystem. Keep the
    // production refusal and check both branches with inert metadata.
    assert!(require_run_mount(root.meta, run.meta).is_err());
    let mut other = run.meta;
    other.stamp.id.dev ^= 1;
    assert_eq!(require_run_mount(root.meta, other), Ok(()));
    let open = || File::open(&lab.path).unwrap();
    let m = open().metadata().unwrap();
    assert!(Folder::root(open(), Owner(m.uid() ^ 1, m.gid())).is_err());
    assert!(Folder::root(open(), Owner(m.uid(), m.gid() ^ 1)).is_err());
    for name in ["", "..", ".", "a/b", "a\0b"] {
        assert!(root.named(name).is_err());
    }
    mode(&lab.path, 0o777);
    assert!(Folder::root(open(), Owner(m.uid(), m.gid())).is_err());
}

#[test]
fn the_external_receipt_and_independent_boot_approval_are_both_mandatory() {
    let lab = Lab::new(Source::Package);
    let root = lab.folder();
    let approve = lab.authority();
    let first = lab.collect(None).unwrap();
    let held = first.executable().unwrap();
    let catalog = pins::parse(&lab.catalog).unwrap();
    let boot = Release::from(catalog.boot()).receipt(Source::Boot).unwrap();
    assert!(native_r::validate_receipt(&boot, catalog).is_ok());
    assert!(native_r::validate_receipt(&lab.receipt, catalog).is_ok());
    assert_ne!(boot, lab.receipt);
    for retained in [None, Some(&held)] {
        for different in [
            &[][..],
            boot.as_slice(),
            &lab.receipt[..lab.receipt.len() - 1],
            &[0; 2049][..],
        ] {
            let result = Snapshot::collect(&root, retained, &approve, different, || {});
            assert_eq!(result.err(), Some("snapshot-verification-receipt"));
        }
        let mut bad = lab.authority();
        bad.pins[0] ^= 1;
        assert_eq!(
            Snapshot::collect(&root, retained, &bad, &lab.receipt, || {}).err(),
            Some("native-pins-changed")
        );
        let mut swapped = lab.authority();
        swapped.media.swap(0, 1);
        assert_eq!(
            Snapshot::collect(&root, retained, &swapped, &lab.receipt, || {}).err(),
            Some("snapshot-profile")
        );
        let capture = Snapshot::collect(&root, retained, &approve, &lab.receipt, || {}).unwrap();
        capture.image().check(&approve).unwrap();
    }
}

#[test]
fn shared_inventory_matches_the_independent_r1_contract() {
    use a22x_mm_launch_native::layout;
    assert_eq!(
        layout::HELPERS.as_slice(),
        native_r::HELPERS.lines().collect::<Vec<_>>().as_slice()
    );
    assert_eq!(layout::MARKERS, native_r::MARKERS);
    for (component, role) in layout::COMPONENTS
        .into_iter()
        .zip([Role::Manager, Role::Adapter])
    {
        assert_eq!(component, (role.descriptor(), role.entry()));
    }
    assert_eq!(a22x_mm_launch_native::REQUIRES, native_r::REQUIRES);
}

/// The whole way of a finished image on the PC: the selector publishes its
/// release from A22X_TREE (the unpacked runtime, private and writable), the
/// launcher collects it and accepts the manager. No program is started.
#[test]
#[ignore = "needs A22X_TREE"]
fn a_finished_image_is_selected_and_launched() {
    use a22x_selector::native_r::{Action, Admission, Phase, Record, Runtime};
    struct Yes;
    impl Admission for Yes {
        fn check(&self, _: Phase, _: &Record<'_>) -> a22x_selector::Result<[u8; 32]> {
            Ok([4; 32])
        }
    }
    let path = PathBuf::from(std::env::var_os("A22X_TREE").unwrap());
    let catalog = disk::read(path.join(CATALOG)).unwrap();
    let media = ["a22x-volte", "a22x-volte2"].map(|lane| {
        sha256(disk::read(path.join(format!("run/a22x/lib/{lane}/media-stock.json"))).unwrap())
    });
    let uid = disk::metadata(&path).unwrap().uid();
    let root = a22x_selector::Dir::open(&path, uid).unwrap();
    let runtime = Runtime {
        root: &root,
        pins: sha256(catalog.clone()),
        media,
        admission: &Yes,
    };
    let receipt = runtime.execute(Action::Select).unwrap();
    assert_eq!(runtime.execute(Action::Verify).unwrap(), receipt);
    let expected = disk::read(std::env::var_os("A22X_RECEIPT").unwrap()).unwrap();
    assert_eq!(receipt, expected);
    let lab = Lab {
        path,
        catalog: catalog.clone(),
        receipt,
    };
    let authority = || Authority {
        pins: sha256(catalog.clone()),
        media,
    };
    let snapshot =
        Snapshot::collect(&lab.folder(), None, &authority(), &lab.receipt, || {}).unwrap();
    // The rest of the host is the synthetic one, with the tools of this image.
    let tool = |name: &str| -> &'static str {
        Box::leak(hex(&disk::read(lab.path.join(name)).unwrap()).into_boxed_str())
    };
    let mut host = support::r1(true);
    host.manager.dispatch_hash = tool(&pins::MANAGER_LAUNCH[1..]);
    host.adapter.ready_hash = tool(&pins::ADAPTER_READY[1..]);
    let boundary = Boundary {
        ordinal: 1,
        context: Context {
            pid: support::MM.pid,
            uid: 0,
            euid: 0,
            root: "/",
            run_is_mount: true,
            runtime: ROOT,
            argv: &[LAUNCHER],
        },
        host,
        journal: snapshot.journal(),
        image: snapshot.image(),
    };
    prepare(authority(), &boundary).map(|_| ()).unwrap();
    let manager = snapshot.executable().unwrap().metadata().unwrap().len();
    eprintln!("selected and accepted, manager of {manager} bytes");
}
