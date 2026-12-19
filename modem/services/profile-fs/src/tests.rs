// SPDX-License-Identifier: MIT
//! Isolated files only. The public constructor always uses Owner::ROOT.
use super::*;
use std::fs::{self, DirBuilder, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::{symlink, DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

// Serialize fixture descriptor-number assertions even under cargo's default
// multithreaded harness. Each test owns a new private subdirectory.
static FIXTURES: Mutex<()> = Mutex::new(());

struct Fixture {
    path: PathBuf,
    owner: Owner,
    _lock: MutexGuard<'static, ()>,
}

fn mode(path: &Path, permissions: u32) {
    fs::set_permissions(path, Permissions::from_mode(permissions)).unwrap();
}

fn write_new(path: &Path, data: &[u8]) {
    let mut fd = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o400)
        .open(path)
        .unwrap();
    fd.write_all(data).unwrap();
    mode(path, 0o400);
}

fn root(path: &Path) -> File {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(path)
        .unwrap()
}

fn closed(fd: RawFd) -> bool {
    // SAFETY: F_GETFD is only a query and reports EBADF on a closed handle.
    unsafe { libc::fcntl(fd, libc::F_GETFD) == -1 }
}

impl Fixture {
    fn new() -> Self {
        let lock = FIXTURES.lock().unwrap_or_else(|e| e.into_inner());
        let path = (0..1000)
            .find_map(|index| {
                let path =
                    std::env::temp_dir().join(format!("profile-fs-{}-{index}", std::process::id()));
                DirBuilder::new()
                    .mode(0o700)
                    .create(&path)
                    .ok()
                    .map(|()| path)
            })
            .unwrap();
        let st = fs::metadata(&path).unwrap();
        let fixture = Self {
            path,
            owner: Owner {
                uid: st.uid(),
                gid: st.gid(),
            },
            _lock: lock,
        };
        for node in Node::REQUIRED {
            write_new(&fixture.entry(node), b"X_1=-2\n");
        }
        fixture
    }

    fn entry(&self, node: Node) -> PathBuf {
        self.path.join(node.name().to_str().unwrap())
    }

    fn set(&self, node: Node, data: &[u8]) {
        let staged = self.path.join("staged");
        write_new(&staged, data);
        fs::rename(staged, self.entry(node)).unwrap();
    }

    fn open(&self) -> Result<Store, Error> {
        Store::open_for(root(&self.path), self.owner)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.path).unwrap();
    }
}

#[test]
fn process_and_object_owners_are_separate_checks() {
    let f = Fixture::new();
    for (real, effective) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
        assert_eq!(
            Owner::ROOT.check_ids(real, effective).is_ok(),
            real == 0 && effective == 0
        );
    }
    // SAFETY: query this process only. Tests never change either identity.
    let privileged = unsafe { libc::getuid() == 0 && libc::geteuid() == 0 };
    assert_eq!(
        Store::open(root(&f.path)).is_ok(),
        privileged && f.owner.uid == 0 && f.owner.gid == 0
    );
    assert!(Store::open_for(
        root(&f.path),
        Owner {
            gid: f.owner.gid ^ 1,
            ..f.owner
        }
    )
    .is_err());
    assert!(Store::open_for(
        root(&f.path),
        Owner {
            uid: f.owner.uid ^ 1,
            ..f.owner
        }
    )
    .is_err());
    assert!(f.open().is_ok());
}

#[test]
fn identity_matrix_matches_the_python_contract() {
    // SAFETY: Linux stat is an integer-only C record. Only synthetic metadata
    // is supplied to the pure predicate, never passed back to the OS.
    let mut metadata: libc::stat = unsafe { std::mem::zeroed() };
    let mut decisions = Vec::new();
    let mut accepted = 0u32;
    for directory in [false, true] {
        for kind in [libc::S_IFREG, libc::S_IFDIR, libc::S_IFLNK, libc::S_IFIFO] {
            for mode in 0..=0o7777 {
                metadata.st_mode = kind | mode;
                for (uid, gid, links) in [(0, 0, 1), (0, 0, 2), (0, 1, 1), (1, 0, 1), (1, 1, 1)] {
                    metadata.st_uid = uid;
                    metadata.st_gid = gid;
                    metadata.st_nlink = links;
                    let want = uid == 0
                        && gid == 0
                        && if directory {
                            kind == libc::S_IFDIR && mode & 0o022 == 0
                        } else {
                            kind == libc::S_IFREG && mode == 0o400 && links == 1
                        };
                    let actual = sys::identity(&metadata, Owner::ROOT, directory).is_ok();
                    assert_eq!(actual, want);
                    decisions.push(u8::from(actual));
                    accepted += u32::from(actual);
                }
            }
        }
    }
    assert_eq!((decisions.len(), accepted), (163840, 2049));

    // The optional AST comparison supplies decision bits, never raw values.
    for (real, effective) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
        decisions.push(u8::from(Owner::ROOT.check_ids(real, effective).is_ok()));
    }
    for node in Node::REQUIRED {
        let mut dst = vec![0; node.max_len()];
        for byte in 0..=255 {
            let frame = [byte, b'\n'];
            decisions.push(u8::from(node.read_into(&mut &frame[..], &mut dst).is_ok()));
        }
        let max = node.max_len();
        for len in [0, 1, max - 1, max, max + 1] {
            let frame = vec![b'\n'; len];
            decisions.push(u8::from(node.read_into(&mut &frame[..], &mut dst).is_ok()));
        }
    }
    assert_eq!(decisions.len(), 164_888);
    if std::env::var("A22X_TEST_PROFILE_POLICY").as_deref() == Ok("1") {
        let mut oracle = vec![0; decisions.len()];
        let mut input = io::stdin().lock();
        input.read_exact(&mut oracle).unwrap();
        assert_eq!(input.read(&mut [0]).unwrap(), 0);
        assert!(oracle == decisions);
    }
}

#[test]
fn directory_flags_and_group_or_other_write_are_rejected() {
    let f = Fixture::new();
    assert!(Store::open_for(File::open(&f.path).unwrap(), f.owner).is_err());
    let inherited = root(&f.path);
    // SAFETY: this test owns a newly opened, synthetic directory descriptor.
    assert_eq!(
        unsafe { libc::fcntl(inherited.as_raw_fd(), libc::F_SETFD, 0) },
        0
    );
    assert!(Store::open_for(inherited, f.owner).is_err());
    for permissions in [0o720, 0o702, 0o777] {
        mode(&f.path, permissions);
        assert!(f.open().is_err());
    }
    mode(&f.path, 0o755);
    let mut reader = f.open().unwrap();
    mode(&f.path, 0o722);
    assert!(reader.read(Node::Head, &mut [0; 128]).is_err());
    assert!(reader.is_closed());
}

#[test]
fn required_files_must_already_exist_and_be_distinct_private_regular_files() {
    let f = Fixture::new();
    let path = f.entry(Node::Dual);
    fs::remove_file(&path).unwrap();
    assert!(f.open().is_err());
    fs::create_dir(&path).unwrap();
    assert!(f.open().is_err());
    fs::remove_dir(&path).unwrap();
    symlink(f.entry(Node::Head), &path).unwrap();
    assert!(f.open().is_err());
    assert!(sys::open_readonly(&root(&f.path), Node::Dual).is_err());
    fs::remove_file(&path).unwrap();
    fs::hard_link(f.entry(Node::Head), &path).unwrap();
    assert!(f.open().is_err());
    f.set(Node::Dual, b"A\n");
    for permissions in [0o200, 0o440, 0o444, 0o600, 0o1400, 0o4400] {
        mode(&path, permissions);
        assert!(f.open().is_err());
    }
    mode(&path, 0o400);
    assert!(f.open().is_ok());
}

#[test]
fn replacement_is_terminal_even_if_the_original_file_returns() {
    let f = Fixture::new();
    let mut store = f.open().unwrap();
    let saved = f.path.join("saved");
    fs::rename(f.entry(Node::Home), &saved).unwrap();
    f.set(Node::Home, b"B\n");
    let mut data = [1; 16];
    assert!(store.read(Node::Home, &mut data).is_err());
    assert!(data.iter().all(|v| *v == 0));
    fs::rename(saved, f.entry(Node::Home)).unwrap();
    assert!(store.is_closed());
    assert!(store.read(Node::State, &mut data).is_err());
    assert!(f.open().is_ok());
}

#[test]
fn independently_supplied_directory_detects_path_rebinding() {
    let f = Fixture::new();
    let first = f.path.join("first");
    let second = f.path.join("second");
    fs::create_dir(&first).unwrap();
    for node in Node::REQUIRED {
        write_new(&first.join(node.name().to_str().unwrap()), b"A\n");
    }
    let mut store = Store::open_for(root(&first), f.owner).unwrap();
    store.verify_root(&root(&first)).unwrap();
    fs::rename(&first, &second).unwrap();
    fs::create_dir(&first).unwrap();
    // Only the pinned directory is ever addressed by read.
    assert_eq!(store.read(Node::Home, &mut [0; 4]).unwrap(), 2);
    assert!(store.verify_root(&root(&first)).is_err());
    assert!(store.is_closed());
}

#[test]
fn one_fresh_read_per_node_and_no_record_handle_survives() {
    let f = Fixture::new();
    let directory = root(&f.path);
    let root_number = directory.as_raw_fd();
    let mut store = Store::open_for(directory, f.owner).unwrap();
    let mut data = [1; 128];
    for node in Node::REQUIRED {
        for _ in 0..2 {
            let mut fd = -1;
            let size = store
                .checked(|dir| {
                    let record = dir.open_node(node)?;
                    fd = record.file.as_raw_fd();
                    assert!(!closed(fd));
                    record.read(&mut data)
                })
                .unwrap();
            assert!(closed(fd));
            assert!(data[..size] == *b"X_1=-2\n");
        }
    }
    assert!(!closed(root_number));
    store.close();
    assert!(closed(root_number));
    store.close();
    assert!(store.read(Node::Home, &mut data).is_err());
    assert!(data.iter().all(|b| *b == 0));
}

#[test]
fn post_read_checks_detect_rename_and_mode_change() {
    let f = Fixture::new();
    for node in [Node::Home, Node::Sec] {
        for rename in [false, true] {
            f.set(node, b"X\n");
            let mut store = f.open().unwrap();
            let mut child = -1;
            let result = store.checked(|dir| {
                let record = dir.open_node(node)?;
                child = record.file.as_raw_fd();
                if rename {
                    // Preserve the old link and descriptor while replacing the entry.
                    fs::rename(f.entry(node), f.path.join("old")).unwrap();
                    f.set(node, b"Y\n");
                } else {
                    mode(&f.entry(node), 0o600);
                }
                record.read(&mut [0; 32])
            });
            assert!(result.is_err());
            assert!(closed(child) && store.is_closed());
        }
    }
}

#[test]
fn sec_is_checked_lazily_and_opaque() {
    let f = Fixture::new();
    let mut store = f.open().unwrap();
    let mut bytes = [1; 8];
    assert!(store.read(Node::Sec, &mut bytes).is_err());
    assert!(store.is_closed());
    let mut store = f.open().unwrap();
    let opaque = [0xff, b'/', 0, b'\n'];
    f.set(Node::Sec, &opaque);
    assert_eq!(store.read(Node::Sec, &mut bytes).unwrap(), opaque.len());
    assert!(bytes[..opaque.len()] == opaque);
    assert!(bytes[opaque.len()..].iter().all(|v| *v == 0));
    fs::remove_file(f.entry(Node::Sec)).unwrap();
    symlink(f.entry(Node::Head), f.entry(Node::Sec)).unwrap();
    assert!(store.read(Node::Sec, &mut bytes).is_err());
    assert!(store.is_closed() && bytes.iter().all(|v| *v == 0));
}

#[test]
fn every_limit_includes_lf_and_requires_eof() {
    let f = Fixture::new();
    for node in Node::REQUIRED.into_iter().chain([Node::Sec]) {
        let limit = node.max_len();
        let mut record = vec![b'X'; limit];
        record[limit - 1] = b'\n';
        f.set(node, &record);
        let mut dst = vec![1; limit + 1];
        assert_eq!(f.open().unwrap().read(node, &mut dst).unwrap(), limit);
        assert!(dst[limit] == 0);
        // The extra byte must be detected even after an apparently valid LF.
        record.push(b'\n');
        f.set(node, &record);
        let mut store = f.open().unwrap();
        assert!(store.read(node, &mut dst).is_err());
        assert!(store.is_closed() && dst.iter().all(|v| *v == 0));
        f.set(node, b"A\nB\n");
        let mut store = f.open().unwrap();
        assert!(store.read(node, &mut dst[..2]).is_err());
        assert!(store.is_closed());
        assert_eq!(f.open().unwrap().read(node, &mut dst[..4]).unwrap(), 4);
        for bad in [b"".as_slice(), b"X"] {
            f.set(node, bad);
            assert!(f.open().unwrap().read(node, &mut dst).is_err());
        }
        f.set(node, b"A\n");
    }
}

#[test]
fn framing_check_does_not_decode_values() {
    let mut data = [0u8; 12];
    for byte in 0..=255 {
        let record = [byte, b'\n'];
        let allowed = byte.is_ascii_alphanumeric() || b"_= \n-".contains(&byte);
        for node in Node::REQUIRED {
            assert_eq!(node.read_into(&mut &record[..], &mut data).is_ok(), allowed);
        }
        assert!(Node::Sec.read_into(&mut &record[..], &mut data).is_ok());
    }
    assert!(Node::State.read_into(&mut &b"X\n"[..], &mut []).is_err());
}

struct Split<'a>(&'a [u8], bool);
impl Read for Split<'_> {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        if self.0.is_empty() && self.1 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let size = dst.len().min(2);
        self.0.read(&mut dst[..size])
    }
}

#[test]
fn only_sec_accepts_partial_reads_and_eof_errors_never_pass() {
    let mut dst = [0; 8];
    let input = b"A\nB\n";
    for node in Node::REQUIRED {
        assert!(node.read_into(&mut Split(input, false), &mut dst).is_err());
        assert!(node.read_into(&mut Split(b"A\n", true), &mut dst).is_err());
    }
    assert_eq!(
        Node::Sec
            .read_into(&mut Split(input, false), &mut dst)
            .unwrap(),
        4
    );
    assert!(Node::Sec
        .read_into(&mut Split(input, true), &mut dst)
        .is_err());
}

#[test]
fn empty_first_read_is_terminal_without_another_attempt() {
    struct Empty(bool);
    impl Read for Empty {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            assert!(!self.0);
            self.0 = true;
            Ok(0)
        }
    }
    for node in Node::REQUIRED.into_iter().chain([Node::Sec]) {
        assert!(node.read_into(&mut Empty(false), &mut [0; 8]).is_err());
    }
}
