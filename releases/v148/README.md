# v148 boot.img — kernel #166

The SM-A226B BOOT image for every panel this phone ships with (internally
"BOOT v1r9"). It is v147 with a new kernel, its device tree and two more touch
firmware files; the header and command line are byte-identical to v147, and
the v147 ramdisk is kept byte for byte.

- File: [boot.img](https://github.com/Dodaskot/a22x-mainline/releases/download/v148/boot.img), **33,554,432 bytes (32 MiB)**.
- SHA-256:
  `07e2433c64fe7cc0e641ac0a8d215472d1b89987e39e740a86e43ee3177b8ff3`.
- [SHA256SUMS](https://github.com/Dodaskot/a22x-mainline/releases/download/v148/SHA256SUMS) covers the image and the
  [component/source manifest](https://github.com/Dodaskot/a22x-mainline/releases/download/v148/kernel166-provenance.json).

For the **Samsung Galaxy A22 5G SM-A226B** with an unlocked bootloader.
The image is for the **BOOT partition only** and expects a Linux root
filesystem in `userdata`; the [A22x recovery](../../recovery/README.md)
installs one, and can flash this image itself (**Install → Flash a
partition → boot**).

## What changed since v147

The SM-A226B is built with several display and touch panels. Until now the
system's kernel knew only the JDI panel with its Himax HX83112F touch; the
recovery learned the others first. Kernel #166 is the full system kernel #138
with everything the recovery's kernel #164 added for them, ported commit by
commit, not the recovery's kernel itself: the system keeps its own
configuration, boot splash and USB sleep handling, and nothing of the
recovery's Android-decryption stack comes along.

**Touch on every panel.** Novatek NT36675 (Tianma panel; the controller has no
flash, so the driver loads `novatek_ts_fw.bin` at every start, now in the
ramdisk), ILITEK ILI7807S (TXD panel) and FocalTech FT8722 (Truly panel), next
to Himax HX83112F, whose TXD variant gets its own firmware file too. All share
one SPI chip select: each driver first reads the chip's identity and only then
claims the device, so one panel revision never locks out another. A double tap
wakes the screen on the Novatek panel (`nt36xxx.wake_gesture`, on by
default); on Himax it is opt-in, because the panel then has to sleep with its
rails on (`wake_gesture` of the Himax driver with the panel's
`keep_power_in_standby`), so the JDI panel sleeps exactly as before. Novatek is
told when a charger is plugged (the stock driver's noise handling).

**Display on every panel.** The Tianma NT36672C and Truly FT8722 panels are
driven natively, as the JDI one, each by its own panel driver
(`tianma_native`, `truly_native`, on by default; the Truly path has not run on
such a phone yet); the TXD panel keeps the bootloader's framebuffer unless
`ili_native=1` is given. On the framebuffer path the display power domain is
left to the bootloader, so the picture never goes dark.

**Device tree.** The touch node lists all four controllers with the Novatek
properties (as the recovery's); `mmc0`/`mmc1` aliases keep the eMMC on
`mmcblk0` and the SD card on `mmcblk1` whatever probes first; the torch goes
up to 175 mA, as the recovery's flashlight.

**More of a full system kernel**, options the recovery already had:
casefolding (`UNICODE`) and f2fs compression and security labels, so Android's
`/data` mounts with all its features; fs-verity; quota format v2; dm-snapshot;
binderfs (Waydroid); the virtual Bluetooth controller. Two USB gadget fixes
(an aborted request is always unmapped; whole OUT packets in one DMA
transfer) and a Panfrost fix (read-only mappings of shared buffers are
cacheable) come from the recovery too.

The kernel source: branch
[`a22x-boot`](https://github.com/Dodaskot/linux-a22x/tree/a22x-boot), tag
`a22x-boot-kernel166`, which is kernel #138 plus 29 commits, also
[kernel/a22x-boot/0008–0036](../../kernel/a22x-boot/); config
[a22x-boot-k166.config](../../kernel/config/a22x-boot-k166.config).

## Validation and limits

Flashed on 2026-12-01 with the recovery's own flash helper (which saved the
previous BOOT and read the new one back) on the owner's phone with the JDI
panel and Himax touch. It started `7.2.0-a22x+ #166`. That phone has Android
on `userdata`, so the kernel stayed in the initramfs, as designed: USB
networking and the telnet shell came up, and the following was read there.

- **Display:** `a22x-display: JDI panel … native MediaTek display`; the DSI
  connector connected and enabled, `mediatekdrmfb` on fb0, backlight 200/255.
- **Touch:** the shared SPI node, which now names Novatek first, was claimed
  by the Himax driver only (`HX83112F touch ready after panel power-on`, input
  device and interrupt present); the Novatek, ILITEK and FocalTech drivers
  left the chip alone. All three firmware files were in `/lib/firmware`.
  Touch with a finger was not tried with this image (nobody at the phone); its
  Himax driver code is the one the recovery's kernel runs on that phone.
- **No new kernel problems:** every error and warning line of the start
  matched kernel #148's log from the same phone (68 lines); new were only
  `fsverity=yes` (the new option) and a harmless note that the FT8722 driver
  has no SPI id table.
- Back to the recovery with the restart markers in SRAM; the previous BOOT was
  restored and read back.

Not checked with this image: an installed Linux system (Wi-Fi, Bluetooth,
sound, sleep, desktop) — no phone with a Linux root was free; the kernel
changes for those parts are only the USB gadget and Panfrost fixes the
recovery already runs, and the Wi-Fi/Bluetooth modules were rebuilt against it
with identical code. Novatek, ILITEK and FocalTech touch and the Tianma, Truly
and TXD panels run here for the first time in a system kernel: they are the
recovery's drivers, but this project has no such phone, so the first test is
yours if you have one. The cellular modem is not provided.

## Contents and source

- Linux 7.2 kernel #166 and its device tree (`mt6833-samsung-a22x-nfc-experimental.dts`). Source:
  [linux-a22x `a22x-boot`](https://github.com/Dodaskot/linux-a22x/tree/a22x-boot),
  with config and patches in this repository. GPL-2.0.
- Ramdisk, `/init`, charger and BusyBox: unchanged from v145, see
  [releases/v145](../v145/README.md#contents-and-source). Touch firmware
  (`Himax_firmware_fw_jdi.bin`, `Himax_firmware_fw_txd.bin`,
  `novatek_ts_fw.bin`) is Samsung's stock firmware from `/vendor/firmware`,
  proprietary; `boot/build-initramfs.sh` takes it from your own phone.
- The Wi-Fi and Bluetooth modules (`conn/`) of v145–v147 serve this kernel:
  built against kernel #165 and #166 their code is identical.
