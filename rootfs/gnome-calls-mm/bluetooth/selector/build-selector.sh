#!/bin/sh
# Build the optional selector change on top of the exact D16 application.
set -eu
[ "$#" = 3 ] || exit 2
work=$(realpath -- "$1")
previous=$(realpath -- "$2")
out=$(realpath -m -- "$3")
here=$(dirname "$(realpath -- "$0")")
check () {
    got=$(sha256sum < "$2")
    [ "$1" = "$(echo "$got" | cut -d' ' -f1)" ] || exit 1
}
check ecb929ec0428cfdaec1fa73ca754a254c78f50089187ec188d99ed6b3bafe53a "$here/../build-bt.sh"
check 4d263e87789e711fdf4cb56f88f2643f436cbdcfa7482047439d11ee9b395744 "$here/0009-calls-selector.patch"
check 8a7f2998e9eb1b04bf87387d4b12166eea97463584438f26945c6a1b9da6b54b "$previous/gnome-calls"
check 49b4507a51e7b46e724710c34a68769a62c5b2ebd1bf5867cea2a213fc3a16a0 "$previous/libmm.so"
check 6df792bd3c9f31376d6d913ab8fa9713b1fe68664d1cbf7ff5b51c0203394ab7 "$previous/SHA256SUMS"
(cd "$previous" && sha256sum --check SHA256SUMS)
mkdir -- "$out"
cd "$work/source"
SOURCE_DATE_EPOCH=$(dpkg-parsechangelog -STimestamp)
export SOURCE_DATE_EPOCH
check 12e2ae681b04b5e3496079fd4aaecd6114ccaca920b742c2b0aa76a7ee21ec4b src/calls-call-selector-item.c
patch --fuzz=0 --forward --batch -p1 < "$here/0009-calls-selector.patch"
check 4ebfd7a657ad8c6dc29e5196e42f988e7179d8108234e380aff30bd0ff93bfdf src/calls-call-selector-item.c
ninja -C obj-aarch64-linux-gnu -j2 plugins/provider/mm/libmm.so src/gnome-calls
aarch64-linux-gnu-strip --strip-unneeded -o "$out/libmm.so" obj-aarch64-linux-gnu/plugins/provider/mm/libmm.so
cmp "$out/libmm.so" "$previous/libmm.so"
aarch64-linux-gnu-strip --strip-unneeded -o "$out/gnome-calls" obj-aarch64-linux-gnu/src/gnome-calls
check 5733554de171d6332cd89796bf4c953086c3bd0d625080ce7d99649c8528c65c "$out/gnome-calls"
cp "$previous/gnome-calls" "$out/gnome-calls-before-selector"
for f in libmm-baseline.so libmm-before-d12.so libmm-before-d9.so gnome-calls-before-d9 libmm-before-d16.so gnome-calls-before-d16; do
    cp "$previous/$f" "$out/$f"
done
cd "$out"
sha256sum libmm-baseline.so libmm-before-d12.so libmm-before-d9.so gnome-calls-before-d9 libmm-before-d16.so gnome-calls-before-d16 gnome-calls-before-selector gnome-calls libmm.so > SHA256SUMS
sha256sum --check SHA256SUMS
