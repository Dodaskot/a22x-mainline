# PCM 2 for A22x BOOT kernel 166

This optional ASoC patch connects the modem audio interface to the
`mt6833-mt6359` machine driver. The existing AFE driver provides the
bidirectional PCM 2 interface. The patch adds one back end with no user
PCM device, keeps the path available across suspend and requests immediate
power down when playback stops. The [HFP bridge](../../rootfs/a22x-audio/)
and a controller that selects the headset are separate components.

The reference build used the SM-A226B BOOT kernel. This directory leaves
the default BOOT and Recovery patch series unchanged. The change has been
compiled and verified offline. Audio through a physical headset, call
switching, suspend behaviour and standby current still require testing.

## Verify the source

Use Git, Python 3 and a local checkout of
[linux-a22x](https://github.com/Dodaskot/linux-a22x/tree/a22x-boot-kernel166)
containing commit `e9a60ea717bf720c6122136a78d097893e7fcb31`. From this
directory run

```sh
python3 -IB check.py /path/to/linux-a22x
```

The check reads that commit into a temporary index and writes new objects
to a temporary directory. It verifies the changed file and the complete
source tree, reverses the patch and compares the original tree again.
It leaves the checkout and its index unchanged. The expected output is
`909a37384eadcab3ec61e4e2c84e39a051de44a5`.

## Apply and reverse in a clean source checkout

Use a dedicated clean worktree at the exact commit above. Run these from
the same directory, setting `src` to the root of that worktree.

```sh
set -eu
src=/path/to/linux-a22x
test "$(git -C "$src" rev-parse HEAD)" = e9a60ea717bf720c6122136a78d097893e7fcb31
test -z "$(git -C "$src" status --porcelain)"
delta="$PWD/mt6833-mt6359-pcm2.patch"
python3 -IB check.py "$src"
git -C "$src" apply --check "$delta"
git -C "$src" apply "$delta"
```

## Build the driver

The reference build used LLVM 23.1.1 and the unchanged [BOOT
configuration](../config/a22x-boot-k166.config). Keep the source,
toolchain and output paths free of spaces. Use a new output directory
outside the kernel worktree. Adjust `llvm` to the directory containing
`clang` and `ld.lld`. The output is a built-in audio object.

```sh
set -eu
llvm=/path/to/llvm/bin
out=$(mktemp -d)
cp ../config/a22x-boot-k166.config "$out/.config"
build_a22x_pcm2() {
    make -C "$src" O="$out" ARCH=arm64 LLVM="$llvm/" \
        RUSTC=/nonexistent/a22x-rustc PAHOLE=/nonexistent/a22x-pahole \
        USERLDFLAGS=-nostdlib LOCALVERSION=+ KBUILD_BUILD_VERSION=167 \
        KBUILD_BUILD_USER=a22x KBUILD_BUILD_HOST=mainline-recovery \
        KBUILD_BUILD_TIMESTAMP='Sun Dec 13 00:47:40 UTC 2026' -j2 "$@"
}
build_a22x_pcm2 olddefconfig
cmp ../config/a22x-boot-k166.config "$out/.config"
build_a22x_pcm2 sound/soc/mediatek/mt8192/mt6833-mt6359.o
```

For a full kernel, use the same function in the same shell with
`build_a22x_pcm2 Image.gz modules` followed by
`build_a22x_pcm2 mediatek/mt6833-samsung-a22x-nfc-experimental.dtb`.
Allow enough storage for a full kernel build. Build identifiers may
depend on the toolchain and debug paths. The verified build kept the
board DTB, ramdisk and kernel configuration identical. The driver
has ten links, with the original nine descriptors preserved.

## Reverse the source change

To undo this source change before any other edits, keep the same shell
variables and run

```sh
git -C "$src" apply --reverse --check "$delta"
git -C "$src" apply --reverse "$delta"
test -z "$(git -C "$src" status --porcelain)"
```

## Device prerequisites

A matching kernel release string alone is insufficient. The modem
launcher and five modules check the full build version, including the
timestamp. Prepare and verify the corresponding module group and a
separate recovery group for the previous BOOT kernel before installing
a kernel. The handset also needs its own local modem resources. Preserve
the original BOOT image and userspace files together. Reversing this
patch affects only the kernel source. No installation or flashing takes
place in the commands above.
