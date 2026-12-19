// SPDX-License-Identifier: GPL-2.0-or-later
#![forbid(unsafe_code)]
use a22x_admission_native::sha256;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../mm-launch-native/src/generation.rs");
    let source = include_bytes!("../mm-launch-native/src/generation.rs");
    let actual: String = sha256(source.to_vec())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(
        actual, "d806e42696a4600fd9de7b3c5a435d65204303a2ef9928819c479482d5ea2f78",
        "the R1 reader changed; requalify its contract before packaging"
    );
    println!("cargo:rustc-env=A22X_READER_SOURCE={actual}");
}
