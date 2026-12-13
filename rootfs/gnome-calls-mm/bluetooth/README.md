# GNOME Calls Bluetooth control for A22x

This optional application and provider extend the [Debian 13 arm64 package](../README.md) for GNOME Calls 48.2-1. Install the two files together. The D13 plugin and the previous D9 pair retain their own installation records. The new pair adds an audio control to an ongoing call. The headset, phone audio drivers, voice service and Bluetooth audio bridge require separate installation and qualification.

## Changes

- Patch 0003 enables waiting calls only for plugin `a22x` with the boolean `Voice.A22xCallManagement` set by the controller. It exposes `Call.A22xSetHeld` on a specific call and watches `Call.A22xCanHold`.
- Patch 0004 adds a hold control, leaves its state tied to modem confirmation, and restores the remaining call after a switch or rejection. Hidden or identical caller IDs can occupy separate pages.
- Patch 0005 gives the A22x USSD proxy at least 35 seconds for a controller with a 30-second network deadline. It fixes proxy replacement and cancellation handling.
- Patch 0006 binds the dialog to the selected origin as soon as the user sends a request. Cancel also works before the first reply. A closed operation cannot overwrite a newer dialog. A failed operation displays a brief generic message. A new request always requires an explicit user action.

- Patch 0007 identifies calls belonging to the A22x modem using the original service owner and object paths. This also works when waiting calls are disabled.
- Patch 0008 uses the inactive Add call position for a Bluetooth toggle when the controller exports all five audio properties. The call display listens to changes without polling. Selecting Bluetooth sends one asynchronous request to the owner of the displayed call. The app preserves the original microphone and speaker controls and leaves the encryption indicator unchanged.

The application uses the existing ModemManager USSD API. Transport selection, registration, call management and media remain the responsibility of the modem stack.

## Audio controls

The system service is `org.freedesktop.ModemManager1` at `/org/freedesktop/ModemManager1`. Its `org.a22x.CallAudio` interface provides `SetBluetooth(b) → b` and the read-only booleans `BluetoothRequested`, `BluetoothActive`, `BluetoothBlocked`, `Speaker` and `Mute`. The usual session service remains responsible for microphone and speaker actions. Use the same access policy as the A22x audio service. Verify that the logged-in user can read the properties and request a route before a device test.

| Button | Meaning |
| --- | --- |
| Bluetooth | Selects Bluetooth for a single active A22x call. It is unavailable while a call is held or a second call is present. |
| Connecting | The request is in flight or the controller is waiting for the voice service. After acceptance, tap again to cancel. |
| Connected | The controller confirmed the active route. The button appears pressed. Tap it to return to the handset. |
| Stopping | The controller is processing the request to stop Bluetooth. |
| Failed | A request failed or the route was lost. There is no automatic retry. |
| Blocked | The controller could not confirm release. The button stays disabled while the block persists. |

Using the speaker releases Bluetooth. Microphone mute follows the system controller across route changes. A second call or a hold releases Bluetooth. Resuming the conversation requires a fresh, explicit selection. An older controller without a complete interface keeps the original disabled Add call position. The previous D9 provider can handle USSD and call waiting. It cannot supply this Bluetooth control.

## Build from the provider directory

Use the verified Debian source files and build dependencies listed in the [provider build guide](../README.md). Run as an ordinary user from the directory containing both `build.sh` and `bluetooth/`. The builder creates new work and binary output directories. It first reproduces the Debian package and D13 fixes. The pinned D9 build then applies patches 0003–0006 before 0007–0008 are added. It checks the input files, intermediate results and final hashes. Preserve the ARM64 sysroot and toolchain used for a release.

```sh
(cd bluetooth && sha256sum --check SHA256SUMS)
sh bluetooth/build-bt.sh . gnome-calls_48.2-1.dsc calls-work calls-output
(cd calls-output && sha256sum --check SHA256SUMS)
dpkg-deb --extract gnome-calls_48.2-1_arm64.deb calls-reference
python3 -IB bluetooth/check_symbols.py --reference calls-reference --build calls-output
python3 -IB bluetooth/test_ui_pair.py --reference calls-reference --build calls-output
```

The reference root is an extracted, authenticated Debian package. The symbol check compares architecture, direct libraries, and exported dynamic names and attributes. The transaction tests use temporary directories, real copies of both files and a simulated service manager. A different toolchain can produce different hashes. Review and requalify such builds before changing a pin.

| Component | SHA-256 |
| --- | --- |
| Debian application | `db9709dd66438a4bd9d3bd82279eb5c967a79d08de014e9ac163464c1f487535` |
| Debian provider | `e46b3b6cc2ee4f47892b4d7d32ae9c6616b7e6cb3a18636b28c99f3dd99a4204` |
| D13 provider with an intact installation journal | `ff5f713e205804404d79f599af1340990e5becf2229cf2cb8d8b7d163d307ebe` |
| Previous D9 application | `f1812df6fbd66f90589b7c40eef1195ff8daef6189795758dc5a72f039788a19` |
| Previous D9 provider | `c4cc11d40b619900e54ed272d116c9cc4a55a17034ee3bb239c8679423b03ad1` |
| D16 application | `8a7f2998e9eb1b04bf87387d4b12166eea97463584438f26945c6a1b9da6b54b` |
| D16 provider | `49b4507a51e7b46e724710c34a68769a62c5b2ebd1bf5867cea2a213fc3a16a0` |

## Controlled deployment and rollback

Hardware verification of this pair is pending. The intended target is an idle Debian 13 arm64 phone with an active GNOME Calls user service. Keep both `A22X_CS_MULTI` and `A22X_IMS_MULTI` off during installation and rollback. Close any active USSD dialog and wait until all calls have ended. Keep a working remote recovery path.

Use a trusted root-owned staging directory with `bluetooth/ui_pair.py`, its byte-identical previous helpers `bluetooth/d9_pair.py` and `bluetooth/deploy_plugin.py`, `calls-output/gnome-calls` and `calls-output/libmm.so`. The three Python files have to stay together. The installer checks the package version, trusted path components, desktop owner, GUI process, voice and USSD state, originals and candidate pair. Only a verified D9 installation with an intact journal and backups is eligible for a direct upgrade from D9. Use these commands as root from the staging directory during an authorized installation.

```sh
/usr/bin/python3 -IB bluetooth/ui_pair.py preflight --folder calls-output
/usr/bin/python3 -IB bluetooth/ui_pair.py install --folder calls-output
/usr/bin/python3 -IB bluetooth/ui_pair.py preflight
```

The two replacements are separate filesystem operations. A pending journal protects the transition. The installer preserves both current files next to their originals with suffix `.before-d16`. It leaves D13 and D9 backups and journals unchanged. It restarts only the current owner's `calls-daemon.service`, verifies a new process and D-Bus owner, checks the installed application and provider in use, and confirms the telephone origin.

Only after successful postchecks should a compatible controller activate waiting calls. Its allowlist must include the paired provider's exact hash. The default configuration leaves both options off. Changing the on-disk files alone cannot validate a running GUI. Confirm each activation with the live application, then test ordinary CS, IMS, USSD and the complete modem regression set.

To restore, first disable both multi-call options and verify idle state again. Keep the three scripts from this release. Restoration uses the preserved originals and needs no candidate files.

```sh
/usr/bin/python3 -IB bluetooth/ui_pair.py rollback
/usr/bin/python3 -IB bluetooth/ui_pair.py preflight
```

A failed install attempts restoration under the same ownership and idle checks. An interrupted or uncertain transaction can leave `libmm.so.calls-bt-pair.json` pending in the provider directory. Inspect the active owner and call state, retain all evidence, and run rollback when idle. A pending transaction never starts another install. Unexpected files, damaged backups or changes in ownership require separate investigation. Restore D16 first, then D9 if installed, before an independent D13 rollback or a package upgrade. Keep each journal and its backups until the transition is confirmed. A later change of baseline requires a fresh review of the installation records.

## Evidence boundary

The ARM64 application and provider were exercised in isolated GUI and D-Bus tests using synthetic controller inputs. These tests cover the controls, displayed replies and selected call targets. Actual carrier behavior, audio, lock-screen presentation and the real desktop service restart still require device verification.
