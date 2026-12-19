# A22x dual-SIM profile settings

This caller connects the read-only NM reader in `a22x-profile-io` with the
per-slot policy in `a22x-profile-policy`. It reuses the modem view and signal
rules from `a22x-nm-client`. It opens no connection, performs no activation
and requests no secrets. It does not change the SIM1 APN startup sequence.
Python is used only in the source-tree comparison test.

## Selection

Use `marked` to recognize a managed declaration and `auto` to validate its
structure for a particular binding. Use `prefer` for ranking one observation
and `accepted` for a strict single-snapshot check. A marker alone grants no
permission. A live policy decision requires `Settings`.

The BOOT modem view has an empty `sim_id`. The device name, interface and
binding slot must agree. Each eligible GSM row must have an absent or empty
`sim-id`. An operator profile still needs the home operator and a managed
profile still needs its explicit marker and disabled autoconnect.

| Binding | Modem and GSM device-id | Connection interface-name |
| --- | --- | --- |
| One | `a22x-modem` | `a22x-sim1` |
| Two | `a22x-slot2` | `a22x-sim2` |

Both complete typed GSM snapshots must match, even for an unselected
profile on the other slot or a field unused by ranking. The unpinned
entry points in `profile-policy` preserve the original Python behavior.
The BOOT policy deliberately requires both names for both slots.

## MM owner integration

1. Install `MATCH_RULES` once on the owner's registered connection. Use one
   `Settings::default()` for the lifetime of that connection and provide
   BOOTTIME nanoseconds. A replacement connection needs a fresh owner.
2. Call `bind(binding)` for a new nonzero generation on the affected slot.
   Call `start(op, now_ns, modem, roaming)` once per logical read. The operation
   carries the original serial, strictly increasing within that binding.
   The owner supplies the home operator and a known roaming state.
3. Drive `step(&connection, now_ns)` after starting and after dispatching.
   Flush the channel in the owner's event loop. Forward incoming messages
   in order with `dispatch(&connection, now_ns, &message)`. Service
   `deadline_ns()` with `expire(now_ns)`. Each method budget is 500 ms and
   the complete read lasts at most 3 seconds.
4. Consume every returned decision once, matching the original operation
   including its generation. Each call returns at most two decisions. Only
   two equal reads against one stable NM owner can give a positive result.
   Keep the returned owner, profile handles and input values out of logs.
5. Call `cancel(op)` on policy cancellation and `interrupt(binding)` on slot
   withdrawal. A newer generation also discards its predecessor. These
   withdrawals suppress completion. The other slot remains independent.

For an operation already owned by the secondary profile reader in
`profile-io`, use that single reader. Starting the same read through two
callers would duplicate work. A returned decision never authorizes switching
SIMs, writing a profile, or activating a connection.

## Offline validation

The development checkout needs sibling crates, the original
`sim2_profile.py` source, Python 3 and a local `dbus-daemon`. Test daemons
use explicit private addresses, no service directories and synthetic NM
owners. The tests do not access the system or user bus.

```sh
cargo fmt --check
cargo clippy --locked --offline --all-targets --no-deps -j1 -- -D warnings
cargo test --locked --offline -j1
cargo build --locked --offline --release -j1
```

The Python comparison runs 4,096 cases for each slot through the unmodified
selection functions and fake asynchronous callbacks. Python receives its
original profile format. Rust receives the same rows plus the required
matching interface name. The tests compare the marker, managed profile,
preference, strict acceptance, callback count and final read verdict.
Crossed and missing names are separate negative tests for the new contract.
