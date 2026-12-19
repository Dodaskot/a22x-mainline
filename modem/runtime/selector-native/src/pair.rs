// SPDX-License-Identifier: GPL-2.0-or-later
//! Review-only profile. The production selector has no approved pairs.
//! No path, package preference or component may expand this table at runtime.

struct Reviewed {
    version: &'static str,
    userspace: &'static str,
    manager: &'static str,
    adapter: &'static str,
}

// Include only the three synthetic hashes produced by tests/pair_profile.py.
// In particular, --all-features must not introduce a production selection.
const APPROVED: &[Reviewed] = &[
    #[cfg(all(
        feature = "pair-fixture",
        not(any(feature = "standalone", feature = "legacy-writer"))
    ))]
    Reviewed {
        version: "0.2.1+rust.13",
        userspace: "8fa71af68b9eafe4de3dfc35155584374307f6e357c1203ed4915b6d7fe938db",
        manager: "3d6a9b260b21bb72e55c52f2c4f9065d5e8742cd167db658930c54a4b857ade9",
        adapter: "ebb40524afba27c44cace4806656251f09d9d9405ef7577e7255075698b90bf5",
    },
];

pub(crate) fn manager(pin: &str) -> bool {
    APPROVED.iter().any(|entry| entry.manager == pin)
}

pub(crate) fn allowed(version: &str, userspace: &str, mm: &str, adapter: Option<&str>) -> bool {
    // All previous MM profiles remain single-owner. A paired-capable MM
    // needs an approved userspace even when the adapter was not requested.
    if !manager(mm) {
        return adapter.is_none();
    }
    APPROVED.iter().any(|entry| {
        entry.version == version
            && entry.userspace == userspace
            && entry.manager == mm
            && adapter.is_none_or(|pin| pin == entry.adapter)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs_are_absent_from_shipping_builds() {
        assert_eq!(
            APPROVED.len(),
            usize::from(cfg!(all(
                feature = "pair-fixture",
                not(any(feature = "standalone", feature = "legacy-writer"))
            )))
        );
        assert!(!allowed(
            "0.2.1+rust.13",
            "not-reviewed",
            "not-reviewed",
            Some("not-reviewed")
        ));
        assert!(allowed("earlier", "old", "old", None));
    }
}
