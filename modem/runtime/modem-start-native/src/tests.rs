// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;

#[test]
fn no_implicit_or_cli_selected_reserve() {
    let root = Some(OsStr::new("/run/a22x"));
    let p = OsStr::new(ENTRY);
    assert_eq!(operation(&[p], root), Ok(Operation::Start));
    assert_eq!(
        operation(&[p, OsStr::new("stop")], root),
        Ok(Operation::Stop)
    );
    assert_eq!(
        operation(&[p, OsStr::new("settle")], root),
        Ok(Operation::Settle)
    );
    for sub in ["--reserve", "runtime.ko", "start", "--root", "stop ", ""] {
        assert!(operation(&[p, OsStr::new(sub)], root).is_err());
    }
    assert!(operation(&[OsStr::new("a22x-modem")], root).is_err());
    assert!(operation(&[p], None).is_err());
    assert!(operation(&[p], Some(OsStr::new("/run/a22x-selected"))).is_err());
}
#[test]
fn only_a_successful_end_is_deliberate() {
    assert!(deliberate(Some(OsStr::new("success"))));
    for other in [
        "",
        "exit-code",
        "timeout",
        "signal",
        "core-dump",
        "watchdog",
        "Success",
    ] {
        assert!(!deliberate(Some(OsStr::new(other))));
    }
    assert!(!deliberate(None));
}
#[test]
fn exact_normal_mode_at_word_two() {
    for len in 0..12 {
        assert!(boot_mode(&[0; 12][..len]).is_err());
    }
    let mut tag = [3; 12];
    tag[8..].fill(0);
    assert_eq!(boot_mode(&tag), Ok(Mode::Normal0));
    for i in 8..12 {
        tag[i] = 8;
        assert_eq!(boot_mode(&tag), Ok(Mode::Other));
        tag[i] = 0;
    }
}
#[test]
fn one_owner_no_partial_inventory() {
    for name in [
        "a22x_ccci",
        "a22x_mt6315_r",
        "a22x_ccb_cold_init",
        "a22x_ccci_runtime_probe",
        // n103 on: the runtime with the owner inside
        "a22x_ccci_modem",
        // n106 on: the one module, the platform driver of mediatek,mddriver
        "a22x_modem",
    ] {
        let row = format!("wifi 1 0 - Live x\n{name} 1 0 - Live x\n");
        assert!(kernel_clean(row.as_bytes()).is_err());
    }
    for bad in [
        b"\n".as_slice(),
        b"a22x_ccci",
        b" wifi 3 0\n",
        b"wifi 1\n\n",
    ] {
        assert!(kernel_clean(bad).is_err());
    }
    kernel_clean(b"wifi 1 0 - Live x\nbtif 1 0 - Live x\n").unwrap();
    // Before the first module of the whole system.
    kernel_clean(b"").unwrap();
}
#[test]
fn only_explicit_notify_addresses() {
    assert!(
        notify_address(OsStr::new("@abstract"))
            .unwrap()
            .as_abstract_name()
            .is_some()
    );
    assert_eq!(
        notify_address(OsStr::new("/run/systemd/notify"))
            .unwrap()
            .as_pathname(),
        Some(Path::new("/run/systemd/notify"))
    );
    for bad in [
        "",
        "@",
        "notify",
        "/tmp/notify",
        "/run/../etc",
        "/runtime/notifier",
    ] {
        assert!(notify_address(OsStr::new(bad)).is_err());
    }
}
