# A22x voice helper

This crate builds the Linux executable `a22x-voice`. It includes the PCM 2
handover logic previously implemented in `d16_route.py`. The process controls
the speech path for an existing call. The MM service owns call policy, user
choices, SIM selection and call state. The separate `a22x-callaudio` process
owns its desktop D-Bus service.

## Speech parameters (trial, off by default)

The modem cancels the echo of the loudspeaker itself. It does so with its
built-in defaults unless it is given parameters for the output in use. The
phone's own software gives them with every SPEECH_ON and ROUTING; this helper
does only if `/var/lib/a22x-modem/speech-params` holds one of these lines:

| Line | Effect |
| --- | --- |
| `speaker` | parameters on the loudspeaker, everything else as before |
| `speaker gains` | also the microphone, line output and modem levels they were made for |
| `all`, `all gains` | the same for earpiece and wired headset, of their levels only the microphone's. The parameters have a gain of their own, so the sound at the ear can still become louder: try it away from the ear first |

No file, any other text or any failure leaves messages, mixer rows and levels
byte for byte as they are without this feature. The file is read once per call.
Bluetooth never gets parameters.

The values are not part of this program. They are read from the phone's own
`vendor/etc/audio_param_cust/audio_param` (other directories there belong to
other sales regions), to be placed in `/var/lib/a22x-modem/audio_param`. The
driver node `aud-param` stores the block in the shared memory of the modem's
speech engine and answers its place. It takes none unless the modem has reported
version 3.0 (0x30xx) of the parameters, and none again after a write that the
memory did not keep. Format and tests: `src/speech.rs`,
`tests/speech/README.md`.

## Screen at the ear

Every build has the screen worker. While the phone is at the ear the backlight
is off (`bl_power` 4) and comes back when the phone moves away. Brightness,
DPMS and the lock state are not touched. All of these must hold:

* Exactly one live call on either SIM, accepted (MM state 4) and with no
  operation pending. Any other live call, ringing, dialling, waiting or held,
  keeps the light. Ended calls that an application has not deleted do not count.
* The audio path itself uses the earpiece and has read the headset jack as
  empty, and the service reports no speaker and no Bluetooth flag.
* The sensor reads near and has read far at least once since the voice process
  started. A covered or stuck sensor therefore never darkens the screen.

The light comes back on far, the end of the call, a route change, a second
call, a press of the power key, any display power change by someone else, the
end of any process of the chain, or a lease of six seconds without an answer.
After the power key it stays on until the sensor has been far again. Phosh uses
the same far and power key rules for its black layer.

The caller is confirmed without file hashes: the unique owner of the MM name
runs as root, is the process that was given by the voice process, and is the
parent of that voice process. Both are held by their /proc directory against
PID reuse. If one process is killed, its parent or the others give the light
back. Only SIGKILL of the voice process, the worker and the panel writer at
the same instant leaves the mask. The power button or the next call removes it.

`tests/ear_session.py ELF` runs whole calls with the real ELF in bubblewrap.

## Native R file admission

The optional `native-r` feature needs Rust 1.89 or newer, the adjacent
`release-pins` crate and the MM daemon's shared SHA-256 module. It affects only
Bluetooth: `hfp-select` is accepted after the trusted BOOT
`/run/a22x/native-r.pins`, the selected receipt, lock, manifest and markers
have been read. A conflicting `A22X_RUNTIME` fails. The released BOOT is built
without this feature.

```sh
source ./release-env.sh
cargo test --locked --offline --release -j1 --features native-r --bin a22x-voice -- native_r:: --test-threads=1
```

## Packaging and lifecycle for the default build

* Install the ARM64 PIE with mode 0755 at
  `$A22X_RUNTIME/lib/a22x-modem/a22x-voice` in the complete v2 set.
  The paired executable `$A22X_RUNTIME/libexec/a22x-hfp/hfp-select` is
  invoked directly with no arguments. The caller selects the voice executable
  from that runtime. The HFP path defaults to the legacy `/usr/local` root
  when the environment variable is absent. The voice process
  has no Python dependency. Roll back the complete runtime as a unit.
* The version string is `a22x-voice 0.1.0`. Both `--version` and `--help`
  work before UID, driver or D-Bus access. Unknown forms exit with status 2.
  The service invokes `run earpiece` as root. The optional initial output is
  one of `earpiece`, `speaker`, `headset`. With no arguments the default is
  `run earpiece`. SIGTERM, SIGHUP and SIGINT request cleanup. The parent
  must observe exit before creating a new owner. Its existing stop windows
  are 2.5 seconds locally and 7.5 seconds for Bluetooth.
* `A22X_VOICE_LEFT` comes from the service when the last helper was killed or
  has failed: the token of its open headset request, or 0. The new helper
  first removes the crosspoints of the bridge, opens both directions, and then
  answers `reverted` for this token. If that cannot be confirmed it says so in
  the journal, keeps the voice at the phone and gives no answer.
* `off` requests a standalone shutdown. The separate diagnostic mode
  `answer [output]` can answer a real call. It ignores old events, consumes
  a single new opportunity, and cancels the pending answer on an intervening
  connection or release. The service never needs this mode.
* Production commands are `/usr/bin/amixer`, `/usr/bin/aplay`,
  `/usr/bin/arecord` and the runtime's `hfp-select`. The two optional display
  workers re-execute this ELF. The Linux dynamic dependencies in the tested
  ARM64 build are libdbus-1.so.3, libgcc_s.so.1, libm.so.6 and libc.so.6.
  ALSA uses card `mt6833mt6359`, playback 0 and capture 3, stereo signed
  16-bit samples at 48000 Hz. Existing diagnostic overrides
  `A22X_VOICE_PLAY` and `A22X_VOICE_REC` default to /dev/zero and /dev/null.
  Neither needs to be set for ordinary calls.

## Control files and ownership

The driver endpoints under `/sys/kernel/debug/a22x_sms/` are `aud-on`,
`aud`, `aud-route` and, for diagnostic answers only, `calls`. The process
tracks audio sequences, replies to the four supported modem requests and
does not log message payloads. A busy mailbox can decline a packet before
dispatch. Only this explicit EAGAIN is retried. A short or indeterminate
write ends that attempt. The first message of a call waits up to 5 s for the
last one of the call before, any other message 0.5 s.

If standard output is a pipe, the process writes one byte `R` there when the
modem has confirmed SPEECH_ON, and nothing else. For an outgoing call the
service sends no media start before that. For an incoming one the helper itself
starts only after the media start.

The controller atomically replaces `/run/a22x-voice-ctl` with at most
512 bytes. It contains one key per line.

| Key | Meaning |
| --- | --- |
| `route` | `speaker`, `earpiece`, `headset` or `bluetooth`. An explicit speaker request wins over a wired jack. |
| `mute` | `1` mutes the local uplink, `0` clears mute. |
| `bt` | Explicit Bluetooth request token in CLOCK_MONOTONIC nanoseconds. It must fall within the running voice process's lifetime. |
| `bt_release` | The previous positive token together with a local route and no current `bt`. |

`/run/a22x-voice-bt-status` contains one line with the token, a space and
`active`, `reverted` or `blocked`. A consumed token cannot reopen a lost
graph. A blocked session retains exclusive ownership until shutdown.
`/run/a22x-voice-tone` containing `ringback` selects 425 Hz with 5 ms
edges, one second on and four seconds of silence.

The helper verifies the current local graphical login through login1,
checks the runtime directory and PipeWire socket owner, drops supplementary
groups and sets the child's UID and GID before executing the HFP selector.
The bridge writes `L` when staged, replies `P` to `o`, `M` to `m`, `U` to
`u`, and accepts `q` on shutdown. Both front ends must be closed before
acquisition and then running with the same child PID and PCM parameters.
Foreign mixer keys reject the transition. A partially changed path is muted
and unwound in reverse. The direct microphone stays gated if exclusive
ownership cannot be verified.

The two screen workers need a supported panel, a unique current MM and
SensorProxy owner and two live pipe leases. The panel writer leaves brightness
and DPMS alone and yields to external power changes.

## Reproducing the offline checks

Use a non-root Linux account, the locked crate cache, Rust, pkg-config,
libdbus development files, Python with dbus-python and PyGObject, dbus-daemon,
bubblewrap and binutils. The ARM64 pass additionally needs an AArch64 GNU
linker, target Rust standard library, target libdbus development files and
qemu-aarch64. The isolation script expects the test host's runtime libraries
in /usr/lib. The ARM64 argument is a sysroot with usr/lib and the target
dynamic loader.

```sh
cargo fmt --all -- --check
cargo clippy --locked --offline --all-targets -- -D warnings
bash tests/verify.sh
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=-Wl,-rpath-link,$SYSROOT/usr/lib/aarch64-linux-gnu"
export PKG_CONFIG_LIBDIR_aarch64_unknown_linux_gnu="$SYSROOT/usr/lib/aarch64-linux-gnu/pkgconfig"
export PKG_CONFIG_SYSROOT_DIR_aarch64_unknown_linux_gnu="$SYSROOT"
export PKG_CONFIG_PATH_aarch64_unknown_linux_gnu=""
bash tests/verify.sh "$SYSROOT"
```

Both verification commands source `release-env.sh` before compiling. A standalone
release build must source this file from the crate root as well. Rust panic
locations can include absolute registry paths even after stripping. The
verification script rejects the local Cargo, source and home directory
prefixes in the release binary.

The first test pass runs the synthetic driver, parser, PCM and panel tests.
Three additional tests run only under `tests/private_bus.py`, which provides
a temporary bus with synthetic login1, MM and sensor owners and no activation
directories. The graph test uses a stub child running as the same
unprivileged test user.
`tests/isolated_elf.py` runs the actual optimized binary under
bubblewrap with fresh tmpfs mounts, a FIFO transport and stub audio commands.
It verifies the complete 960000-byte tone, speech messages, mute and output
sequence, termination, worker cleanup and `off`. Additional ELF scenarios cover
invalid control files, a missing Bluetooth backend, stale requests, the
unacknowledged stop timeout and a synthetic delayed answer with cancellation.
It requires isolation and has no direct execution fallback. The same
script accepts the original
hash-pinned Python file for a paired native-host memory comparison.

The reference generator uses the two original source files from commit
`86d02b1ee86b895226685000fb2016bd4f87c94b` in the sibling modem-userspace
directory. Its digest checks reject a changed baseline. No physical modem,
sound card, headset, active desktop, power saving or live panel behavior
is established by these checks.

## Attribution

The wire protocol follows the shipped Python implementation and its source
credit to Serlk's [t2-speechd](https://github.com/Serlk/titan2-tools) for
the Unihertz Titan 2. This crate uses GPL-2.0-or-later. See COPYING and
THIRD_PARTY for the licence text, project notice and Rust crate notices.
