use a22x_ims_runtime::*;
use std::fs::{DirBuilder, File};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};
pub struct Fixture(PathBuf);
impl Fixture {
    pub fn new() -> Self {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
            ".private-{}-{}",
            std::process::id(),
            clock().unwrap().boot_ns
        ));
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
    pub fn config(&self) -> Config {
        let hex = std::env::var("A22X_TEST_DIGEST").unwrap();
        assert_eq!(hex.len(), 64);
        Config {
            worker: File::open(std::env::var_os("A22X_TEST_WORKER").unwrap()).unwrap(),
            digest: std::array::from_fn(|i| {
                u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()
            }),
            marker_dir: File::open(&self.0).unwrap(),
            wake: false,
        }
    }
    pub fn attach(&self, r: &mut Runtime, owner: Binding) {
        let serial = r.last_serial() + 1;
        r.attach(owner, serial, self.config(), |a| {
            assert_eq!(
                a,
                Attempt {
                    binding: owner,
                    serial,
                    kind: Kind::Attach
                }
            );
            Ok(())
        })
        .unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}
pub fn pair(generation: u64) -> [Binding; 2] {
    Slot::ALL.map(|slot| Binding { slot, generation })
}
pub fn wait(r: &mut Runtime, done: impl Fn(&Runtime) -> bool) -> Vec<Notice> {
    let mut out = Vec::new();
    let end = Instant::now() + Duration::from_secs(10);
    for _ in 0..256 {
        if done(r) {
            return out;
        }
        assert!(Instant::now() < end);
        out.extend(
            r.poll_once(&mut [], Some(Duration::from_millis(100)), &mut ())
                .unwrap(),
        );
    }
    panic!("worker did not make bounded progress")
}
pub fn demand() -> Demand {
    Demand {
        selected: true,
        switch_on: true,
        sim_ready: true,
        sim2_ready: true,
        ..Demand::default()
    }
}
