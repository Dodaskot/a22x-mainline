#!/bin/sh
# GNOME Calls 48.2-1 with the optional A22x audio route control.
set -eu
[ "$#" = 4 ] || exit 2
provider=$(realpath -- "$1")
dsc=$(realpath -- "$2")
work=$(realpath -m -- "$3")
out=$(realpath -m -- "$4")
here=$(dirname "$(realpath -- "$0")")
check () {
    got=$(sha256sum < "$2")
    [ "$1" = "$(echo "$got" | cut -d' ' -f1)" ] || exit 1
}
check a37a505cf9c8fd6e1d02c27f5b1d9ec6151c9f3e263c3571d3146080a38f33f1 "$here/build-ui.sh"
sh "$here/build-ui.sh" "$provider" "$here" "$dsc" "$work" "$out"
check c4cc11d40b619900e54ed272d116c9cc4a55a17034ee3bb239c8679423b03ad1 "$out/libmm.so"
check f1812df6fbd66f90589b7c40eef1195ff8daef6189795758dc5a72f039788a19 "$out/gnome-calls"
mv "$out/libmm.so" "$out/libmm-before-d16.so"
mv "$out/gnome-calls" "$out/gnome-calls-before-d16"
cd "$work/source"
SOURCE_DATE_EPOCH=$(dpkg-parsechangelog -STimestamp)
export SOURCE_DATE_EPOCH
check 26e5802081a0a4bdd6dcbac14c459affee4966345e83cd308774a4491ba0fc8d "$here/0007-mm-a22x-audio.patch"
check 0e5743f79c4b0e366fc0d6b3c616273f0c8c6360b9dbcc128104fa847265e669 "$here/0008-calls-a22x-audio.patch"
for patchname in 0007-mm-a22x-audio.patch 0008-calls-a22x-audio.patch; do
    patch --fuzz=0 --forward --batch -p1 < "$here/$patchname"
done
check 9c0f3ed0c292c053594617f42b4e1312d1715e7c3dd309cb1cd1df473d629447 plugins/provider/mm/calls-mm-origin.c
check 09d55903fb5ea0982b7e0960dcec4b11748aac720dce04373bb29c7c8361f68f src/calls-ui-call-data.c
check df37c92004bfa94b65c97cc88bc6f12095e0ae9226769d506bf2cdb6dc6555a3 subprojects/libcall-ui/src/cui-call-display.c
check d6cb443cd93a4d249824777d4ec93ed4b8cec9b41702a4dcd1294c454463fe0c subprojects/libcall-ui/src/cui-call-display.ui
check 06dece4fb4b3d044e08792e213cce49af1649c3fffc1784020fb7ac4665b71e7 subprojects/libcall-ui/src/cui-a22x-audio.inc
ninja -C obj-aarch64-linux-gnu -j2 plugins/provider/mm/libmm.so src/gnome-calls
aarch64-linux-gnu-strip --strip-unneeded -o "$out/libmm.so" obj-aarch64-linux-gnu/plugins/provider/mm/libmm.so
aarch64-linux-gnu-strip --strip-unneeded -o "$out/gnome-calls" obj-aarch64-linux-gnu/src/gnome-calls
check 49b4507a51e7b46e724710c34a68769a62c5b2ebd1bf5867cea2a213fc3a16a0 "$out/libmm.so"
check 8a7f2998e9eb1b04bf87387d4b12166eea97463584438f26945c6a1b9da6b54b "$out/gnome-calls"
(cd "$out" && sha256sum libmm-baseline.so libmm-before-d12.so libmm-before-d9.so gnome-calls-before-d9 libmm-before-d16.so gnome-calls-before-d16 gnome-calls libmm.so > SHA256SUMS && sha256sum --check SHA256SUMS)
