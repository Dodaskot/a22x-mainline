// SPDX-License-Identifier: GPL-2.0-or-later
//! Manager replies are injected. No command, system bus or sysfs; type-wide
//! drop-ins are read only under a synthetic root.
#![forbid(unsafe_code)]
use a22x_layout_native::*;
use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStringExt;

// Independent fixture from the conditional set, not the entire checked set.
const UNITS: [(&str, bool); 10] = [
    ("a22x-conn.service", true),
    ("a22x-sram.service", false),
    ("a22x-usbnet.service", false),
    ("a22x-wmt-launcher.service", false),
    ("a22x-charger-mode.service", false),
    ("a22x-deep-sleep.service", false),
    ("t2-powerd.service", false),
    ("a22x-modem.service", true),
    ("a22x-modemd.service", false),
    ("a22x-ofono.service", false),
];
const OTHER: [&str; 10] = [
    "a22x-sim.service",
    "a22x-sms-store.service",
    "a22x-ims-net.service",
    "a22x-sim2-kick.service",
    "a22x-sim2-kick.timer",
    "a22x-select.service",
    "a22x-provision.service",
    "a22x-uapi.service",
    "a22x-binding.service",
    "a22x-ofono-native.service",
];

fn rows(name: &str, selection: bool) -> [String; 3] {
    let base = format!("/run/systemd/system/{name}");
    let mut list = format!("DropInPaths={base}.d/00-a22x-boot-layout.conf");
    if selection {
        list.push_str(&format!(" {base}.d/90-e4bt-selection.conf"));
    }
    [
        "LoadState=loaded".into(),
        format!("FragmentPath={base}"),
        list,
    ]
}

fn verify(name: &str, success: bool, stdout: Vec<u8>) -> Result<(), LayoutError> {
    let mut issued = 0;
    let result = exec_condition([OsString::from(name)], |show| {
        issued += 1;
        assert_eq!(show.program, "/usr/bin/systemctl");
        assert_eq!(
            show.args,
            [
                "show",
                "--no-pager",
                "-pLoadState",
                "-pFragmentPath",
                "-pDropInPaths",
                name
            ]
        );
        Ok(Reply { success, stdout })
    });
    assert_eq!(issued, 1);
    result
}

#[test]
fn one_read_only_query_accepts_each_unique_property_in_any_order() {
    let mut count = 0;
    for (name, selection) in UNITS {
        let v = rows(name, selection);
        assert_eq!(
            expected_dropins(name),
            v[2].strip_prefix("DropInPaths=").unwrap()
        );
        for [a, b, c] in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            for suffix in ["", "\n", "\n\n\n"] {
                let output = format!("{}\n{}\n{}{suffix}", v[a], v[b], v[c]);
                assert!(output.len() < 512);
                assert_eq!(verify(name, true, output.into_bytes()), Ok(()));
                count += 1;
            }
        }
    }
    assert_eq!(count, 180);
    println!("CONDITION\tpermutations\t{count}");
}

#[test]
fn no_manager_read_for_wrong_arity_other_units_or_non_utf8() {
    fn forbidden(_: Show<'_>) -> io::Result<Reply> {
        panic!("unauthorized manager query")
    }
    assert_eq!(exec_condition([], forbidden), Err(LayoutError::Arguments));
    assert_eq!(
        exec_condition([UNITS[0].0.into(), UNITS[1].0.into()], forbidden),
        Err(LayoutError::Arguments)
    );
    assert_eq!(
        exec_condition([OsString::from_vec(vec![0xff])], forbidden),
        Err(LayoutError::Arguments)
    );
    let mut count = 3;
    for name in OTHER.into_iter().chain([
        "",
        "--all",
        "*",
        "/run/systemd/system/a22x-conn.service",
        "a22x-sram.service\n",
        "a22x-conn.service ",
        "a22x-conn.service\0",
        "ModemManager.service",
    ]) {
        assert_eq!(expected_dropins(name), "");
        assert_eq!(
            exec_condition([name.into()], forbidden),
            Err(LayoutError::UnknownUnit)
        );
        count += 1;
    }
    println!("CONDITION\tinvalid-argv\t{count}");
}

#[test]
fn an_override_missing_property_or_failed_query_refuses_the_unit() {
    let mut count = 0;
    for (name, selection) in UNITS {
        let v = rows(name, selection);
        let all = v.join("\n");
        let mut bad = vec![
            Vec::new(),
            vec![0xff],
            vec![0; MAX_SHOW + 1],
            all.replace("LoadState=loaded", "LoadState=masked")
                .into_bytes(),
            all.replace("LoadState=loaded", "LoadState=not-found")
                .into_bytes(),
            all.replace("LoadState=loaded", "LoadState=bad-setting")
                .into_bytes(),
            all.replacen("/run/systemd/", "/etc/systemd/", 1)
                .into_bytes(),
            all.replace("FragmentPath=/run", "FragmentPath=/run/..")
                .into_bytes(),
            all.replace("00-a22x-boot-layout.conf", "99-foreign.conf")
                .into_bytes(),
            format!("{}\n{}\nDropInPaths=", v[0], v[1]).into_bytes(),
            format!("{all} /etc/override.conf").into_bytes(),
            format!("{all}\nOther=1").into_bytes(),
            format!("\n{all}").into_bytes(),
            format!("{all}\0").into_bytes(),
            format!("{all} ").into_bytes(),
            all.replace('\n', "\r\n").into_bytes(),
            all.replace('\n', "\n\n").into_bytes(),
            format!("{all}{}", "\n".repeat(MAX_SHOW)).into_bytes(),
        ];
        for i in 0..3 {
            let mut short = v.to_vec();
            short.remove(i);
            bad.push(short.join("\n").into_bytes());
            bad.push(format!("{all}\n{}", v[i]).into_bytes());
            let mut duplicate = v.clone();
            duplicate[i] = v[(i + 1) % 3].clone();
            bad.push(duplicate.join("\n").into_bytes());
        }
        if selection {
            let (a, b) = v[2].split_once(' ').unwrap();
            bad.push(format!("{}\n{}\n{a}", v[0], v[1]).into_bytes());
            bad.push(
                format!(
                    "{}\n{}\nDropInPaths={b} {}",
                    v[0],
                    v[1],
                    a.strip_prefix("DropInPaths=").unwrap()
                )
                .into_bytes(),
            );
            bad.push(all.replace(' ', "  ").into_bytes());
        } else {
            bad.push(
                format!("{all} /run/systemd/system/{name}.d/90-e4bt-selection.conf").into_bytes(),
            );
        }
        for output in bad {
            assert_eq!(verify(name, true, output), Err(LayoutError::Refused));
            count += 1;
        }
        assert_eq!(
            verify(name, false, all.into_bytes()),
            Err(LayoutError::Manager)
        );
        for err in [
            io::ErrorKind::NotFound,
            io::ErrorKind::TimedOut,
            io::ErrorKind::Interrupted,
        ] {
            assert_eq!(
                check_layout(name, |_| Err(err.into())),
                Err(LayoutError::Manager)
            );
        }
        count += 4;
    }
    assert_eq!(count, 324);
    println!("CONDITION\trefused\t{count}");
}

fn elf() -> Vec<u8> {
    // Inspect build output as bytes. Never execute it against the host.
    std::fs::read(env!("CARGO_BIN_EXE_a22x-layout")).unwrap()
}

#[test]
fn archive_entries_are_complete_and_the_elf_is_directly_executable() {
    let payload = elf();
    assert_eq!(CONDITIONAL, UNITS.map(|(unit, _)| unit));
    let mut checked = vec![];
    let entries = install_conditions(
        |unit| {
            checked.push(unit.to_owned());
            true
        },
        &payload,
    )
    .unwrap();
    assert_eq!(entries.len(), 21);
    assert_eq!(checked.len(), 10);
    for (i, (name, _)) in UNITS.into_iter().enumerate() {
        let path = format!("run/systemd/system/{name}");
        assert_eq!(checked[i], path);
        let dir = &entries[2 * i];
        let dropin = &entries[2 * i + 1];
        assert_eq!(dir.path, format!("{path}.d"));
        assert_eq!(dir.mode, 0o040755);
        assert!(dir.data.is_empty());
        assert_eq!(dropin.path, format!("{path}.d/00-a22x-boot-layout.conf"));
        assert_eq!(dropin.mode, 0o100644);
        assert_eq!(
            dropin.data,
            b"[Service]\nExecCondition=/run/a22x/libexec/a22x-layout %n\n"
        );
    }
    let bin = entries.last().unwrap();
    assert_eq!(bin.path, "run/a22x/libexec/a22x-layout");
    assert_eq!(bin.mode, 0o100755);
    assert!(std::ptr::eq(bin.data, payload.as_slice()));
    #[cfg(target_arch = "aarch64")]
    assert_eq!(bin.data[18..20], [183, 0]);
    #[cfg(target_arch = "x86_64")]
    assert_eq!(bin.data[18..20], [62, 0]);
    println!("INSTALL\tentries\t{}", entries.len());
}

#[test]
fn no_partial_archive_on_missing_unit_or_bad_elf() {
    let mut payload = elf();
    for (name, _) in UNITS {
        let missing = format!("run/systemd/system/{name}");
        let result = install_conditions(|s| s != missing, &payload);
        assert!(matches!(result,Err(InstallError::MissingCompanion(n)) if n==name));
    }
    for bad in [
        b"".as_slice(),
        b"#!/bin/sh\n",
        b"\x7fELF",
        &payload[..63],
        &payload[..64],
    ] {
        assert!(matches!(
            install_conditions(|_| true, bad),
            Err(InstallError::InvalidElf)
        ));
    }
    // Preserve the full program header table, but remove every segment.
    let offset = u64::from_le_bytes(payload[32..40].try_into().unwrap()) as usize;
    let count = u16::from_le_bytes([payload[56], payload[57]]) as usize;
    assert!(matches!(
        install_conditions(|_| true, &payload[..offset + count * 56]),
        Err(InstallError::InvalidElf)
    ));
    payload[24..32].fill(0xff);
    assert!(matches!(
        install_conditions(|_| true, &payload),
        Err(InstallError::InvalidElf)
    ));
    payload[32..40].fill(0xff);
    assert!(matches!(
        install_conditions(|_| true, &payload),
        Err(InstallError::InvalidElf)
    ));
    println!("INSTALL\trefused\t18");
}

// Fedora's type-wide drop-in, read under a synthetic root of this user.
const FEDORA: &str = "/usr/lib/systemd/system/service.d/10-timeout-abort.conf";
const FEDORA_TEXT: &[u8] = b"# This file is part of the systemd package.\n\
#\n\
[Service]\n\
TimeoutStopFailureMode=abort\n";

struct Root(std::path::PathBuf, u32);

impl Root {
    fn new() -> Self {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "a22x-layout-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::DirBuilder::new()
            .mode(0o755)
            .create(&path)
            .unwrap();
        let uid = path.metadata().unwrap().uid();
        Self(path, uid)
    }

    fn put(&self, path: &str, data: &[u8], mode: u32) -> std::path::PathBuf {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let file = self.0.join(path.strip_prefix('/').unwrap());
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(file.parent().unwrap())
            .unwrap();
        std::fs::write(&file, data).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
        file
    }

    fn check(&self, name: &str, paths: &str) -> Result<(), LayoutError> {
        let stdout = format!(
            "LoadState=loaded\nFragmentPath=/run/systemd/system/{name}\nDropInPaths={paths}\n"
        );
        check_layout_in(
            name,
            |_| {
                Ok(Reply {
                    success: true,
                    stdout: stdout.into_bytes(),
                })
            },
            &self.0,
            self.1,
        )
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_verified_type_wide_drop_in_is_ignored_anywhere_among_ours() {
    let root = Root::new();
    root.put(FEDORA, FEDORA_TEXT, 0o644);
    root.put("/etc/systemd/system/service.d/zz.conf", b"[Unit]\n", 0o444);
    let mut count = 0;
    for (name, selection) in UNITS {
        let v = rows(name, selection);
        let ours: Vec<&str> = v[2]
            .strip_prefix("DropInPaths=")
            .unwrap()
            .split(' ')
            .collect();
        let mut lists = vec![
            format!("{FEDORA} {}", ours.join(" ")),
            format!("{} {FEDORA}", ours.join(" ")),
            format!(
                "{} {FEDORA} /etc/systemd/system/service.d/zz.conf",
                ours.join(" ")
            ),
        ];
        if selection {
            // Fedora: systemd orders by file name across directories.
            lists.push(format!("{} {FEDORA} {}", ours[0], ours[1]));
        }
        for list in lists {
            assert_eq!(root.check(name, &list), Ok(()), "{name} {list}");
            count += 1;
        }
    }
    assert_eq!(count, 32);
    println!("CONDITION\tshared-drop-in\t{count}");
}

#[test]
fn any_other_drop_in_or_unverified_file_refuses() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let name = "a22x-conn.service";
    let v = rows(name, true);
    let ours: Vec<&str> = v[2]
        .strip_prefix("DropInPaths=")
        .unwrap()
        .split(' ')
        .collect();
    let between = |path: &str| format!("{} {path} {}", ours[0], ours[1]);
    let root = Root::new();
    root.put(FEDORA, FEDORA_TEXT, 0o644);
    let mut count = 0;
    // Places other than the type-wide directory, an unlisted own drop-in.
    for path in [
        "/usr/lib/systemd/system/a22x-.service.d/10-timeout-abort.conf",
        "/usr/lib/systemd/system/a22x-conn-.service.d/10-timeout-abort.conf",
        "/usr/lib/systemd/system/a22x-conn.service.d/10-timeout-abort.conf",
        "/opt/service.d/10-timeout-abort.conf",
        "/lib/systemd/system/service.d/10-timeout-abort.conf",
    ] {
        root.put(path, FEDORA_TEXT, 0o644);
        assert_eq!(root.check(name, &between(path)), Err(LayoutError::Refused));
        count += 1;
    }
    assert_eq!(
        root.check(name, &format!("{FEDORA} {}", ours[1])),
        Err(LayoutError::Refused)
    );
    assert_eq!(
        root.check(name, &format!("{} {} {FEDORA}", ours[1], ours[0])),
        Err(LayoutError::Refused)
    );
    count += 2;
    // Contents beyond the reviewed keys.
    let mut long = FEDORA_TEXT.to_vec();
    long.resize(4097, b'#');
    for text in [
        &b"[Service]\nExecStartPre=/bin/true\n"[..],
        b"[Service]\nEnvironment=LD_PRELOAD=/x.so\n",
        b"[Service]\nUser=nobody\n",
        b"[Install]\nWantedBy=multi-user.target\n",
        b"[Socket]\nTimeoutStopFailureMode=abort\n",
        b"[Service]\nTimeoutStopFailureMode=abort \\\nExecStartPre=/bin/true\n",
        b"[Service]\nTimeoutStopFailureMode=ab\xffort\n",
        &long,
    ] {
        let root = Root::new();
        root.put(FEDORA, text, 0o644);
        assert_eq!(
            root.check(name, &between(FEDORA)),
            Err(LayoutError::Refused)
        );
        count += 1;
    }
    // Missing, group-writable, a symlink, a hard link, a writable directory.
    let root = Root::new();
    assert_eq!(
        root.check(name, &between(FEDORA)),
        Err(LayoutError::Refused)
    );
    root.put(FEDORA, FEDORA_TEXT, 0o664);
    assert_eq!(
        root.check(name, &between(FEDORA)),
        Err(LayoutError::Refused)
    );
    let root = Root::new();
    let real = root.put("/usr/lib/systemd/system/real.conf", FEDORA_TEXT, 0o644);
    std::fs::create_dir(real.parent().unwrap().join("service.d")).unwrap();
    symlink("../real.conf", root.0.join(&FEDORA[1..])).unwrap();
    assert_eq!(
        root.check(name, &between(FEDORA)),
        Err(LayoutError::Refused)
    );
    let root = Root::new();
    let file = root.put(FEDORA, FEDORA_TEXT, 0o644);
    std::fs::hard_link(&file, root.0.join("copy.conf")).unwrap();
    assert_eq!(
        root.check(name, &between(FEDORA)),
        Err(LayoutError::Refused)
    );
    let root = Root::new();
    let file = root.put(FEDORA, FEDORA_TEXT, 0o644);
    let dir = file.parent().unwrap();
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o775)).unwrap();
    assert_eq!(
        root.check(name, &between(FEDORA)),
        Err(LayoutError::Refused)
    );
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(root.check(name, &between(FEDORA)), Ok(()));
    count += 6;
    // Another owner: the system check would require root.
    let root = Root::new();
    root.put(FEDORA, FEDORA_TEXT, 0o644);
    let other = Root(root.0.clone(), root.1 ^ 1);
    assert_eq!(
        other.check(name, &between(FEDORA)),
        Err(LayoutError::Refused)
    );
    std::mem::forget(other);
    count += 1;
    assert_eq!(count, 22);
    println!("CONDITION\tshared-refused\t{count}");
}
