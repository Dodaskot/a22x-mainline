# A22x network policy

This library performs no I/O. It borrows typed observations from the MM owner.
Its only dependency is the existing telephony contract with default features disabled.
The caller owns files, timers, the bus, and execution of any directed action.
Never reuse an MM operation serial or log profile, address, or card data.

## BOOT profile identity

The BOOT adapter publishes an empty SIM identifier. Use the software device
names in `DEVICE_IDS` and the slot ports for profile discovery. The old
`SIM_IDS` constant has been removed. Call
`profile_slot(device_id, interface_name, sim_id)` on GSM profiles.

| Slot | MM device identifier and `gsm.device-id` | `connection.interface-name` |
| --- | --- | --- |
| SIM1 | `a22x-modem` | `a22x-sim1` |
| SIM2 | `a22x-slot2` | `a22x-sim2` |

Both fields must match exactly. Omit `gsm.sim-id` or leave it empty.
Missing fields, mixed pairs, hardware identifiers and pseudonyms in the
SIM field do not identify a slot. The single-device adapter can use
`a22x0` only with an explicit physical binding, its exact device name and
an empty SIM field. It cannot infer a slot from that shared interface.

GNOME choice uses `connection.type=gsm` and IPv4 route metric 1040 on
exactly one matching slot. Autoconnect determines availability independently.
Only a nonzero, stable VersionId can contribute. On generation changes
interrupt each reader even when its initial operation names the other slot.
A replacement invalidates the shared scan and the retired slot's cached
path and availability. Recheck the selected slot before storing a change.

## Integration

- Use nanoseconds from BOOTTIME for scheduling and the shared `Binding` for the
  chosen physical slot. The freshness gate alone takes MONOTONIC milliseconds
  to compare against the kernel counters. On a replacement, flight, or restart,
  call `interrupt(binding)` on all active state machines before advancing the
  generation. Call `Recovery::forget`, `Preparation::owner_changed`, and
  `Settings::owner_changed` on NM name loss or bus replacement, even when the
  unique sender reacquires the name. Cancel any retained bearer request then.
- `data_choice(Setting::Missing)` defaults to SIM1. All other failures and
  malformed preferences produce no choice. `Lane::parse` needs six distinct
  counters. Pass the selected slot and `data_owner(lane, selected)` to the
  bearer policy. Never redirect a refused request.
- Call `State::prepare` on each ordered observation of the requested slot.
  Supply `Request::confirmed` from an independent preference, lane, and card
  read immediately before a switch. Only an automatically resolved profile of
  that same SIM2 generation may populate `Apn`. The two sides of the comparison
  are both required. `Intent::Idle` has no completion. For each Switch or Connect
  submit exactly one `Event` to `observe`. A confirmed switch returns
  `switched_from` for immediate old bearer withdrawal. Apply the bearer
  engine's cancellation and scheduling updates using `cancel_reconnect` and
  `schedule_reconnect`. Use a profile path when `Target::path` is present.
- Feed `Primary::removed` on removal. Compute session availability with
  `status.pdn == Some(5) && alias_exists && primary.fresh(...)` and
  `Primary::session`. On address change withdraw and defer recovery by four
  seconds. `Primary::recovery_mode` is a polling hint. Withdraw before collecting
  Down evidence. The owner checks the earliest outstanding deadline and also
  feeds normal observations, policy changes, and transport completions.
- `Settings::poll` opens at most one read. Forward settings signals to
  `changed`. Supply the entire ListConnections set to `nm_choice`, with
  VersionId read before GetSettings and again for all used paths at the end.
  Pass the result to `complete` with the independently read preference. For a
  Store, write its exact content with a protected temporary file, fsync, atomic
  replacement and report the outcome to `stored`. Preserve the distinction
  between a missing file and a read error.
- Preserve typed variants, duplicates and missing fields. Request only
  GetSettings, never GetSecrets. Project the permitted binding and policy keys
  and discard unrelated values. Use the actual unique reply sender for
  `nm::Read::owner`. Calls must disable autostart and consume at most 700 ms
  apiece under their shared step deadline.
- Feed `nm::peer_idle` the peer slot and complete device list. On read failure
  pass false. For SIM2 verify `nm::nm_caller` before retaining the first request.
  Run `Preparation::begin`, `checked`, `repeat`, `checked`, `start_recheck`,
  `finish` in order. Each successful check returns the same nonzero activation
  serial for bearer-core. The owner of that request enforces its 100 second wait.
  Each complete walk has a 5 second budget and the final directed reads have
  one shared 700 ms budget. Cancel the operation on any interrupted read.
- For SIM1 call `Recovery::prepare` before querying NM. On success collect two
  independent walks and a final version, device, owner, and local stamp for
  `checked`. The address token must represent the full canonical session with
  DNS data. `Action::Remembered` completes a watch. Directed actions must target
  the returned unique owner and paths exactly once. Report a read failure to
  `failed` and a dispatched result to `observe`. Apply a returned
  `poll_after_ns` via `Primary::defer_recovery`. Call `note_close` on every
  MM disconnect before the publication revision advances.
- Unknown write or activation results hold a barrier. Only independent
  reconciliation of the original operation can clear it. A read timeout never
  implies a successful action. No background tasks run inside the library.

## DDS mode handover

`dds::Transfer` is an isolated policy for the interval after the explicit
DDS target was acknowledged and the previous internet session went down.
The owner supplies a unique request, both current card generations, modem
boot and service generations, an exclusive BOOTTIME deadline, uninterrupted
observation sequence and both policies. Missing preference evidence blocks
entry. `None` in a preference means the absence of a user restriction was
confirmed. Each populated preference must match the intended final mode.

1. Call `begin` once with a fresh pair in physical SIM1/SIM2 order. The only
   automatic case has (30, 0) on the old slot, (14, 0) on the target and
   explicit NR permission there. Already-correct, LTE/LTE, missing and other
   modes produce no action.
2. Consume each `Change` once. Preserve the exact token for `Completed`.
   A positive acknowledgement requests a fresh `Readback` of **both** slots
   after that acknowledgement. Cached modes, preferences and registration
   reports cannot serve as readings. Only verified LTE/LTE allows raising the
   target. Its own readback must confirm the complete final pair.
3. Keep the instance and its `original()` through failure. Only a definite
   target rejection permits an explicit `Restore` with new LTE/LTE evidence.
   Restoration checks both preferences and old-slot NR permission again and
   needs its own acknowledgement and pair readback. It never changes DDS.
4. Call `interrupt` on loss of evidence or an expired request. Unknown outcomes
   require independent reconciliation by the owner. Never recreate the request
   or retry a decision. A completed mode transfer proves neither an active NSA
   link nor data ownership. The owner establishes session and path separately.

### Portable owner

`dds::executor::execute(owner, target, deadline_ns)` runs one synchronous
attempt on the owner's serialized port. Call it once for a reserved serial.
The owner retains uncertainty across invocations, checks the uninterrupted
source, validates the old session release and competing requests, and
rechecks the actual grant under its lock at dispatch. All method deadlines
are exclusive BOOTTIME nanoseconds. The port must enforce them directly.

* `Authorization::Denied` permits no mode operations. `Inspect` permits
  only the initial GET pair. `Apply` requires separate external approval.
  Unknown or malformed persistent preferences block entry. Use
  `Preference::Known { common: Some((30, 0)), per_slot: [None; 2] }` only
  for a verified shared NR preference without per-card restrictions.
* The explicit target must match the selected, settled, fault-free lane.
  Both cards, owner, boot, serial, policies and switch count remain fixed.
  Each complete pair is read previous slot first. Each successful transfer
  uses two initial GETs and two SETs, each followed by two independent GETs.
  CP values 75 and 11 map to MM (30, 0) and (14, 0) respectively.
* The owner projects validated radio-core n086 receipts into `Proof`. Validate
  witnesses, record IDs, request/ACK correlation, fault counters and the
  fresh GET immediately preceding each SET there. Use the independent
  verified GET after an ACK on the affected slot. `Proof.mode` for an ACK is
  the requested mode. Each observation must fit the five-second freshness
  window, including time spent waiting for the other slot.
* A terminal refusal on the first SET preserves the original modes. A refusal
  after confirmed LTE/LTE returns `Recovery::Manual`. A lost or ambiguous
  effect returns `Recovery::Reconcile` with no verified pair. Preserve the
  original pair for review. The executor issues no compensating action.

### One-shot profile recovery

Use `dds::reconnect::Planner` only for an externally reserved operation.
Preserve the unique operation serial and the owner's durable barrier. The NM
owner supplies a complete ListConnections projection with version checks,
two independent NM walks and a final directed check for every `Survey`.
Pass a fresh `Witness` from the same observation. Its separate user consent
must cover this exact profile. The profile path, UUID, version, device,
unique NM sender, ownership epoch and physical card must remain stable.

1. `Planner::remember` captures the active profile before the mode transfer
   with NM state 100, MM state 11 and a connected internet bearer. Exactly
   one enabled, pinned, high-priority GSM profile must match the GNOME
   selection. Only use the report from this same reserved DDS attempt.
2. After `Stop::Complete`, call `plan` once with new evidence. It requires
   the same selected slot and settled lane, PDN 5, NM state 30 with no active
   connection, MM state 8 and no internet bearer. Use the exact returned
   operation, profile and port for the existing client's reconnect query.
   Keep the general reconnect scheduler inactive during this transaction.
3. Before applying the intent, recheck current owner, device, VersionId,
   selection, authority, consent, availability and the exclusive deadline.
   Invalidate the plan on any intervening settings or owner change.
   `completed` takes the original operation and its actual delivery outcome.
   A timeout or an unknown outcome never releases another action.
4. Only `confirm` can accept a fresh independent 100/11/connected observation
   with a new active object. A newer MM authority generation is acceptable
   after delivery only for the same physical run, card epoch and card event.
   Refusal, uncertainty, stale evidence or a changed profile never selects
   another SIM or issues another request.

An owner using the existing `a22x-nm-client` can translate the borrowed plan
as follows. The device path and version come from fresh directed checks.

```rust
use a22x_network_core::{dds::reconnect::Activation, nm::Modem};
use a22x_nm_client::{Intent, Query, Snapshot};

pub fn query<'a>(plan: &Activation<'a>) -> Query<'a> {
    Query::Reconnect(plan.target)
}

pub fn checked_activation(
    plan: &Activation<'_>,
    read: Snapshot,
    device_path: &str,
    version: u64,
    modem: Modem<'_>,
    roaming: bool,
) -> Result<Intent, a22x_network_core::Error> {
    if read.operation() != plan.op || read.owner() != plan.owner
        || read.profile_path() != plan.target.path
        || device_path != plan.device || version != plan.version
    {
        return Err(a22x_network_core::Error::Stale);
    }
    read.target(modem, roaming)
}
```


## Offline verification

Run from this crate with its offline Cargo cache. The test-only differential
probe executes synthetic cases against selected unmodified Python definitions.
It uses in-memory GLib variants and no actual bus. The example is omitted from
normal builds.

```sh
cargo test --locked --offline -j1
cargo clippy --locked --offline --all-targets -j1 -- -D warnings
cargo build --locked --offline --release -j1 --lib --example network_oracle
python3 -B tests/differential.py "${CARGO_TARGET_DIR:-target}/release/examples/network_oracle"
```

See `tests/lane.rs` for confirmed and uncertain actions, `tests/settings.rs`
for edge-triggered choice, and `tests/binding.rs` for the complete SIM1 and
SIM2 proof sequences.

### Intentional differences from Python

The differential probe compares 1,692 policy scenarios using equivalent
slot assignments in each representation. It requires two rejections when
the final PREPARE port changes and one when the recovery watch lacks a
device binding. A separate 64-case matrix gives both implementations the
same wire fields. It expects 32 old pseudo-SIM profiles to be ignored and
two new exact pairs to become discoverable. All 1,719 remaining outcomes
must match. See `tests/identity.rs` for independent pair and generation tests.

### Recovery and preparation comparisons

Run from this crate with an existing private output directory in `out`.
The core test captures typed outcomes. The client tests run on the isolated
synthetic bus described in [nm-client](../nm-client/README.md).

```sh
cargo test --locked --offline --lib -- --test-threads=1 --nocapture > "$out/core.log"
cargo test --locked --offline --manifest-path ../nm-client/Cargo.toml --test private_bus -- --test-threads=1 --nocapture > "$out/client.log"
cargo build --locked --offline --example network_oracle
python3 -B tests/recovery_compare.py --out "$out" --logs "$out/core.log" "$out/client.log" --oracle "${CARGO_TARGET_DIR:-target}/debug/examples/network_oracle"
```

Use `--source FILE` before `--oracle` to select the original Python
definitions. The comparison writes both raw projections and the verdicts.
The 320 `pairs` and 34 `translated` cases encode the same logical slots
using each implementation's identifiers. The other profile matrices use
identical fields. All data are synthetic. One stable owner epoch is assumed
for individual MM stamps. Owner changes have separate client tests.

Of 2,473 scenarios, 2,229 have matching results. Each of the remaining 244
has two independent expectations in `tests/recovery_compare.py`.

* 221 exercise the BOOT identity rules above, including the local modem
  view and the single-device port.
* 14 require SIM2 to retain device membership, port, type, autoconnect,
  available profile, active GSM type and UUID through the final check.
* 2 reject an edit during a single SIM1 snapshot. Each snapshot requires
  a repeated VersionId, including in the pure policy interface.
* 6 require the final SIM1 device and IP interface to remain suitable.
* 1 blocks a fresh recovery watch following an unanswered activation until
  independent reconciliation. The original lease has already been spent.
