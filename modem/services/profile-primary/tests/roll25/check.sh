#!/usr/bin/env bash
# Use only the local E-rust offline toolchain and a disposable archived MM tree.
set -euo pipefail
programs=$(cd -- "$(dirname -- "$0")" && pwd -P)
role=$programs
while [[ $role != / && ! -f $role/../env.sh ]]; do role=$(dirname -- "$role"); done
[[ $role != / && ${role##*/} == dialplan ]]
source "$role/../env.sh" dialplan
[[ $R == "$role" && $R == /home/* ]]
worktree="$R/primary-roll25"
revision=18ba908eff64138648a7b5d50a6e4dcbbb35c590
if grep -q '^fn verify_presence_edges(' "$programs/verify_primary.rs"; then
    revision=17301684cd74f87f94540ce01ac1910aeda62a1a
fi
reference=17a5639100a1e45840d5b123717a8368f648749d
module=packaging/a22x/modem-userspace/root-usr/lib/a22x/lib/a22x-d17-auto-v1/a22x-modemd.py
export TMPDIR="$R/evidence/tmp"
mkdir -p "$TMPDIR"
export CARGO_TARGET_DIR="$R/target/roll25"
export EVIDENCE
EVIDENCE=$(mktemp -d "$R/evidence/replay.XXXXXXXX")
export RUNNER="$EVIDENCE/overlay/packaging/a22x/native/roll25-offline"
echo "$revision $EVIDENCE"
mkdir -p "$EVIDENCE/overlay"
git -C "$worktree" archive "$revision" packaging/a22x | tar -xf - -C "$EVIDENCE/overlay"
git -C "$worktree" show "$reference:$module" > "$EVIDENCE/reference.py"
python3 -B -I -S "$programs/oracle.py" "$EVIDENCE/reference.py" > "$EVIDENCE/python.tsv"
python3 -B -I -S "$programs/prepare.py" > "$EVIDENCE/source-prefix.tsv"
cd "$RUNNER"
cargo check --offline --features service --tests -j1 > "$EVIDENCE/check.log" 2>&1
cargo clippy --locked --offline --features service --bin roll25-offline --tests -j1 -- -D warnings > "$EVIDENCE/clippy.log" 2>&1
for arch in host arm64; do
    if [[ $arch == arm64 ]]; then
        rust_arm64
        export RUSTFLAGS="${RUSTFLAGS:-} -Clink-arg=-Wl,-rpath-link,$PKG_CONFIG_SYSROOT_DIR/usr/lib/aarch64-linux-gnu"
        export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER="qemu-aarch64 -L $PKG_CONFIG_SYSROOT_DIR -E LD_LIBRARY_PATH=/usr/lib/aarch64-linux-gnu"
    fi
    log="$EVIDENCE/$arch.log"
    # Compile before creating the private endpoint. Only tests use the endpoint.
    cargo test --no-run --locked --offline --features service --bin roll25-offline -j1 > "$EVIDENCE/$arch-build.log" 2>&1
    python3 -B -I -S "$programs/private_bus.py" cargo test --locked --offline --features service --bin roll25-offline -j1 verify_ -- --test-threads=1 --nocapture > "$log" 2>&1
    tail -2 "$log"
done
cd "$worktree/packaging/a22x"
python3 -B -I -S "$programs/map.py" "$EVIDENCE" "$revision"
if [[ -f $programs/mapping.json ]]; then
    cmp "$programs/mapping.json" "$EVIDENCE/mapping.json"
fi
