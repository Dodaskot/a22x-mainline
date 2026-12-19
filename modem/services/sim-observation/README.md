# Secondary SIM observation

This crate implements read-only policy for the secondary MM owner. It accepts
typed state and borrowed synthetic or independently checked observations. It
opens no files or bus connections, issues no commands and receives no secrets.
The four dependencies are local Rust crates.

## Service evidence

1. Keep one `State::default()` for a verified driver run. The owner checks
   driver health, ownership and full run before and after the reads. Decode
   each v2 line once with `Snapshot::parse`. If the UI also requires the
   boundary, use `Observation::parse` and pass its `sample()` to this layer.
2. Call `State::observe(Pair)`. The before and after samples must bracket any
   supplied signal or lane reading. The native profile observes both in order
   so the first can interrupt registration continuity. The record's run,
   epoch and card event identify the card. The profile serial separates
   withdrawn and republished observations of the same card.
3. On failure, absence or a changed owner, retire the old MM binding and
   cancel its outstanding work. For a visible line, bind the MM owner's
   strictly increasing secondary `Binding` to `radio.owner` with `State::bind`.
   Confirm service availability with `State::services(binding)` at use time.
   An old `Radio` is a projection from one poll. Any live action still requires
   the owner's independent authorization.
4. Send `State::interrupt()` on lost authority, suspension, malformed source
   data or an abandoned read. It returns a previously bound owner, if any.
   On driver restart retire this state and continue the MM generation sequence
   with a new state. The independent primary binding is outside this crate.

`Radio::owner` is always a secondary `Generation`. Wrap it as the secondary
witness when integrating with an MM model that also accepts a primary card
counter. `current` is the latest full snapshot. `cs_code` and `ps_code` represent
registered domains newer than this card observation. Conflicting home and
roaming reports yield unknown MM registration. An unregistered PS never
supplies a registered code. Card lock state and known signal quality are
separate fields.

The dedicated signal and optional data lane use `signal-core` with equal
bracketing snapshots and the confirmed secondary card. A recent zero is a
real measurement. Missing, stale or inconsistent readings clear the quality.
Use CLOCK_BOOTTIME nanoseconds for `deadline_ns()` and `expire()`, and
CLOCK_MONOTONIC milliseconds for `Lane::read_monotonic_ms`. Schedule expiry
even if there is no further driver activity. The lane age includes time spent
waiting between the read and publication.

## Presentation

`ReadOnlySlot2::card()`, `v1()`, `v2()` and `local(selection)` share the
observer, display projection and typed updates. Supply a distinct nonzero
connection serial on every bus acquisition. Supply complete health fields,
or `Read::Lost` on any parse or read error. The legacy observers use one
bounded record with a subsequent health check. `Double` carries both
observations and both health rechecks. Local mode additionally requires an
independent two-row card read in between two equal snapshots.

Handle `Update::withdraw` first, including dependency cancellation. Then apply
the `Intent` to publish a new surface, revise a changed display, do nothing
or schedule one deferred passive crosscheck under the same startup. An export
failure requires `interrupt()`. The observer retains the highest verified
snapshot across a lost window. It suppresses cached domain reports at join.
On a new card event it withdraws the previous display and requires newer
reports even inside the same epoch. After read loss local mode also excludes
reports at or below the last observed counter. These stricter conditions
account for four explicit differences in the Python replay.

`selection` parses only the three numeric card witnesses. Local `selected()`
requires the original anchor, exact continuity and a visible line. The helper
`confirmed_transition` checks the single witnessed epoch edge separately.
The surrounding settings owner handles policy, authority and confirmations.

Use a separate `Slot2Domains` for one secondary binding. Supply the original
event and `Context` at begin, receive and confirm. The adapter verifies its
pending request before passing a `DomainReply`. The order is packet, circuit,
then an independent settings confirmation. Clear on any loss of ownership,
read failure or interruption. `decorate_view` changes only display state,
access technology, registration and active status on a freshly derived
display. The supplement never changes the native snapshot or service rights.
The low-level observer leaves constant properties and publication to its
caller. The optional adapter below provides those policies. The caller
still owns SettingsSlot2 and all I/O.

## Optional observer adapter

Use one `Sidecar` per optional SIM2 observation surface. Supply the connection
serial and a verified `Health` to `poll`. The external owner implements
`Source` and `Publisher`. The source supplies bounded synthetic or validated
rows and independent guards. It can defer a single passive local crosscheck
for 24 ms if the bus and startup still match. No action may be resubmitted.
Use `slot2_card_exact` to retain the separate `INSIDE_PF_ERROR` label.
`slot2_card` is the earlier service-neutral projection. Both errors revoke
visibility. The observer retains the original label in `previous_label`.

`Objects::for_sample` contains every base property with its variant type.
The trusted adapter can provide additional secondary interfaces for the
data plane and per-SIM services. Apply their handlers in this order over
the default refusal handler. Register SIM before Modem, retire handles in
reverse order and publish state changes after all property changes.
`interrupt` retires the dependent owner even if the removal signal failed.
Keep this optional surface separate from a real MM export on the same path.

Local admission consumes a caller-side receipt for the exact witness.
`LocalPort` supplies only independent session evidence, the argument shape
and an opaque outcome. The crate never receives credentials or writes a
request. Ambiguous receipts remain spent. After `Decision::Awaiting`, only
advance `verify` to observe a single transition before the deadline. Reject
duplicate session fields, even if a later entry appears to correct the
earlier value. READY must coincide with the new epoch boundary.

`service_sample` distinguishes a skipped turn from lost service evidence.
Pass a checked observation to the independent MM service owner.
`mm-sim-state::State::sim2_service_ready` admits only reports newer than
the card, and its second effect requires a confirmed first effect. Any
unknown completion remains blocked pending separate reconciliation.

## Offline verification

Run in this directory with a private target directory. The cross commands
use the team's preconfigured offline `rust_arm64` function.

```bash
cargo fmt --check
cargo clippy --locked --offline --all-targets -j1 -- -D warnings
cargo test --locked --offline -j1
cargo build --offline --locked --release --example observation_differential --lib -j1
python3 -B -I tests/differential.py "$CARGO_TARGET_DIR/release/examples/observation_differential"
(
  rust_arm64
  cargo test --offline --locked --lib --tests -j1
  cargo build --offline --locked --release --example observation_differential --lib -j1
  python3 -B -I tests/differential.py qemu-aarch64 -L "$PKG_CONFIG_SYSROOT_DIR" \
    "$CARGO_TARGET_DIR/$CARGO_BUILD_TARGET/release/examples/observation_differential"
)
```

The Python driver selects the reference functions and observer methods by AST.
All clocks, bus identities, radio state, card reads, property publication
and lane reads are in-memory fixtures. The report distinguishes matching
decisions from mandatory stricter outcomes. The example is a test probe only.
