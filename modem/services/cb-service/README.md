# A22x Cell Broadcast service

`a22x-cb-service` is the MM owner's stateful adapter around `a22x-cb-core`.
Only SIM1 is active. The service never opens a device, sends a command,
spawns a helper, connects to a bus or reads the environment. The caller
provides validated snapshots and executes typed effects once.

## Owner contract

* Supply a separately opened, effective-UID-owned 0700 `cb.v1` directory to
  `Service::open(journal)`. Keep one service for the lifetime of MM. It
  independently locks the directory even if the caller duplicates a handle.
* Verify the current physical run and SIM1 event counter before calling
  `bind(owner, run_ns, card_event, now_ns)`. All three numeric arguments are
  u64. The event counter must be a nonzero u32. MM supplies the fresh
  `Binding`. A changed public MM generation can recover deduplication only
  with the same independently witnessed run and card counter. Decreasing
  BOOTTIME or a regressed card counter within a run is rejected.
* At bind, seed the active source from the current snapshot before processing
  new events. The initial head establishes a cursor. Old rows and partial
  messages are never replayed into the new generation.
* Call `Service::process(owner, now_ns, event)`. The return value carries the
  original owner, ordered alerts, a read-fault flag, the missing row count
  and optional channel verdict or recheck. Pass `Event::ReadFault` on I/O
  failure. Use CLOCK_BOOTTIME in nanoseconds for all service times. Process
  `Event::Tick` at `deadline_ns()` if present.
* Revalidate the MM owner and the physical witness immediately before
  dispatch. Check `reserved(alert.owner, alert.serial)`, then consume the
  alert exactly once. Pass the fixed type `cell-broadcast`, `alert.title`
  and `alert.body` as separate UTF-8 arguments. No shell is involved.
  `alert.message_serial` is the source identifier. `alert.serial` is the
  unique journal ticket. They are separate from transport serials.
* Complete with `complete(owner, serial, Outcome)`. Use Confirmed only for an
  unambiguous handoff, Rejected for a proved refusal and Unknown if the
  result is uncertain. This receipt never attests to visible user delivery.
  Neither an in-flight reservation nor an unknown result creates a retry job.
* On READY loss process `Event::ContextLost`, then `interrupt(owner)` on
  withdrawal. Discard outstanding external effects for that generation.
  An old callback cannot settle a new ticket.

## Sources

The owner passes the full validated `Node::Sec` string as
`Event::Legacy(snapshot)` only when the dedicated interface is absent.
The MM event selector checks the 32768-byte, 64-record SEC bounds. A single
identical trailing row is allowed. Other consumers keep their own cursors.

The dedicated interface in `a22x_sms` uses `cb_heads` (64 bytes maximum,
v1 followed by two unsigned u64 counters) and `cb0` (8192 bytes maximum,
one to 32 complete rows when the head advances). Pass
`Event::Dedicated { head, rows, seen_ms }` with the full CLOCK_MONOTONIC
milliseconds sampled before handling any pages. Sequence numbers are nonzero
u64 and device time is the low u32 of monotonic milliseconds. IPC0 tokens
040d/3, 041a/3 and 8001/2 require respectively zero or 180, two and ten
lowercase hex digits. A malformed dedicated read cannot reactivate SEC.
The dedicated source choice survives MM restarts within the run.

## Journal and failures

The journal records the run and card witness, public generation, ticket
numbers, channel and message serials, BOOTTIME stamps, disposition and
channel-change barrier. It contains no alert text, profile data or subscriber
identity. A CRC-32 detects accidental corruption. A private regular 0600
file with one link is written exclusively as `receipts.new`, synced,
renamed to `receipts` and followed by a directory sync before any effect
is returned. All names are relative to the locked directory descriptor.
The owner must keep the directory private and stable.

All alerts returned by one `process` call are reserved in one transaction. The
D11 deduplication window is 24 hours and 256 completed message keys.
At most 256 live callbacks can be tracked, including ones whose message
keys aged out. Reopening converts abandoned reservations to Unknown. A
crash after reservation but before dispatch can suppress an undelivered
alert. The service deliberately does not replay a possibly executed effect.
A staging residue, invalid journal or failed commit requires independent
review. Never discard the state or reopen an empty alternate directory
to retry an effect.

## Optional capabilities

Both features are disabled by default.

* `local-v1` admits an explicit `prepare` only with the two current checks,
  profile file witnesses and intervening boundary required by cb-core.
  The owner must also enforce its own operation journal and current
  binding at submission. An unknown channel result persists as
  `pending_channel()` across a restart and prevents a new change. Continue
  receiving alerts independently. Only a fresh post-page
  `Event::Finalize` with unambiguous evidence releases this barrier.
* `history-append` permits one `append_history(file, local_time, &mut alert)`
  before notification completion. MM must have independently selected and
  checked a separate private history file. Pass an existing 0600 regular file
  with one link, opened write-only with O_APPEND and O_NOFOLLOW. Supply the
  local timestamp as `YYYY-MM-DD HH:MM:SS`. The output follows the D11
  history format. An uncertain append never triggers a retry and never
  acknowledges the notification.

## Ordered callback interface

The existing batch interface remains available. For a single owner that
handles each alert before moving to the next page, implement `Receiver`
and call `Service::read`. A false result allows exactly the owner's
validated shared SEC input to be passed to `read_legacy`. The latter
never opens a second cursor or treats an SEC event as a channel verdict.
Return `Error::NotFound` for an absent head and other errors for failed
reads. A readable malformed head selects the dedicated source permanently
within this run. The owner provides bounded observations from the same
trusted sources as for `process`.

Each completed alert is reserved durably before any callback sees its
content. `current` must confirm the same physical SIM1 witness immediately
before history or notification. A failed private history append does not
suppress the single notification. Return an immediate outcome for the
handoff. A queued handoff does not attest that an alert was displayed.
Leave deferred completion to the existing batch API if needed.

With `local-v1`, implement `Setup` and call `Service::setup` explicitly.
The owner supplies a checked document, independent context and invocation
on each side of the cursor read. The change is reserved before `command`.
Flush the ranges via `flush_request` before sampling CLOCK_MONOTONIC.
A failed command or flush leaves an unresolved reservation. A failed
`arm` keeps the original timer deadline available via `deadline_ns()`.
Never interpret a write or log success as an accepted modem verdict.
No callback interface is connected to a device by this library.

## Offline checks

Run `cargo test --offline --locked -j1` and
`cargo test --offline --locked -j1 --all-features`. The integration tests
use only synthetic snapshots and private temporary directories. See
`tests/contract/flows.rs` for the owner lifecycle and
`tests/contract/storage.rs` for the restart and write-failure cases.
