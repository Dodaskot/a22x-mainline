// SPDX-License-Identifier: GPL-2.0-or-later
//! Absolute paths below one root, so that tests can use a directory instead
//! of the running system.
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

pub struct Files(PathBuf);

impl Files {
    pub fn system() -> Self {
        Self("/".into())
    }

    #[cfg(test)]
    pub fn at(root: &std::path::Path) -> Self {
        Self(root.into())
    }

    pub fn path(&self, path: &str) -> PathBuf {
        self.0.join(path.trim_start_matches('/'))
    }

    /// The contents without surrounding white space. A file that cannot be
    /// read is the same as an empty one, as in the shell.
    pub fn text(&self, path: &str) -> String {
        fs::read(self.path(path))
            .map(|b| String::from_utf8_lossy(&b).trim().to_owned())
            .unwrap_or_default()
    }

    /// One write to an existing file; attributes take a value in one piece.
    pub fn put(&self, path: &str, value: &str) -> io::Result<()> {
        fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(self.path(path))?
            .write_all(format!("{value}\n").as_bytes())
    }

    pub fn exists(&self, path: &str) -> bool {
        self.path(path).exists()
    }

    /// Absolute names of the entries of a directory, in order.
    pub fn list(&self, dir: &str) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(self.path(dir))
            .into_iter()
            .flatten()
            .filter_map(|e| Some(format!("{dir}/{}", e.ok()?.file_name().to_str()?)))
            .collect();
        names.sort_unstable();
        names
    }
}

#[cfg(test)]
pub mod testing {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A private directory, removed at the end of the test.
    pub struct Tree(PathBuf);

    impl Tree {
        pub fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "a22x-system-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
        pub fn files(&self) -> Files {
            Files::at(&self.0)
        }
        pub fn add(&self, path: &str, data: impl AsRef<[u8]>) {
            let path = self.files().path(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
