#!/bin/bash
# The 18 programs of the A22x modem stack, statically linked for aarch64 with musl.
# Needs: a Rust toolchain with the aarch64-unknown-linux-musl target, clang and llvm-ar,
# rust-lld, and the musl 1.2.5 headers (MUSL_INCLUDE). libdbus is built from the crate's
# vendored sources. Output: $CARGO_TARGET_DIR/aarch64-unknown-linux-musl/release
set -eu
M=$(cd "$(dirname "$0")/.." && pwd)
R=$M/services; RT=$M/runtime
: "${MUSL_INCLUDE:?set MUSL_INCLUDE to the musl 1.2.5 include directory}"
export CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$M/target}
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=${RUST_LLD:-rust-lld}
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="-C linker-flavor=ld.lld -C link-self-contained=yes -C target-feature=+crt-static"
# libdbus from the crate's vendored sources: clang with the musl headers (musl 1.2.5, signature checked).
export CC_aarch64_unknown_linux_musl=clang AR_aarch64_unknown_linux_musl=llvm-ar
export CFLAGS_aarch64_unknown_linux_musl="--target=aarch64-linux-musl -nostdinc -isystem $(clang -print-resource-dir)/include -isystem $MUSL_INCLUDE"
b() { cargo build --release --locked --target aarch64-unknown-linux-musl "$@"; }
b --manifest-path $RT/runtime-native/Cargo.toml --bins
b --manifest-path $RT/modem-start-native/Cargo.toml --bins
b --manifest-path $RT/system-native/Cargo.toml --bins
b --manifest-path $RT/ofono-ready-native/Cargo.toml --bins
b --manifest-path $RT/conn-selector-native/Cargo.toml --bins
b --manifest-path $R/native/mm-daemon/Cargo.toml --bin a22x-modemd --no-default-features --features service
b --manifest-path $R/native/Cargo.toml --bin a22x-ofono-owner --features ofono-owner
b --manifest-path $R/native/Cargo.toml --bin a22x-callaudio --features call-audio
b --manifest-path $R/voice-native/Cargo.toml --bin a22x-voice
b --manifest-path $R/ims-net-native/Cargo.toml --bin a22x-ims-net
b --manifest-path $R/ims-worker/Cargo.toml --bins
b --manifest-path $RT/layout-native/Cargo.toml --bins
b --manifest-path $RT/selector-native/Cargo.toml --bin a22x-sms-writer --features legacy-writer
b --manifest-path $R/native/Cargo.toml --bin a22x-sim --features sim-collector
b --manifest-path $R/notify-native/Cargo.toml --bins
b --manifest-path $R/sim-watchdog/Cargo.toml --bins
b --manifest-path $R/hfp-select/Cargo.toml --bins
O=$CARGO_TARGET_DIR/aarch64-unknown-linux-musl/release
for f in a22x-runtime a22x-mm-launch a22x-modem a22x-system a22x-ofono-ready a22x-conn-select a22x-modemd a22x-ofono-owner a22x-callaudio a22x-voice a22x-ims-net a22x-ims a22x-layout a22x-sms-writer a22x-sim a22x-notify a22x-sim2-kick hfp-select; do
  printf '%-20s %s\n' "$f" "$(file -b $O/$f | grep -oE '(statically|dynamically) linked')"
done
