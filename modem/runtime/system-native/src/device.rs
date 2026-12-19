// SPDX-License-Identifier: GPL-2.0-or-later
//! Start the modem only on the phone model it is written for. Nothing of one
//! unit is checked: the modem's files come from the phone's own partitions,
//! so every SM-A226B with any modem firmware is the same to this check.
use crate::{Result, files::Files};
use std::fs;

const COMPATIBLE: &str = "/proc/device-tree/compatible";
const MODEL: &[u8] = b"samsung,a22x";

pub fn check(files: &Files) -> Result<()> {
    verify(files).map_err(|e| format!("device-check: REFUSED: {e}"))?;
    println!("a22x-device-check: OK (SM-A226B)");
    Ok(())
}

fn verify(files: &Files) -> Result<()> {
    let compatible = fs::read(files.path(COMPATIBLE)).unwrap_or_default();
    if compatible.split(|b| *b == 0).any(|name| name == MODEL) {
        Ok(())
    } else {
        Err("unsupported device".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::testing::Tree;

    #[test]
    fn the_model_passes_whatever_the_unit() {
        let tree = Tree::new();
        tree.add(COMPATIBLE, b"samsung,a22x\0mediatek,mt6833\0");
        assert!(verify(&tree.files()).is_ok());
        // No eMMC identity, no modem partition, no binding file is needed.
        let other = Tree::new();
        other.add(COMPATIBLE, b"mediatek,mt6833\0samsung,a22x\0");
        assert!(verify(&other.files()).is_ok());
    }

    #[test]
    fn another_model_refuses() {
        for data in [
            &b"samsung,a22\0mediatek,mt6833\0"[..],
            b"samsung,a22x5g\0",
            b"samsung,a22x",
            b"",
        ] {
            let tree = Tree::new();
            tree.add(COMPATIBLE, data);
            let ok = verify(&tree.files()).is_ok();
            // Without the terminating NUL the last name still counts.
            assert_eq!(ok, data == b"samsung,a22x", "{data:?}");
        }
        assert!(verify(&Tree::new().files()).is_err(), "no device tree");
    }
}
