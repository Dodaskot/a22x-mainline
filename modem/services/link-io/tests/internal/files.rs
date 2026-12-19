use super::*;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static ID: AtomicU64 = AtomicU64::new(1);
        let root = std::env::temp_dir().join(format!(
            "link-io-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let fixture = Self(root);
        fixture.write("ifindex", b"17\n");
        fixture.write(
            "ifalias",
            b"fixture 2001:db8::1 v4=192.0.2.1 dns4=192.0.2.53\n",
        );
        fixture.write("mode", b"0\n");
        fixture
    }
    fn write(&self, name: &str, bytes: &[u8]) {
        let path = self.0.join(name);
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    fn open(&self, name: &str) -> File {
        File::open(self.0.join(name)).unwrap()
    }
    fn interface(&self) -> Interface {
        Interface {
            dir: self.open("."),
            mode: self.open("mode"),
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn held_interface_rechecks_ifindex_alias_and_mode() {
    let dir = Fixture::new();
    let iface = dir.interface();
    let first = iface.sample().unwrap();
    assert_eq!(first.index, 17);
    assert!(first.fast_shape && !first.none);
    dir.write("mode", b"1\n");
    let next = iface.sample().unwrap();
    assert!(next.none && first.same_link(next));
    dir.write("ifindex", b"18\n");
    assert!(!first.same_link(iface.sample().unwrap()));
    dir.write("ifindex", b"17\n");
    dir.write("ifalias", b"fixture :: v4=192.0.2.2\n");
    assert!(!first.same_link(iface.sample().unwrap()));
    dir.write("mode", b"1\n0\n");
    assert!(matches!(iface.sample(), Err(Error::Protocol)));
    dir.write("mode", b"1");
    assert!(matches!(iface.sample(), Err(Error::Protocol)));
}

#[test]
fn rejected_descriptor_inputs_never_spawn() {
    let dir = Fixture::new();
    let iface = dir.interface();
    for invalid in ["0\n", "017\n", "+5\n", "2147483648\n", "2\n5\n", "42", ""] {
        dir.write("ifindex", invalid.as_bytes());
        assert!(matches!(iface.sample(), Err(Error::Protocol)));
    }
    dir.write("ifindex", b"2\n");
    fs::remove_file(dir.0.join("ifalias")).unwrap();
    symlink("mode", dir.0.join("ifalias")).unwrap();
    assert!(matches!(iface.sample(), Err(Error::Stale)));
    dir.write("test", b"not an executable");
    assert!(Program::open(dir.open("test"), "ip").is_err());
    fs::set_permissions(dir.0.join("test"), fs::Permissions::from_mode(0o700)).unwrap();
    assert!(Program::open(dir.open("test"), "ip").is_err());
    let config = Config {
        iface: dir.open("."),
        addr_gen_mode: dir.open("mode"),
        iptables: dir.open("test"),
        ip6tables: dir.open("test"),
        null: fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.0.join("mode"))
            .unwrap(),
    };
    assert!(matches!(Files::open(config), Err(Error::InvalidArgs)));
}

/// Only this inert host fixture is ever executed. It checks argv and exits.
/// It has no networking, filesystem mutation or process-launching logic.
#[test]
#[cfg(target_arch = "x86_64")]
fn fixed_argv_reaches_only_the_pinned_synthetic_executable() {
    use crate::{Binding, Link, Operation, Outcome, Setup, Slot};
    let dir = Fixture::new();
    dir.write("mode", b"1\n");
    dir.write("silent", b"");
    dir.write(
        "fixture.rs",
        br#"
fn main() {
    assert!(std::env::vars_os().next().is_none());
    let args: Vec<_> = std::env::args().collect();
    let words: Vec<_> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["ip6tables","-C","INPUT","-i","a22x0","-j","A22XIN"]
        | ["iptables","-C","INPUT","-i","a22x0","-j","A22XIN4"]
        | ["iptables","-C","FORWARD","-i","a22x0","-j","A22XFWD4"]
        => {},
        _ => std::process::exit(2)
    }
}
"#,
    );
    let status = Process::new("rustc")
        .current_dir(&dir.0)
        .args(["--edition=2021", "fixture.rs", "-o", "fixture"])
        .status()
        .unwrap();
    assert!(status.success());
    fs::set_permissions(dir.0.join("fixture"), fs::Permissions::from_mode(0o700)).unwrap();
    let silent = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.0.join("silent"))
        .unwrap();
    // A regular private test sink avoids touching a system device. Only the
    // test module can construct this adapter without the production null FD.
    let port = Files {
        iface: dir.interface(),
        v4: Program::open(dir.open("fixture"), "iptables").unwrap(),
        v6: Program::open(dir.open("fixture"), "ip6tables").unwrap(),
        null: silent,
        child: None,
        done: None,
        stopped: false,
    };
    let session = port.sample().unwrap().session;
    let mut link = Link {
        port,
        state: Default::default(),
    };
    let binding = Binding {
        slot: Slot::Two,
        generation: 1,
    };
    let op = Operation { binding, serial: 9 };
    link.bind(binding).unwrap();
    let effect = Setup {
        op,
        session,
        family: session.family().unwrap(),
    };
    assert_eq!(link.apply(binding, 17, 0, effect), Ok(None));
    let mut now = 0;
    for _ in 0..1000 {
        assert_eq!(link.pending(), Some(op));
        now = link.deadline_ns().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1));
        if let Some(done) = link.poll(now).unwrap() {
            assert_eq!(done.outcome, Outcome::Confirmed);
            assert_eq!(done.op, op);
            assert_eq!(done.io_serial, 17);
            break;
        }
    }
    assert!(link.pending().is_none() && link.uncertain().is_none());
    assert_eq!(link.deadline_ns(), None);
    assert_eq!(link.poll(now), Ok(None));
    assert_eq!(fs::metadata(dir.0.join("silent")).unwrap().len(), 0);
    // After metadata changes neither the old role nor a fixed argv can
    // authorize launching the unverified replacement.
    fs::set_permissions(dir.0.join("fixture"), fs::Permissions::from_mode(0o600)).unwrap();
    let next = Setup {
        op: Operation {
            binding,
            serial: 10,
        },
        ..effect
    };
    assert_eq!(
        link.apply(binding, 18, now, next).unwrap().unwrap().outcome,
        Outcome::Rejected
    );
    assert!(link.pending().is_none());
}

#[test]
fn addr_gen_mode_is_written_through_its_own_descriptor() {
    let dir = Fixture::new();
    dir.write("mode", b"0\n");
    let iface = dir.interface();
    iface.set_mode(b"1\n").unwrap();
    assert_eq!(fs::read(dir.0.join("mode")).unwrap(), b"1\n");
    // Replaced under the same name: the held descriptor no longer names it.
    fs::remove_file(dir.0.join("mode")).unwrap();
    dir.write("mode", b"0\n");
    assert!(iface.set_mode(b"1\n").is_err());
    assert_eq!(fs::read(dir.0.join("mode")).unwrap(), b"0\n");
}
