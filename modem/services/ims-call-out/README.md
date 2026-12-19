# ims-call-out

This library handles the shared SIM1 and SIM2 behavior of `call_out.py`.
It works entirely on caller-provided data. The worker owns dispatch, clocks,
templates, the event source and all transport recovery.

## Integration

1. Create a separate `State::new(binding)` and `Profile::from_hex` for each
   current card generation. Use a nonzero generation. Supply verified template
   strings and the carrier table from that lane. Select the home PLMN even
   when roaming. Missing entries use carrier code zero. A generation change
   invalidates the old state and profile.
2. Use `audio_codec` to choose an AMR mapping and matching telephone events.
   `sdp_remote` accepts a SIP message with a CRLF separator. `sdp_endpoint`
   accepts just the body. The caller applies dialog, direction, stream count
   and address policy before activating media.
3. Build a single-use `Plan` using `ims_state`, `call_list`, `incoming_prepare`,
   `outgoing_prepare`, `media_start`, `media_stop`, `activity` or `idle`.
   Pass it to `State::prepare` with that binding, a strictly increasing nonzero
   serial and boottime nanoseconds. The first `Intent` contains its typed
   operation, payload and completion rule. Keep payloads out of logs.
4. For a registration timestamp, call `Intent::stamp` with current wall-clock
   milliseconds just before dispatch. Capture the sequence watermark before
   enqueueing. Return `Event::Sent` with that watermark and the dispatch token.
   A failed or uncertain send must instead return `SendFailed` or `SendUnknown`.
   The owner bounds its own enqueue time. Once enqueued, use `deadline_ns`
   and `Event::Tick` for the delay or verdict timeout. Deliver each candidate
   response line as `Event::Record` for the current token. The optional
   `Wait::poll_delay_ns` takes the zero-based empty-poll count.
5. Process each `Update::Next` once. `Pending` awaits more events.
   `Complete` carries a per-step report. An incoming offer can be published
   after the immediate queue acknowledgement for its call-list entry.
   Both incoming preparation steps require acceptance. Registration success
   requires the final registration acknowledgement. Only a fully acknowledged
   media start sets `MediaState::Active`. Inspect the individual receipts even
   when `Report::failure` is empty, especially for lenient outgoing calls.
6. A strict stop attempts the three distinct cleanup steps, retaining the
   first failure. `interrupt` ends a pending operation immediately. A partial
   start keeps its address-free, line-bound deletion template for cleanup.
   An interrupted operation and its serial cannot be replayed.

The event source must serialize dispatches per line and maintain monotonic
record sequence numbers. Where a late response to an earlier operation is
indistinguishable from a new response to the same operation, the owner must
resolve the transport state before admitting more work. This library never
resubmits an uncertain dispatch.

## Input boundaries

SDP bodies are ASCII, NUL-free and limited to 32 KiB. Call-list strings
must be printable ASCII and fit the one-byte length field. Validation of the
dial plan belongs to the caller. Templates are bounded hexadecimal strings
with the documented local-address and carrier placeholders. Invalid templates
are rejected before dispatch. A verdict record must contain five fields in
one line, a decimal sequence and an even-length hexadecimal response for the
correct lane, command and message type.

## Offline verification

Run `cargo test --offline --locked -j1` from this directory. On x86-64, a
host-only integration test compares the two adjacent Python sources with
synthetic profiles, clocks and in-memory records. It needs Python 3 and the
source tree. All native tests also run under the configured ARM64 runner with
`cargo test --offline --locked --lib --tests -j1`. Fixtures are excluded from
the package and the runtime library has no Python dependency.
