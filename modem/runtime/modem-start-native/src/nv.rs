// SPDX-License-Identifier: GPL-2.0-or-later
//! The modem's files come from the partitions of the phone this runs on.
//! One image of them is written to a private directory in /run just before
//! the module is loaded. Nothing is written to the partitions.
use super::{ENTRY, Result, checked};
use a22x_nv_store::{device, image, layer};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::time::{Duration, Instant};

const DIR: &str = "/run/a22x-nv";
const IMAGE: &str = "/run/a22x-nv/store.bin";
const LAYERS: &str = "/var/lib/a22x-modem/nv-layer";
const LIMIT: Duration = Duration::from_secs(10);

/// The child: read, merge the layer of the modem's own changes, write.
pub(super) fn build() -> Result<()> {
    use std::io::Write;
    checked(device::private_mounts())?;
    let scratch = Path::new(DIR).join("mount");
    checked(
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&scratch),
    )?;
    let (mut store, id) = checked(device::read(
        Path::new("/sys/class/block"),
        Path::new("/dev"),
        &scratch,
    ))?;
    let own = store.len();
    let layer = checked(layer::directory(Path::new(LAYERS), &id))?;
    checked(layer::apply(&layer, &mut store))?;
    let data = checked(image::encode(&store))?;
    let temporary = format!("{IMAGE}.new");
    let mut file = checked(
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temporary),
    )?;
    checked(file.write_all(&data))?;
    drop(file);
    checked(std::fs::rename(&temporary, IMAGE))?;
    // Counts only. Names and contents stay out of the journal.
    eprintln!(
        "a22x-modem: {own} modem files from this phone, {} with its changes",
        store.len()
    );
    Ok(())
}

const NOW: &str = "/sys/kernel/debug/a22x_ccci_runtime_probe/nv-image";

/// The modem's files as they are now, compared with the partitions. Only
/// the difference is kept, in the root file system, private to root.
pub(super) fn keep() -> Result<()> {
    let now = checked(image::decode(&checked(std::fs::read(NOW))?))?;
    checked(device::private_mounts())?;
    let scratch = Path::new(DIR).join("mount");
    checked(
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&scratch),
    )?;
    let (base, id) = checked(device::read(
        Path::new("/sys/class/block"),
        Path::new("/dev"),
        &scratch,
    ))?;
    let dir = checked(layer::directory(Path::new(LAYERS), &id))?;
    checked(
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir),
    )?;
    let (written, gone) = checked(layer::save(&dir, &base, &now))?;
    eprintln!("a22x-modem: {written} changed modem files kept, {gone} deleted names");
    Ok(())
}

static CHILD: std::sync::Mutex<Option<(std::process::Child, Instant)>> =
    std::sync::Mutex::new(None);

/// The parent, early: start reading while the modem is being powered.
pub(super) fn begin() {
    let _ = std::fs::remove_file(IMAGE);
    let child = std::process::Command::new("/proc/self/exe")
        .arg0(ENTRY)
        .arg("files")
        .env_clear()
        .env("A22X_RUNTIME", "/run/a22x")
        .current_dir("/")
        .stdin(std::process::Stdio::null())
        .spawn();
    match (child, CHILD.lock()) {
        (Ok(child), Ok(mut slot)) => *slot = Some((child, Instant::now())),
        _ => eprintln!("a22x-modem: the modem files could not be read (start)"),
    }
}

/// The parent, just before the module: the image is whole, or there is none.
pub(super) fn finish() {
    let Some((mut child, started)) = CHILD.lock().ok().and_then(|mut slot| slot.take()) else {
        return;
    };
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return,
            Ok(Some(_)) | Err(_) => break,
            Ok(None) if started.elapsed() >= LIMIT => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    // A half-written image must not be taken for a whole one.
    let _ = std::fs::remove_file(IMAGE);
    eprintln!("a22x-modem: the modem files could not be read");
}

/// Before the modem is stopped, in a process of its own and for a bounded
/// time. A stop never waits for it longer, and never fails because of it.
pub(super) fn keep_before_stop() {
    let child = std::process::Command::new("/proc/self/exe")
        .arg0(ENTRY)
        .arg("keep")
        .env_clear()
        .env("A22X_RUNTIME", "/run/a22x")
        .current_dir("/")
        .stdin(std::process::Stdio::null())
        .spawn();
    let Ok(mut child) = child else { return };
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) if started.elapsed() >= LIMIT => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}
