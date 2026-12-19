# A22x Authority1 differential tests

This crate compares two independent private D-Bus providers. One executes the
SHA-256-pinned Python methods using the existing synthetic provider. The other
is the default private build of native/mm-daemon using its temporary card
files and a local datagram peer. Both bus addresses must identify fresh test
sockets. The Python fixture creates an uninitialized owner and supplies
synthetic observations in place of hardware. It retains the original
PerSim.card_now, PerSim.exported and ModemAuthority.authorize methods.

No service or guest features are enabled. The supervised policy, the host
bus, activation and any physical operation are outside the test. The tests
never read an inbox, use a real subscriber or contact a network. Keep the
existing synthetic fixture and its private directory checks in place.

## Scope of the results

The 97 cases cover both Authority1 methods, all nine inner routes, type and
ownership checks, line replacement, child revocation, per-line lists,
pending work and delayed replies. Both references and both CPU targets
must agree on the case records. Each run compares 83 matching results,
six known differences and eight states injected only in the Python provider.
Ordinary child paths are local to their respective processes. Compare the
resulting ownership, service, generation and pending bits. Error names and
the typed synthetic USSD strings are compared exactly. Error prose is out
of scope.

* The daemon reports changes for new children and for two hidden transitions.
  Python reports changes when visible serials change.
* After loss, PUK, PIN and recovery the primary serials are 2 in Python and
  5 in native MM. On secondary return they are 2 and 3. Both deny stale
  requests.
* A retired primary child under a fresh generation yields WrongState in
  Python and NotFound in native MM. Both reject the operation.

The standalone Rust library represents the Python public serial separately
from a native Binding. It leaves access checks, wire types, actual work and
I/O with the owner. It is not linked into the daemon. The projection example
checks the 14 differing or reference-only results plus four control cases on
both architectures. These results have their own section in the mapping.

## Library contract

Call Authority::refresh with both current observations before binding new
objects. Register each live handle exactly once with bind. Keep retired
objects until their owner removes them. Use remove on actual object removal.
Update pending using the original Binding. Use withdraw to signal an
immediate revocation even when the next observation could have the same
public values.

Authority::snapshot refreshes both slots and returns a borrowed view.
Snapshot::line and Snapshot::child return only visible serials. The caller
must authenticate the sender and type-check the wire arguments before
Snapshot::invoke. Its fresh callback must read the current accepted witness
again. Only a matching witness reaches the supplied callback, which gets
the underlying Binding. A serial is never used as a replacement Binding.
The nested guard clears on success, error or unwind. The callback remains
responsible for service-specific gates and any asynchronous completion.

## Offline reproduction

Use the repository root, an empty private output directory in OUT, an
absolute build directory in CARGO_TARGET_DIR and the existing offline
Cargo environment. The two Python inputs share the same tested method
bodies. The script compares the AST of every mapped function. Only the two
listed native files are overlaid from the later commit.

```bash
set -euo pipefail
export CARGO_NET_OFFLINE=true
: "${OUT:?private output directory}" "${CARGO_TARGET_DIR:?private build directory}"
base=3ab839e41b5e48821bbceb79a0ca005595fe5503
overlay=36898722d7742d4e90cddc0d25fcf69bb8ab1d86
original=17a5639100a1e45840d5b123717a8368f648749d
p=packaging/a22x
mm=$p/native/mm-daemon
legacy=$p/modem-userspace/root-usr/lib/a22x/lib
mkdir -p "$OUT/base" "$OUT/python-17a5639" "$OUT/build-tmp"
export TMPDIR="$OUT/build-tmp"
git archive "$base" "$p" | tar -xf - -C "$OUT/base"
git archive "$overlay" "$mm/src/incoming.rs" "$mm/tests/inbox.py" |
  tar -xf - -C "$OUT/base"
git archive "$original" "$legacy/a22x-d17-auto-v1/a22x-modemd.py" \
  "$legacy/a22x-d17-auto-v1/lib/sim2_profile.py" "$legacy/a22x-volte/dialplan.py" \
  "$legacy/a22x-modem/a22x_mms.py" "$legacy/a22x-modem/a22x_sms.py" |
  tar -xf - -C "$OUT/python-17a5639"
cd "$p/mm-authority-test"
```

Run the following function once in the host environment, then in a
subshell with the existing AArch64 GNU Rust compiler, cross linker,
target-specific pkg-config sysroot, matching rustdoc and QEMU runner.
The first argument selects the expected capture names. The ARM invocation
must have CARGO_BUILD_TARGET=aarch64-unknown-linux-gnu and the runner
configured as qemu-aarch64 -L followed by the same sysroot path.
The private bus fixture always creates its own disposable directory in /tmp.

```bash
run_authority_capture() (
  set -euo pipefail
  cpu=$1
  binary=$CARGO_TARGET_DIR/release/a22x-modemd
  unset A22X_REPLAY_QEMU_SYSROOT
  if [ "$cpu" = arm ]; then
    export A22X_REPLAY_QEMU_SYSROOT="${PKG_CONFIG_SYSROOT_DIR:?}"
    export RUSTFLAGS="${RUSTFLAGS:-} -C link-arg=-Wl,-rpath-link,$PKG_CONFIG_SYSROOT_DIR/usr/lib/aarch64-linux-gnu"
    binary=$CARGO_TARGET_DIR/aarch64-unknown-linux-gnu/release/a22x-modemd
  fi
  cargo build --manifest-path "$OUT/base/$mm/Cargo.toml" --release --offline --locked -j1
  cargo test --offline --locked -j1
  cargo build --release --offline --locked -j1
  cargo run --release --offline --locked -j1 --example projection > "$OUT/$cpu-projection.tsv"
  for oracle in original current; do
    source_tree=$OUT/base
    if [ "$oracle" = original ]; then source_tree=$OUT/python-17a5639; fi
    capture=$OUT/$oracle-$cpu.json
    python3 -IB tests/differential.py --stage "$OUT/base" \
      --reference "$source_tree" --program "$binary" > "$capture.partial"
    mv "$capture.partial" "$capture"
  done
)
run_authority_capture host
# In the project's cross environment, run_authority_capture arm.
# Once both captures exist, generate the two separate source mappings.
python3 -IB tests/mapping.py "$OUT" --source original > "$OUT/mapping.json"
python3 -IB tests/mapping.py "$OUT" --source current > "$OUT/mapping-current.json"
```

The Python driver uses the installed dbus and gi modules and a private
dbus-daemon. Capture files contain call counts from Python code objects
keyed by qualified name and co_firstlineno. Counts include setup between
observations. The maps preserve decorator lines and def lines separately.
Only methods with complete coverage inside the stated contract receive
OFFLINE_PASS. Standalone Rust results do not alter daemon status.
