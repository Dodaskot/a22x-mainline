// SPDX-License-Identifier: GPL-2.0-or-later
//! Offline next-boot decisions for explicitly marked synthetic Debian roots.
use crate::files::next_io::{Locked, Record};
use crate::{
    BOOT, Choice, Dir, Fields, PACKAGE, Result, Selector, adapter, audit, digest, hex, is_digest,
    manager, pair, require,
};
use std::fmt::Write as _;
use std::path::Path;

#[path = "next_request.rs"]
mod request;
pub use request::{Fallback, Request, Source};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Review,
    Commit,
    Publish,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Profile {
    PythonMm,
    PythonBoth,
    Adapter,
    Manager,
    Pair,
}

/// Handover only. These attestations never authorize a modem operation.
/// A native running profile must be retired and unit/guard claims closed.
pub struct Intent<'a> {
    pub phase: Phase,
    pub running: Profile,
    pub target: Profile,
    pub boot_pin: &'a str,
    pub running_receipt: &'a str,
    pub target_manifest: &'a str,
    pub mm: Option<&'a str>,
    pub ofono: Option<&'a str>,
}

pub trait Admission {
    /// Re-evaluate the exact boot selector, service conflicts, stopped owners,
    /// writer and handover guards. Bind the stable facts (not phase or time)
    /// in the returned digest. Fail on missing evidence or an unknown outcome.
    fn check(&self, intent: &Intent<'_>) -> Result<[u8; 32]>;
}

impl Profile {
    fn new(mm: bool, adapter: bool, ofono: bool) -> Self {
        match (mm, adapter, ofono) {
            (true, true, _) => Self::Pair,
            (true, false, _) => Self::Manager,
            (false, true, _) => Self::Adapter,
            (false, false, true) => Self::PythonBoth,
            (false, false, false) => Self::PythonMm,
        }
    }

    fn from_choice(choice: &Choice) -> Self {
        Self::new(
            choice.manager.is_some(),
            choice.native.is_some(),
            choice.ofono,
        )
    }
}

const SAFE: &str = "0.2.1+rust.12";
const NEXT: &str = "0.2.1+rust.13";
const DEFAULT: &str = "run/a22x/standalone.json";
const COUNT: &str = "var/lib/a22x-modem/attempts";
const LAB: &str = ".a22x-next-boot-fixture";
const LABEL: &[u8] = b"synthetic preference handover v1\n";
const ABSENT: &str = "absent";
const MAX_PLAN: usize = 8192;

/// Compute the hex digest of an independently retained plan or inert input.
pub fn fingerprint(raw: &[u8]) -> Result<String> {
    digest(raw)
}

#[derive(PartialEq, Eq)]
struct Bundle {
    version: &'static str,
    manifest: &'static str,
    mm: &'static str,
    ofono: &'static str,
}

// These are byte-for-byte inert test fixtures. There is deliberately no
// production catalog, wildcard or caller-supplied path for extending it.
const BUNDLES: [Bundle; 2] = [
    Bundle {
        version: SAFE,
        manifest: "5bbeb626f14a4f02e1b6e1ff787c0884776c01f0ea0fa2451b34716b6f8db115",
        mm: "cb85e0cdcb4c981ad65211ce959c696b970d51cbbc0ec5103341b24ab392f13f",
        ofono: "7f1f4b9fb48894970eee4bdfb3851f6b4e7cdfa94426bcabfc9048da16133047",
    },
    Bundle {
        version: NEXT,
        manifest: "8fa71af68b9eafe4de3dfc35155584374307f6e357c1203ed4915b6d7fe938db",
        mm: "3d6a9b260b21bb72e55c52f2c4f9065d5e8742cd167db658930c54a4b857ade9",
        ofono: "ebb40524afba27c44cace4806656251f09d9d9405ef7577e7255075698b90bf5",
    },
];

fn bundle(pin: &str) -> Result<&'static Bundle> {
    BUNDLES
        .iter()
        .find(|item| item.manifest == pin)
        .ok_or("unreviewed-fixture")
}

fn compatible(item: &Bundle, mm: Option<&str>, ofono: Option<&str>) -> Result<()> {
    require(
        ofono.is_none_or(|pin| pin == item.ofono),
        "wrong-bundle-adapter",
    )?;
    if let Some(pin) = mm {
        // Only .13's inert manager can be selected. No .12 MM grant.
        require(
            item.version == NEXT
                && pin == item.mm
                && pair::allowed(item.version, item.manifest, pin, ofono),
            "wrong-bundle-manager",
        )?;
    }
    Ok(())
}

fn package_version(root: &Dir, item: &Bundle) -> Result<String> {
    let status = root.read("var/lib/dpkg/status", 64 << 20, None)?;
    let text = std::str::from_utf8(&status).map_err(|_| "package-metadata")?;
    let version = format!("{}-4~debian13", item.version);
    let mut matched = false;
    for row in text.split("\n\n").filter(|row| !row.trim().is_empty()) {
        let single = |field: &str| -> Result<&str> {
            let mut found = row.lines().filter_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case(field).then_some(value.trim())
            });
            let one = found.next().ok_or("package-metadata")?;
            require(found.next().is_none(), "package-metadata")?;
            Ok(one)
        };
        match single("Package")? {
            "a22x-modemd-native" => return Err("ambiguous-mm-package"),
            "a22x-modem-userspace" => {
                require(!matched, "ambiguous-package")?;
                require(
                    single("Status")? == "install ok installed"
                        && single("Architecture")? == "arm64",
                    "package-not-configured",
                )?;
                require(single("Version")? == version, "wrong-debian-version")?;
                matched = true;
            }
            _ => (),
        }
    }
    require(matched, "package-not-installed")?;
    Ok(version)
}

fn record_pin(record: &Record) -> Result<String> {
    if record.raw.is_empty() {
        require(record.mode == 0, "missing-preference-mode")?;
        return Ok(ABSENT.into());
    }
    require(
        record.raw.len() <= 1024 && matches!(record.mode, 0o600 | 0o644),
        "invalid-preference",
    )?;
    Choice::parse(&record.raw)?;
    digest(&record.raw)
}

fn encode(record: &Record) -> Result<String> {
    record_pin(record)?;
    let mut text = format!("{:o}-", record.mode);
    for byte in &record.raw {
        write!(text, "{byte:02x}").map_err(|_| "preference-encoding")?;
    }
    Ok(text)
}

fn decode(text: &str) -> Result<Record> {
    let (mode, data) = text.split_once('-').ok_or("bad-restore")?;
    let mode = match mode {
        "0" => 0,
        "600" => 0o600,
        "644" => 0o644,
        _ => return Err("bad-restore"),
    };
    require(
        data.len() <= 2048 && data.len().is_multiple_of(2) && crate::is_hex(data, data.len()),
        "bad-restore",
    )?;
    let raw = (0..data.len())
        .step_by(2)
        .map(|pos| u8::from_str_radix(&data[pos..pos + 2], 16).map_err(|_| "bad-restore"))
        .collect::<Result<Vec<_>>>()?;
    let record = Record { mode, raw };
    record_pin(&record)?;
    Ok(record)
}

/// Separate flat schema so old installation tools cannot mistake an offline
/// approval for their production format. Exact bytes and original permissions
/// survive rollback, including a prior absence of /etc/a22x/runtime.json.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Review {
    pub bytes: Vec<u8>,
    pub sha256: String,
}

struct Plan<'a> {
    intent: Intent<'a>,
    default_pin: &'a str,
    attempts: &'a str,
    version: &'a str,
    source: &'a str,
    before: &'a Record,
    after: &'a Record,
}

impl Plan<'_> {
    fn seal(&self, admission: &dyn Admission) -> Result<Review> {
        let id = admission.check(&self.intent)?;
        require(id != [0; 32], "admission-unknown")?;
        let bytes=format!(concat!(
            r#"{{"admission":"{}","after":"{}","attempts":"{}","before":"{}","#,
            r#""boot":"{}","default":"{}","receipt":"{}","schema":"a22x-next-boot-fixture-v1","#,
            r#""source":"{}","target":"{}","version":"{}"}}"#,"\n"),
            hex(&id)?,encode(self.after)?,self.attempts,encode(self.before)?,
            self.intent.boot_pin,self.default_pin,self.intent.running_receipt,
            self.source,self.intent.target_manifest,self.version).into_bytes();
        require(bytes.len() <= MAX_PLAN, "plan-size")?;
        Ok(Review {
            sha256: digest(&bytes)?,
            bytes,
        })
    }
}

fn reviewed(raw: &[u8], expected: &str, boot: &str) -> Result<(Record, Record)> {
    require(
        raw.len() <= MAX_PLAN && digest(raw)? == expected,
        "wrong-plan-digest",
    )?;
    let info = Fields::read(raw)?;
    require(
        info.text("schema")? == "a22x-next-boot-fixture-v1" && info.text("boot")? == boot,
        "bad-plan",
    )?;
    let before = decode(info.text("before")?)?;
    let after = decode(info.text("after")?)?;
    let target = bundle(info.text("target")?)?;
    let source = info.text("source")?;
    let version = match source {
        "boot" if target.manifest == boot => target.version.to_owned(),
        "package" => format!("{}-4~debian13", target.version),
        _ => return Err("bad-plan-source"),
    };
    let mut canonical = String::from("{");
    for (i, key) in [
        "admission",
        "after",
        "attempts",
        "before",
        "boot",
        "default",
        "receipt",
        "schema",
        "source",
        "target",
        "version",
    ]
    .iter()
    .enumerate()
    {
        let value = info.text(key)?;
        match *key {
            "schema" | "source" | "before" | "after" => (),
            "version" => require(value == version, "bad-plan-version")?,
            _ => require(
                is_digest(value) && value.bytes().any(|b| b != b'0'),
                "bad-plan-pin",
            )?,
        }
        if i > 0 {
            canonical.push(',');
        }
        write!(canonical, r#""{key}":"{value}""#).map_err(|_| "plan-encoding")?;
    }
    canonical.push_str("}\n");
    require(
        canonical.as_bytes() == raw && before != after,
        "bad-plan-shape",
    )?;
    Ok((before, after))
}

/// A lab-only next-boot interface. It cannot run any selected executable.
/// Neither the root, the default choice nor admission is implicit.
pub struct Offline<'a> {
    root: Dir,
    boot: &'static Bundle,
    admission: &'a dyn Admission,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Inspection {
    pub receipt_sha256: String,
    pub running: Profile,
    pub preference_sha256: String,
}

impl<'a> Offline<'a> {
    pub fn open(path: &Path, boot_pin: &str, admission: &'a dyn Admission) -> Result<Self> {
        require(
            path.is_absolute() && path.parent().is_some(),
            "fixture-required",
        )?;
        // SAFETY: geteuid has no arguments.
        let root = Dir::open(path, unsafe { libc::geteuid() })?;
        let offline = Self {
            root,
            boot: bundle(boot_pin)?,
            admission,
        };
        offline.marked()?;
        Ok(offline)
    }

    fn marked(&self) -> Result<()> {
        require(
            self.root.read(LAB, 64, Some(0o600))? == LABEL
                && self.root.read(".a22x-selector-fixture", 96, Some(0o600))?
                    == b"synthetic-selector-inbox-v2\n",
            "fixture-required",
        )
    }

    fn idle(&self) -> Result<()> {
        self.root.ofono_idle()?;
        self.root.mm_idle()
    }

    fn attempts(&self) -> Result<String> {
        let raw = self.root.read(COUNT, 2, None)?;
        require(
            matches!(raw.strip_suffix(b"\n").unwrap_or(&raw), b"0" | b"1" | b"2"),
            "attempt-limit-or-unknown",
        )?;
        digest(&raw)
    }

    fn running(&self) -> Result<(String, Profile)> {
        self.marked()?;
        // These synthetic records match the fixture selector. A real system
        // requires independently admitted records and unit identities.
        let snapshot = Selector {
            root: &self.root,
            boot_pin: self.boot.manifest,
            media: [b"synthetic first\n", b"synthetic second\n"],
            native_units_verified: true,
            v2_dispatch_verified: true,
            mm_dispatch_verified: true,
            inbox_dispatch_verified: true,
            mm_idle: &|| self.idle(),
        }
        .verify()?;
        let active = Fields::read(&snapshot)?;
        let item = bundle(active.text("manifest_sha256")?)?;
        let mm = active.manager()?;
        let ofono = active.native()?;
        compatible(item, mm, ofono)?;
        require(
            active.text("version")? == item.version,
            "wrong-active-version",
        )?;
        Ok((
            digest(&snapshot)?,
            Profile::new(mm.is_some(), ofono.is_some(), active.flag("ofono")?),
        ))
    }

    pub fn inspect(&self) -> Result<Inspection> {
        let locked = Locked::new(&self.root)?;
        let (receipt_sha256, running) = self.running()?;
        let preference_sha256 = record_pin(&locked.current()?)?;
        Ok(Inspection {
            receipt_sha256,
            running,
            preference_sha256,
        })
    }

    fn target(&self, request: &Choice) -> Result<(&'static Bundle, &'static str, String)> {
        let boot = self.root.provider_dir(BOOT)?;
        let baseline = audit(&boot, self.boot.manifest, false)?;
        require(
            baseline.v2 && baseline.version == self.boot.version,
            "boot-incompatible",
        )?;
        let (dir, item, source, version) = match &request.package {
            None => (boot, self.boot, "boot", self.boot.version.to_owned()),
            Some(pin) => {
                let item = bundle(pin)?;
                let dir = self.root.provider_dir(PACKAGE)?;
                let selected = audit(&dir, item.manifest, false)?;
                require(
                    selected.v2 && selected.version == item.version,
                    "package-incompatible",
                )?;
                let version = package_version(&self.root, item)?;
                (dir, item, "package", version)
            }
        };
        let mm = request.manager.as_deref();
        let ofono = request.native.as_deref();
        compatible(item, mm, ofono)?;
        if let Some(pin) = mm {
            manager(&dir, pin, request.inbox, request.data)?;
        }
        if let Some(pin) = ofono {
            adapter(&dir, pin)?;
            dir.child("libexec")?
                .child("a22x-ofono")?
                .exact(&["component.json", "a22x-ofono-owner"])?;
        }
        // Even a default Python target must have no leftover selection tokens
        // in its source directory. Markers belong only to the active snapshot.
        for marker in [
            crate::MM_NATIVE,
            crate::INBOX_NATIVE,
            crate::DATA_NATIVE,
            crate::ENABLED,
            crate::NATIVE,
            "mm.cs.multi",
            "mm.mode.read",
            "mm.ofono.pair",
        ] {
            dir.absent(marker).map_err(|_| "source-marker")?;
        }
        Ok((item, source, version))
    }

    fn review(
        &self,
        locked: &Locked<'_>,
        phase: Phase,
        before: &Record,
        after: &Record,
    ) -> Result<Review> {
        self.idle()?;
        let (receipt, running) = self.running()?;
        let attempts = self.attempts()?;
        require(
            locked.current()? == *before && before != after,
            "stale-choice",
        )?;
        let default = self.root.read(DEFAULT, 1024, None)?;
        let fallback = Choice::parse(&default)?;
        require(
            fallback.package.is_none() && fallback.manager.is_none() && fallback.native.is_none(),
            "not-safe-boot",
        )?;
        let request = Choice::parse(if after.raw.is_empty() {
            &default
        } else {
            &after.raw
        })?;
        let target = Profile::from_choice(&request);
        let (item, source, version) = self.target(&request)?;
        let mm = request.manager.as_deref();
        let ofono = request.native.as_deref();
        let intent = Intent {
            phase,
            running,
            target,
            boot_pin: self.boot.manifest,
            running_receipt: &receipt,
            target_manifest: item.manifest,
            mm,
            ofono,
        };
        let sealed = Plan {
            intent,
            default_pin: &digest(&default)?,
            attempts: &attempts,
            version: &version,
            source,
            before,
            after,
        }
        .seal(self.admission)?;
        if phase == Phase::Publish {
            // A re-evaluation can observe a different owner. Check the target,
            // source and all five markers again after the external handover.
            require(
                self.running()? == (receipt, running)
                    && self.root.read(DEFAULT, 1024, None)? == default
                    && self.target(&request)? == (item, source, version),
                "handover-changed",
            )?;
        }
        self.idle()?;
        require(
            locked.current()? == *before && self.attempts()? == attempts,
            "handover-changed",
        )?;
        Ok(sealed)
    }

    /// Build a review without creating a preference or a directory.
    /// For an absent preference pass the exact word "absent".
    pub fn dry_run(&self, previous: &str, request: &[u8]) -> Result<Review> {
        require(!request.is_empty() && request.len() <= 1024, "choice-size")?;
        let locked = Locked::new(&self.root)?;
        let before = locked.current()?;
        require(record_pin(&before)? == previous, "stale-choice")?;
        let after = Record {
            raw: request.to_vec(),
            mode: 0o600,
        };
        self.review(&locked, Phase::Review, &before, &after)
    }

    /// Restoration itself is a dry run. The caller must review the new
    /// direction and explicitly apply the new digest, just as on entry.
    pub fn restore(&self, raw: &[u8], expected: &str) -> Result<Review> {
        let (before, after) = reviewed(raw, expected, self.boot.manifest)?;
        let locked = Locked::new(&self.root)?;
        require(locked.current()? == after, "stale-choice")?;
        self.review(&locked, Phase::Review, &after, &before)
    }

    /// No implicit retries. An uncertain final sync requires inspection.
    pub fn apply(&self, raw: &[u8], expected: &str) -> Result<()> {
        let (before, after) = reviewed(raw, expected, self.boot.manifest)?;
        let locked = Locked::new(&self.root)?;
        let fresh = |phase| {
            let latest = self.review(&locked, phase, &before, &after)?;
            require(latest.bytes == raw, "plan-changed")
        };
        fresh(Phase::Commit)?;
        locked.publish(&before, &after, || fresh(Phase::Publish))
    }
}

#[cfg(test)]
#[path = "next_tests.rs"]
mod tests;
