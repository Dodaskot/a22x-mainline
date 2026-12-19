#!/usr/bin/env bash
# Run from the crate root. All test DSOs and temporary XML stay off the system paths.
set -euo pipefail
export CARGO_NET_OFFLINE=true
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-"$PWD/target"}"
export EVIDENCE="${EVIDENCE:-"$CARGO_TARGET_DIR/dialplan-check"}"
mkdir -p "$EVIDENCE/host-eds"
cargo_flags=(--offline --locked -j1)
cc -shared -fPIC -O2 -Wall -Wextra -Werror tests/fixtures/eds.c \
    -o "$EVIDENCE/host-eds/libebook-contacts-1.2.so.4"

case "${CARGO_BUILD_TARGET:-host}" in
    host)
        target="$CARGO_TARGET_DIR/release"
        runner=()
        eds_runner=(env LD_LIBRARY_PATH="$EVIDENCE/host-eds")
        cargo test "${cargo_flags[@]}"
        cargo clippy "${cargo_flags[@]}" --all-targets -- -D warnings
        ;;
    aarch64-unknown-linux-gnu)
        target="$CARGO_TARGET_DIR/$CARGO_BUILD_TARGET/release"
        runner=(qemu-aarch64 -L "${PKG_CONFIG_SYSROOT_DIR:?cross sysroot required}")
        mkdir -p "$EVIDENCE/arm64-eds"
        aarch64-linux-gnu-gcc -shared -fPIC -O2 -Wall -Wextra -Werror -DTEST_GLIB \
            tests/fixtures/eds.c -o "$EVIDENCE/arm64-eds/libebook-contacts-1.2.so.4"
        ln -sf libebook-contacts-1.2.so.4 "$EVIDENCE/arm64-eds/libglib-2.0.so.0"
        eds_runner=("${runner[@]}" -E LD_LIBRARY_PATH="$EVIDENCE/arm64-eds")
        cargo test "${cargo_flags[@]}" --lib --tests
        ;;
    *) echo "Unsupported test target" >&2; exit 2 ;;
esac
cargo build "${cargo_flags[@]}" --release --lib --examples
cargo tree --offline --locked -e normal
sha256sum "$target/libims_dialplan.rlib" "$target/examples/differential"
wc -c "$target/libims_dialplan.rlib" "$target/examples/differential"
readelf -d "$target/examples/differential" | grep NEEDED
"${runner[@]}" "$target/examples/measure"

reference=(python3 -I -B -S tests/reference.py)
LD_LIBRARY_PATH="$EVIDENCE/host-eds" "${reference[@]}" |
    "${eds_runner[@]}" "$target/examples/differential" --require-format

if [[ "${CHECK_NO_EDS:-0}" == 1 ]]; then
    "${reference[@]}" | "${runner[@]}" "$target/examples/differential" --require-unavailable
fi

# Optional validation with host libphonenumber through a test-only EDS adapter.
if [[ "${CARGO_BUILD_TARGET:-host}" == host && "${CHECK_LIBPHONENUMBER:-0}" == 1 ]]; then
    mkdir -p "$EVIDENCE/host-phone"
    c++ -std=c++17 -O2 -Wall -Wextra -Werror -fPIC -shared tests/fixtures/phone.cc \
        -lphonenumber -o "$EVIDENCE/host-phone/libebook-contacts-1.2.so.4"
    LD_LIBRARY_PATH="$EVIDENCE/host-phone" "${reference[@]}" |
        LD_LIBRARY_PATH="$EVIDENCE/host-phone" "$target/examples/differential" --require-format
fi
