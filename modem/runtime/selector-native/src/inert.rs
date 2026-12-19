// SPDX-License-Identifier: GPL-2.0-or-later
//! Shared inert fixtures for selector tests and the independent admission bridge.
use super::digest;
use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) fn put(path: impl AsRef<Path>, data: impl AsRef<[u8]>, mode: u32) {
    let path = path.as_ref();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn inert(tag: &str) -> Vec<u8> {
    let mut bytes = vec![0; 64];
    bytes[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    bytes[16..24].copy_from_slice(&[3, 0, 183, 0, 1, 0, 0, 0]);
    bytes[24..32].copy_from_slice(&4096_u64.to_le_bytes());
    bytes.extend(tag.as_bytes());
    bytes
}

pub(super) struct Lab(pub(super) PathBuf);
impl Lab {
    pub(super) fn new() -> Self {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "synthetic-next-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        Self(path)
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn record(data: &[u8]) -> String {
    format!(
        r#"{{"sha256":"{}","size":{}}}"#,
        digest(data).unwrap(),
        data.len()
    )
}

pub(super) fn provider(root: &Path, version: &str, manager: &str) -> [String; 3] {
    let mut manifest = String::from(r#"{"files":{"#);
    for (i, key) in include_str!("inventory-v2.txt").lines().enumerate() {
        let tag = format!("synthetic {version} {key}\n");
        let binary = include_str!("elf-v2.txt").lines().any(|name| name == key);
        let data = if binary {
            inert(&tag)
        } else {
            tag.into_bytes()
        };
        put(
            root.join(key),
            &data,
            if key.ends_with(".py") { 0o644 } else { 0o755 },
        );
        if i > 0 {
            manifest.push(',');
        }
        write!(manifest, r#""{key}":{}"#, record(&data)).unwrap();
    }
    writeln!(
        manifest,
        r#"}},"requires":{},"schema":"a22x-userspace-v2","version":"{version}"}}"#,
        include_str!("requires-v2.json").trim_end()
    )
    .unwrap();
    put(root.join("runtime.json"), &manifest, 0o644);
    let adapter = inert(&format!("synthetic adapter {version}"));
    let mm = inert(&format!("synthetic MM fixture {version}"));
    let ofono = format!(
        concat!(
            r#"{{"architecture":"arm64","automatic_activation":false,"cargo_lock_sha256":"{}","#,
            r#""component":"a22x-ofono-native","entry":"a22x-ofono-owner","files":{{"a22x-ofono-owner":{}}},"#,
            r#""requires":{{"authority":"org.a22x.ModemAuthority1","authority_version":1,"explicit_selection":true,"#,
            r#""manager":"org.freedesktop.ModemManager1","only_provider":"org.ofono"}},"#,
            r#""schema":"a22x-ofono-component-v1","selectable_by_userspace_v1":false,"#,
            r#""source_commit":"{}","version":"0.1.6"}}"#,
            "\n"
        ),
        "b".repeat(64),
        record(&adapter),
        "a".repeat(40)
    );
    let descriptor = format!(
        concat!(
            r#"{{"architecture":"arm64","automatic_activation":false,"cargo_lock_sha256":"{}","#,
            r#""component":"a22x-modemd-native","entry":"a22x-modemd","files":{{"a22x-modemd":{}}},"#,
            r#""requires":{{"explicit_selection":true,"only_provider":"org.freedesktop.ModemManager1","#,
            r#""run_ns":"u64-decimal","selection":"a22x-selection-v2","userspace":"a22x-userspace-v2"}},"#,
            r#""schema":"a22x-mm-component-v1","source_commit":"{}","version":"{}"}}"#,
            "\n"
        ),
        "4".repeat(64),
        record(&mm),
        "3".repeat(40),
        manager
    );
    put(
        root.join("libexec/a22x-ofono/a22x-ofono-owner"),
        adapter,
        0o755,
    );
    put(
        root.join("libexec/a22x-ofono/component.json"),
        &ofono,
        0o644,
    );
    put(root.join("libexec/a22x-mm/a22x-modemd"), mm, 0o755);
    put(
        root.join("libexec/a22x-mm/component.json"),
        &descriptor,
        0o644,
    );
    [manifest, descriptor, ofono].map(|s| digest(s.as_bytes()).unwrap())
}
