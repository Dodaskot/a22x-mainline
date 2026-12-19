use a22x_cb_service::*;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::Write;
use std::os::unix::fs::{symlink, DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

#[path = "contract/flows.rs"]
mod flows;
#[cfg(feature = "history-append")]
#[path = "contract/history.rs"]
mod history;
#[path = "contract/policy.rs"]
mod policy;
#[path = "contract/storage.rs"]
mod storage;

const FIRST: Binding = Binding {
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
const RUN: u64 = 7_000_000;
const NOW: u64 = 8_000_000;
const CARD: u64 = 3;
const DAY: u64 = 86_400_000_000_000;

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT_DIR: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        // Only repeated offline runs opt in. Keep final checks on Cargo's
        // normal storage even when the caller sets TMPDIR for other jobs.
        let base = match std::env::var_os("A22X_CB_TEST_TMPDIR") {
            Some(path) => {
                let base = PathBuf::from(path);
                assert!(base.is_absolute(), "A22X_CB_TEST_TMPDIR must be absolute");
                base
            }
            None => PathBuf::from(env!("CARGO_TARGET_TMPDIR")),
        };
        let root = base.join(format!("cb-{}-{id}", std::process::id()));
        DirBuilder::new().mode(0o700).create(&root).unwrap();
        Self(root)
    }
    fn root(&self) -> File {
        File::open(&self.0).unwrap()
    }
    fn open(&self) -> Service {
        Service::open(self.root()).unwrap()
    }
    fn bound(&self, owner: Binding, now: u64) -> Service {
        let mut service = self.open();
        service.bind(owner, RUN, CARD, now).unwrap();
        service
    }
    fn file(&self, name: &str, bytes: &[u8]) -> File {
        let mut file = OpenOptions::new()
            .write(true)
            .mode(0o600)
            .create_new(true)
            .open(self.0.join(name))
            .unwrap();
        file.write_all(bytes).unwrap();
        file
    }
    fn journal(&self) -> Vec<u8> {
        fs::read(self.0.join("receipts")).unwrap()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn row(seq: u64, id: u16, channel: u16, pp: u8, text: &str) -> String {
    use std::fmt::Write;
    let mut raw = [0; 90];
    raw[..2].copy_from_slice(&[1, 88]);
    raw[2..4].copy_from_slice(&id.to_be_bytes());
    raw[4..6].copy_from_slice(&channel.to_be_bytes());
    raw[6] = 0x48;
    raw[7] = pp;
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

fn legacy(s: &mut Service, owner: Binding, now: u64, text: &str) -> Update {
    s.process(owner, now, Event::Legacy(text)).unwrap()
}

fn dedicated(s: &mut Service, owner: Binding, now: u64, head: u64, rows: Option<&str>) -> Update {
    s.process(
        owner,
        now,
        Event::Dedicated {
            head: &format!("v1 {head} 0\n"),
            rows,
            seen_ms: 105,
        },
    )
    .unwrap()
}

fn alert(s: &mut Service) -> Alert {
    assert!(legacy(s, FIRST, NOW, "").alerts.is_empty());
    legacy(s, FIRST, NOW, &row(1, 0xdead, 4380, 0, "synthetic"))
        .alerts
        .pop()
        .unwrap()
}
