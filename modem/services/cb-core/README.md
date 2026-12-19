# A22x Cell Broadcast core

This is the D11 SIM1 reader and channel policy for the Rust MM owner. It depends
on the local telephony types and the GSM codec shared with SMS and USSD. It has
no I/O, timers, notification implementation or Python runtime dependency.

## Integration

Keep a single `State::default()` for this process. Use
`a22x_telephony::subscription::Binding` with a nonzero generation. SIM2 remains
passive and receives `Error::Unsupported`. Timestamps ending in `_ns` in the
state API are CLOCK_BOOTTIME. File stamps use the filesystem timestamps.

* Call `State::observe(binding, now_ns, event)` for each read. A dedicated
  snapshot uses `Event::Dedicated { head, rows, seen_ms }` with the full v1
  counters, the complete SIM1 row text if the high counter advanced, and full
  CLOCK_MONOTONIC milliseconds sampled before any delivery. A first read or
  reset establishes a cursor. Incomplete or inconsistent reads set
  `Update.read_fault` without partially accepting a suffix. Use
  `Event::ReadFault` on I/O errors. After a dedicated head appears, never fall
  back to legacy rows, even if the head was malformed.
* Only when no dedicated head has ever appeared, supply the SEC snapshot in
  `Event::Legacy(text)`. Keep this cursor separate from the USSD cursor. For
  a shared read, retain all complete rows from the least advanced consumer.
  The legacy stream cannot establish a positive or negative channel verdict.
* For every `Update.alerts` entry, preserve the order. The notification
  arguments are the literal `cell-broadcast`, `alert.title()`, and
  `alert.body` as separate UTF-8 strings. The owner handles its existing
  private log with the timestamp, decimal channel, four-digit lowercase hex
  serial and body. Never write the body to diagnostic logs. Schedule the
  notification once without blocking the MM loop. Embedded NUL is replaced
  with U+FFFD. Incomplete pages expire after five minutes. Deduplication
  lasts 24 hours from completion, with FIFO bounds of 32 pending and 256 seen.
* Save `State::receipts()` in order through the owner's journal for coordinated
  deduplication. Use `State::restore(binding, now_ns, receipts)` once on a fresh
  state after the owner independently verifies the same boot and card
  generation. Only completion keys and times are restored. An outstanding
  action must also stay blocked in the owner's action journal after restart.
  A receipt records completion in the core, without asserting visible delivery.
* Submit `Event::ContextLost` as READY is withdrawn. Then use
  `State::interrupt(binding)` at a generation change and process its update.
  The old generation cannot be reused. Interrupt clears partial and completed
  content and retains the barrier on an unknown channel change.

## Optional local-v1 policy

1. The owner provides the exact profile mode and invocation. Use
   `cb_context(home, status, state, reports)` followed by
   `CBContext::active(conditions)` to check the registration and ownership
   witnesses. The profile only selects an explicit home, serving and roaming
   tuple. Missing and expired documents must still be observed to invalidate
   previously issued grants.
2. Open the atomically published file with nonblocking, close-on-exec and
   no-follow semantics. Sample the same descriptor before and after one bounded
   read of at most 16385 bytes. Sample the path identity without following links.
   Pass these to `Document::checked` with the permission and special bits in
   `FileStamp.mode`. Supply `None` on a failed check or unavailable context.
3. Build a `Request` with the initial `Check`, the intervening `Boundary`, and
   a fresh second `Check`. For legacy SEC the owner also checks the USSD and
   CS floors. `State::prepare(binding, serial, now_ns, request)` uses the MM
   serial, increasing from one. `Intent::Unchanged` carries no work.
   `Intent::Apply(change)` consumes the grant before exposing the single
   payload. A stale, reordered or expired final check cannot release a payload.
4. Send `Event::Published { serial, logged_ms }` only after a successful write
   and flushed log, using full CLOCK_MONOTONIC milliseconds. Report an
   uncertain write with `Event::DispatchUnknown`. Keep polling independently
   of USSD. Arrange `Event::Tick` at `deadline_ns()`, the first instant after
   the inclusive five-second window.
5. Process all alerts even on refusal or uncertainty. If `Update.recheck`
   contains a serial, immediately re-read the context after processing the
   suffix and submit `Event::Finalize { serial, context }` with fresh boottime.
   Only `Update.verdict` completes the operation, paired with `Update.owner`.
   An unknown result has no retry or automatic unblocking path.

## Ordered owner observations

Use `State::prepare_with` for a lazy channel request. A missing document
suppresses the context reads. A consumed or unchanged offer suppresses the
boundary and second read. Each observation samples the invocation independently.
Use `Conditions::observe` to short-circuit unavailable observations in order.
Persist `after_ns()` even when no payload is issued.

`State::read_with` consumes one dedicated read and returns false only when
the dedicated head is absent and has never been observed. Only in that case
may the owner feed its separately validated SEC snapshot to `legacy_with`.
The ring input receives typed notices in order. Preserve the completion
receipt before any external effect. Stop the owner on a failed handoff of
a notice. A successful response remains provisional until the suffix has
been exhausted and the context and deadline have been sampled again.
The durable adapter implements this protocol in `a22x-cb-service`.

## Offline verification

Run `cargo test --offline --locked -j1`. The external integration test
`tests/contract/state.rs` contains the synthetic happy path, refusal and
unknown write in `external_smoke_accept_refuse_and_unresolved_dispatch`.
No real message is sent or delivered in any test.

On x86_64 the same command also runs `tests/reference.py` via isolated Python
in the test harness. It reads the original D11 and GSM functions from the
sibling Python source tree. Only selected definitions are executed. Fake clocks,
in-memory rows and a recording sink cover text, frames, assembly, contexts,
policy, dedicated snapshots and legacy SEC. The target library and ARM64 tests
contain no Python launcher.
