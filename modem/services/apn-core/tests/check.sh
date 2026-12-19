#!/usr/bin/env bash
# Run from the crate root. Python executes a strict AST allowlist on fixtures only.
set -euo pipefail
export CARGO_NET_OFFLINE=true
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-"$PWD/target"}"
export EVIDENCE="${EVIDENCE:-"$CARGO_TARGET_DIR/apn-check"}"
mkdir -p "$EVIDENCE"
cargo_flags=(--offline --locked -j1)
case "${CARGO_BUILD_TARGET:-host}" in
    host)
        target="$CARGO_TARGET_DIR/release"
        runner=()
        cargo fmt -- --check
        cargo test "${cargo_flags[@]}"
        cargo clippy "${cargo_flags[@]}" --all-targets -- -D warnings
        ;;
    aarch64-unknown-linux-gnu)
        target="$CARGO_TARGET_DIR/$CARGO_BUILD_TARGET/release"
        runner=(qemu-aarch64 -L "${PKG_CONFIG_SYSROOT_DIR:?cross sysroot required}")
        cargo test "${cargo_flags[@]}" --lib --tests
        ;;
    *) echo "Unsupported test target" >&2; exit 2 ;;
esac
cargo build "${cargo_flags[@]}" --release --lib --example apn_differential
cargo tree --offline --locked -e normal
sha256sum "$target/libapn_core.rlib" "$target/examples/apn_differential"
wc -c "$target/libapn_core.rlib" "$target/examples/apn_differential"
readelf -d "$target/examples/apn_differential" | grep NEEDED
python3 -I -B -S tests/reference.py |
    python3 -I -B -S -c '
import resource, subprocess, sys
subprocess.run(sys.argv[1:], check=True)
stats = resource.getrusage(resource.RUSAGE_CHILDREN)
print(f"probe user_s={stats.ru_utime:.6f} sys_s={stats.ru_stime:.6f} maxrss_kib={stats.ru_maxrss}")
' "${runner[@]}" "$target/examples/apn_differential"
