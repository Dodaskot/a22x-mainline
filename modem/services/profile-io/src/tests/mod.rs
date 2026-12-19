// SPDX-License-Identifier: MIT
//! No connection, device, operational file, or other service is opened here.
use super::*;
use std::fs::{self, File};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

mod explicit;
mod lifecycle;
mod projection;
mod settings;
mod storage;

const SEC: u64 = 1_000_000_000;
const NOW: u64 = 3 * SEC;
const OWNER: Binding = Binding {
    slot: Slot::Two,
    generation: 1,
};
const KEY: CardKey = CardKey {
    run_ns: SEC,
    epoch: 1,
    card_event: 3,
};
const PAIR: Pair = Pair {
    serial: 1,
    event: 11,
    source: 2 * SEC,
    control: 2,
};
const MBPI: &[u8] = br#"<r><network-id mcc="001" mnc="01"/></r>"#;
const ANDROID: &[u8] =
    br#"<apns><apn mcc="001" mnc="01" apn="attach.test" type="default,supl"/></apns>"#;
const DATA: &[u8] = br#"{"data_profiles_v1":{"00101":["ipv4v6","Data.test"]}}"#;
const INITIAL: &[u8] = br#"{"initial_profiles_v1":{"00101":["data.test","ATTACH.test"]}}"#;

fn clock(t: u64) -> Clocks {
    Clocks {
        boottime_ns: t,
        monotonic_ns: t,
    }
}

struct Fixture(PathBuf);
fn mode(p: &Path, m: u32) {
    fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
}
fn write(p: &Path, m: u32, body: &[u8]) {
    fs::write(p, body).unwrap();
    mode(p, m);
}
fn dir(p: &Path) -> File {
    File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(p)
        .unwrap()
}

impl Fixture {
    fn new() -> Self {
        static ID: AtomicUsize = AtomicUsize::new(0);
        let base = std::env::var_os("TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let root = base.join(format!(
            ".profile-io-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let tree = Self(root);
        for dir in ["run", "policy", "db"] {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(tree.path(dir))
                .unwrap();
        }
        write(&tree.path("db/serviceproviders.xml"), 0o644, MBPI);
        write(&tree.path("db/apns-conf.xml"), 0o644, ANDROID);
        write(&tree.path("policy/index"), 0o600, DATA);
        tree
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn config(&self) -> Config {
        Config {
            run: dir(&self.path("run")),
            catalogues: dir(&self.path("db")),
            policy: dir(&self.path("policy")),
            data: Some(File::open(self.path("policy/index")).unwrap()),
        }
    }
    fn files(&self) -> Files {
        let mut files = Files::open_as(self.config(), sys::Owner::test()).unwrap();
        files.bind(OWNER).unwrap();
        files.select_card(OWNER, KEY).unwrap();
        files
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn reference() -> &'static str {
    static DATA: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    DATA.get_or_init(|| {
        if let Some(path) = std::env::var_os("A22X_PROFILE_IO_REFERENCE") {
            return fs::read_to_string(path).unwrap();
        }
        let output = std::process::Command::new("python3")
            .args(["-ISB", "tests/reference.py"])
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    })
}
