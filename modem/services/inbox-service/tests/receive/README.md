# D18 incoming SMS comparison

The packaged Python profiles select PerSim and automatic SIM2. The daemon
creates PerSim and schedules `sms_poll`. Its sole call to `_Sms2Inbox.attach`
is in `attach_secondary_store`, which refuses a PerSim owner before invoking
the supplied store. No packaged caller injects that store. The probe checks
the profile flags, Python AST, refusal with a synthetic store and absence of
calls to all 15 private adapter methods. The optional paired source remains
available to external Python fixtures. Those 15 methods receive no credit.

D18 establishes its boundary in `Inbox::attach` by recording existing files
as history. `queue`, `poll_writer` and `admit` check a fresh batch and its
native receipts against the binding and file contents. `poll_with` assembles
and publishes complete messages. `snapshot` borrows verified rows for one
generation. `interrupt` and a backend line change retire those objects.
These checks cover the active D18 role without reproducing the D17 paired
lease protocol.

The standalone driver uses synthetic inputs and real file I/O in a fresh
private directory. The acknowledgement callback checks each expected
receipt once. The original Python methods run with a local recorder for
signals. Neither side opens a bus or submits a message. The observer checks
lists, routing, changes, file movement and decoded properties. It sorts
unordered batches and retains list order in the explicit routing scenarios.
The three routing modes include unsent drafts. SIM1 collector admission uses
a synthetic callback. Full MMS collection and bus delivery are outside scope.

Each Python source and CPU must produce the same 104 comparisons. The seven
known differences remain visible and any unexpected result fails the run.

* Three historical files, one untagged and one for each slot, appear in
  Python. D18 retains them without claiming ownership for a fresh binding.
* Two cases use distinct equal-length binary bodies. Python deduplicates
  their display placeholder. Rust keeps both bodies distinct.
* Two cases compare the raw `mm_child` Storage field (0) with Python (2).
  This fixture covers the component at `47f7e10`. It does not evaluate
  storage overrides made by a later MM Manager.

## Standalone Cargo tests

Run `cargo test --locked --offline -j1` in this directory. Seven replay
tests feed fixed command streams to the same parser and output writer as
the executable. They exercise sequence wrap and duplicate archives,
cross-SIM multipart isolation, exact expiry, SIM1 holds, old files, binary
identity and all three draft routing modes. Each replay creates a separate
private directory. Set TMPDIR to a fresh absolute directory when running
the executable or tests under a shared runner.

### Current D18 ownership

Run `cargo test --locked --offline -j1 -- d18::` for five additional Rust
tests. Each compares the filesystem inbox and a complete set of independently
attributed records on **separate backends**. Only this test build enables
`sms-service/d18-records`. Both sides share the decoder and the routing
library. The test compares ownership, lists, metadata, object IDs and
archive results. It provides no evidence of a Python call or bus delivery.

The inputs use an alphabetic sender and the same multipart reference on both
slots. An old file at startup or a fragment from a retired generation cannot
complete a current message. During deletion, a change to an unrelated line
allows the original completion. Loss of the owner or mirrored caller makes
the reply stale even after both files reached the archive. A repeated Delete
of a removed child returns `NotFound`. The legacy paired adapter had a
separate set of previously removed paths for successful repeated dismissal.

In the packaged D18 source at `57038bc`, the automatic second slot and
PerSim select the ordinary Python reader. In the native supervised service
the manager checks an empty queue before attaching the inbox and checks the
specific lane again when binding it. The guest profile skips attachment.
The mirror scenario exercises the routing library. It does not assert that
the native service selected that mode. The private adapter's 15 methods
remain outside these checks.

## Reproduction

Run in Bash from `packaging/a22x/inbox-service` on the candidate based on
`0a2f78e`. Its Python source is byte-identical to the `47f7e10` source pin.
Set `EVIDENCE` and `CARGO_TARGET_DIR` to fresh absolute paths and
`ARM_SYSROOT` to the prepared AArch64 GNU sysroot. Use the existing offline
host and cross Rust environments, including the AArch64 linker, pkg-config
and QEMU runner. Python needs the same GI dependencies as native/tests.

```bash
set -eu
export TMPDIR="$EVIDENCE/tmp"
mkdir -p -m 700 "$TMPDIR" "$EVIDENCE/original"
repo=$(git rev-parse --show-toplevel)
a=packaging/a22x/modem-userspace/root-usr/lib/a22x/lib
git -C "$repo" archive 17a5639100a1e45840d5b123717a8368f648749d \
  "$a/a22x-d17-auto-v1/a22x-modemd.py" "$a/a22x-d17-auto-v1/lib/sim2_profile.py" \
  "$a/a22x-volte/dialplan.py" "$a/a22x-modem/a22x_mms.py" "$a/a22x-modem/a22x_sms.py" |
  tar -xf - -C "$EVIDENCE/original"
cargo test --locked --offline -j1
cargo test --manifest-path tests/receive/Cargo.toml --locked --offline -j1
cargo build --manifest-path tests/receive/Cargo.toml --release --locked --offline -j1
# Switch to the prepared cross environment for the following two cargo commands.
target=aarch64-unknown-linux-gnu
cargo test --target "$target" --locked --offline -j1
cargo test --target "$target" --manifest-path tests/receive/Cargo.toml --locked --offline -j1
cargo build --target "$target" --manifest-path tests/receive/Cargo.toml --release --locked --offline -j1
for source in original current
do
  tree="$repo"
  if [ "$source" = original ]; then tree="$EVIDENCE/original"; fi
  python3 -IB tests/receive.py "$CARGO_TARGET_DIR/release/inbox-receive" \
    --tree "$tree" > "$EVIDENCE/receive-$source-host.json"
  python3 -IB tests/receive.py "$CARGO_TARGET_DIR/$target/release/inbox-receive" \
    --tree "$tree" --sysroot "$ARM_SYSROOT" > "$EVIDENCE/receive-$source-arm.json"
done
python3 -IB tests/receive_map.py "$EVIDENCE" --target "$(git rev-parse HEAD)"
```
