//! Test process used only inside a selected, synthetic private-bus tree.
//! No audio, D-Bus or transport descriptors. The child records its own PID.
use std::fs;
use std::path::Path;
use std::time::Duration;

fn main() {
    let path = std::env::current_exe().unwrap();
    let root = path
        .ancestors()
        .find(|p| p.parent() == Some(Path::new("/tmp")))
        .unwrap();
    assert!(root
        .file_name()
        .unwrap()
        .as_encoded_bytes()
        .starts_with(b"a22x-v5-bus-"));
    assert_eq!(
        fs::read(root.join("audio-test-only")).unwrap(),
        b"A22x isolated synthetic audio\n"
    );
    let args: Vec<_> = std::env::args().skip(1).collect();
    if path == root.join("usr/bin/ip") || path == root.join("usr/sbin/xtables-nft-multi") {
        use std::io::Write;
        let tool = std::env::args().next().unwrap();
        if path == root.join("usr/bin/ip") {
            assert_eq!(tool, "ip");
        } else {
            assert!(matches!(tool.as_str(), "iptables" | "ip6tables"));
        }
        assert!(std::env::vars().next().is_none());
        let mut count = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(root.join("link.count"))
            .unwrap();
        writeln!(count, "{tool}").unwrap();
        if root.join("link.hold").is_file() {
            std::thread::sleep(Duration::from_secs(8));
        }
        if root.join("link.refuse").is_file() {
            std::process::exit(2);
        }
        return;
    }
    let name = if args == ["run", "earpiece"] {
        assert_eq!(
            path,
            root.join("run/a22x-selected/lib/a22x-modem/a22x-voice")
        );
        assert_eq!(std::env::var("A22X_RUNTIME").unwrap(), "/run/a22x-selected");
        "voice"
    } else {
        assert_eq!(path, root.join("usr/bin/systemd-inhibit"));
        assert_eq!(
            args,
            [
                "--what=sleep:idle",
                "--who=A22x",
                "--why=call",
                "--mode=block",
                "sleep",
                "infinity"
            ]
        );
        assert!(std::env::var_os("A22X_RUNTIME").is_none());
        "wake"
    };
    assert_eq!(std::env::var("PATH").unwrap(), "/usr/bin:/bin");
    assert!(std::env::var_os("DBUS_SYSTEM_BUS_ADDRESS").is_none());
    let tmp = root.join(format!("{name}.new"));
    fs::write(&tmp, std::process::id().to_string()).unwrap();
    fs::rename(tmp, root.join(format!("{name}.pid"))).unwrap();
    for _ in 0..800 {
        if root.join(format!("{name}.exit")).exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}
