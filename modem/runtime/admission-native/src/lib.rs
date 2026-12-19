// SPDX-License-Identifier: GPL-2.0-or-later
//! Pure decisions for an independent collector. All facts belong to a single
//! capture. Missing observations must fail collection or use the unknown
//! variants. This library never launches, modifies, or contacts a service.
//! A next-boot digest is not a permission to invoke the live adapter.
// Only armv8 allows itself CPU instructions behind their feature check.
#![deny(unsafe_code)]

mod armv8;
mod bus;
mod digest;
/// Type-wide drop-ins of the distribution. Collectors apply it; a view
/// handed to these checks carries only our own drop-ins.
pub mod drop_in;
mod handover;
mod pair;
mod units;

pub use bus::*;
use digest::Transcript;
pub use digest::{sha256, sha256_blocks, sha256_stream};
pub use handover::*;
pub use pair::*;
pub use units::*;

pub type Result<T> = core::result::Result<T, &'static str>;
pub type Digest = [u8; 32];

/// A refusal names its place in the journal (many checks share a reason).
#[track_caller]
fn require(condition: bool, reason: &'static str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        eprintln!(
            "a22x admission refused ({reason}) at {}",
            std::panic::Location::caller()
        );
        Err(reason)
    }
}

fn pin(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        && s.bytes().any(|b| b != b'0')
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Review,
    Commit,
    Publish,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Profile {
    PythonMm = 1,
    PythonBoth = 2,
    Adapter = 3,
    Manager = 4,
    Pair = 5,
}

impl Profile {
    fn manager(self) -> bool {
        matches!(self, Self::Manager | Self::Pair)
    }
    fn adapter(self) -> bool {
        matches!(self, Self::Adapter | Self::Pair)
    }
}

/// Mirrors selector-native::next_boot without linking the selector or its I/O.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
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

/// Independently pinned artifacts and their actual measured counterparts.
/// A zero digest means that the collector has no usable proof.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Seal {
    pub expected: Digest,
    pub measured: Digest,
}
impl Seal {
    fn verify(self, out: &mut Transcript, reason: &'static str) -> Result<()> {
        require(
            self.measured != [0; 32] && self.measured == self.expected,
            reason,
        )?;
        out.field(self.measured);
        Ok(())
    }
}

/// Read-only hashes of the verified selector, PID1 unit inventory, effective
/// D-Bus rules and platform guard. Never derived from the requested preference.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Inventory {
    pub selector: Seal,
    pub layout: Seal,
    pub policy: Seal,
    pub guard: Seal,
}
impl Inventory {
    fn verify(self, out: &mut Transcript) -> Result<()> {
        self.selector.verify(out, "wrong-selector")?;
        self.layout.verify(out, "wrong-unit-inventory")?;
        self.policy.verify(out, "wrong-loaded-policy")?;
        self.guard.verify(out, "wrong-platform-guard")
    }
}

/// The reviewed table mirrors selector-native/src/pair.rs at 688d79f.
/// Its only row is synthetic and disappears from all shipping profiles.
pub const FIXTURES: bool = cfg!(all(
    feature = "pair-fixture",
    not(any(feature = "standalone", feature = "legacy-writer"))
));
const MANIFEST: &str = "8fa71af68b9eafe4de3dfc35155584374307f6e357c1203ed4915b6d7fe938db";
const MANAGER: &str = "3d6a9b260b21bb72e55c52f2c4f9065d5e8742cd167db658930c54a4b857ade9";
const ADAPTER: &str = "ebb40524afba27c44cace4806656251f09d9d9405ef7577e7255075698b90bf5";

impl Intent<'_> {
    fn bind(&self, out: &mut Transcript) -> Result<()> {
        require(
            pin(self.boot_pin) && pin(self.running_receipt) && pin(self.target_manifest),
            "invalid-intent",
        )?;
        require(
            self.mm.is_some() == self.target.manager()
                && self.ofono.is_some() == self.target.adapter()
                && self.mm.is_none_or(pin)
                && self.ofono.is_none_or(pin),
            "wrong-components",
        )?;
        if self.target == Profile::Pair || self.mm == Some(MANAGER) {
            require(
                FIXTURES
                    && self.target_manifest == MANIFEST
                    && self.mm == Some(MANAGER)
                    && self.ofono.is_none_or(|o| o == ADAPTER),
                "unreviewed-pair",
            )?;
        }
        // Capture phase is verified by the collector on each call. Phase and
        // sample timestamps cannot enter the stable three-way commitment.
        out.field([self.running as u8, self.target as u8]);
        for s in [
            self.boot_pin,
            self.running_receipt,
            self.target_manifest,
            self.mm.unwrap_or_default(),
            self.ofono.unwrap_or_default(),
        ] {
            out.field(s);
        }
        Ok(())
    }
}

/// Stable run_ns from two independent generation reads. Line generations
/// belong to GetSnapshot and are not compared to this number.
pub fn generation(values: [u64; 2]) -> Result<u64> {
    require(
        values[0] != 0 && values[0] != u64::MAX && values[0] == values[1],
        "mm-generation",
    )?;
    Ok(values[0])
}
