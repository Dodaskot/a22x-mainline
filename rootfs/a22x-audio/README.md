# A22x Debian call audio

This source tree contains the local voice worker, a GNOME Calls session adapter and a Bluetooth Hands-Free Profile (HFP) audio bridge for the A22x. It needs a compatible kernel, modem service and desktop session. It does not install services, provide a modem, pair headsets or choose a Bluetooth profile. No executable image, target sysroot, call data or device configuration is included.

## Build the bridge

Use a clean source copy and a GNU AArch64 Linux cross toolchain with GNU Make and binutils. The Makefile takes headers and libraries from an **absolute** target sysroot. Use a simple directory name without spaces. The reference build used GCC 16.2.0, Debian 13 arm64 headers and libraries, glibc 2.41, PipeWire 1.4.2, ALSA 1.2.14 and libsamplerate 0.2.2. Prepare the following paths under the sysroot.

* `usr/include` must include the libc, Linux, ALSA and samplerate headers, with `aarch64-linux-gnu`, `pipewire-0.3` and `spa-0.2` subdirectories.
* `usr/lib/aarch64-linux-gnu` must contain `Scrt1.o`, `crti.o`, `crtn.o`, `libpipewire-0.3.so.0`, `libasound.so.2`, `libsamplerate.so.0`, `libm.so.6`, `libc.so.6`, `libc_nonshared.a`, `libgcc_s.so.1` and `ld-linux-aarch64.so.1`. Resolve library links within the target tree.
* `usr/lib/gcc-cross/aarch64-linux-gnu/14` must contain target `crtbeginS.o`, `crtendS.o` and `libgcc.a`. Pass `D16_CRT` to Make if your target compiler runtime uses a different location. `ARM_CC` selects the compiler.

Set `D16_SYSROOT` in your shell and run these commands from this directory. The build needs neither root nor access to audio devices.

```sh
make -C hfp -B target-arm64 D16_SYSROOT="$D16_SYSROOT"
aarch64-linux-gnu-readelf -Whld hfp/build/arm64/a22x-hfp-bridge
sha256sum hfp/build/arm64/a22x-hfp-bridge
```

The reference output is a 75,984-byte AArch64 PIE with interpreter `/lib/ld-linux-aarch64.so.1` and SHA-256 `16804f8486eada734046b4cb7bfe76182cbf944bb31c085c02755b1086a40fde`. Matching it requires the same build inputs. Compiler, runtime or library changes can change the hash. Keep the entire `hfp/build` directory out of source distributions.

## Integration layout

| Source or build output | Target path | File mode |
| --- | --- | --- |
| `a22x-voice` | `/usr/local/lib/a22x-modem/a22x-voice` | 0755 |
| `d16_route.py` | `/usr/local/lib/a22x-modem/d16_route.py` | 0644 |
| `a22x-callaudio` | `/usr/local/lib/a22x-modem/a22x-callaudio` | 0644 |
| `hfp/d16_select.py` | `/usr/local/libexec/a22x-hfp/d16_select.py` | 0644 |
| `hfp/build/arm64/a22x-hfp-bridge` | `/usr/local/libexec/a22x-hfp/a22x-hfp-bridge` | 0755 |

Package code and parent directories under root ownership, with directories at 0755. Python 3 with PyGObject, Gio and GLib, ALSA utilities (`amixer`, `aplay`, `arecord`), login1, the bridge libraries and PipeWire tools (`pw-dump`) must be available. The session adapter runs as the desktop user via `/usr/bin/python3 /usr/local/lib/a22x-modem/a22x-callaudio`. Keep **one** session activation provider for `org.mobian_project.CallAudio`. A second provider such as callaudiod would contend for that name. Activation files and system bus policy belong to the integrating package.

The modem service starts one privileged `a22x-voice run earpiece` worker per audio session. It owns call lifetime and writes `/run/a22x-voice-ctl` and `/run/a22x-voice-tone`. The worker publishes generation-specific Bluetooth status at `/run/a22x-voice-bt-status`. Keep those files under service control. Do not start a parallel worker, edit runtime state by hand or run the bridge as root. The worker discovers the foreground graphical session on seat0 via login1 and starts the selector with that user's identity. The session must already have permission to access both voice PCMs and its PipeWire socket.

## Audio modes and limits

* **Local** uses the earpiece or an inserted wired headset, with headset microphone detection. The speaker overrides this choice. The `run` command accepts `earpiece` or `speaker`. `off` tears down the local path. Silent playback and discarded capture keep the codec available. A local 425 Hz ringback tone uses one second on and four seconds off when requested.
* **Bluetooth** needs one active call with a running voice worker, no second live call or pending call transition, and one free HFP mSBC source and sink on the same BlueZ device. Use mono 16 kHz headset audio. The selector rejects ambiguous or linked pairs and never changes the default device. A2DP, CVSD and automatic reconnection are unsupported. A link loss or a second call cancels the route. An unconfirmed teardown can leave audio blocked until the call ends.
* **Hardware** is specific to the A22x audio machine. The kernel must provide `/sys/kernel/debug/a22x_sms/{aud,aud-on,aud-route}`, `/proc/asound`, `/sys/class/sound`, the `mt6833mt6359` mixer and PCM 2 routing. The bridge uses DL2 playback on PCM 1 and UL2 capture on PCM 4, both interleaved stereo S16_LE at 48 kHz. A different sound card or driver requires porting and verification.

## GNOME Calls support

The session adapter exposes `SelectMode`, `EnableSpeaker` and `MuteMic`. It has **no HFP selector**. Selecting a headset in desktop settings only prepares the profile. A compatible client must explicitly request `SetBluetooth(true)` on system bus name `org.freedesktop.ModemManager1`, object `/org/freedesktop/ModemManager1`, interface `org.a22x.CallAudio`. This is a device extension.

A successful method reply acknowledges the request. Display Bluetooth audio as connected only after `BluetoothActive` becomes true. Read initial properties and follow `PropertiesChanged` for `BluetoothRequested`, `BluetoothActive`, `BluetoothBlocked`, `Speaker` and `Mute`. Follow call additions, deletions and state changes, the service owner, and headset profile and link changes. Clear stale state when a call or owner disappears. Use `SetBluetooth(false)` for local return. Enabling the speaker cancels Bluetooth. A new Bluetooth attempt requires an explicit user action.

## Rollback and validation

Before installation, save the previous files, symbolic links, ownership, permissions and activation settings. Record which paths were absent. Install only between calls with the previous worker stopped. To roll back, end calls, let the worker release the audio devices and stop the integrating services. Restore the saved versions and activation settings as one set. Remove only files added by this installation. Restart the previous providers and verify the session has one audio owner.

Clean rebuilds and tests with virtual audio can verify the bridge and control protocol. They cannot establish real SCO transport or audible calls. On a qualified target, check both directions, mute, speaker, jack changes, headset loss, a second call, hangup and ordinary media playback after release. Test circuit-switched calls and VoLTE separately. Keep the speech protocol attribution in `a22x-voice`.
