#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-or-later
# Run only non-device tests. The production binary runs inside bubblewrap.
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_BUILD_JOBS=2 CARGO_NET_OFFLINE=true
source ./release-env.sh
target=()
qemu=()
case $# in
    0) ;;
    1)
        sysroot=$(realpath -e "$1")
        target=(--target aarch64-unknown-linux-gnu)
        qemu=(--arm64-sysroot "$sysroot")
        export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER="qemu-aarch64 -L $sysroot"
        ;;
    *) printf 'usage: bash tests/verify.sh [aarch64-sysroot]\n' >&2; exit 2 ;;
esac
out=$(mktemp -d)
trap 'rm -f -- "$out"/{artifacts,release}; rmdir -- "$out"' EXIT
python3 -IB tests/python_oracle.py
cargo test --locked --offline "${target[@]}" -- --test-threads=1
cargo test --locked --offline "${target[@]}" --no-run --message-format json > "$out/artifacts"
python3 -IB tests/private_bus.py "$out/artifacts" "${qemu[@]}"
cargo build --locked --offline "${target[@]}" --release --message-format json > "$out/release"
binary=$(python3 -IB - "$out/release" <<'PY'
import json
import sys
with open(sys.argv[1]) as stream:
    path, = [item["executable"] for item in map(json.loads, stream)
             if item.get("executable") and item["target"]["name"] == "a22x-voice"]
print(path)
PY
)
python3 -IB tests/isolated_elf.py "$binary" "${qemu[@]}"
# The workers start this ELF again by its path, which needs the native target.
[ ${#qemu[@]} -gt 0 ] || python3 -IB tests/ear_session.py "$binary"
stat -c 'ELF bytes %s mode %a' "$binary"
sha256sum Cargo.lock "$binary"
readelf -W -h "$binary" | grep -E 'Type:|Machine:'
readelf -W -d "$binary" | grep 'NEEDED'
if readelf -W -d "$binary" | grep -E 'RPATH|RUNPATH'; then exit 1; fi
python3 -IB - "$binary" <<'PY'
from pathlib import Path
import os
import sys
elf = Path(sys.argv[1]).read_bytes()
for marker in [b"/home/", b"/Users/", str(Path.cwd()).encode(),
               str(Path(os.environ.get("CARGO_HOME", "~/.cargo")).expanduser().resolve()).encode()]:
    if len(marker) > 1 and marker in elf:
        raise SystemExit("private build path in release ELF")
print("PASS no local build paths")
PY
