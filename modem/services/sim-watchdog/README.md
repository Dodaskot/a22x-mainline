# SIM2 startup check

Build and install only `a22x-sim2-kick`. It takes no arguments. The one-shot
unit can invoke the executable directly using the existing timer, ordering
and service requirements. `A22X_KICK_DRY=1` reports eligibility without
creating a stamp or requesting a restart.

The check pins the ModemManager bus owner and matches its PID to the main
process of `a22x-modemd.service`. It checks SIM2 access technology and both
lines' USSD, message states and call lists before and after the current PID's
journal query. The only qualifying journal result is status 1 with empty
stdout and stderr. It uses no bus activation and requests no message bodies.
The five-second probe deadline is checked before each bus call. Each call
allows 800 ms, each command that reads state allows two seconds, and dispatch
allows three seconds.

An eligible run creates `/run/a22x-sim2-kick.done` exclusively before issuing
`systemctl --no-block try-restart a22x-modemd.service`. Dispatch failure or
timeout consumes this boot's attempt. Success reports only command acceptance.
A busy or already stamped invocation exits quietly with status 0. Errors
produce a short diagnostic with status 1.

## Offline verification

Use Rust 1.89 or newer, pkg-config and libdbus development files. The tests
also need Python 3.11 or newer, PyGObject, dbus-daemon and the original
Python script in the adjacent modem-userspace tree.

```sh
cargo test --locked --offline -j1
cargo build --locked --offline --release -j1
```

The differential test uses a private Unix socket, a synthetic provider,
temporary command stubs and a temporary stamp. It compares command arguments,
property reads, output, exit status, stamp creation and behavior on the next
invocation. A separate unit test rejects malformed bus replies. Cross-tests
use the configured Cargo runner for AArch64. No test invokes the installed
executable or connects to a host bus.
