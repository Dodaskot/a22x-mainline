# Incoming IMS voice

This library implements the shared SDP answer from both `volte_in.py` files
and the single incoming dialog from `Service.incoming`. It performs no I/O.
The worker owns the clock, leases, protected transport, media execution,
registration checks and user interface.

## Driver contract

- Allocate one `Session` per origin and keep the resulting version after every
  successful answer. Reuse an existing response for retransmissions.
- Feed complete, framed SIP requests into `Incoming::new` and
  `Incoming::observe`. Use a fresh local tag and the current binding. Select
  `ringing_secs` from the worker's policy or use `DEFAULT_RINGING_SECS`.
- Dispatch returned intents in order. Deliver a matching queued CANCEL before
  reporting preparation or media success. A cancellation or a failed plan
  cannot produce an active notification. Treat late completions as stale.
- Use `ims-call-out` with the same binding to execute `Prepare`,
  `MediaStart` and `MediaStop`. Map `Reset` to inactive call activity and
  `Clear` to clearing the modem call list. Feed one outcome back for each
  requested preparation and media start, including a media update. The
  executor owns plan deadlines. The SIP retry schedule only replays cached
  wire responses.
- Use monotonic elapsed nanoseconds and feed `Tick` at `deadline_ns()`. Feed
  `Rejected` only for a rejection matching `local_identity()`. Route unrelated
  `Idle` requests and outgoing collisions in the worker.
- Use `Bye::render` with the current transport and fresh transaction values.
  `Bye::TIMEOUT_NS` is the response budget. Deliver `Report` only to the
  worker pipe. Do not log numbers, payloads, identifiers, or headers.
- Accept `Handoff` atomically and return `Event::Handoff(true)` to transfer
  ownership to multi-call. Return `false` to continue as a single call. The
  worker must serialize this decision before routing further events.
- Use `into_session()` when done. An immediate unsupported SDP offer returns
  a terminal state with Trying and Not Acceptable Here replies and no media
  work.

## Bounds and compatibility

The codec selector and RTP port come from `ims-call-out`. SDP is limited to
32 KiB of ASCII with valid line boundaries. Overflow of the next origin
version fails without changing the session. SIP framing limits come from
`a22x-ims-core`. Missing or ambiguous mandatory headers fail validation.
The driver must present an initial INVITE with a remote From tag.

The single-call implementation applies the multi-call display privacy rule,
checks dialog tags on UPDATE and BYE, and matches CANCEL by transaction even
outside the preparation queue. It caches the two possible successful PRACK
transactions and the most recent eight accepted PRACK or UPDATE exchanges.
A duplicate in that window reuses the wire reply. Handoff waits for both ACK
and any reliable provisional acknowledgement, in either order. These guards
are stricter than the legacy single-call loop. Timing logs and call transport
observations remain outside this library.

## Offline verification

Place the sibling crates `native`, `ims-core` and `ims-call-out` alongside
this directory. Run `cargo test --offline --locked -j1` and
`cargo build --offline --locked --release -j1`. On x86-64 Linux, the
differential tests also require Python 3 and the sibling `modem-userspace`
source tree. They extract only the relevant Python functions, supply
synthetic messages and virtual time, and record media intents in memory.
All Rust-only tests run under the ARM64 emulator. No fixture or Python
runtime is required by the production library.
