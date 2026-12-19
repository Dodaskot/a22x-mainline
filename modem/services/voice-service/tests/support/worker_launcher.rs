//! Host-side executable for the offline AArch64 owner test only. Compile
//! with rustc and fixed paths to the verified worker and its QEMU sysroot.
use std::os::unix::process::CommandExt;
use std::process::Command;

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    assert_eq!(args.len(), 10);
    assert_eq!(args[0], "--slot");
    assert_eq!(args[2], "--generation");
    assert!(matches!(
        (args[1].as_str(), args[3].as_str()),
        ("1", "2") | ("2", "3")
    ));
    assert_eq!(args[4], "--events-fd");
    assert_eq!(args[6], "--actions-fd");
    assert_eq!(args[8], "--marker-dir");
    let error = Command::new("/usr/bin/qemu-aarch64")
        .args(["-L", env!("TEST_SYSROOT"), env!("TEST_WORKER")])
        .args(&args)
        .exec();
    panic!("{error}");
}
