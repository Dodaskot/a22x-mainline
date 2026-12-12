#!/bin/sh
# Build the ModemManager provider with the Debian Calls 48.2-1 arm64 ABI.
set -eu

if [ "$#" -ne 3 ]; then
    echo "Usage: sh build.sh gnome-calls_48.2-1.dsc new-work-directory new-output-directory" >&2
    exit 2
fi
dsc=$(realpath -- "$1")
work=$(realpath -m -- "$2")
output=$(realpath -m -- "$3")
patches=$(dirname "$(realpath -- "$0")")/patches
sources=$(dirname "$dsc")

verify() {
    actual=$(sha256sum < "$2")
    if [ "${actual%% *}" != "$1" ]; then
        echo "SHA-256 mismatch for $(basename "$2")" >&2
        exit 1
    fi
}

verify 90ab8f2e7461732dda1aee1db70e3c01f5889c7ec28a4392c4ac4a3224e0b8a6 "$dsc"
verify d18abd956236ffb1e50f0dbb00e4e881f627efeceb4937b32564b105779a03f6 "$sources/gnome-calls_48.2.orig.tar.xz"
verify a1a225f40e348480c505e6214434f42930f2d19b0c45f15fcc3255ea0a7a3211 "$sources/gnome-calls_48.2-1.debian.tar.xz"
verify cc1c51909bce8bfdd56995a191dfb88274314392589b52de51285c80ff16aef5 "$patches/0001-mm-call-proxy-lifetime.patch"
verify e9ce2e134a92ff7ffead1f6a51f35722942629f7fa8af9df8f1f123b9be92cfe "$patches/0002-mm-skip-disconnected-secondary.patch"

mkdir -- "$work"
mkdir -- "$output"
cd "$work"
dpkg-source -x "$dsc" source
cd source

SOURCE_DATE_EPOCH=$(dpkg-parsechangelog -STimestamp)
export SOURCE_DATE_EPOCH
export DEB_BUILD_OPTIONS="nocheck parallel=4"
export DEB_BUILD_PROFILES="nocheck nodoc"
dpkg-architecture -aarm64 -c 'debian/rules override_dh_auto_configure'
builddir=obj-aarch64-linux-gnu
target=plugins/provider/mm/libmm.so

build_plugin() {
    ninja -C "$builddir" -j4 "$target"
    aarch64-linux-gnu-strip --strip-unneeded -o "$output/$1" "$builddir/$target"
}
build_plugin libmm-baseline.so
for change in 0001-mm-call-proxy-lifetime.patch 0002-mm-skip-disconnected-secondary.patch; do
    patch --fuzz=0 --forward -p1 < "$patches/$change"
done
verify 2064c9dba289e35ad26782fc43c5b4cb9b2d2f2f74ce29c0adc4f2bb291ec39b plugins/provider/mm/calls-mm-origin.c
build_plugin libmm.so
(cd "$output" && sha256sum libmm-baseline.so libmm.so > SHA256SUMS)
