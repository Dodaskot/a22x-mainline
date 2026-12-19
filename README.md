# Mainline Linux for the Samsung Galaxy A22 5G (SM-A226B, `a22x`)

Main repository: https://gitlab.com/pessdres/a22x-mainline
(mirror: https://github.com/Dodaskot/a22x-mainline; prebuilt images are also
attached to the GitHub releases).

> **AI-assisted development.** This port was developed with heavy use of
> AI coding assistants (Claude and Codex). Validation includes builds,
> offline checks and the hardware tests stated in each report. New packaging
> features awaiting hardware tests are marked explicitly. See
> [docs/PROVENANCE.md](docs/PROVENANCE.md) for the published baseline.

Linux 7.2 port for the Samsung Galaxy A22 5G, MediaTek MT6833 (Dimensity 700).

**Modem (19.12.2026):** mobile data, VoLTE calls, SMS and dual-SIM standby work on mainline
Linux with the driver in [modem/](modem/README.md) ([українською](modem/README.uk.md)): one
BOOT for Debian, Arch Linux ARM, Mobian, Fedora, Ubuntu and Manjaro installed side by side by
Mainline Recovery, with Phosh, Plasma Mobile or Lomiri.
It boots from the stock Samsung LK bootloader as an ordinary `boot.img`:
no bootloader, modem or other partition is replaced. The userspace used
for the published setup is Arch Linux ARM with Phosh. The latest modem
validation uses Debian 13.8 with Phosh on kernel build #166.

The latest release is **v148 (kernel build #166)**: one BOOT image for every
panel this phone ships with. Besides the JDI panel with Himax touch, the
system's kernel now drives the Tianma panel with Novatek NT36675 touch, the
Truly panel with FocalTech FT8722 and the TXD panel with ILITEK ILI7807S, as
the recovery does: kernel #138 with the recovery kernel's panel, touch,
display and USB fixes ported onto it, the touch firmware in the ramdisk, and
general options the recovery had (casefolding and f2fs compression for
Android's data, fs-verity, binderfs). Branch
[`a22x-boot`](https://github.com/Dodaskot/linux-a22x/tree/a22x-boot) and
[kernel/a22x-boot/](kernel/a22x-boot/). See the
[prebuilt v148 boot.img](releases/v148/README.md)
([v147](releases/v147/README.md): one battery percent for every system,
[v146](releases/v146/README.md), [v145](releases/v145/README.md)).

**[Mainline Recovery 1.0.2](recovery/README.md)** ([українською](recovery/README.uk.md))
is a Linux recovery for the RECOVERY partition, with its own kernel #139
(branch [`a22x-recovery`](https://github.com/Dodaskot/linux-a22x/tree/a22x-recovery):
the phone's kernel, branch `a22x`, trimmed for the recovery).
From its touch interface it installs Debian, Ubuntu, Fedora, Arch Linux ARM,
Manjaro, Mobian or postmarketOS from a catalog or a file. You choose the
desktop and extra shells (Phosh, GNOME, Plasma Mobile, Xfce, Sxmo, Lomiri), the
sign-in screen, the language, the account and the apps. Several systems can
stay side by side with a shared `/home` and switch in both directions. The
recovery README lists what works and the known problems, with screenshots and
the [test results](recovery/docs/TEST_RESULTS.md). It also installs Android:
Samsung's firmware, GSIs and ROM files; LineageOS 20 (by Loftenth) and the BakaSU
root kernel (by Kazaf 132) were installed with it and started. Decrypting Android's data is not available
yet. The recovery image for any SM-A226B and the installer app are published with
the releases of [mainline-recovery](https://github.com/Dodaskot/mainline-recovery/releases).

v144 (kernel #107) added the minimal charging screen, kept kernel logs on
UART instead of the display, and carried the MT6359 power-off and
normal-restart fixes. The
[public kernel branch](https://github.com/Dodaskot/linux-a22x/tree/a22x) and
this repository's **143-patch series** describe kernel #107. See the
[source and validation report](docs/KERNEL-SYNC-20261104.md) and the
[charger implementation](boot/charger/README.md).

Earlier v135, v142, v143 and v144 releases remain unchanged. v144 also retains
their USB-C/OTG and GPU watchdog fixes and the subsequent #102 Himax
teardown fix. See [provenance](docs/PROVENANCE.md) for the release history.

> **Status: experimental.** Cellular data, SMS and calls now work in the
> development setup. Incoming and outgoing VoLTE calls carried two-way
> audio on one registration. The published images still lack the modem
> stack. Camera support and long-term qualification remain open. Flashing
> anything may brick your device. You need an unlocked bootloader. Keep a
> stock `boot.img` for rollback.

## What works

| Area | State |
|---|---|
| Boot | stock LK, header-v2 boot.img with a 0x180000 shim, UART earlycon |
| Display | native MT6833 DSI (C-PHY) + JDI HX83112F panel, DCS backlight: brightness from the system settings slider (checked live in Plasma Mobile on 2026-11-10) and automatic brightness, 60/90 Hz switched without a dark flash (v145), boot splash (v145), full power-off; simpledrm fallback; Tianma NT36672C and Truly FT8722 panels natively, TXD on the bootloader framebuffer unless `ili_native=1` (v148) |
| Touch | Himax HX83112F zero-flash (JDI and TXD panels), Novatek NT36675 (Tianma), FocalTech FT8722 (Truly), ILITEK ILI7807S (TXD); stock firmware required for Himax and Novatek (v148) |
| GPU | Mali-G57 via Panfrost, DVFS 390–955 MHz |
| CPU / CCI | DVFS, little 2.0 GHz / big 2.203 GHz, CCI 1.131 GHz, PSCI CPU idle |
| RAM | 3.44 GiB usable of 4 GiB (Android ZMC pool reclaimed), 4266 MT/s on both channels |
| Thermal | LVTS sensors, CPU/GPU/SoC zones, restored after system sleep |
| Storage | eMMC, microSD (SDR104) |
| USB | NCM networking and USB-C OTG storage; both plug orientations and return to charging/NCM tested; v145 keeps large uploads and re-attaches after system sleep; v146 keeps the link to a computer through sleep |
| Audio | speaker (SIA8109), earpiece, headphones + jack detection, built-in microphone (ALSA UCM provided) |
| Wi-Fi / Bluetooth | vendor gen4m Wi-Fi port and own HCI-over-STP Bluetooth driver (`conn/`) |
| Battery | MT6359 fuel gauge (coulomb counter), MT6360 charger; v144 adds an initramfs-only power-off charging display; v147 starts the count from the percent kept in the PMIC and keeps it there, shared with the recovery and Android's gauge |
| Sensors | ICM-40607 IMU, MMC5603 magnetometer, MN78911 light/proximity and auto-brightness; absolute lux scale uncalibrated |
| Misc | torch, vibration, volume/power keys, RTC |
| Sleep | s2idle (CPU/cluster off, 26 MHz off) works in everyday use: installed systems suspend by themselves and with the Power key and wake with the Power key; display, Wi-Fi and USB come back. The earlier measurement without the modem was about 11.3 mA asleep (stock Android: about 7.3–7.9 mA); it is not a standby-current figure for the current modem stack. While a computer is attached (v146), its USB traffic keeps the phone awake and the link up |
| NFC | Samsung S3NRN82: reading and writing tags/cards works (e.g. a PolygoCard transit card); no contactless payments; a tag cannot wake the phone from sleep yet |

## Cellular modem: verified development status

**Updated 2026-12-12.** The SM-A226B development system uses Debian 13 and
kernel build 166. The latest voice tests used an n063-derived driver.
Older results refer to the development builds identified in each report.

| Function | Verified development status |
|---|---|
| SIM1 and network registration | Working; the modem starts with the phone and registers on the tested network |
| LTE mobile data | Working in Phosh through NetworkManager; real IP traffic and HTTPS transfers verified |
| 5G NSA | Verified NR secondary-cell activation; the user reports stable data. NR-specific throughput and continuous NR activity have not been measured |
| Outgoing VoLTE | Working, including an AMR-WB/16 kHz call with microphone and received audio confirmed by the user |
| Incoming calls | Circuit-switched fallback and an incoming VoLTE call over TCP both worked. The owner confirmed two-way audio |
| SMS | Sending with a delivery report, receiving, local storage and Chatty integration work in the tested scenarios |
| Incoming-event wakeup | An incoming VoLTE call woke the handset from s2idle with USB disconnected. Earlier tests covered circuit-switched calls and SMS |
| Proximity during calls | Screen turns off when the phone is held to the ear |
| Suspend/resume with the modem | Verified in bounded tests; n057 completed a 418.7 s sleep and recovered ping/HTTPS traffic afterwards |

The custom desktop daemon exposes a ModemManager-compatible D-Bus API.
The single-call version of the [IMS service](rootfs/a22x-ims/) handled an
outgoing call and two incoming calls on one registration. The second incoming call woke the handset after
94 seconds in s2idle. Two-way speech and IPv4 and IPv6 mobile data worked
during all three calls. The service then renewed its registration automatically.
See the [call evidence and limits](docs/MODEM-VALIDATION-20261212.md).

The next version adds call waiting, hold and switching over IMS and
user-initiated supplementary services. These additions have passed offline
tests. They need a compatible controller and an updated Calls provider.
The older provider may reject a waiting call before it appears on screen.

The [controller and archive builder](rootfs/a22x-controller/) combine the
userspace components and services for a matched development image. The
private archive requires local IMS and data inputs. A complete installation
also needs the kernel, device-specific resources, a compatible desktop and
a verified rollback. The integrated package has passed offline checks only.

Before booting a new image, run the [offline dependency check](rootfs/a22x-check/)
on an inactive copy. It checks paths, the kernel build declared for the
launcher, the public files and ARM64 library requirements for the audio
bridge. Tests cover ten synthetic layouts and the Debian bridge with six
ARM64 libraries. The modem still needs testing on each distribution.

The [modem input kit](kernel/a22x-modem-kit/) checks local build inputs
for three driver variants. It binds the assembler to the local table.
Driver sources and device resources must come from an independently
verified private set for the target handset. This repository cannot yet
produce a complete modem module on its own.

The [mobile data builder](rootfs/a22x-data/) combines local APN catalogues
with the IMS profile. It leaves ambiguous networks unresolved. Keep stock
inputs and generated profiles outside the repository. Test the chosen APN
on each subscription, including while roaming.

The [messaging helpers](rootfs/a22x-messaging/) handle SMS parts,
desktop notifications and MMS profile selection. They recognize incoming
WAP Push messages. Sending and receiving pictures in Chatty still needs
an independent MMS data connection and an end-to-end test.

The [incoming SMS collector](rootfs/a22x-inbox/) saves primary SIM
messages before acknowledging them. It can use queue notifications on
a compatible kernel. Keep one writer for the inbox. The staging tool
builds a separate, inactive directory and checks its rollback.

The [call audio sources](rootfs/a22x-audio/) include the handset worker,
session adapter and an experimental Bluetooth HFP bridge. The bridge builds
for ARM64 and has been tested with virtual audio. Handset use requires
the PCM 2 kernel change, a compatible controller and a headset selector.
Two-way audio with a physical Bluetooth headset remains unverified.
The optional [PCM 2 patch](kernel/a22x-pcm2/) includes a source check,
build instructions and a rollback procedure for the BOOT kernel.

For Debian 13 on ARM64, the [GNOME Calls patch series](rootfs/gnome-calls-mm/bluetooth/)
adds call waiting controls, USSD and headset selection. Build and install
the application and its ModemManager provider as a pair. The new controls
have been tested on an emulated display with simulated calls.

The optional [call list fix](rootfs/gnome-calls-mm/bluetooth/selector/)
keeps the labels in sync when a waiting call is accepted or a held call
resumes. Tests used two simulated calls with the ARM64 widgets. This
update requires the installed D16 application and provider pair.

Remaining work includes general NV persistence, a reproducible full
installation, extended reliability testing and an overnight standby
measurement with the modem and daily services enabled.

The [passive SIM status reader](rootfs/a22x-sim/) reports the driver’s
two sets of slot labels. Its offline tests cover changes, stale readings
and reboots. The portable reader still needs testing on a handset.

On Debian 13 arm64, the [GNOME Calls 48.2 provider fixes](rootfs/gnome-calls-mm/)
prevent phantom calls and keep new incoming calls ringing while the previous
call is being removed. The directory includes build, test and rollback instructions.

Not working / not done:

- Modem release integration and the remaining modem functions listed above.
- Camera.
- GPS and fingerprint (deferred).

Details: [docs/HARDWARE.md](docs/HARDWARE.md).

The [2026-10-17 development report](docs/VALIDATION-20261017.md) records
OpenCL score 174 with a Gaussian Blur validation failure, an experimental
Vulkan score 989 with no reported workload validation failures, touchscreen
shell selection and the FS582 modem checkpoint. The v143 boot image includes
the kernel #101 watchdog change; Mesa drivers and shell configuration are
installed separately in the root filesystem.

The [2026-10-24 modem report](docs/MODEM-VALIDATION-20261024.md) records
**FS1446 / HS2 confirmed**, with a successful independent capture audit and
no AP reboot during the corrected run. The test infrastructure remains
separate from the published boot release; reaching HS2 does not enable
cellular service in that image.

The [2026-12-11 modem report](docs/MODEM-VALIDATION-20261211.md) covers
the DigRF supply fix, SIM1, LTE and 5G NSA data, calls, SMS and wakeup.
The [2026-12-12 follow-up](docs/MODEM-VALIDATION-20261212.md) documents
incoming and outgoing VoLTE with simultaneous mobile data.

The [2026-11-03 SIM1 report](docs/MODEM-VALIDATION-20261103.md) records the
earlier ASSERT107, RF power/clock checks, captured PC Monitor limits and a
bounded post-fault DHL test. A new stock RF comparison controller has passed
39 host tests; its Android capture is still pending. These diagnostics do
not establish the cause of the fault or add cellular support to v143.

The [2026-10-18 GPU compute report](docs/GPU-COMPUTE-20261018.md) records
**Vulkan 1415** ([result](https://browser.geekbench.com/v6/compute/6942135)),
up from r4's 1236/1233, and **OpenCL 748**
([result](https://browser.geekbench.com/v6/compute/6941745)), up from Rusticl r2's
698. A later instrumented Vulkan run uploaded **1432**
([result](https://browser.geekbench.com/v6/compute/6942162)); its archived
post-run checks are incomplete, so it is listed separately. These results use
private Mesa builds, which are **not bundled in the boot image**. See the report
for per-workload scores, driver changes and validation limits.

## Repository layout

```
kernel/patches/   143 patches on top of Linux v7.2 (git am), with series file
                  (same source as linux-a22x branch a22x / kernel #107)
kernel/a22x-boot/ 7 patches above #107: BOOT kernel #138 (branch a22x-boot)
kernel/a22x-recovery/ 12 patches above #107: recovery kernel #139 and its config (branch a22x-recovery)
kernel/config/    a22x-boot-k121.config, a22x-recovery-k139.config, a22x-v144.config (#107),
                  historical v135 config + fragments
kernel/build.sh   clone v7.2, apply the series, build Image.gz/DTBs/modules
kernel/update-patches.sh  regenerate kernel/patches from the kernel tree
conn/             MediaTek connectivity drivers (WMT, BTIF, gen4m Wi-Fi, BT HCI)
                  ported out-of-tree from the Samsung GPL release, + systemd units
boot/             mkboot.sh (boot.img for stock LK), initramfs init, flash.sh
boot/charger/     static AArch64 minimal charger, host/ARM tests and build helper
recovery/         Mainline Recovery 1.0.2: touch interface, Linux installer, tests (MIT)
rootfs/           ALSA UCM profile, feedbackd theme
tools/            bring-up helpers (memtool, clock/DT generators, smoke test)
docs/             building/flashing guide, hardware notes, provenance
releases/v148/    latest prebuilt boot.img, kernel #166, every panel (Git LFS)
releases/v147/    prebuilt boot.img, kernel #138 (Git LFS)
releases/v146/    prebuilt boot.img, kernel #122 (Git LFS)
releases/v145/    prebuilt boot.img, kernel #121 (Git LFS)
releases/v144/    prebuilt boot.img, kernel #107 + minimal charger (Git LFS)
releases/v143/    historical prebuilt boot.img, kernel #101 (Git LFS)
releases/v142/    prebuilt v142 boot.img (Git LFS)
releases/v135/    prebuilt v135 boot.img + matching conn modules (Git LFS)
```

## Quick start

```sh
kernel/build.sh                              # -> kernel/linux, kernel/out
KSRC=$PWD/kernel/linux KOUT=$PWD/kernel/out conn/build.sh
BUSYBOX=... HIMAX_FW=... boot/build-initramfs.sh
OUT=$PWD/kernel/out boot/mkboot.sh local     # -> boot/images/boot-mainline-local.img
boot/flash.sh boot/images/boot-mainline-local.img  # phone in Download mode
```

The prebuilt [v145 boot.img](releases/v145/README.md) contains kernel #121
(patches 0001–0143 plus `kernel/a22x-boot/`) and the tested initramfs. It is
the exact image used on the phone; no publication rebuild was substituted.
The root filesystem is installed separately, most easily with the
[A22x recovery](recovery/README.md).

The prebuilt [v144 boot.img](releases/v144/README.md) contains patches
0001–0143, kernel #107 and the tested minimal charger. Build Wi-Fi/BT
modules against kernel tag `a22x-v144` with `a22x-v144.config` and
`conn/build.sh`.

Historical [v143](releases/v143/README.md), [v142](releases/v142/README.md)
and [v135](releases/v135/README.md) images retain their original contents.
The v135 connectivity-module archive is specific to that older build.

Full instructions, the root filesystem layout and rollback:
[docs/BUILDING.md](docs/BUILDING.md).

## Proprietary firmware

The source tree contains no Samsung/MediaTek firmware. The prebuilt images
`releases/v145/boot.img`, `releases/v144/boot.img`, `releases/v143/boot-a22x-v143.img`,
`releases/v142/boot-a22x-v142.img` and `releases/v135/boot-a22x-v135.img`
are the exception: their initramfs contains the stock touch firmware
`Himax_firmware_fw_jdi.bin` (Samsung/Himax, proprietary), see
[releases/v145](releases/v145/README.md), [releases/v144](releases/v144/README.md), [releases/v143](releases/v143/README.md),
[releases/v142](releases/v142/README.md) and [releases/v135](releases/v135/README.md).

For your own builds, obtain these **five binary firmware files** from the stock
`/vendor/firmware` of the same device:

- touch: `Himax_firmware_fw_jdi.bin` (built into the initramfs)
- connectivity: `soc2_2_ram_mcu_1_1_hdr.bin`, `soc2_2_ram_bt_1_1_hdr.bin`,
  `soc2_2_ram_wifi_1_1_hdr.bin`, `WIFI_RAM_CODE_soc2_2_1_1.bin`


The two text configurations, `WMT_SOC.cfg` and `wifi.cfg`, are now provided
as [documented A22X defaults](conn/firmware/README.md). They do not require
extraction from Android. The optional boot bundle uses them when no local
override is supplied. The five controller firmware binaries remain proprietary.

The [Himax firmware investigation](docs/HIMAX-OPEN-FIRMWARE.md) includes an
open offline format inspector and verified section/CRC analysis. An open
replacement controller program has not yet been implemented.

## License

Kernel patches and `conn/` are GPL-2.0 (Linux kernel and the Samsung/MediaTek
GPL source release respectively). Everything else in this repository is
GPL-2.0-only unless a file says otherwise. See [LICENSE](LICENSE).

## Installation and optional boot bundle

Start with [Arch Linux ARM + Phosh installation](docs/ARCH-PHOSH-INSTALL.md)
and [kernel build/flashing instructions](docs/BUILDING.md). An
[optional boot bundle](docs/BOOT-BUNDLE.md) can carry matching connectivity
modules and locally supplied firmware; it is not yet hardware-validated and
does not replace the proprietary controller firmware with open code.
