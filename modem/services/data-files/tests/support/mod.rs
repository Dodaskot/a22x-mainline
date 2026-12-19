use std::fs::{self, DirBuilder, File, Permissions};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

pub const STATE:&str="pdn=5 stop=0 finished=0 blocked=0 error=0 registered=12 state=2 t_first=20 t_def=50 t_act=60 t_cfg=70 t_rs=7 t_ra=8 t_up=100\n";
pub const LANE: &str = "lane=0 phase=5 want=0 step=0 fail=0 switches=7\n";
pub const ALIAS: &str = "fixture 2001:db8::1 v4=192.0.2.1 dns4=192.0.2.53\n";

pub struct Fixture(pub PathBuf);

impl Fixture {
    pub fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "data-files-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        let f = Self(path);
        for dir in ["sms", "interface", "markers", "settings"] {
            DirBuilder::new().mode(0o700).create(f.0.join(dir)).unwrap();
        }
        f.write("sms/state", STATE);
        f.write("sms/data_lane", LANE);
        f.write("interface/ifalias", ALIAS);
        f
    }

    pub fn write(&self, name: &str, bytes: impl AsRef<[u8]>) {
        let path = self.0.join(name);
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(path, Permissions::from_mode(0o600)).unwrap();
    }

    pub fn dir(&self, name: &str) -> File {
        File::open(self.0.join(name)).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
