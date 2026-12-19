// SPDX-License-Identifier: GPL-2.0-or-later
//! Files and D-Bus arguments only. No modem node is opened.
use super::*;
use std::{
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    sync::atomic::{AtomicU32, Ordering},
};

struct Root(PathBuf);
impl Root {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "a22x-controls-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(path.join(NODES)).unwrap();
        fs::create_dir_all(path.join("run")).unwrap();
        fs::create_dir_all(path.join("var/lib/a22x-modem")).unwrap();
        Self(path)
    }
    fn node(&self, name: &str, mode: u32) -> PathBuf {
        let path = self.0.join(NODES).join(name);
        fs::write(&path, b"").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }
    fn uid(&self) -> u32 {
        self.0.metadata().unwrap().uid()
    }
}
impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_code_goes_only_into_the_private_node_itself() {
    let root = Root::new();
    let (dir, uid) = (&root.0, root.uid());
    let path = root.node(VERIFY, 0o200);
    assert_eq!(write_node(dir, uid, VERIFY, b"0000"), Ok(true));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"0000");
    assert_eq!(write_node(dir, uid, VERIFY, b"1111"), Err(Error::Rejected));
    assert_eq!(write_node(dir, uid + 1, VERIFY, b""), Err(Error::Rejected));
    fs::remove_file(&path).unwrap();
    assert!(write_node(dir, uid, VERIFY, b"1111").is_err());
    let other = root.node("other", 0o200);
    symlink(&other, &path).unwrap();
    assert!(write_node(dir, uid, VERIFY, b"1111").is_err());
    assert_eq!(other.metadata().unwrap().len(), 0);
}

#[test]
fn markers_and_the_saved_choice_are_whole() {
    let root = Root::new();
    let marker = root.0.join(RADIO_OFF);
    for present in [true, true, false, false] {
        mark(&marker, present).unwrap();
        assert_eq!(marker.exists(), present);
    }
    mark(&marker, true).unwrap();
    assert_eq!(marker.metadata().unwrap().mode() & 0o7777, 0o600);
    let file = root.0.join(NETWORKS);
    for mask in [14, 30, 2] {
        save_networks(&file, mask).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), format!("{mask}\n"));
    }
    assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn only_whole_decimal_codes_leave_a_message() {
    let call =
        |method: &str| Message::new_method_call("a.b", "/", crate::bus::SIM, method).unwrap();
    assert!(codes(&call("SendPin").append1("1234"), "SendPin").is_some());
    for bad in ["", "123", "123456789", "12 4", "+123"] {
        assert!(codes(&call("SendPin").append1(bad), "SendPin").is_none());
        assert!(codes(&call("EnablePin").append2(bad, true), "EnablePin").is_none());
    }
    assert!(codes(&call("SendPuk").append2("12345678", "0000"), "SendPuk").is_some());
    assert!(codes(&call("SendPuk").append2("1234567", "0000"), "SendPuk").is_none());
    assert!(codes(&call("SendPuk").append2("12345678", "000"), "SendPuk").is_none());
    assert!(codes(&call("EnablePin").append2("1234", false), "EnablePin").is_some());
    assert!(codes(&call("ChangePin").append2("1234", "4321"), "ChangePin").is_none());
    assert!(codes(&call("SendPin").append1(1234u32), "SendPin").is_none());
}
