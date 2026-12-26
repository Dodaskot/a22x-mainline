use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

static NEXT: AtomicU32 = AtomicU32::new(0);

pub struct Temp(pub PathBuf);

impl Temp {
    /// In memory where /tmp is, as /run on the phone. Every step of the audio
    /// syncs its file, and on a busy disk one of these took up to 1.8 s.
    pub fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            ".audio-io-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }

    pub fn program(&self, image: &[u8]) {
        let path = self.0.join("fixture");
        fs::write(&path, image).unwrap();
        fs::set_permissions(path, Permissions::from_mode(0o700)).unwrap();
    }

    pub fn config(&self) -> super::Config {
        let root = File::open(&self.0).unwrap();
        let executable = self.0.join("fixture");
        super::Config {
            uid: root.metadata().unwrap().uid(),
            root,
            voice: File::open(&executable).unwrap(),
            inhibit: File::open(&executable).unwrap(),
            sink: OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.0.join("sink"))
                .unwrap(),
        }
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
