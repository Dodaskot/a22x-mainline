# IMS media

This library supplies the two group callbacks of `a22x_ims_dispatch::Ports`.
Keep one registration and dialog owner per SIM generation. The owner provides
the clock, entropy, private SIP path, cancellation queue and media executor.
The library opens no devices and performs no network, bus or audio I/O.

## Integration

For an owner implementing `Events`, create a local adapter and borrow the
same profile used by the primary call.

```rust,ignore
let mut local = Local::new(binding, epoch, &mut owner)?;
let mut group = local.attach(path, profile.as_ref())?;
```

With a pre-existing `group::Port`, use `Group::new` with its binding, epoch
and dialog. If the dialog number is assigned later, use `Group::pending`.
The raw port carries the binding and dialog. Its caller guarantees the
registration epoch. `Local::attach` derives all three values from one owner.

* Advertise the selected dialog in the owner before `group_config`. This
  call moves the registered path once, preserving the dispatcher's previous
  leg serial. A rejected transfer leaves the primary driver responsible.
* Keep the same `Group` through the final `group` call. The dispatcher
  already owns the group driver and consumes its reports and idle packets.
  Handoff transfers the active media without another start.
* Reserve a new key in the owner's ledger before every packet or media plan.
  Use one increasing serial sequence across both kinds. The key includes the
  scope and action. Feed a plan to the existing owner of the CP state using
  the key serial as its plan serial. Return a matching receipt synchronously.
  The plan validator checks the CP tokens, command sequence and verdicts.
* An unavailable final result must be reported as unknown. Do not poll, block
  or resubmit. An uncertain SIP delivery fences signaling while an independent
  media release remains possible. An unconfirmed release prevents new media.
* Inspect `Group::fault()` and `Group::blocked()` after stepping the dispatcher.
  The generic `clear_call_list` callback cannot return its final error.
  Keep unresolved keys with the owner, including after dropping the group.
  Create a fresh group for the next dialog. Never log private payloads.

## Audio descriptions

`Audio::parse` borrows the SDP body, delegates endpoint and codec selection
to the CP helpers and checks the single-stream negotiation rules. It retains
the original payload labels and normalized mapping names. `offered` checks
an answer against an offer. `precedes` checks origin and version continuity.
`describe` updates the direction and version with CRLF line endings.
The existing group driver continues to own its internal dialog state.

## Offline verification

Run `cargo test --locked --offline -j1 -- --test-threads=1` from this directory
in the source tree. Python runs only the test references with synthetic inputs.
The two lanes use their respective source files. Tests compare ordered reports,
packet bytes and the CP plans derived from the reference's media operations.
The synthetic executor and fixture data are confined to tests. The Rust runtime
has no Python dependency.
