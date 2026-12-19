#!/usr/bin/env bash
# Run in the crate root with the archived Rust dependencies and Python oracles.
set -euo pipefail
export CARGO_NET_OFFLINE=true
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-"$PWD/target"}"
export TMPDIR="${TMPDIR:-"$CARGO_TARGET_DIR/profile-tests-tmp"}"
mkdir -p "$TMPDIR"
flags=(--offline --locked -j1)
case "${CARGO_BUILD_TARGET:-host}" in
    host)
        target="$CARGO_TARGET_DIR/release"
        runner=()
        cargo fmt -- --check
        cargo clippy "${flags[@]}" --all-targets -- -D warnings
        cargo test "${flags[@]}"
        ;;
    aarch64-unknown-linux-gnu)
        target="$CARGO_TARGET_DIR/$CARGO_BUILD_TARGET/release"
        runner=(qemu-aarch64 -L "${PKG_CONFIG_SYSROOT_DIR:?cross sysroot required}")
        cargo test "${flags[@]}" --lib --tests
        ;;
    *) echo "Unsupported offline target" >&2; exit 2 ;;
esac
cargo build "${flags[@]}" --release --lib --example primary_oracle
cargo tree --offline --locked -e normal
sha256sum "$target/liba22x_profile_primary.rlib" "$target/examples/primary_oracle"
wc -c "$target/liba22x_profile_primary.rlib" "$target/examples/primary_oracle"
readelf -d "$target/examples/primary_oracle" | grep NEEDED
python3 -B -I -S tests/reference.py |
    python3 -B -I -S -c '
import resource, subprocess, sys
subprocess.run(sys.argv[1:], check=True)
stats=resource.getrusage(resource.RUSAGE_CHILDREN)
print(f"probe user_s={stats.ru_utime:.6f} sys_s={stats.ru_stime:.6f} maxrss_kib={stats.ru_maxrss}")
' "${runner[@]}" "$target/examples/primary_oracle"
