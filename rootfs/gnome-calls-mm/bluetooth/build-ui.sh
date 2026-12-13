#!/bin/sh
# Additional GNOME Calls 48.2-1 changes, extending the verified D12 build.
set -eu
[ "$#" = 5 ] || exit 2
provider=$(realpath -- "$1")
base=$(realpath -- "$2")
dsc=$(realpath -- "$3")
work=$(realpath -m -- "$4")
out=$(realpath -m -- "$5")
here=$(dirname "$(realpath -- "$0")")
check () {
    got=$(sha256sum < "$2")
    [ "$1" = "$(echo "$got" | cut -d' ' -f1)" ] || exit 1
}
check 846abb0a1a06712bd2bafe72663d1fcdfc4bf0d8dc3a68d35fd0ab09c085f3f2 "$base/build-gnome-calls.sh"
sh "$base/build-gnome-calls.sh" "$provider" "$dsc" "$work" "$out"
check 666ab5c7db1b097527b5f645b61a81f4df112e3b2f447362e05c6f42c3f882c4 "$out/libmm.so"
check 1150b1222ed23c7f7a63dc337a1f8f5422d679952059bab582c5f05ec7c9cc72 "$out/gnome-calls"
mv "$out/libmm.so" "$out/libmm-before-d9.so"
mv "$out/gnome-calls" "$out/gnome-calls-before-d9"
cd "$work/source"
SOURCE_DATE_EPOCH=$(dpkg-parsechangelog -STimestamp)
export SOURCE_DATE_EPOCH

check 122db404c4b06b01a0748e77a748d96b3b099d95de850128609faa55c38f5a68 "$here/0005-mm-ussd.patch"
check 7c883fb7ba56f236b8754be03296228a939c7d9d21b60bfb8218fb3aa3db10ff "$here/0006-calls-ussd.patch"
for f in 0005-mm-ussd.patch 0006-calls-ussd.patch; do
    patch --fuzz=0 --forward --batch -p1 < "$here/$f"
done
check 5148bbc0e1dab6ae325352b8ffcbd086a4e3c4674754ae726ca544b377e046e2 plugins/provider/mm/calls-mm-origin.c
check aa2dafbde8dbcfa0868d7b5e501b3c6eb05242cc748285f0c8a38b50a6828d6b src/calls-new-call-box.c
check 0ea129435a5e0fa33ac642f3e1c5da1cdbbf0757b839715ad069b9ce302d4807 src/calls-new-call-box.h
check cf8c1b57191b00395b8de6cea3474dd60f0d6b5b2361575bdaf6e06fce6c4f3c src/calls-main-window.c
ninja -C obj-aarch64-linux-gnu -j2 plugins/provider/mm/libmm.so src/gnome-calls
aarch64-linux-gnu-strip --strip-unneeded -o "$out/libmm.so" obj-aarch64-linux-gnu/plugins/provider/mm/libmm.so
aarch64-linux-gnu-strip --strip-unneeded -o "$out/gnome-calls" obj-aarch64-linux-gnu/src/gnome-calls
check c4cc11d40b619900e54ed272d116c9cc4a55a17034ee3bb239c8679423b03ad1 "$out/libmm.so"
check f1812df6fbd66f90589b7c40eef1195ff8daef6189795758dc5a72f039788a19 "$out/gnome-calls"
(cd "$out" && sha256sum libmm-baseline.so libmm-before-d12.so libmm-before-d9.so gnome-calls-before-d9 gnome-calls libmm.so > SHA256SUMS && sha256sum --check SHA256SUMS)
