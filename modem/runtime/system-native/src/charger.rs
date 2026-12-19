// SPDX-License-Identifier: GPL-2.0-or-later
//! Power-off charging. With "on" in the file, /init of BOOT shows the
//! charging screen when the bootloader starts the phone in its charging mode
//! (switched off, cable attached). A restart sometimes lands in that mode by
//! mistake, so "off" is written for restarts only: the system then starts.
//! The bootloader prepares no modem in that mode. Such a start therefore
//! restarts the phone once more, and the second one is taken as it is.
use crate::{Result, files::Files};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;

const FILE: &str = "/etc/a22x/charger-mode";
const NEW: &str = "/etc/a22x/charger-mode.new";
const AGAIN: &str = "/etc/a22x/charger-mode.again";
const BOOT: &str = "/proc/device-tree/chosen/atag,boot";

/// The bootloader's word for a phone that was switched off with a cable.
fn charging(files: &Files) -> bool {
    fs::read(files.path(BOOT)).is_ok_and(|tag| tag.get(8..12) == Some(&[8, 0, 0, 0]))
}

/// True when this start has to be repeated. The note is on the disk before
/// the restart, so there is never more than one in a row.
fn repeat(files: &Files) -> bool {
    let noted = files.exists(AGAIN);
    if charging(files) && files.text(FILE) == "off" && !noted {
        return fs::File::create(files.path(AGAIN))
            .and_then(|note| note.sync_all())
            .and_then(|()| fs::File::open(files.path("/etc/a22x"))?.sync_all())
            .is_ok();
    }
    if noted {
        let _ = fs::remove_file(files.path(AGAIN));
    }
    false
}

pub fn run(
    files: &Files,
    job: &str,
    queued: impl Fn(&[&str]) -> bool,
    restart: impl Fn() -> Result<()>,
) -> Result<()> {
    if job == "start" && repeat(files) {
        eprintln!("a22x-system: a restart came up in the charging mode, restarting once more");
        return restart();
    }
    let mode = match job {
        "start" => "on",
        "stop" if queued(&["reboot.target"]) => "off",
        "stop" => "on",
        _ => return Err(crate::USAGE.into()),
    };
    if files.text(FILE) == mode {
        return Ok(());
    }
    write(files, mode).map_err(|e| format!("charger mode not saved: {e}"))
}

/// The phone may lose power right after a shutdown: the old or the new file,
/// never a part of one.
fn write(files: &Files, mode: &str) -> std::io::Result<()> {
    let (path, new) = (files.path(FILE), files.path(NEW));
    let dir = path.parent().ok_or(std::io::ErrorKind::NotFound)?;
    fs::create_dir_all(dir)?;
    let mut file = fs::File::create(&new)?;
    writeln!(file, "{mode}")?;
    file.set_permissions(fs::Permissions::from_mode(0o644))?;
    file.sync_all()?;
    fs::rename(&new, &path)?;
    fs::File::open(dir)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::testing::Tree;

    #[test]
    fn off_only_for_a_restart() {
        let tree = Tree::new();
        let files = tree.files();
        let value = || fs::read_to_string(files.path(FILE)).unwrap();
        let run = |files: &Files, job: &str, queued: &dyn Fn(&[&str]) -> bool| {
            run(files, job, queued, || panic!("no restart"))
        };
        run(&files, "start", &|_| panic!("no query at the start")).unwrap();
        assert_eq!(value(), "on\n");
        let mode = fs::metadata(files.path(FILE)).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o644);
        run(&files, "stop", &|t| t == ["reboot.target"]).unwrap();
        assert_eq!(value(), "off\n");
        run(&files, "stop", &|_| false).unwrap();
        assert_eq!(value(), "on\n");
        assert!(!files.exists(NEW));
        assert!(run(&files, "restart", &|_| false).is_err());
    }

    #[test]
    fn a_restart_into_the_charging_mode_is_repeated_once() {
        let tag = |mode: u8| [3, 0, 0, 0, 2, 8, 0, 0x41, mode, 0, 0, 0, 1, 0, 0, 0];
        let restarts = std::cell::Cell::new(0);
        let start = |files: &Files| {
            run(
                files,
                "start",
                |_| false,
                || {
                    restarts.set(restarts.get() + 1);
                    Ok(())
                },
            )
            .unwrap();
            restarts.get()
        };
        let tree = Tree::new();
        let files = tree.files();
        tree.add(BOOT, tag(8));
        tree.add(FILE, "off\n");
        assert_eq!(start(&files), 1);
        // The same again: the system stays, and the note is gone.
        assert_eq!(start(&files), 1);
        assert_eq!(files.text(FILE), "on");
        assert!(!files.exists(AGAIN));
        // Started by hand from the charging screen, or an ordinary restart.
        assert_eq!(start(&files), 1);
        for (mode, file) in [(0, "off\n"), (0, "on\n"), (1, "off\n"), (8, "on\n")] {
            let tree = Tree::new();
            tree.add(BOOT, tag(mode));
            tree.add(FILE, file);
            assert_eq!(start(&tree.files()), 1, "{mode} {file}");
        }
    }

    #[test]
    fn an_unchanged_mode_is_not_written_again() {
        use std::os::unix::fs::MetadataExt;
        let tree = Tree::new();
        tree.add(FILE, "on\n");
        let files = tree.files();
        let inode = || fs::metadata(files.path(FILE)).unwrap().ino();
        let before = inode();
        run(&files, "start", |_| false, || panic!("no restart")).unwrap();
        assert_eq!(inode(), before);
    }
}
