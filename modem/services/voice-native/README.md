# A22x voice helper

This crate builds the Linux executable `a22x-voice`. It includes the PCM 2
handover logic previously implemented in `d16_route.py`. The process controls
the speech path for an existing call. The MM service owns call policy, user
choices, SIM selection and call state. The separate `a22x-callaudio` process
owns its desktop D-Bus service.

## Native R

The R profile requires the explicit `native-r` feature, Rust 1.89 or newer,
the adjacent `release-pins` crate and the MM daemon's shared SHA-256 module.
Use the complete source tree. Build the first command for the target platform.

```sh
source ./release-env.sh
cargo build --locked --offline --release -j1 --features native-r
cargo test --locked --offline --release -j1 --features native-r --bin a22x-voice -- native_r:: --test-threads=1
```

In this profile the optional screen worker requires the trusted BOOT
`/run/a22x/native-r.pins`, the canonical selected receipt and selector lock,
both component and service executable hashes, the two BOOT helper hashes,
all five selected markers and the voice and HFP entries in the approved
runtime manifest. Admission reads these files without launching any service.
The R build excludes the legacy controller allowlist and hash subprocess.
For explicitly requested Bluetooth it accepts only the pinned
`/run/a22x-selected/libexec/a22x-hfp/hfp-select`. A conflicting
`A22X_RUNTIME` fails. The desktop process keeps the active local user's
identity.

The worker checks the root MM owner, the MM to voice process relationship,
the executing images, and the unique MM and SensorProxy names before and
after a screen request. The current Authority1 bindings and child paths
must agree with both published SIMs' Voice lists. Only one active,
non-pending call is eligible. Speaker and all three Bluetooth flags must
be false. Both sensor properties must be true. The worker drains queued
changes before granting, checks again on renewal and stops on a failed
owner or file check. Existing panel checks and the two expiring pipe
leases still apply. The test filter above uses synthetic in-memory data.
It does not exercise a live bus, panel, sensor or process tree.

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
* `off` requests a standalone shutdown. The separate diagnostic mode
  `answer [output]` can answer a real call. It ignores old events, consumes
  a single new opportunity, and cancels the pending answer on an intervening
  connection or release. The service never needs this mode.
* Production commands are `/usr/bin/amixer`, `/usr/bin/aplay`,
  `/usr/bin/arecord`, the runtime's `hfp-select`, and `/usr/bin/sha256sum`
  for the legacy proximity controller allowlist. The two optional display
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
write ends that attempt.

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

The default build's proximity workers retain the original two exact SHA-256
controller checks in `src/screen.rs`. The current D17 controller is outside
this allowlist. Its proximity behavior therefore remains disabled here.
The separate workers need a supported panel, a unique current MM and
SensorProxy owner, a single active compatible call and two live pipe leases.
The panel writer leaves brightness and DPMS alone and yields to external
power changes. The legacy worker's Modem/0 path is limited to this guarded
compatibility feature.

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
