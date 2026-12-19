# A22x IMS USSI

This Rust library implements user-initiated supplementary-service dialogs on the existing IMS registration. It uses the sibling `ims-core` crate for SIP parsing and transaction matching and `ims-reginfo` for its streaming XML parser. It has no sockets, timers, background threads, Python runtime, or media path.

## Worker integration

Keep one `Dialogs` per SIM and binding. The worker must check the owner and registration epoch before routing a command or packet to that instance. Operator eligibility, fallback selection and MM operation ownership remain with the controller. An implementation shared by two SIMs does not grant USSI eligibility on either SIM.

1. Supply a `Transport` with the current `Registration`, cryptographic random bytes, and the worker's existing client `send` and server `answer` paths. Return an error if delivery is uncertain. Forward `Event::encode()` to the matching worker epoch, adding one line terminator at the pipe boundary. Do not log control lines, tokens, SIP messages, XML or event text.
2. On accepted registration use `register_home` with the home key and public policy rows. A worker that already resolves the home policy can call `registered` with a fresh random cookie and optional `Mode`. Missing policy produces no ready announcement.
3. Pass each drained command batch to `control(now_ms, usable, voice, commands, transport)`. Set `usable` false on binding loss and `voice` true for in-call processing or a queued call or quit. Commands may include the `ussi ` prefix. A matching cancellation in the same batch suppresses a pending start. The offline worker may call `wire::offline` without a transport.
4. Use milliseconds from CLOCK_BOOTTIME, including suspend. Call `expire` on a timer and cap the reader wait with `timeout_ms`. Implement the optional `Transport::now_ms` and `usable` hooks to recheck registration immediately before sending a new INVITE.
5. The single IMS reader handles locally ended voice INVITEs in the voice module, then calls `receive`. A true return consumes that packet, including late finals. Otherwise continue with normal IMS processing.
6. Call `reset(true, transport)` before withdrawal while the old path is still usable. On registration or binding loss call `reset(false, transport)` to clear state without sending on a replacement path. An uncertain operation is never redialed by this library.

The MM side encodes `wire::Command` and decodes `wire::Event`. For malformed response data, `wire::event_token` recovers the token of a structurally valid need or result envelope for the controller's invalid-response path.

## Bounds and behavior

A registration holds one active dialog and at most eight retired dialogs for 32 seconds. Each caches up to 16 server replies and eight additional confirmed fork ACKs. Only ACKs and cached server responses are replayed. A normal prompt gives the user 120 seconds. Invalid INFO XML triggers error code 1 and a five-second wait. A peer BYE is answered before interpreting its XML, so a malformed final result ends locally.

The reader accepts 8192 UTF-8 bytes of XML and 2048 bytes of result text. Outgoing text is limited to 182 Unicode scalar values. Only direct, unqualified fields carry results. Extensions are parsed for well-formedness. No DTDs or entity declarations are accepted.

The shared SIP parser recognizes compact header names and rejects ambiguous transaction keys. Its header and body bounds apply before dialog dispatch. The state machine also expires a due timer before accepting a packet and rejects a generated Call-ID that collides with an unexpired retired dialog. These checks are intentional guardrails beyond the Python comparison cases.

## Offline verification

Run the following inside this crate in the combined source tree containing both sibling crates and the reference scripts.

```sh
cargo test --locked --offline -j1
cargo clippy --locked --offline -j1 --all-targets -- -D warnings
cargo build --locked --offline --release -j1
cargo test --locked --offline --release -j1 --test lifecycle release_workload -- --nocapture
```

The host differential test reads the two Python source files for each SIM by AST and evaluates only protocol functions with synthetic transports. Set `USSI_REFERENCE` if the reference library tree is elsewhere. To replay the same traces under a configured ARM64 runner, first generate them on the host.

```sh
export USSI_TRACE_DIR="$(mktemp -d)"
for name in a22x-volte a22x-volte2
do
    python3 -I -B tests/oracle.py "${USSI_REFERENCE:-../modem-userspace/root-usr/lib/a22x/lib}" "$name" > "$USSI_TRACE_DIR/$name.trace"
done
cargo test --target aarch64-unknown-linux-gnu --locked --offline -j1
```

The tests and generated traces are host-side verification assets. No physical registration, operator interaction or live transport is exercised.

## Shared reader

`Dialogs::read` accepts a single callback for the owner's existing reader. The callback receives the bounded wait in milliseconds and returns the BOOTTIME observation after that wait plus an optional message. An unrelated message passes through with its own arrival metadata. The owner continues to drive `expire` and bound waits with `timeout_ms`.

The owner supplies a `LateVoice` view of detached voice legs. Its owner key includes the binding generation and registration epoch. A response matching one of those legs is consumed before USSI lookup, including when both dialogs have the same Call-ID. Only a current, unexpired, usable leg receives the response. The voice owner remains responsible for disposition of any delivery error. A recognized response is never resubmitted to another handler.

The shared-reader entry point selects the full Call-ID header, as in the original event loop. Canonical stream framing expands compact names before dispatch. The existing `receive` entry point also accepts compact names for callers that already handled detached voice replies. Supplying an optional `LateVoice` implementation is an integration decision for the dispatcher owner. This library never opens a reader or creates a second voice table.
