# IMS registration events

`a22x-ims-reg-event` implements the shared subscription logic from both
`reg_event.py` modules. It relies on the adjacent `native`, `ims-core` and
`ims-reginfo` crates. Production builds link no Python code. The library owns
no sockets, timers, credentials or worker threads.

## Worker integration

1. After registration, create a `Subscription` with the current `Binding`,
   default SIP identity, local contact and optional subscription lifetime in
   seconds. Use a separate instance for each SIM. Drop it on generation change.
2. Run `tick` immediately and again at each `deadline_ns()`. Use a consistent
   monotonic nanosecond clock across `handle` and `tick`. A missing deadline
   disables scheduled work.
3. Feed packets only from the binding's authenticated protected flow into
   `handle`. It returns `false` for traffic belonging to another handler.
   Keep the same transport for replies and provide fresh cryptographic entropy.
   A known local send failure backs off. Report an ambiguous result with
   `Error::Timeout`, `Aborted` or `Stale` to disarm future sends.
4. After a handled packet, consume `take_loss_event()` once. Act only for
   the current registration when `matches_aor` also succeeds. A `Lost`
   direction alone can describe ordinary expiration. During a loss drain,
   suspend ticks and keep offering packets so the accepted transaction can
   receive the same answer for up to 32 seconds. The cache holds 64 entries.
5. For an orderly withdrawal of an established subscription call `close` once.
   On transport loss or SIM replacement simply drop the instance.

Reject invalid identities at setup. Invalid generation or clock regression
returns `Stale` before transport effects. A NOTIFY header containing a lone CR
or NUL returns `Protocol` without echoing it. Shared SIP transaction matching
also rejects ambiguous final responses. Use the typed observations for
diagnostics and keep raw packets and URI values out of logs.

## Synthetic checks

Execute these commands in the crate directory with all three local
dependencies available. For cross builds configure the target compiler,
linker and QEMU runner first. The Python script runs solely on the host.

```sh
cargo fmt --check
cargo clippy --offline --locked --all-targets --no-deps -j1 -- -D warnings
cargo test --offline --locked --lib --tests -j1
cargo build --offline --locked --release -j1
python3 -I -B tests/differential.py
```

The differential test loads both original modules independently and compiles
only their four pure SIP helper definitions from each `ims.py`. Generated
requests supply random bytes for the corresponding Rust request. The test
compares packets byte for byte, observation order, deadlines, direction,
loss events and handler ownership. No transport is opened and no trace is
written. To compare a release build, pass the command to run the already
built `differential` example as arguments to the script.
