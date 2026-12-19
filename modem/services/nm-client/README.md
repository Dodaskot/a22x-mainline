# A22x NetworkManager client

This library drives asynchronous requests on a registered
`&dbus::blocking::Connection` provided by the MM owner. It does not open a
connection, acquire bus names, install callbacks, start services, spawn
processes, or access the modem or files. It has no internal worker or retry
loop. The test binary uses a separate isolated bus.

## Owner contract

1. Create `Client::new()` and install the five exported `MATCH_RULES` on
   the connection before starting any request. Use a dedicated supplied
   connection or forward replies from the existing MM dispatch loop in
   arrival order. Pass the unique name of the actual MM owner even if the
   client connection has a different unique name.
2. Start one operation with
   `snapshot(conn, mm_owner, op, now_ns, deadline_ns, query)`. The operation
   comes from network-core and carries the physical binding and original MM
   serial. All timestamps are BOOTTIME nanoseconds. A busy client returns
   `InProgress` without queuing a duplicate. The owner pumps the connection
   and forwards each message to `dispatch(conn, now_ns, &message)`. Schedule
   `poll(now_ns)` at `deadline_ns()`. The current D-Bus reply serial is
   available through `reply_serial()`.
3. Deliver every `Notice`, including any cancelled completion carried by
   an owner or settings event. On NM or MM loss invalidate network-core's
   settings, preparation, and recovery state. Forward settings events to
   the settings and automatic-profile readers. Forward WWAN state to the
   radio policy. On a card generation change call `interrupt(binding)`.
   Interrupt both core and client for every retired binding. A pending
   choice or a read of that peer also depends on the retired generation.
   Repeating an old interruption cannot cancel a new read.
   Call `reset()` before replacing a connection even if unique names match.
4. Use the completed snapshot in the same dispatch callback. Recheck the
   local card, selected lane, ownership and current policy before executing a
   directed action. Apply a returned intent once through
   `apply(conn, mm_owner, op, now_ns, deadline_ns, intent)`. The client checks
   the exact operation, latest snapshot and owner epoch. It queries both MM
   and NM ownership again before dispatch and after a successful response.
5. Report read failures to the originating core (including interrupted
   reads). A refused action before dispatch is a known rejection. For a
   dispatched action use `Completion::Applied` to call the original core's
   `observe`. Unknown outcomes block writes until independent reconciliation
   in both components. The client permits read-only reconciliation and
   requires a fresh snapshot after `reconciled(op, outcome)`.

## Read operations

| Query | Consumer |
| --- | --- |
| `Owner`, `Wwan` | `owner()`, `wwan_enabled()` |
| `Choice` | `complete_settings` or `with_choice` after the full profile and version pass |
| `Peer(slot)` | `peer_idle` for the specified peer. Treat a read failure as busy. |
| `Preparing` | `preparing` twice around the existing retained SIM2 request. Keep the second verified `Pin`. |
| `Recheck(&pin)` | `still_preparing` after link setup within a shared 700 ms deadline |
| `Recovery` | `recovery` with fresh MM evidence. Save `profile_path()` only after a successful watch. |
| `Reconnect(target)` | `target` after a network-core Connect intent for the selected slot |
| `Disconnect` | `target` only after bearer-core requests one old-slot peer disconnect |

The owner publishes an empty MM SIM identifier for BOOT. For discovery the
client projects `gsm.device-id` and `connection.interface-name` and applies
`a22x_network_core::profile_slot` through the core. The two valid pairs are
`a22x-modem` with `a22x-sim1` and `a22x-slot2` with `a22x-sim2`.
A nonempty `gsm.sim-id` excludes a profile. The decoder replaces foreign
device IDs and nonempty SIM IDs with a rejection marker. It retains no
hardware value for these fields. PREPARE and recovery reread the NM modem
identity on the directed device before accepting the final snapshot.

Before reading a recovery profile, the client matches the interface, MM
object path and software radio name on exactly one device. Any conflicting
claim or replacement of a previously witnessed profile ends the walk.
Both recovery passes read VersionId before and after GetSettings. A changed
path or version stops the second pass before another GetSettings. The final
directed read checks the version again before issuing an intent.

Every method call disables auto-start. Recipient, sender, reply serial and
reply shape must match. Recovery reads two complete walks and rechecks the
exact profile and device. An implicit reconnect requires one unambiguous
available profile. The legacy single-device case uses the original MM object
and retains the physical slot binding. A failed operation never falls back
to the other slot. Only policy fields are decoded, and unknown SIM identifiers
are discarded. No service credentials are requested or logged.

The path limits are 64 entries for NM device properties and 256 for the
settings list. An input over 1024 bytes per retained field, 128 sections or
512 fields per section fails closed. Each call is bounded to 700 ms, with a
5 second walk budget and a 2 second recovery budget. The caller's earlier
deadline always wins.

## Offline verification

```sh
cargo test --locked --offline -j1 -- --test-threads=1
cargo clippy --locked --offline --all-targets -j1 -- -D warnings
cargo build --locked --offline -j1 --release
```

`tests/private_bus.rs` starts a fresh local daemon for each case with an
empty environment and a private abstract socket. Its configuration provides
no service directories. The two simulated services have separate connections.
Each test explicitly kills and reaps its daemon. No host or user bus is used.
The ARM64 run executes the client, policy and fixture under QEMU user mode
against the same isolated host daemon. It exercises no phone or deployed NM.
