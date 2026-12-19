use std::fs::{self, DirBuilder, File};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

pub struct Stage {
    pub root: PathBuf,
}

impl Stage {
    pub fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("radio-files-test-{}-{id}", std::process::id()));
        DirBuilder::new().mode(0o700).create(&root).unwrap();
        Self { root }
    }

    pub fn directory(&self) -> File {
        File::open(&self.root).unwrap()
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}
