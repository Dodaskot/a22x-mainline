// SPDX-License-Identifier: GPL-2.0-or-later
//! Independent consumer of D's reviewed BOOT pins. Nothing here invokes the
//! selector, launcher, readiness executable or either bus owner.
use crate::{invalid, sha::digest, Result};
use a22x_release_pins::{self as pins, Record};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Entry(pub &'static str, pub u32, pub usize);
const EXEC: usize = 16 << 20;
const PIN: Entry = Entry(pins::PATH, 0o644, pins::MAX_BYTES);
const LOCK: Entry = Entry("/run/a22x-selector.lock", 0o600, 64);
const RECEIPT: Entry = Entry("/run/a22x-selected/selection.json", 0o644, 2048);
const MANIFEST: Entry = Entry("/run/a22x-selected/runtime.json", 0o644, 65536);
const M: Entry = Entry(
    "/run/a22x-selected/libexec/a22x-mm/component.json",
    0o644,
    16384,
);
const O: Entry = Entry(
    "/run/a22x-selected/libexec/a22x-ofono/component.json",
    0o644,
    16384,
);
pub(super) const MM: Entry = Entry(
    "/run/a22x-selected/libexec/a22x-mm/a22x-modemd",
    0o755,
    EXEC,
);
const OFONO: Entry = Entry(
    "/run/a22x-selected/libexec/a22x-ofono/a22x-ofono-owner",
    0o755,
    EXEC,
);
pub(super) const VOICE: Entry = Entry("/run/a22x-selected/lib/a22x-modem/a22x-voice", 0o755, EXEC);
pub(super) const HFP: Entry = Entry(
    "/run/a22x-selected/libexec/a22x-hfp/hfp-select",
    0o755,
    EXEC,
);
const BRIDGE: Entry = Entry(
    "/run/a22x-selected/libexec/a22x-hfp/a22x-hfp-bridge",
    0o755,
    EXEC,
);
const LAUNCH: Entry = Entry(pins::MANAGER_LAUNCH, 0o755, EXEC);
const READY: Entry = Entry(pins::ADAPTER_READY, 0o755, EXEC);
const INVALID: &str = "unverified native selection";

fn receipt(row: Record<'_>) -> String {
    format!(
        concat!(
            r#"{{"entry":"{}","fallback":"refuse","manifest_sha256":"{}","#,
            r#""mm_component":"a22x-mm-component-r1","mm_data_native":true,"mm_inbox_native":true,"#,
            r#""mm_native_sha256":"{}","mm_ofono_pair":true,"mode":"native-r","ofono":true,"#,
            r#""ofono_component":"a22x-ofono-component-v1","ofono_native_sha256":"{}","#,
            r#""origin":"{}","reason":"{}-selected","root":"/run/a22x-selected","#,
            r#""schema":"a22x-selection-r1","source":"{}","state":"selected","state_schema":"a22x-state-v1","#,
            r#""uapi":"a22x-16609-n084-inbox2-v1","userspace_schema":"a22x-userspace-r1","version":"{}"}}"#,
            "\n"
        ),
        MM.0,
        row.manifest,
        row.mm,
        row.ofono,
        row.source.origin(),
        row.source.as_str(),
        row.source.as_str(),
        row.version
    )
}

fn record(entry: Entry, data: &[u8]) -> String {
    let path = entry
        .0
        .strip_prefix("/run/a22x-selected/")
        .expect("fixed selected path");
    format!(
        r#""{path}":{{"sha256":"{}","size":{}}}"#,
        digest(data),
        data.len()
    )
}

// The approved H already authenticates the canonical manifest bytes. Also
// bind the running helper to its exact digest and length within those bytes.
pub(super) fn check(mut read: impl FnMut(Entry) -> Result<Vec<u8>>) -> Result<()> {
    let pins = read(PIN)?;
    let catalog = pins::parse(&pins).map_err(invalid)?;
    let selected = read(RECEIPT)?;
    let source = [Some(catalog.boot()), catalog.package()]
        .into_iter()
        .flatten()
        .find(|row| selected == receipt(*row).as_bytes())
        .ok_or_else(|| invalid(INVALID))?
        .source;
    let manifest = read(MANIFEST)?;
    let row = catalog
        .select(source, &digest(&manifest))
        .map_err(invalid)?;
    if read(LOCK)? != digest(&selected).as_bytes() {
        return Err(invalid(INVALID));
    }
    for (entry, expected) in [
        (M, row.mm),
        (O, row.ofono),
        (MM, row.mm_elf),
        (OFONO, row.ofono_elf),
        (LAUNCH, row.mm_launch),
        (READY, row.ready),
    ] {
        if digest(&read(entry)?) != expected {
            return Err(invalid(INVALID));
        }
    }
    let text = std::str::from_utf8(&manifest).map_err(|_| invalid(INVALID))?;
    if !text.ends_with(&format!(
        "\"schema\":\"a22x-userspace-r1\",\"version\":\"{}\"}}\n",
        row.version
    )) {
        return Err(invalid(INVALID));
    }
    for helper in [VOICE, HFP, BRIDGE] {
        if text.matches(&record(helper, &read(helper)?)).count() != 1 {
            return Err(invalid(INVALID));
        }
    }
    for marker in [
        "/run/a22x-selected/mm.native",
        "/run/a22x-selected/mm.inbox.native",
        "/run/a22x-selected/mm.data.native",
        "/run/a22x-selected/ofono.enabled",
        "/run/a22x-selected/ofono.native",
    ] {
        if read(Entry(marker, 0o644, 2))? != b"1\n" {
            return Err(invalid(INVALID));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    type Fixture = BTreeMap<&'static str, Vec<u8>>;

    fn fixture(package: bool) -> Fixture {
        let mut files = Fixture::new();
        for entry in [M, O, MM, OFONO, LAUNCH, READY, VOICE, HFP, BRIDGE] {
            files.insert(entry.0, entry.0.as_bytes().to_vec());
        }
        let helpers = [VOICE, BRIDGE, HFP]
            .map(|entry| record(entry, &files[entry.0]))
            .join(",");
        let manifest = format!("{{\"files\":{{{helpers}}},\"requires\":{{}},\"schema\":\"a22x-userspace-r1\",\"version\":\"0.3.0+r.1\"}}\n");
        files.insert(MANIFEST.0, manifest.into_bytes());
        let [h, m, o, mm, ofono, launch, ready] =
            [MANIFEST, M, O, MM, OFONO, LAUNCH, READY].map(|e| digest(&files[e.0]));
        let row = format!("0.3.0+r.1 {h} {m} {o} {mm} {ofono} {launch} {ready}\n");
        let mut pins = format!("R1 boot {row}");
        let (source, origin) = if package {
            pins.push_str(&format!("R1 package {row}"));
            ("package", "/usr/lib/a22x/native-r")
        } else {
            ("boot", "/run/a22x/native-r")
        };
        files.insert(PIN.0, pins.into_bytes());
        // Independent INTEGRATION-R receipt literal. No serializer under test.
        let selected = format!(
            r#"{{"entry":"/run/a22x-selected/libexec/a22x-mm/a22x-modemd","fallback":"refuse","manifest_sha256":"{h}","mm_component":"a22x-mm-component-r1","mm_data_native":true,"mm_inbox_native":true,"mm_native_sha256":"{m}","mm_ofono_pair":true,"mode":"native-r","ofono":true,"ofono_component":"a22x-ofono-component-v1","ofono_native_sha256":"{o}","origin":"{origin}","reason":"{source}-selected","root":"/run/a22x-selected","schema":"a22x-selection-r1","source":"{source}","state":"selected","state_schema":"a22x-state-v1","uapi":"a22x-16609-n084-inbox2-v1","userspace_schema":"a22x-userspace-r1","version":"0.3.0+r.1"}}"#
        ) + "\n";
        files.insert(LOCK.0, digest(selected.as_bytes()).into_bytes());
        files.insert(RECEIPT.0, selected.into_bytes());
        for path in [
            "/run/a22x-selected/mm.native",
            "/run/a22x-selected/mm.inbox.native",
            "/run/a22x-selected/mm.data.native",
            "/run/a22x-selected/ofono.enabled",
            "/run/a22x-selected/ofono.native",
        ] {
            files.insert(path, b"1\n".to_vec());
        }
        files
    }

    fn verify(files: &Fixture) -> Result<()> {
        check(|entry| {
            files
                .get(entry.0)
                .cloned()
                .ok_or_else(|| invalid("missing"))
        })
    }

    #[test]
    fn both_sources_require_all_reviewed_bytes_including_helpers() {
        for package in [false, true] {
            let f = fixture(package);
            verify(&f).unwrap();
            for path in f.keys() {
                let mut missing = f.clone();
                missing.remove(path);
                assert!(verify(&missing).is_err(), "missing {path}");
                let mut changed = f.clone();
                changed.get_mut(path).unwrap()[0] ^= 1;
                assert!(verify(&changed).is_err(), "changed {path}");
            }
        }
    }

    #[test]
    fn no_source_substitution_with_identical_selected_digests() {
        let mut f = fixture(true);
        f.insert(PIN.0, fixture(false).remove(PIN.0).unwrap());
        assert!(verify(&f).is_err());
        let mut f = fixture(false);
        let receipt = String::from_utf8(f[RECEIPT.0].clone())
            .unwrap()
            .replace("refuse", "allow");
        f.insert(LOCK.0, digest(receipt.as_bytes()).into_bytes());
        f.insert(RECEIPT.0, receipt.into_bytes());
        assert!(verify(&f).is_err());
    }

    #[test]
    fn pin_mismatch_and_self_consistent_substitute_rejected() {
        let mut f = fixture(false);
        let substitute = b"unreviewed new daemon";
        let old_m = digest(&f[M.0]);
        f.insert(MM.0, substitute.to_vec());
        f.insert(M.0, digest(substitute).into_bytes());
        let receipt = String::from_utf8(f[RECEIPT.0].clone())
            .unwrap()
            .replace(&old_m, &digest(&f[M.0]));
        f.insert(LOCK.0, digest(receipt.as_bytes()).into_bytes());
        f.insert(RECEIPT.0, receipt.into_bytes());
        assert!(verify(&f).is_err());
    }
}
