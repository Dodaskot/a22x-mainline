use super::*;
use std::fs::{self, DirBuilder, OpenOptions, Permissions};
use std::os::unix::fs::{symlink, DirBuilderExt, FileExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

mod delivery;
#[cfg(target_arch = "x86_64")]
mod differential;
mod sources;

const OWNER: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const NEXT: Binding = Binding {
    slot: Slot::One,
    generation: 2,
};
const SECOND: Binding = Binding {
    slot: Slot::Two,
    generation: 1,
};
const NOW: u64 = 10_000_000;

// A fork in a parallel test inherits every journal lock until execve.
// Keep process creation and immediate drop/reopen checks in separate scopes,
// just as the MM owner serializes its operations. Never retry a failed lock.
static PROCESS: Mutex<()> = Mutex::new(());

struct Temp {
    _process: MutexGuard<'static, ()>,
    path: PathBuf,
    silent: File,
}

fn synthetic_elf(path: &Path) -> &'static [u8] {
    static ELF: OnceLock<Vec<u8>> = OnceLock::new();
    ELF.get_or_init(|| {
        let out = path.join("fixture");
        assert!(Command::new("cc")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("TMPDIR", path)
            .args([
                "-std=c11",
                "-Wall",
                "-Wextra",
                "-Werror",
                "-O2",
                "tests/offline/helper.c",
                "-o"
            ])
            .arg(&out)
            .status()
            .unwrap()
            .success());
        let bytes = fs::read(&out).unwrap();
        fs::remove_file(out).unwrap();
        bytes
    })
}

fn mode(path: impl AsRef<Path>, permissions: u32) {
    fs::set_permissions(path, Permissions::from_mode(permissions)).unwrap();
}

impl Temp {
    fn new() -> Self {
        let process = PROCESS.lock().unwrap();
        static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
        let token = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("cb-watcher-{}-{token}", std::process::id()));
        for dir in [&path, &path.join("sources"), &path.join("journal")] {
            DirBuilder::new().mode(0o700).create(dir).unwrap();
        }
        let name = path.join("silent");
        let silent = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&name)
            .unwrap();
        fs::remove_file(name).unwrap();
        let executable = path.join("notify");
        fs::write(&executable, synthetic_elf(&path)).unwrap();
        mode(&executable, 0o700);
        Self {
            path,
            silent,
            _process: process,
        }
    }

    fn config(&self) -> Config {
        Config {
            journal: File::open(self.path.join("journal")).unwrap(),
            sources: File::open(self.path.join("sources")).unwrap(),
            notify: File::open(self.path.join("notify")).unwrap(),
            null: self.silent.try_clone().unwrap(),
        }
    }

    fn bound(&self, owner: Binding) -> Watcher {
        let mut w = Watcher::open(self.config()).unwrap();
        w.bind(owner, 1, 1, NOW).unwrap();
        w
    }

    fn source(&self, name: &str, data: Option<&[u8]>) {
        let path = self.path.join("sources").join(name);
        if path.symlink_metadata().is_ok() {
            fs::remove_file(&path).unwrap();
        }
        if let Some(data) = data {
            fs::write(&path, data).unwrap();
            mode(path, 0o400);
        }
    }

    fn markers(&self) -> Vec<u8> {
        let mut data = vec![0; self.silent.metadata().unwrap().len() as usize];
        self.silent.read_exact_at(&mut data, 0).unwrap();
        data
    }

    fn journal(&self) -> Vec<u8> {
        fs::read(self.path.join("journal/receipts")).unwrap()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.path).unwrap();
    }
}

fn row(seq: u64, serial: u16, text: &str) -> String {
    use std::fmt::Write;
    let mut raw = [0; 90];
    raw[..2].copy_from_slice(&[1, 88]);
    raw[2..4].copy_from_slice(&serial.to_be_bytes());
    raw[4..6].copy_from_slice(&4380u16.to_be_bytes());
    raw[6] = 0x48;
    for (out, ch) in raw[8..]
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(text.encode_utf16())
    {
        *out = ch.to_be_bytes();
    }
    let mut line = format!("{seq} 101 ipc0 040d/3 ");
    for byte in raw {
        write!(&mut line, "{byte:02x}").unwrap();
    }
    line.push('\n');
    line
}

fn legacy(w: &mut Watcher, text: &str) -> Update {
    w.step(OWNER, NOW, Some(text.as_bytes())).unwrap()
}

fn key(w: &mut Watcher, body: &str) -> Key {
    assert!(legacy(w, "").ready.is_empty());
    let out = legacy(w, &row(1, 123, body));
    assert_eq!(out.ready.len(), 1);
    out.ready[0]
}

fn wait_until(mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(8);
    while !done() {
        assert!(
            Instant::now() < end,
            "synthetic child did not reach expected state"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn drain(w: &mut Watcher, now: u64) -> Vec<Completion> {
    let mut done = Vec::new();
    wait_until(|| {
        done.extend(w.poll(now).unwrap());
        w.running.is_empty()
    });
    done
}
