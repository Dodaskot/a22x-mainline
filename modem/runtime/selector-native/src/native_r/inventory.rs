// SPDX-License-Identifier: GPL-2.0-or-later
//! All paths are fixed identifiers. No filename comes from runtime.json.
use super::{
    Component, Dir, HELPERS, MANIFEST, MARKERS, MEDIA, MM_VERSION, OFONO_VERSION, RECEIPT,
    REQUIRES, Release, Result, digest, elf, is_hex, require, valid_pin, valid_version,
};
use std::fmt::Write;

/// One program, as in the launcher and in the packer of BOOT.
const MAX_FILE: usize = 6 << 20;
const MAX_SET: usize = 16 << 20;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    Manager,
    Adapter,
}

impl Role {
    pub fn entry(self) -> &'static str {
        match self {
            Self::Manager => "libexec/a22x-mm/a22x-modemd",
            Self::Adapter => "libexec/a22x-ofono/a22x-ofono-owner",
        }
    }

    pub fn descriptor(self) -> &'static str {
        match self {
            Self::Manager => "libexec/a22x-mm/component.json",
            Self::Adapter => "libexec/a22x-ofono/component.json",
        }
    }

    /// Passive build-time helper. The resulting digest still requires
    /// independent approval before it can enter the runtime catalog.
    pub fn encode(self, data: &[u8], lock: &str, commit: &str) -> Result<Vec<u8>> {
        require(
            data.len() <= MAX_FILE
                && valid_pin(lock)
                && is_hex(commit, 40)
                && commit.bytes().any(|b| b != b'0'),
            "component-provenance",
        )?;
        elf::check(self.entry(), data)?;
        let file = record(data)?;
        Ok(match self {
            Self::Manager => format!(concat!(
                r#"{{"architecture":"arm64","automatic_activation":false,"cargo_lock_sha256":"{}","#,
                r#""component":"a22x-modemd-native","entry":"a22x-modemd","files":{{"a22x-modemd":{}}},"#,
                r#""requires":{{"explicit_selection":true,"only_provider":"org.freedesktop.ModemManager1","#,
                r#""run_ns":"u64-decimal","selection":"a22x-selection-r1","userspace":"a22x-userspace-r1"}},"#,
                r#""schema":"a22x-mm-component-r1","source_commit":"{}","version":"{}"}}"#, "\n"
            ),lock,file,commit,MM_VERSION),
            Self::Adapter => format!(concat!(
                r#"{{"architecture":"arm64","automatic_activation":false,"cargo_lock_sha256":"{}","#,
                r#""component":"a22x-ofono-native","entry":"a22x-ofono-owner","files":{{"a22x-ofono-owner":{}}},"#,
                r#""requires":{{"authority":"org.a22x.ModemAuthority1","authority_version":1,"explicit_selection":true,"#,
                r#""manager":"org.freedesktop.ModemManager1","only_provider":"org.ofono"}},"#,
                r#""schema":"a22x-ofono-component-v1","selectable_by_userspace_v1":false,"#,
                r#""source_commit":"{}","version":"{}"}}"#, "\n"
            ),lock,file,commit,OFONO_VERSION),
        }.into_bytes())
    }

    fn verify(
        self,
        dir: &Dir,
        pin: Component<'_>,
        output: Option<&Dir>,
        capacity: &mut usize,
    ) -> Result<()> {
        let raw = dir.native_read(self.descriptor(), 4096, Some(0o644))?;
        require(digest(&raw)? == pin.descriptor, "component-digest")?;
        let data = dir.native_read(self.entry(), MAX_FILE.min(*capacity), Some(0o755))?;
        *capacity -= data.len();
        require(digest(&data)? == pin.elf, "component-elf-digest")?;
        let text = std::str::from_utf8(&raw).map_err(|_| "component-json")?;
        let get = |tag: &str| {
            text.split_once(tag)
                .and_then(|(_, after)| after.split_once('"'))
                .map(|(value, _)| value)
                .ok_or("component-json")
        };
        require(
            self.encode(
                &data,
                get(r#""cargo_lock_sha256":""#)?,
                get(r#""source_commit":""#)?,
            )? == raw,
            "component-mismatch",
        )?;
        if let Some(target) = output {
            target.write(self.descriptor(), &raw, 0o644)?;
            target.write(self.entry(), &data, 0o755)?;
        }
        Ok(())
    }
}

fn record(data: &[u8]) -> Result<String> {
    Ok(format!(
        r#"{{"sha256":"{}","size":{}}}"#,
        digest(data)?,
        data.len()
    ))
}

/// Produce the exact portable manifest without executing or resolving
/// dependencies. The callback sees only the seven fixed helper names.
pub fn manifest(
    version: &str,
    read: impl FnMut(&'static str) -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    helpers(version, read, None, &mut { MAX_SET })
}

fn helpers(
    version: &str,
    mut read: impl FnMut(&'static str) -> Result<Vec<u8>>,
    output: Option<&Dir>,
    capacity: &mut usize,
) -> Result<Vec<u8>> {
    require(valid_version(version), "native-version")?;
    let mut raw = String::from(r#"{"files":{"#);
    for (i, name) in HELPERS.lines().enumerate() {
        let data = read(name)?;
        require(data.len() <= MAX_FILE.min(*capacity), "native-payload-size")?;
        *capacity -= data.len();
        elf::check(name, &data)?;
        if i != 0 {
            raw.push(',')
        }
        write!(raw, r#""{name}":{}"#, record(&data)?).map_err(|_| "manifest-write")?;
        if let Some(target) = output {
            target.write(name, &data, 0o755)?;
        }
    }
    writeln!(
        raw,
        r#"}},"requires":{REQUIRES},"schema":"a22x-userspace-r1","version":"{version}"}}"#
    )
    .map_err(|_| "manifest-write")?;
    Ok(raw.into_bytes())
}

fn names(area: Area) -> Vec<&'static str> {
    let mut names: Vec<_> = HELPERS.lines().collect();
    names.push(MANIFEST);
    for role in [Role::Manager, Role::Adapter] {
        names.extend([role.entry(), role.descriptor()]);
    }
    if area != Area::Provider {
        names.extend(MEDIA);
        names.extend(MARKERS);
        names.push(RECEIPT);
    }
    names
}

fn folders(names: &[&'static str]) -> std::collections::BTreeSet<&'static str> {
    let mut folders = std::collections::BTreeSet::new();
    for key in names {
        for (i, _) in key.match_indices('/') {
            folders.insert(&key[..i]);
        }
    }
    folders
}

pub(super) fn stamp(dir: &Dir, area: Area, out: &mut Vec<crate::files::Stamp>) -> Result<()> {
    out.push(dir.native_dir_stamp()?);
    let paths = names(area);
    for name in folders(&paths) {
        out.push(dir.provider_dir(name)?.native_dir_stamp()?);
    }
    for name in paths {
        out.push(dir.native_file_stamp(name)?);
    }
    Ok(())
}

fn layout(dir: &Dir, area: Area) -> Result<()> {
    dir.native_meta(if area == Area::Stage { 0o700 } else { 0o755 })?;
    let names = names(area);
    for name in folders(&names) {
        dir.provider_dir(name)?.native_meta(0o755)?;
    }
    dir.exact(&names)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Area {
    Provider,
    Stage,
    Selected,
}

/// Publish only into a new private sibling. Never expose a partly verified image.
pub(super) fn scan(
    dir: &Dir,
    release: Release<'_>,
    area: Area,
    output: Option<&Dir>,
) -> Result<()> {
    layout(dir, area)?;
    let raw = dir.native_read(MANIFEST, 32768, Some(0o644))?;
    require(digest(&raw)? == release.manifest, "native-manifest-digest")?;
    let mut capacity = MAX_SET;
    let canonical = helpers(
        release.version,
        |name| dir.native_read(name, MAX_FILE, Some(0o755)),
        output,
        &mut capacity,
    )?;
    require(raw == canonical, "native-manifest-mismatch")?;
    if let Some(target) = output {
        target.write(MANIFEST, &raw, 0o644)?;
    }
    Role::Manager.verify(dir, release.mm, output, &mut capacity)?;
    Role::Adapter.verify(dir, release.ofono, output, &mut capacity)?;
    layout(dir, area)
}
