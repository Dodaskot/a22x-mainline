# SPDX-License-Identifier: GPL-2.0-or-later
# Source this file in the crate root before building a distributable ELF.
# Preserve the target's linker arguments. Rust panic locations can include
# private Cargo registry paths even when debug sections have been stripped.
voice_cargo=$(realpath -e "${CARGO_HOME:-$HOME/.cargo}")
voice_src=$(pwd -P)
voice_map="--remap-path-prefix=$voice_cargo=/cargo --remap-path-prefix=$voice_src=/src/a22x-voice"
if [[ -n ${CARGO_ENCODED_RUSTFLAGS:-} ]]; then
    export CARGO_ENCODED_RUSTFLAGS="$CARGO_ENCODED_RUSTFLAGS"$'\x1f'"--remap-path-prefix=$voice_cargo=/cargo"$'\x1f'"--remap-path-prefix=$voice_src=/src/a22x-voice"
elif [[ -n ${RUSTFLAGS:-} ]]; then
    export RUSTFLAGS="$RUSTFLAGS $voice_map"
else
    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS:-} $voice_map"
    export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS="${CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS:-} $voice_map"
fi
unset voice_cargo voice_src voice_map
