#!/bin/sh
# Extend the A22x 48.2 provider build in a clean Debian arm64 cross-build environment.
set -eu
if [ "$#" != 4 ]; then
    echo "Usage: sh build-gnome-calls.sh gnome-calls-mm gnome-calls_48.2-1.dsc new-work-dir new-output-dir" >&2
    exit 2
fi
provider=$(realpath -- "$1")
dsc=$(realpath -- "$2")
work=$(realpath -m -- "$3")
out=$(realpath -m -- "$4")
patches=$(dirname "$(realpath -- "$0")")
verify() {
    got=$(sha256sum < "$2")
    if [ "${got%% *}" != "$1" ]; then
        echo "SHA-256 mismatch for $(basename "$2")" >&2
        exit 1
    fi
}
verify d3d32780e38d63dd6358c8d859f9123ea4beb0fb77785e35d3a8372e4266e21a "$provider/build.sh"
verify 3062255ed543d68aae2f8defd8cf8fe1c94b9bbe06b635c9f9b52245d40c9336 "$patches/0003-mm-managed-waiting.patch"
verify e304912cf6a578dd467c7e562b0c301573a3fa746b23c0c7c9ee4a4e7f6cb3ec "$patches/0004-calls-hold-controls.patch"
# Checks the .dsc, tarballs and the first two patches, then builds them.
sh "$provider/build.sh" "$dsc" "$work" "$out"
mv "$out/libmm.so" "$out/libmm-before-d12.so"
cd "$work/source"
SOURCE_DATE_EPOCH=$(dpkg-parsechangelog -STimestamp)
export SOURCE_DATE_EPOCH
for change in 0003-mm-managed-waiting.patch 0004-calls-hold-controls.patch; do
    patch --fuzz=0 --forward -p1 < "$patches/$change"
done
verify 67e6b0177c05279482cb26a4e875e155c414b6bd87cd72de7315625799d96442 plugins/provider/mm/calls-mm-origin.c
verify 4b4f25b0cfaaf2ae4c0cf470440e44cf65ef248015b3b8eff8be513d5bd15475 src/calls-ui-call-data.c
verify 80ea329f6a704e79c22ba8d613e54aa8e8de2efc34206c726908b376294a7a24 src/calls-call-window.c
verify cb17df6efc3ce7464f95cd481ea4f88e9fbea997205a106d315e100c9fc5a5d6 subprojects/libcall-ui/src/cui-call-display.c
builddir=obj-aarch64-linux-gnu
ninja -C "$builddir" -j2 plugins/provider/mm/libmm.so src/gnome-calls
aarch64-linux-gnu-strip --strip-unneeded -o "$out/libmm.so" "$builddir/plugins/provider/mm/libmm.so"
aarch64-linux-gnu-strip --strip-unneeded -o "$out/gnome-calls" "$builddir/src/gnome-calls"
(cd "$out" && sha256sum libmm-baseline.so libmm-before-d12.so libmm.so gnome-calls > SHA256SUMS && sha256sum -c SHA256SUMS)
