//! Compare every selected component to BOOT-authorized bytes. Neither a
//! source from another pin nor a matching filename authorizes a fallback.
use super::*;
use std::collections::BTreeSet;

const MANIFEST: &str = "/run/a22x-selected/runtime.json";
const RECEIPT: &str = "/run/a22x-selected/selection.json";
const MM_DESC: &str = "/run/a22x-selected/libexec/a22x-mm/component.json";
const OWNER_DESC: &str = "/run/a22x-selected/libexec/a22x-ofono/component.json";
const FLAGS: [&str; 5] = [
    "mm.native",
    "mm.inbox.native",
    "mm.data.native",
    "ofono.enabled",
    "ofono.native",
];
const MEDIA: [&str; 2] = [
    "lib/a22x-volte/media-stock.json",
    "lib/a22x-volte2/media-stock.json",
];
pub(super) const HELPERS: [&str; 7] = [
    "bin/a22x-sim",
    "lib/a22x-modem/a22x-callaudio",
    "lib/a22x-modem/a22x-notify",
    "lib/a22x-modem/a22x-sim2-kick",
    "lib/a22x-modem/a22x-voice",
    "libexec/a22x-hfp/a22x-hfp-bridge",
    "libexec/a22x-hfp/hfp-select",
];

fn text(raw: &[u8]) -> Result<&str> {
    std::str::from_utf8(raw).map_err(|_| Fail::Policy)
}

fn field<'a>(input: &'a str, label: &str) -> Result<&'a str> {
    input
        .split_once(label)
        .and_then(|(_, v)| v.split_once('"'))
        .map(|(value, _)| value)
        .ok_or(Fail::Policy)
}

pub(super) fn selection(r: Record<'_>) -> String {
    format!(
        concat!(
            r#"{{"entry":"{}","fallback":"refuse","manifest_sha256":"{}","mm_component":"a22x-mm-component-r1","#,
            r#""mm_data_native":true,"mm_inbox_native":true,"mm_native_sha256":"{}","mm_ofono_pair":true,"mode":"native-r","#,
            r#""ofono":true,"ofono_component":"a22x-ofono-component-v1","ofono_native_sha256":"{}","origin":"{}","#,
            r#""reason":"{}-selected","root":"/run/a22x-selected","schema":"a22x-selection-r1","source":"{}","#,
            r#""state":"selected","state_schema":"a22x-state-v1","uapi":"a22x-16609-n084-inbox2-v1","#,
            r#""userspace_schema":"a22x-userspace-r1","version":"{}"}}"#,
            "\n"
        ),
        MM,
        r.manifest,
        r.mm,
        r.ofono,
        r.source.origin(),
        r.source.as_str(),
        r.source.as_str(),
        r.version
    )
}

pub(super) fn descriptor(owner: bool, lock: &str, git: &str, elf: &str, size: usize) -> String {
    let common = format!(
        r#"{{"architecture":"arm64","automatic_activation":false,"cargo_lock_sha256":"{lock}","#
    );
    let file = format!(r#"{{"sha256":"{elf}","size":{size}}}"#);
    if owner {
        format!(
            concat!(
                r#"{}"component":"a22x-ofono-native","entry":"a22x-ofono-owner","files":{{"a22x-ofono-owner":{}}},"#,
                r#""requires":{{"authority":"org.a22x.ModemAuthority1","authority_version":1,"explicit_selection":true,"#,
                r#""manager":"org.freedesktop.ModemManager1","only_provider":"org.ofono"}},"schema":"a22x-ofono-component-v1","#,
                r#""selectable_by_userspace_v1":false,"source_commit":"{}","version":"0.1.7"}}"#,
                "\n"
            ),
            common, file, git
        )
    } else {
        format!(
            concat!(
                r#"{}"component":"a22x-modemd-native","entry":"a22x-modemd","files":{{"a22x-modemd":{}}},"#,
                r#""requires":{{"explicit_selection":true,"only_provider":"org.freedesktop.ModemManager1","run_ns":"u64-decimal","#,
                r#""selection":"a22x-selection-r1","userspace":"a22x-userspace-r1"}},"schema":"a22x-mm-component-r1","#,
                r#""source_commit":"{}","version":"0.1.10"}}"#,
                "\n"
            ),
            common, file, git
        )
    }
}

fn component(input: &mut Inputs, r: Record<'_>, owner: bool) -> Result<()> {
    let (path, program, expected, elf) = if owner {
        (OWNER_DESC, OWNER, r.ofono, r.ofono_elf)
    } else {
        (MM_DESC, MM, r.mm, r.mm_elf)
    };
    let raw = input.read(path, 0o644, 2048)?;
    require(digest(&raw) == expected)?;
    let raw = text(&raw)?;
    let lock = field(raw, r#""cargo_lock_sha256":""#)?;
    let git = field(raw, r#""source_commit":""#)?;
    require(
        pins::digest(lock)
            && git.len() == 40
            && git.bytes().any(|b| b != b'0')
            && git
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
    )?;
    if owner {
        require(lock == digest(include_bytes!("../../../../Cargo.lock")))?;
    }
    let size = input.executable(program, elf)?;
    require(raw == descriptor(owner, lock, git, elf, size))
}

fn inventory(input: &Inputs) -> Result<()> {
    // All non-directory members were already opened or checked for metadata.
    let top = input.root.join(SELECTED);
    let mut entries = BTreeSet::new();
    for (path, _) in &input.files {
        if path.starts_with(&top) && path != &top {
            entries.insert(path.clone());
        }
    }
    for (dir, _) in &input.directories {
        if dir.starts_with(&top) {
            for item in dir.read_dir().map_err(|_| Fail::Policy)? {
                require(entries.remove(&item.map_err(|_| Fail::Policy)?.path()))?;
            }
        }
    }
    require(entries.is_empty())
}

fn helpers(input: &mut Inputs, manifest: &str, version: &str) -> Result<()> {
    // H covers the complete manifest, including all platform requirements.
    let (files, requires) = manifest
        .split_once(r#"},"requires":{"#)
        .ok_or(Fail::Policy)?;
    require(
        requires.contains(r#""mode":"native-r""#)
            && requires.ends_with(&format!(
                "}},\"schema\":\"a22x-userspace-r1\",\"version\":\"{version}\"}}\n"
            )),
    )?;
    let mut expected = String::from(r#"{"files":{"#);
    for rel in HELPERS {
        let marker = format!(r#""{rel}":{{"sha256":""#);
        let hash = field(files, &marker)?;
        require(pins::digest(hash))?;
        let size = input.executable(&format!("/{SELECTED}/{rel}"), hash)?;
        expected.push_str(&format!(r#"{marker}{hash}","size":{size}}},"#));
    }
    expected.pop();
    require(files == expected)
}

pub(super) fn verify(input: &mut Inputs) -> Result<String> {
    let pins = input.read(pins::PATH, 0o644, pins::MAX_BYTES as u64)?;
    let catalog = pins::parse(&pins).map_err(|_| Fail::Policy)?;
    let raw = input.read(RECEIPT, 0o644, 2048)?;
    let source =
        Source::from_name(field(text(&raw)?, r#""source":""#)?).map_err(|_| Fail::Policy)?;
    let manifest = input.read(MANIFEST, 0o644, 8192)?;
    let r = catalog
        .select(source, &digest(&manifest))
        .map_err(|_| Fail::Policy)?;
    require(raw == selection(r).as_bytes())?;
    let hash = digest(&raw);
    require(input.read(LOCK, 0o600, 64)? == hash.as_bytes())?;
    for flag in FLAGS {
        require(input.read(&format!("/{SELECTED}/{flag}"), 0o644, 2)? == b"1\n")?;
    }
    component(input, r, false)?;
    component(input, r, true)?;
    helpers(input, text(&manifest)?, r.version)?;
    for path in MEDIA {
        // Media profiles belong to the selector and are never read here.
        input.regular(&format!("/{SELECTED}/{path}"), 0o600, MAX_ELF)?;
    }
    inventory(input)?;
    input.executable(pins::MANAGER_LAUNCH, r.mm_launch)?;
    input.executable(pins::ADAPTER_READY, r.ready)?;
    Ok(hash)
}
