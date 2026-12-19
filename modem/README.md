# A22x modem driver (SM-A226B, MT6833) — mainline Linux

Українською: [README.uk.md](README.uk.md).

This directory holds the userspace of the modem driver that gives the Galaxy A22 5G mobile data,
VoLTE calls, SMS and dual-SIM standby on mainline Linux without Android. It is the code of the BOOT
image **`dw`** (19.12.2026), verified on the phone as described below.

| Part | Here | State |
|---|---|---|
| Kernel module `a22x_ccci_runtime_probe` (+4 start helpers) | not here | **private until work package W12**: the source still carries a few values recorded from one phone. Its behaviour is described below. |
| Services (Rust): `a22x-modemd`, IMS/VoLTE, call audio, SIM, SMS, notifications | [`services/`](services/) | public, source of `dw` |
| BOOT runtime (Rust): selection, admission checks, unit set, shared state, packer | [`runtime/`](runtime/) | public, source of `dw` |
| Build | [`build/`](build/) | `build-musl.sh` (all programs), `pack-boot.sh` (needs the private inputs) |

Kernel: `7.2.0-a22x-camid-r1-e4bt` (branch `a22x-boot-k16609-camid-r1-e4bt` of linux-a22x). Recovery that installs the systems below:
[Mainline Recovery 1.1.0-beta75](https://github.com/Dodaskot/mainline-recovery/releases/tag/v1.1.0-beta75)
(installs beside any working A22x BOOT, brings the packages the modem stack needs).

## How it works

**One BOOT for every system.** The BOOT ramdisk carries `a22x-runtime.cpio.xz` (checked by SHA-256
before unpacking). At start it is unpacked to `/run/a22x`, its systemd units go to
`/run/systemd/system`, the five modem modules to `/run/a22x/lib/a22x-modem/<uname -r>/`. Nothing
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
across both SIMs. Since `dw`: while a call is up and the network refreshes the session, the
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

## Verified (19.12.2026, one BOOT for all, Mainline Recovery installs side by side)

| System · shell | Modem | Data | VoLTE | Outgoing | Incoming | SMS | Brought by packages |
|---|---|---|---|---|---|---|---|
| Debian 13 · Phosh (dual-SIM build) | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ ↓↑ | — |
| Arch Linux ARM · Phosh 0.59 | ✅ | ✅ | ✅ | ✅ | — | — | NM, polkit, PipeWire, Phosh |
| Mobian 13 · Phosh | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ ↓↑ | openssh-server |
| Fedora 45 · Plasma Mobile | ✅ | ✅ IPv4+IPv6 | ✅ | ✅ | ✅ | ✅ ↓↑ | iptables-nft, pipewire-utils, mobile-broadband-provider-info, NetworkManager-wwan |
| Ubuntu 26.04 · Lomiri | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ ↓↑ | alsa-utils, mobile-broadband-provider-info |
| Manjaro ARM · Phosh | ✅ | ✅ | ✅ | ✅ | — | ↑ | openssh, alsa-utils |

"—": not tested on that system. The Recovery's first start installs the missing programs the stack
needs (firewall, PipeWire and ALSA tools, operator catalogue, NM modem plugin) and retries them
until they are in. Systemd 255–262, dbus-daemon and dbus-broker, NetworkManager 1.46–1.58.

Other results of `dw`: `a22x-modemd` uses about 11 % of one core when idle (was ≈54 %); start to
mobile data ≈30 s, to VoLTE ≈35–40 s.

## Known limits

- The same RFC 5057 probe for a single **incoming** call and the renewal of the SIM2 P-CSCF routes
  (they expire after 3600 s; after that SIM2 cannot re-register or call until the next start)
  are implemented and tested offline, not yet in a verified BOOT.
- Mainline Recovery older than 1.1.0-beta75 refuses to start Linux with this kernel
  (`BOOT_PROFILE_MISMATCH`).
- The module is still five modules (W06) and still carries recorded values (W12).
- VoWiFi: not yet.

## Build

```sh
MUSL_INCLUDE=/path/to/musl-1.2.5/include build/build-musl.sh        # 18 static programs
cargo build --release --manifest-path runtime/boot-r-native/Cargo.toml   # the packer (host)
PRIVATE=/path/to/private KO=/path/to/a22x_ccci_runtime_probe.ko build/pack-boot.sh NEW PREVIOUS
```

Tests: `cargo test --offline --manifest-path <crate>/Cargo.toml` in any crate (the daemon also
with `--features service`). Known failing tests that predate `dw`: `ims-mo-driver`
`original_persistent_calls_both_lanes` (User-Agent of the legacy Python reference),
`link-io` `differential_both_connectors_and_bearer_publication`, `admission-bridge`
`late_owner_guard_and_revalidation_fail_before_the_rename`, `ofono-prepare-native`
`only_bounded_readiness_before_the_first_complete_pair`.

`services/modem-userspace/` and `runtime/modem-userspace/` keep the legacy Python userspace; the
parity tests replay it.

The kernel-side parts of the private module that live in the same branches (`nv-store/kernel/`,
`sim2-nr/`) are left out here until W12; nothing in the build above needs them.

Development: AI-assisted (Claude), see [../docs/PROVENANCE.md](../docs/PROVENANCE.md).
