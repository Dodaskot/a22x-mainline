// SPDX-License-Identifier: GPL-2.0-or-later
//! One modem state for every system on the phone (W09).
//!
//! The Recovery keeps several systems on userdata and moves only their root
//! entries when it switches; its own `/.a22x-systems` stays where it is. The
//! modem's state lives below it in `shared/modem`, root only:
//!
//! - `var` is bound over `/var/lib/a22x-modem` before any modem service
//!   starts: the NV change layer (keyed by the nvdata partition), the
//!   network-mode choice, the start counter;
//! - `choices` keeps the user's SIM and VoLTE choices; `/etc/a22x` of the
//!   running system gets them at start and gives them back when they change.
//!
//! The first start copies (never moves) what the system already had. A
//! system without the Recovery's directory keeps everything where it was.
use crate::files::Files;
use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::Path;

pub(crate) const MANAGER: &str = "/.a22x-systems";
const SHARED: &str = "/.a22x-systems/shared";
const MODEM: &str = "/.a22x-systems/shared/modem";
const VAR: &str = "/.a22x-systems/shared/modem/var";
const CHOICES: &str = "/.a22x-systems/shared/modem/choices";
const LOCAL_VAR: &str = "/var/lib/a22x-modem";
const LOCAL_CHOICES: &str = "/etc/a22x";
/// What the current stack keeps in /var/lib/a22x-modem. Older experiments'
/// leftovers there stay with their system.
const STATE: [&str; 6] = [
    "nv-layer",
    "network-mode",
    "attempts",
    "charging-mode-starts",
    "sim2-access.v1",
    "approval",
];
/// The user's own modem choices in /etc/a22x.
const NAMES: [&str; 5] = ["voice-sim", "volte", "data-sim", "sms-sim", "apn"];

/// The owner of the tree's root: root on the phone, the user in tests.
fn owner(files: &Files) -> io::Result<u32> {
    Ok(fs::metadata(files.path("/"))?.uid())
}

fn root_dir(files: &Files, path: &str) -> io::Result<bool> {
    match fs::symlink_metadata(files.path(path)) {
        Ok(m) => Ok(m.is_dir() && m.uid() == owner(files)? && m.mode() & 0o022 == 0),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn private_dir(files: &Files, path: &str) -> io::Result<()> {
    let p = files.path(path);
    match fs::symlink_metadata(&p) {
        Ok(m) if m.is_dir() && !m.file_type().is_symlink() => {
            if m.uid() != owner(files)? || m.mode() & 0o077 != 0 {
                return Err(io::Error::other(format!("{path} is not private to root")));
            }
            Ok(())
        }
        Ok(_) => Err(io::Error::other(format!("{path} is not a directory"))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::DirBuilder::new().mode(0o700).create(&p)?;
            fs::set_permissions(&p, fs::Permissions::from_mode(0o700))
        }
        Err(e) => Err(e),
    }
}

fn empty(path: &Path) -> io::Result<bool> {
    Ok(fs::read_dir(path)?.next().is_none())
}

/// A copy with the same modes and owners; links stay links, nothing else
/// than files, directories and links is copied.
fn copy(from: &Path, to: &Path) -> io::Result<()> {
    let m = fs::symlink_metadata(from)?;
    let kind = m.file_type();
    if kind.is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(from)?, to)?;
    } else if kind.is_dir() {
        fs::DirBuilder::new().mode(0o700).create(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy(&entry.path(), &to.join(entry.file_name()))?;
        }
        fs::set_permissions(to, fs::Permissions::from_mode(m.mode() & 0o7777))?;
    } else if kind.is_file() {
        fs::copy(from, to)?;
        fs::set_permissions(to, fs::Permissions::from_mode(m.mode() & 0o7777))?;
        fs::File::open(to)?.sync_all()?;
    } else {
        return Ok(());
    }
    std::os::unix::fs::lchown(to, Some(m.uid()), Some(m.gid()))
}

/// Replace `to` with the bytes of `from` in one rename, keeping the mode.
fn put(from: &Path, to: &Path) -> io::Result<()> {
    let data = fs::read(from)?;
    if fs::read(to).ok().as_deref() == Some(data.as_slice()) {
        return Ok(());
    }
    let mode = fs::metadata(from)?.mode() & 0o7777;
    let dir = to.parent().ok_or_else(|| io::Error::other("no parent"))?;
    let new = dir.join(format!(
        ".{}.shared",
        to.file_name().and_then(|n| n.to_str()).unwrap_or("choice")
    ));
    fs::write(&new, &data)?;
    fs::set_permissions(&new, fs::Permissions::from_mode(mode))?;
    fs::File::open(&new)?.sync_all()?;
    fs::rename(&new, to)?;
    fs::File::open(dir)?.sync_all()
}

fn same_place(a: &Path, b: &Path) -> bool {
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    }
}

/// Before the modem services: the shared place, the first copy, the choices
/// into /etc/a22x, and the shared state bound over /var/lib/a22x-modem.
pub fn prepare(files: &Files, bind: impl Fn(&Path, &Path) -> io::Result<()>) -> io::Result<()> {
    if !root_dir(files, MANAGER)? {
        println!("a22x-system: no Recovery systems here, the modem state stays with this system");
        return Ok(());
    }
    for dir in [SHARED, MODEM, VAR, CHOICES] {
        private_dir(files, dir)?;
    }
    let (var, local_var) = (files.path(VAR), files.path(LOCAL_VAR));
    if !same_place(&var, &local_var) {
        if empty(&var)? && local_var.is_dir() {
            let mut copied = 0;
            for name in STATE {
                let from = local_var.join(name);
                if fs::symlink_metadata(&from).is_ok() {
                    copy(&from, &var.join(name))?;
                    copied += 1;
                }
            }
            println!("a22x-system: modem state of this system copied to the shared place ({copied} entries)");
        }
        fs::DirBuilder::new().recursive(true).mode(0o755).create(&local_var)?;
        bind(&var, &local_var)?;
        println!("a22x-system: shared modem state in use");
    }
    let (choices, local) = (files.path(CHOICES), files.path(LOCAL_CHOICES));
    if local.is_dir() {
        let first = empty(&choices)?;
        for name in NAMES {
            let (shared, own) = (choices.join(name), local.join(name));
            if shared.is_file() && !first {
                put(&shared, &own)?;
            } else if own.is_file() {
                put(&own, &shared)?;
            }
        }
    }
    Ok(())
}

/// When /etc/a22x changed: the user's choices go to the shared place.
pub fn save(files: &Files) -> io::Result<()> {
    if !root_dir(files, MODEM)? {
        return Ok(());
    }
    let (choices, local) = (files.path(CHOICES), files.path(LOCAL_CHOICES));
    for name in NAMES {
        let own = local.join(name);
        if own.is_file() {
            put(&own, &choices.join(name))?;
        }
    }
    Ok(())
}

/// mount --bind, with nothing else than the two fixed paths.
pub fn bind(from: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let source = CString::new(from.as_os_str().as_bytes())?;
    let target = CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both are valid C strings for the call; no data argument.
    let rc = unsafe {
        libc::mount(
            source.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            libc::MS_BIND,
            std::ptr::null(),
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::testing::Tree;
    use std::cell::RefCell;

    fn write(root: &Path, path: &str, data: &[u8], mode: u32) {
        let p = root.join(path.trim_start_matches('/'));
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, data).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn setup(tree: &Tree) {
        let r = &tree.files().path("/");
        fs::DirBuilder::new().mode(0o700).create(r.join(".a22x-systems")).unwrap();
        write(r, "/var/lib/a22x-modem/network-mode", b"30\n", 0o644);
        write(r, "/var/lib/a22x-modem/nv-layer/x/file", b"nv", 0o600);
        write(r, "/var/lib/a22x-modem/old-experiment", b"keep here", 0o600);
        write(r, "/etc/a22x/voice-sim", b"2\n", 0o644);
        write(r, "/etc/a22x/volte", b"on\n", 0o644);
    }

    #[test]
    fn first_start_copies_the_state_and_binds_it() {
        let tree = Tree::new();
        setup(&tree);
        let files = tree.files();
        let bound = RefCell::new(vec![]);
        prepare(&files, |a, b| {
            bound.borrow_mut().push((a.to_owned(), b.to_owned()));
            Ok(())
        })
        .unwrap();
        let r = &tree.files().path("/");
        let var = r.join(".a22x-systems/shared/modem/var");
        assert_eq!(fs::read(var.join("network-mode")).unwrap(), b"30\n");
        assert_eq!(fs::read(var.join("nv-layer/x/file")).unwrap(), b"nv");
        assert!(!var.join("old-experiment").exists());
        // Copied, not moved.
        assert!(r.join("var/lib/a22x-modem/network-mode").exists());
        assert_eq!(bound.borrow().len(), 1);
        assert_eq!(
            fs::read(r.join(".a22x-systems/shared/modem/choices/voice-sim")).unwrap(),
            b"2\n"
        );
        for d in ["shared", "shared/modem", "shared/modem/var"] {
            let m = fs::metadata(r.join(".a22x-systems").join(d)).unwrap();
            assert_eq!(m.mode() & 0o777, 0o700);
        }
    }

    #[test]
    fn a_second_system_gets_the_shared_choices_and_gives_back_changes() {
        let tree = Tree::new();
        setup(&tree);
        let files = tree.files();
        prepare(&files, |_, _| Ok(())).unwrap();
        let r = &tree.files().path("/");
        // Another system: other local choices, no var state of its own.
        write(r, "/etc/a22x/voice-sim", b"1\n", 0o644);
        fs::remove_file(r.join("etc/a22x/volte")).unwrap();
        prepare(&files, |_, _| Ok(())).unwrap();
        assert_eq!(fs::read(r.join("etc/a22x/voice-sim")).unwrap(), b"2\n");
        assert_eq!(fs::read(r.join("etc/a22x/volte")).unwrap(), b"on\n");
        // The user changes a choice on this system.
        write(r, "/etc/a22x/data-sim", b"1\n", 0o644);
        save(&files).unwrap();
        assert_eq!(
            fs::read(r.join(".a22x-systems/shared/modem/choices/data-sim")).unwrap(),
            b"1\n"
        );
    }

    #[test]
    fn without_the_recovery_nothing_moves() {
        let tree = Tree::new();
        write(&tree.files().path("/"), "/var/lib/a22x-modem/network-mode", b"30\n", 0o644);
        let files = tree.files();
        prepare(&files, |_, _| panic!("no bind without the Recovery")).unwrap();
        save(&files).unwrap();
        assert!(!tree.files().path("/").join(".a22x-systems").exists());
    }

    #[test]
    fn a_shared_place_open_to_others_is_refused() {
        let tree = Tree::new();
        setup(&tree);
        let r = &tree.files().path("/");
        fs::DirBuilder::new().mode(0o755).create(r.join(".a22x-systems/shared")).unwrap();
        fs::set_permissions(r.join(".a22x-systems/shared"), fs::Permissions::from_mode(0o755))
            .unwrap();
        assert!(prepare(&tree.files(), |_, _| Ok(())).is_err());
    }
}
