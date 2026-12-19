# A22x signal observations

This stateless library converts measurements from a single poll. The MM
owner checks driver health, confirms each card and clears the old quality on
missing reads, withdrawal, suspend or a generation change. It supplies both
clocks. The library has no I/O, storage, retries or external dependencies
beyond the local `a22x-telephony` crate.

## Integration

For SIM1, call `primary(Slot::One, radio.status, rsrp, nr_rsrp).as_tuple()`
only after confirming an unchanged primary card around the fresh state read.
Preserve absent fields as `None`. The RSRP field indicates measurement
support. The stronger negative LTE or NR reading uses the same bounded
−120 to −80 dBm scale as the original daemon.

For SIM2, construct `Evidence` from the admitted profile and two identical
`Snapshot` values around the measurement. Check the current MM owner and
driver run independently. Use the actual before and after observations.
Never synthesize the second observation from the first.

```rust
use a22x_signal_core::{secondary, Evidence, Quality};
use a22x_telephony::{
    registration::{CardKey, Snapshot},
    subscription::{LineState, Slot},
};

fn quality(
    before: Snapshot, after: Snapshot, confirmed: CardKey,
    state: LineState, signal: &[u8], boottime_ns: u64,
) -> Quality {
    let e = Evidence { slot: Slot::Two, state, confirmed, before, after };
    secondary(&e, signal, boottime_ns)
}
```

* `secondary` validates the complete SIM2 signal v1 prefix with the native
  v2 snapshot decoder, including the private boundary. The record needs a
  consistent network, metric family and representable percentage. Pass a
  fresh CLOCK_BOOTTIME reading in nanoseconds.
* The optional older lane uses `from_lane(&e, bytes, read_ms, now_ms)`.
  Bracket this separate source as well. Use CLOCK_MONOTONIC milliseconds
  for both times. The source must have one unambiguous ` sig2=` field and
  one exact registered access code. Only the matching GSM or LTE value
  contributes, independent of the currently selected data SIM.
* A recent 0% measurement is valid. Check `recent` before using the lane as
  a fallback. Both sources expire at 15 seconds. The lane age includes
  elapsed time since the read and rejects a clock regression.
* For every failed check, publish `Quality::UNKNOWN.as_tuple()` to clear
  any previous measurement. Inspect the result anew on every poll.

## Deliberate differences from Python

No registration means unknown, even when Python reported a recent zero.
Missing measurements remain unknown, including the old nonrecent 50% and
60% placeholders. Lane reports with contradictory home and roaming states,
pre-card events, malformed or repeated fields, or expired observations are
also unknown. The lane reader accepts a single ASCII line up to `MAX_LANE`
bytes with an optional final LF and unsigned 64-bit fields.

## Synthetic checks

The reference script extracts only the relevant class, constant and function
definitions from the Python AST. It substitutes an in-memory lane reader.
The report separates exact matches, policy differences and unexpected
results. The probe and Python script are test-only.

```bash
cargo test --locked --offline -j1
cargo clippy --locked --offline --all-targets -j1 -- -D warnings
cargo build --locked --offline --release --example signal_differential --lib -j1
python3 -B -I tests/differential.py "$CARGO_TARGET_DIR/release/examples/signal_differential"
(
  rust_arm64
  cargo test --locked --offline --lib --tests -j1
  cargo build --locked --offline --release --example signal_differential --lib -j1
  python3 -B -I tests/differential.py qemu-aarch64 -L "$PKG_CONFIG_SYSROOT_DIR" \
    "$CARGO_TARGET_DIR/$CARGO_BUILD_TARGET/release/examples/signal_differential"
)
```
