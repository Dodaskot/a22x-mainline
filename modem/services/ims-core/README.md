# A22x IMS core

`a22x-ims-core` is a Rust 2021 library for the SIP and registration policy shared by the two IMS workers. The runtime has no third-party dependencies, I/O, global state, device access or ambient clock.

## Integration

Use `a22x-ims-core = { path = "../ims-core", default-features = false }`. Keep one `Registration<Binding>`, `Routes<Binding>`, `Pending` and `AccessObservation` per physical SIM generation. Drop the whole set on replacement or restart. The worker supplies monotonic operation serials and CLOCK_BOOTTIME nanoseconds.

1. Resolve the public prefix with the dial plan. Supply the matching integer profile to `voice_policy`, or `None` if missing or invalid. The owner maps the ordered output of `advertised_proxies` to opaque path IDs.
2. Use `contact` for dialogs and subscriptions. `RegisterFields::prefix` generates only public SIP fields and allows an optional device feature on a confirmed protected path. The external owner is responsible for validation, private processing and completing the message before `REGISTER_TRAILER`. Never log these strings.
3. Start with `begin_fresh` for one or two advertised slots or `begin` for a single path. `Step::Send` is a declarative instruction for the current leg. Keep its exact request in the owner. Drive `tick` only after a known completed send. Interrupt on an unknown result. The protected leg cannot fail over to another proxy.
4. Pass incoming messages through `observe`. A `Challenge` pauses transmission until the owner has independently validated the challenge and established the new path. Supply that path and the next request to `protected`. Otherwise interrupt. Use one fresh CSeq and branch per leg. An accepted positive grant requires a local binding. A failed or ambiguous withdrawal cannot clear it.
5. On path replacement invoke `Routes::adopt` with the old lease deadline. Keep the prior path for eligible transactions until the returned deadline. The maximum overlap is 32 seconds. Expire records at `deadline_ns`. Check the original stream epoch for TCP replies. Only dispatch `Unrelated` traffic after `Routes::inbound` accepts its route. Registration event traffic can be identified with `subscription_packet`. Dispatch pending messages in order and check `queued_cancel` before an incoming answer.
6. Feed `SipRecords` separately for each inbound server stream. A framing error invalidates that instance. Bounds are 16 KiB for the header, 65,535 body octets, 32 messages per feed, 32 pending messages and 256 transaction routes. Handle queue overflow explicitly.

## Limits and checks

The caller handles transport, credentials, device identity retrieval, link and radio observations, timing, media, recovery and operator policy. This crate does not implement any of those external services. It never authenticates a challenge or establishes transport. Its errors and feature classifications contain no packet values.

Duplicate singleton headers, ambiguous local expiry fields, incomplete withdrawals and malformed lists are rejected conservatively. `headers_with_compact` preserves wire order. `header` and `headers` match only the named field. A late observation is discarded when a prior access read timed out, before a fresh observation is permitted.

Run `cargo test --offline --locked -j1` and `cargo clippy --offline --locked --all-targets -j1 -- -D warnings`. On the host, `tests/oracle.py` extracts only allowlisted pure definitions from the two bundled `ims.py` files and evaluates generated synthetic input. The Python comparison is host-only. Rust tests also run with an ARM64 toolchain and QEMU. These checks cover protocol behavior in isolation. They do not establish device, transport or service readiness.

## Dispatcher integration

`RegisterMetadata::render` produces only local matching fields. `registered_fields` validates an empty-body REGISTER final and projects the public identity, grant and at most 64 ordered service routes. The separate [ports package](ports/README.uk.md) consumes the existing dispatcher API in an integrated source tree. Its dependency on the dispatcher does not add a dependency to this library.
