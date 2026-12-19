// SPDX-License-Identifier: GPL-2.0-or-later
//! Verify canonical selected image bytes. Names come from the selector's
//! published inventory. None of the file names embedded in the input JSON
//! are used as paths. The two private files are represented only by hashes.
use crate::{layout::*, require, Digest, Result, Stamp};
use a22x_admission_native::sha256;
use a22x_release_pins::{self as pins, Record};
use std::collections::BTreeMap;
use std::fmt::Write as _;

pub const ROOT: &str = "/run/a22x-selected";
pub const ENTRY: &str = "/run/a22x-selected/libexec/a22x-mm/a22x-modemd";
pub const REQUIRES: &str = r#"{"arch":"aarch64","board":"samsung,a22x","commands":["amixer","aplay","arecord","ip","pw-dump","pw-record","sha256sum","systemd-inhibit","xtables-nft-multi"],"dbus":"libdbus-1.so.3","glibc_min":"2.39","libraries":["ld-linux-aarch64.so.1","libasound.so.2","libc.so.6","libdbus-1.so.3","libgcc_s.so.1","libm.so.6","libpipewire-0.3.so.0","libsamplerate.so.0"],"mode":"native-r","optional_services":["NetworkManager.service","bluetooth.service"],"services":["dbus.service"],"state":"a22x-state-v1","uapi":"a22x-16609-n084-inbox2-v1","user_services":["pipewire.service","wireplumber.service"]}"#;
const REVOKED_ELF: [&str; 5] = [
    "7241556856cfbcd0fd58fa265a318c9e53022a84c67ce6344d290acf0c175cd5",
    "66065a9592e8a503ee577dc8012c6896af46c3a4a99fe9bfca62d704003b802f",
    "945704f017a609c278e63e6eaf1deeecac8a92ee32a830dd66f64520e6fb53f3",
    "8180d2827f9d57b49e976a7ccb2b54957a616cd809129be34e9ac18197d38272",
    "4cfccebc61c99cf74a15357204241b480e0871bd6bfa2516b4214970349778b5",
];
const REVOKED_SOURCE: [&str; 2] = [
    "adf1e96a36cbd00e5ca31d8ed5cb1a139ef7ecec",
    "5971aa1a74b166c0f7caa3ee2eef68db988d91d7",
];

fn hex(digest: Digest) -> String {
    let mut s = String::with_capacity(64);
    for b in digest {
        write!(s, "{b:02x}").expect("format into String");
    }
    s
}
fn pin(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes().any(|b| b != b'0')
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn elf(b: &[u8]) -> bool {
    b.len() >= 64
        && &b[..7] == b"\x7fELF\x02\x01\x01"
        // EXEC or DYN: a statically linked musl program is EXEC (W10).
        && matches!(b[16..18], [2, 0] | [3, 0])
        && b[18..24] == [183, 0, 1, 0, 0, 0]
        && b[24..32] != [0; 8]
}

/// These values come from the approved BOOT build. The candidate tree
/// and preference file cannot authorize themselves.
pub struct Authority {
    pub pins: Digest,
    pub media: [Digest; 2],
}

struct Component<'a> {
    version: &'static str,
    source_commit: &'a str,
    lock_sha256: &'a str,
}

fn field<'a>(input: &'a str, prefix: &str, n: usize) -> Result<&'a str> {
    input
        .split_once(prefix)
        .and_then(|(_, part)| part.split_once('"'))
        .map(|(value, _)| value)
        .filter(|v| pin(v, n))
        .ok_or("component-provenance")
}

/// One measured entry from an exact, closed selected tree. Paths are
/// relative, except for the absolute selector lock and BOOT catalog.
#[derive(Clone, Copy)]
pub struct Entry<'a> {
    pub path: &'a str,
    pub stamp: Stamp,
    pub uid: u32,
    pub gid: u32,
    pub mode: u32,
    pub links: u64,
    pub body: Body<'a>,
}
#[derive(Clone, Copy)]
pub enum Body<'a> {
    Bytes(&'a [u8]),
    PrivateProfile { size: usize, digest: Digest },
}
#[derive(Clone, Copy)]
pub struct Image<'a> {
    pub path: &'a str,
    pub parent_chain_verified: bool,
    pub before: Stamp,
    pub after: Stamp,
    pub lock: Entry<'a>,
    pub catalog: Entry<'a>,
    pub files: &'a [Entry<'a>],
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct Identity {
    tree: Digest,
    pub executable: Stamp,
    pub elf: Digest,
    pub size: u64,
}

struct Set<'a> {
    entries: BTreeMap<&'a str, &'a Entry<'a>>,
    transcript: Vec<u8>,
    remaining_elf: usize,
}
struct Measured<'a> {
    data: &'a [u8],
    digest: Digest,
    stamp: Stamp,
}
impl Measured<'_> {
    fn record(&self) -> String {
        format!(
            r#"{{"sha256":"{}","size":{}}}"#,
            hex(self.digest),
            self.data.len()
        )
    }
    fn exact(&self, want: &[u8]) -> Result<()> {
        require(self.data == want, "wrong-selected-bytes")
    }
}

fn remember(v: &mut Vec<u8>, stamp: Stamp) {
    for n in [stamp.id.dev, stamp.id.ino, stamp.ctime_ns] {
        v.extend_from_slice(&n.to_le_bytes());
    }
}

impl<'a> Set<'a> {
    fn take(&mut self, path: &str, mode: u32) -> Result<&'a Entry<'a>> {
        let file = self.entries.remove(path).ok_or("missing-selected-file")?;
        require(
            file.stamp.valid()
                && file.uid == 0
                && file.gid == 0
                && file.links == 1
                && file.mode == (libc::S_IFREG | mode),
            "wrong-selected-metadata",
        )?;
        remember(&mut self.transcript, file.stamp);
        Ok(file)
    }
    fn read(&mut self, path: &str, mode: u32, max: usize) -> Result<Measured<'a>> {
        let entry = self.take(path, mode)?;
        let Body::Bytes(data) = entry.body else {
            return Err("wrong-file-kind");
        };
        require(!data.is_empty() && data.len() <= max, "wrong-selected-size")?;
        if mode == 0o755 {
            self.remaining_elf = self
                .remaining_elf
                .checked_sub(data.len())
                .ok_or("native-payload-size")?;
        }
        let digest = sha256(data.to_vec());
        self.transcript.extend_from_slice(&digest);
        Ok(Measured {
            data,
            digest,
            stamp: entry.stamp,
        })
    }
    fn media(&mut self, expected: [Digest; 2]) -> Result<()> {
        for (path, pin) in MEDIA.into_iter().zip(expected) {
            let Body::PrivateProfile { size, digest } = self.take(path, 0o600)?.body else {
                return Err("wrong-file-kind");
            };
            require(
                (1..=MAX_FILE).contains(&size) && pin != [0; 32] && digest == pin,
                "snapshot-profile",
            )?;
            self.transcript.extend_from_slice(&digest);
            self.transcript
                .extend_from_slice(&(size as u64).to_le_bytes());
        }
        Ok(())
    }
    fn runtime(&mut self, auth: Record<'_>) -> Result<()> {
        let manifest = self.read(RUNTIME, 0o644, MAX_MANIFEST)?;
        require(hex(manifest.digest) == auth.manifest, "wrong-manifest")?;
        let mut canonical = String::from(r#"{"files":{"#);
        for (idx, name) in HELPERS.into_iter().enumerate() {
            let entry = self.read(name, 0o755, MAX_FILE)?;
            require(elf(entry.data), "wrong-userspace-elf")?;
            if idx != 0 {
                canonical.push(',');
            }
            write!(canonical, r#""{name}":{}"#, entry.record()).map_err(|_| "manifest-write")?;
        }
        writeln!(
            canonical,
            r#"}},"requires":{},"schema":"a22x-userspace-r1","version":"{}"}}"#,
            REQUIRES.trim_end(),
            auth.version
        )
        .map_err(|_| "manifest-write")?;
        manifest.exact(canonical.as_bytes())
    }

    fn component(&mut self, record: Record<'_>, manager: bool) -> Result<Measured<'a>> {
        let (descriptor, executable) = COMPONENTS[usize::from(!manager)];
        let (version, desc_hash, elf_hash) = if manager {
            ("0.1.10", record.mm, record.mm_elf)
        } else {
            ("0.1.7", record.ofono, record.ofono_elf)
        };
        let component = self.read(descriptor, 0o644, MAX_DESCRIPTOR)?;
        require(hex(component.digest) == desc_hash, "wrong-component-pin")?;
        let text = std::str::from_utf8(component.data).map_err(|_| "component-json")?;
        let c = Component {
            version,
            source_commit: field(text, r#""source_commit":""#, 40)?,
            lock_sha256: field(text, r#""cargo_lock_sha256":""#, 64)?,
        };
        let binary = self.read(executable, 0o755, MAX_FILE)?;
        require(
            hex(binary.digest) == elf_hash && elf(binary.data),
            "wrong-component-elf",
        )?;
        if manager {
            require(
                !REVOKED_SOURCE.contains(&c.source_commit)
                    && !REVOKED_ELF.contains(&hex(binary.digest).as_str()),
                "revoked-mm-binary",
            )?;
        }
        component.exact(&component_bytes(&c, manager, &binary.record()))?;
        Ok(binary)
    }

    fn receipt(&mut self, pin: Digest) -> Result<Record<'a>> {
        let authority = self.read(pins::PATH, 0o644, pins::MAX_BYTES)?;
        require(
            pin != [0; 32] && authority.digest == pin,
            "native-pins-changed",
        )?;
        let catalog = pins::parse(authority.data)?;
        let status = self.read(STATUS, 0o644, MAX_RECEIPT)?;
        let record = [Some(catalog.boot()), catalog.package()]
            .into_iter()
            .flatten()
            .find(|row| status.data == receipt_bytes(*row))
            .ok_or("wrong-receipt")?;
        self.read(LOCK, 0o600, 64)?
            .exact(hex(status.digest).as_bytes())?;
        for key in MARKERS {
            self.read(key, 0o644, 2)?.exact(b"1\n")?;
        }
        Ok(record)
    }
}

// These are byte-level reconstructions of the two selector-native schemas.
// No input field can introduce quotes or escapes into a canonical string.
fn component_bytes(c: &Component<'_>, manager: bool, record: &str) -> Vec<u8> {
    if manager {
        format!(concat!(
            r#"{{"architecture":"arm64","automatic_activation":false,"cargo_lock_sha256":"{}","#,
            r#""component":"a22x-modemd-native","entry":"a22x-modemd","files":{{"a22x-modemd":{}}},"#,
            r#""requires":{{"explicit_selection":true,"only_provider":"org.freedesktop.ModemManager1","#,
            r#""run_ns":"u64-decimal","selection":"a22x-selection-r1","userspace":"a22x-userspace-r1"}},"#,
            r#""schema":"a22x-mm-component-r1","source_commit":"{}","version":"{}"}}"#,"\n"
        ),c.lock_sha256,record,c.source_commit,c.version).into_bytes()
    } else {
        format!(concat!(
            r#"{{"architecture":"arm64","automatic_activation":false,"cargo_lock_sha256":"{}","#,
            r#""component":"a22x-ofono-native","entry":"a22x-ofono-owner","files":{{"a22x-ofono-owner":{}}},"#,
            r#""requires":{{"authority":"org.a22x.ModemAuthority1","authority_version":1,"explicit_selection":true,"#,
            r#""manager":"org.freedesktop.ModemManager1","only_provider":"org.ofono"}},"#,
            r#""schema":"a22x-ofono-component-v1","selectable_by_userspace_v1":false,"#,
            r#""source_commit":"{}","version":"{}"}}"#,"\n"
        ),c.lock_sha256,record,c.source_commit,c.version).into_bytes()
    }
}

fn receipt_bytes(row: Record<'_>) -> Vec<u8> {
    format!(concat!(
        r#"{{"entry":"/run/a22x-selected/libexec/a22x-mm/a22x-modemd","fallback":"refuse","manifest_sha256":"{}","#,
        r#""mm_component":"a22x-mm-component-r1","mm_data_native":true,"mm_inbox_native":true,"mm_native_sha256":"{}","#,
        r#""mm_ofono_pair":true,"mode":"native-r","ofono":true,"ofono_component":"a22x-ofono-component-v1","#,
        r#""ofono_native_sha256":"{}","origin":"{}","reason":"{}-selected","root":"/run/a22x-selected","#,
        r#""schema":"a22x-selection-r1","source":"{}","state":"selected","state_schema":"a22x-state-v1","#,
        r#""uapi":"a22x-16609-n084-inbox2-v1","userspace_schema":"a22x-userspace-r1","version":"{}"}}"#,"\n"
    ),row.manifest,row.mm,row.ofono,row.source.origin(),row.source.as_str(),row.source.as_str(),row.version).into_bytes()
}

impl Image<'_> {
    /// Recheck all 20 selected entries plus the lock and BOOT catalog under
    /// independent approval. This verifies canonical bytes, identities and
    /// hashes. It cannot grant service admission or issue a selector receipt.
    /// The caller must gate capture on the exact output from the trusted
    /// external runtime verifier, which performs full ELF qualification.
    pub fn check(&self, auth: &Authority) -> Result<()> {
        self.verify(auth).map(|_| ())
    }

    pub(crate) fn verify(&self, auth: &Authority) -> Result<(Identity, Record<'_>)> {
        require(
            self.parent_chain_verified
                && self.path == ROOT
                && self.before.valid()
                && self.before == self.after
                && self.lock.path == LOCK
                && self.catalog.path == pins::PATH,
            "wrong-selected-tree",
        )?;
        require(self.files.len() == FILES, "wrong-inventory-size")?;
        let mut set = Set {
            entries: BTreeMap::new(),
            transcript: Vec::new(),
            remaining_elf: MAX_SET,
        };
        remember(&mut set.transcript, self.before);
        let mut ids = std::collections::BTreeSet::new();
        for entry in self.files.iter().chain([&self.lock, &self.catalog]) {
            let id = entry.stamp.id;
            require(
                entry.path.len() <= 255
                    && !entry.path.is_empty()
                    && set.entries.insert(entry.path, entry).is_none()
                    && id != self.before.id
                    && ids.insert((id.dev, id.ino)),
                "invalid-inventory",
            )?;
        }
        let row = set.receipt(auth.pins)?;
        set.media(auth.media)?;
        set.runtime(row)?;
        set.component(row, false)?;
        let manager = set.component(row, true)?;
        require(set.entries.is_empty(), "wrong-inventory")?;
        Ok((
            Identity {
                tree: sha256(set.transcript),
                executable: manager.stamp,
                elf: manager.digest,
                size: manager.data.len() as u64,
            },
            row,
        ))
    }
}
