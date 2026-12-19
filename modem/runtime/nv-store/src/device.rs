// SPDX-License-Identifier: GPL-2.0-or-later
//! Find the modem's partitions on the phone this runs on and read them.
//! Partitions are found by name; nothing is ever written to them.
use crate::{tree, Drive, Error, Result, Store};
use std::ffi::CString;
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

/// The block device whose entry in the partition table has this name.
pub fn partition(sys_block: &Path, dev: &Path, name: &str) -> Result<PathBuf> {
    let mut found = None;
    for entry in std::fs::read_dir(sys_block).map_err(|_| Error::Missing)? {
        let entry = entry.map_err(|_| Error::Io)?;
        let mut text = String::new();
        let Ok(file) = File::open(entry.path().join("uevent")) else {
            continue;
        };
        if file.take(4096).read_to_string(&mut text).is_err() {
            continue;
        }
        let field = |key: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
        };
        if field("PARTNAME") != Some(name) {
            continue;
        }
        let node = field("DEVNAME").ok_or(Error::Invalid)?;
        if node.contains('/') || node.contains("..") || found.replace(dev.join(node)).is_some() {
            // Two partitions of one name: no way to know the right one.
            return Err(Error::Invalid);
        }
    }
    found.ok_or(Error::Missing)
}

/// The identity of an ext4 file system: 16 bytes of its superblock, as 32
/// hexadecimal digits. Read from the device, nothing is mounted for it.
pub fn filesystem_id(device: &File) -> Result<String> {
    let mut block = [0; 1024];
    device
        .read_exact_at(&mut block, 1024)
        .map_err(|_| Error::Io)?;
    if block[0x38..0x3a] != [0x53, 0xef] {
        return Err(Error::Invalid);
    }
    Ok(block[0x68..0x78]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn c(path: &Path) -> Result<CString> {
    use std::os::unix::ffi::OsStrExt;
    CString::new(path.as_os_str().as_bytes()).map_err(|_| Error::Invalid)
}

/// Leave the mount table of everybody else alone: what is mounted from here
/// on is seen by this process only and goes away with it.
pub fn private_mounts() -> Result<()> {
    // SAFETY: plain system calls on constant, valid arguments.
    let ok = unsafe {
        libc::unshare(libc::CLONE_NEWNS) == 0
            && libc::mount(
                std::ptr::null(),
                c"/".as_ptr(),
                std::ptr::null(),
                libc::MS_REC | libc::MS_PRIVATE,
                std::ptr::null(),
            ) == 0
    };
    ok.then_some(()).ok_or(Error::Io)
}

/// Mount read-only and without replaying the journal, so that not one block
/// of the partition changes.
fn mount_read_only(device: &Path, at: &Path) -> Result<()> {
    let (device, at) = (c(device)?, c(at)?);
    let flags =
        libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC | libc::MS_NOATIME;
    // SAFETY: all pointers are valid C strings for the duration of the call.
    let rc = unsafe {
        libc::mount(
            device.as_ptr(),
            at.as_ptr(),
            c"ext4".as_ptr(),
            flags,
            c"noload".as_ptr().cast(),
        )
    };
    (rc == 0).then_some(()).ok_or(Error::Io)
}

/// Everything the modem owns on this phone, and the identity of the
/// partition which holds its settings. Call `private_mounts` first.
pub fn read(sys_block: &Path, dev: &Path, scratch: &Path) -> Result<(Store, String)> {
    let mut store = Store::default();
    let mut id = None;
    for drive in Drive::ALL {
        let device = partition(sys_block, dev, drive.partition())?;
        if drive == Drive::Z {
            id = Some(filesystem_id(&File::open(&device).map_err(|_| Error::Io)?)?);
        }
        let at = scratch.join(drive.partition());
        std::fs::create_dir_all(&at).map_err(|_| Error::Io)?;
        mount_read_only(&device, &at)?;
        // A phone which has never run Android's file service has no
        // directory yet. That is an empty drive, not an error.
        match tree::open_dir(&at.join(Drive::SUBDIR)) {
            Ok(dir) => tree::read(&dir, drive, &mut store)?,
            Err(Error::Missing) => {}
            Err(e) => return Err(e),
        }
    }
    Ok((store, id.ok_or(Error::Missing)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partitions_are_found_by_name_whatever_their_number() {
        let root = std::env::temp_dir().join(format!("nv-dev-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (node, name) in [
            ("mmcblk0p5", "nvdata"),
            ("sda17", "protect1"),
            ("sda18", "nvdata2"),
        ] {
            let dir = root.join("block").join(node);
            std::fs::create_dir_all(&dir).unwrap();
            let text = format!("MAJOR=179\nDEVNAME={node}\nPARTNAME={name}\n");
            std::fs::write(dir.join("uevent"), text).unwrap();
        }
        let find = |name| partition(&root.join("block"), Path::new("/dev"), name);
        assert_eq!(find("nvdata"), Ok(PathBuf::from("/dev/mmcblk0p5")));
        assert_eq!(find("protect1"), Ok(PathBuf::from("/dev/sda17")));
        assert_eq!(find("protect2"), Err(Error::Missing));
        let twice = root.join("block/sdb1");
        std::fs::create_dir_all(&twice).unwrap();
        std::fs::write(twice.join("uevent"), "DEVNAME=sdb1\nPARTNAME=nvdata\n").unwrap();
        assert_eq!(find("nvdata"), Err(Error::Invalid));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_identity_comes_from_an_ext4_superblock_only() {
        let path = std::env::temp_dir().join(format!("nv-sb-{}", std::process::id()));
        let mut image = vec![0u8; 4096];
        image[1024 + 0x38..1024 + 0x3a].copy_from_slice(&[0x53, 0xef]);
        for (i, b) in image[1024 + 0x68..1024 + 0x78].iter_mut().enumerate() {
            *b = 0xa0 + i as u8;
        }
        std::fs::write(&path, &image).unwrap();
        assert_eq!(
            filesystem_id(&File::open(&path).unwrap()).unwrap(),
            "a0a1a2a3a4a5a6a7a8a9aaabacadaeaf"
        );
        image[1024 + 0x38] = 0;
        std::fs::write(&path, &image).unwrap();
        assert_eq!(
            filesystem_id(&File::open(&path).unwrap()),
            Err(Error::Invalid)
        );
        std::fs::remove_file(path).unwrap();
    }
}
