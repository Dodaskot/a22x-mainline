// SPDX-License-Identifier: GPL-2.0-or-later
//! The home network of SIM1, kept for one modem run.
//!
//! The kernel answers one home lookup per card and modem run. An MM which
//! restarts while the modem keeps running cannot ask again, and SIM1 then
//! stayed without its access point, so without data in roaming, until the
//! next start of the modem. The first answer is kept in /run, keyed by the
//! modem run and the card event of SIM1: within one run and card event the
//! home network cannot change, and a reboot starts both anew. The record
//! holds the public network code only, never a subscriber identity.
use std::{
    fs::OpenOptions,
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

const RECORD: &str = "run/a22x-sim1-home.v1";

/// The run and SIM1 card event the record belongs to.
pub(crate) type Mark = (u64, u32);

fn text(mark: Mark, home: &str) -> String {
    format!("v1 {} {} {home}\n", mark.0, mark.1)
}

fn parse(raw: &str, mark: Mark) -> Option<String> {
    let line = raw.strip_suffix('\n')?;
    let mut words = line.split(' ');
    let ok = words.next()? == "v1"
        && words.next()?.parse::<u64>().ok()? == mark.0
        && words.next()?.parse::<u32>().ok()? == mark.1;
    let home = words.next()?;
    (ok && words.next().is_none()
        && matches!(home.len(), 5 | 6)
        && home.bytes().all(|b| b.is_ascii_digit()))
    .then(|| home.to_owned())
}

pub(crate) fn save(root: &Path, uid: u32, mark: Mark, home: &str) -> std::io::Result<()> {
    let path = root.join(RECORD);
    let next = root.join(format!("{RECORD}.new"));
    let _ = std::fs::remove_file(&next);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&next)?;
    if file.metadata()?.uid() != uid {
        let _ = std::fs::remove_file(&next);
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    file.write_all(text(mark, home).as_bytes())?;
    std::fs::rename(&next, path)
}

/// The kept home of exactly this run and card event, if any.
pub(crate) fn load(root: &Path, uid: u32, mark: Mark) -> Option<String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(root.join(RECORD))
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o077 != 0 || meta.len() > 64 {
        return None;
    }
    let mut raw = String::new();
    file.take(65).read_to_string(&mut raw).ok()?;
    parse(&raw, mark)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn root(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("home-keep-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("run")).unwrap();
        dir
    }

    fn uid(dir: &Path) -> u32 {
        dir.metadata().unwrap().uid()
    }

    #[test]
    fn the_home_of_one_run_and_card_event_only() {
        let dir = root("mark");
        let u = uid(&dir);
        let mark = (1_000, 7);
        assert_eq!(load(&dir, u, mark), None);
        save(&dir, u, mark, "00101").unwrap();
        assert_eq!(load(&dir, u, mark).as_deref(), Some("00101"));
        // Another modem run, another card, another owner: nothing.
        assert_eq!(load(&dir, u, (1_001, 7)), None);
        assert_eq!(load(&dir, u, (1_000, 8)), None);
        assert_eq!(load(&dir, u + 1, mark), None);
        // A six-digit code, and the newest record wins.
        save(&dir, u, (2_000, 1), "001001").unwrap();
        assert_eq!(load(&dir, u, (2_000, 1)).as_deref(), Some("001001"));
        assert_eq!(load(&dir, u, mark), None);
        let path = dir.join(RECORD);
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        // Readable by others: not trusted.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(load(&dir, u, (2_000, 1)), None);
        // A link is never followed.
        std::fs::remove_file(&path).unwrap();
        let other = dir.join("other");
        std::fs::write(&other, text((3, 3), "00101")).unwrap();
        std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o600)).unwrap();
        symlink(&other, &path).unwrap();
        assert_eq!(load(&dir, u, (3, 3)), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_whole_canonical_record_counts() {
        let mark = (5, 2);
        assert_eq!(parse("v1 5 2 00101\n", mark).as_deref(), Some("00101"));
        for bad in [
            "v1 5 2 00101",
            "v1 5 2 0010\n",
            "v1 5 2 0010x\n",
            "v1 5 2 0010101\n",
            "v1 5 2 00101 x\n",
            "v2 5 2 00101\n",
            "v1 5 2  00101\n",
            "",
        ] {
            assert_eq!(parse(bad, mark), None, "{bad:?}");
        }
    }
}
