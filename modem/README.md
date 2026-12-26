# A22x modem driver (SM-A226B, MT6833) — mainline Linux

Українською: [README.uk.md](README.uk.md).

This directory holds the modem driver that gives the Galaxy A22 5G mobile data, VoLTE calls, calls over Wi-Fi, SMS and
two SIM cards in standby on mainline Linux without Android. It is the source of the BOOT image
**[v149](../releases/v149/README.md)** (26.12.2026).

| Part | Here |
|---|---|
| Kernel module `a22x_modem.ko` | [`kernel/`](kernel/) |
| Services (Rust): `a22x-modemd`, IMS/VoLTE, call audio, SIM, SMS, notifications | [`services/`](services/) |
| BOOT runtime (Rust): selection, admission checks, unit set, shared state, packer | [`runtime/`](runtime/) |
| Build | [`build/`](build/): `build-musl.sh` (all programs), `public_boot.py` (the image) |
| Licences of other people's parts | [`THIRD-PARTY.md`](THIRD-PARTY.md) |

Kernel: `7.2.0-a22x-camid-r1-e4bt`, tag `a22x-boot-kernel16609` of [linux-a22x](https://github.com/Dodaskot/linux-a22x).
The easy way to use all this: [Mainline Recovery](https://github.com/Dodaskot/mainline-recovery/releases) installs a
distribution, this BOOT and the programs it needs from its own screen. **Phosh is recommended**: its calls, SMS and
settings are made for two SIM cards here.

## How it works

**One BOOT for every system.** The BOOT ramdisk carries `a22x-runtime.cpio.xz` (checked by SHA-256
before unpacking). At start it is unpacked to `/run/a22x`, its systemd units go to
`/run/systemd/system`, the modem module to `/run/a22x/lib/a22x-modem/<uname -r>/`. Nothing
of the stack is installed into the system's `/etc` or `/usr`; the distribution's own ModemManager
gets a runtime mask (like `systemctl mask --runtime`) for this boot only. All 18 programs are
static aarch64 musl binaries, so the stack does not depend on the distribution's libc (W10).

**Start chain.** `a22x-shared-state` → `a22x-binding` (is this an SM-A226B; no per-unit
fingerprint, W01) → `a22x-provision` (bus policy checked by content, W03/W04) → `a22x-select`
(checks the D-Bus daemon, the units systemd really loaded and every competing provider, then
selects the runtime) → `a22x-uapi` → `a22x-modemd` (via `a22x-mm-launch`) and the oFono owner.
`a22x-modem` loads the module: the modem files (NV) are read from the phone's own partitions,
read-only; the modem's own changes go to a change layer (`nv-layer`).

**ModemManager-compatible API.** `a22x-modemd` owns `org.freedesktop.ModemManager1` on the system
bus and shows each SIM as its own modem (`Modem/0` = SIM1, `Modem/1` = SIM2). NetworkManager,
GNOME Calls, Chatty, Plasma Dialer and `mmcli` use it unchanged. `org.ofono` is held by
`a22x-ofono-owner`.

**How SIM1 and SIM2 are kept apart.** There are no AT commands. The services speak the binary
RIL protocol of the MediaTek modem over the CCCI shared-memory rings exposed by the module:
- signalling: one queue (Q1) for both SIMs; each frame names its port: SIM1 193/194, SIM2 195/196;
- data: one DPMAIF channel; SIM1 uses CID 1, SIM2 CID 5; the Linux interface `a22x0` carries the
  session of the SIM chosen for data; switching follows the stock Android sequence;
- IMS (VoLTE): its own queue (3) and interface (`a22x2` for SIM2);
- the module exposes per-SIM debugfs nodes (`calls`/`calls1`, `inbox`/`inbox2`, `state`/`sim2_v2`),
  records are tagged `channel=193|195`.

**VoLTE.** Own SIP/IMS client (registration with IMS AKA through the SIM's AUTHENTICATE, IPsec to
the P-CSCF), media through the modem. A call keeps the SIM it was created on; one call at a time
across both SIMs. While a call is up and the network refreshes the session, the
phone sends one in-dialog OPTIONS every 15 s (RFC 5057) — some networks (Telekom → O2, 19.12.2026)
drop the dialog after the far end hangs up without sending BYE; the probe makes the network end the
call (seen: 408, then BYE, call closed ~5 s after the remote hang-up).

**One modem state for all installed systems (W09).** Where Mainline Recovery keeps several
systems, `/.a22x-systems/shared/modem` holds the NV change layer, network mode and counters
(bound over `/var/lib/a22x-modem`) and the user's choices (voice/data/SMS SIM, VoLTE, APN), synced
with `/etc/a22x`. Every system sees the same modem state.

**Defaults instead of files (W08).** Without user choices: voice on the data SIM, else SIM1; VoLTE
on; network mode 30. No fixed APN, NV or distribution paths: the APN comes from the modem, the SIM
and the system's operator catalogue.

**Safety rules.** The stack never writes `nvdata`, `nvcfg`, `protect1/2`, `md1img` or any modem
or calibration partition; they are read only. A permanent refusal (missing package, foreign unit)
exits with code 78 and is not restarted; transient failures restart with a growing delay (≤60 s).

## Verified on the phone (25.–26.12.2026, Arch Linux ARM with Phosh, two SIM cards of different operators)

| What | Result |
|---|---|
| Starts | 15 of 15: both SIM cards on VoLTE after 21–28 s, mobile data works |
| Outgoing calls in a row, both SIM cards in turn | 20 of 20 with sound |
| Calls of five minutes, VoLTE and Wi-Fi, each SIM | 4 of 4, sound checked every minute |
| Hold by either side, VoLTE and Wi-Fi | works |
| Bluetooth headset, both directions, both SIM cards | 4 of 4 |
| SMS | both SIM cards, about 3 s |
| A call wakes the phone from sleep | both SIM cards, screen on after about 1 s |
| SIM cards changed while running, one card only, no card | registered within 25 s, no restart of the service |
| PIN and PUK in both slots | work |
| Without LTE | the call goes over 2G; with Wi-Fi calling it goes over Wi-Fi |

Operators used: Telekom, Penny (Telekom) and Lidl Connect (Vodafone) in Germany. Debian 13, Mobian 13, Ubuntu 26.04,
Fedora 45 and Manjaro ARM worked with an earlier BOOT on 19.12.2026 and were not tried with v149.

## Known limits

- **Emergency calls (112, 911) were tested on a simulated network only, never for real. Do not rely on this phone for them.**
- While one SIM is in a call, the other cannot make one. A call does not move between VoLTE and Wi-Fi.
- Operators other than those above were not tried. The access point comes from an open table; VoLTE and Wi-Fi calling use
  standard settings, and an operator with special ones may refuse them.
- `a22x-ofono-owner` of v149 was built from an earlier state of `services/` than the one here.
- Mainline Recovery older than 1.1.0-beta76 replaces this BOOT with v148 in a clean installation.

## Build

```sh
MUSL_INCLUDE=/path/to/musl-1.2.5/include build/build-musl.sh        # 18 static programs
cargo build --release --manifest-path runtime/boot-r-native/Cargo.toml   # the packer (host)
A22X_BOOT_PARTS=/path/to/parts python3 build/public_boot.py INPUTS a22x_modem.ko OUT   # its head says what it needs
```

Tests: `cargo test --offline --manifest-path <crate>/Cargo.toml` in any crate (the daemon also
with `--features service`). Known failing tests: `ims-mo-driver`
`original_persistent_calls_both_lanes` (User-Agent of the legacy Python reference),
`link-io` `differential_both_connectors_and_bearer_publication`, `admission-bridge`
`late_owner_guard_and_revalidation_fail_before_the_rename`, `ofono-prepare-native`
`only_bounded_readiness_before_the_first_complete_pair`.

`services/modem-userspace/` and `runtime/modem-userspace/` keep the legacy Python userspace; the
parity tests replay it.

Development: AI-assisted (Claude), see [../docs/PROVENANCE.md](../docs/PROVENANCE.md).
