# A22x desktop notifications

Build with `cargo build --offline --locked --release -j1`. Install the single
`a22x-notify` ELF as a regular executable (0755) under
`/usr/lib/a22x/lib/a22x-modem/`. It requires Linux, libdbus-1 and a system bus
with logind. Root delivery also needs procfs and permission to drop groups and
change to the active user's primary GID and UID.

Call the absolute path asynchronously with exactly three UTF-8 arguments.
Pass the title and body as separate arguments without a shell. Reap the helper.
It ignores stdin, emits no output or pulses, and does not retry. Exit 0 means
that Notifications.Notify returned a uint32. Exit 1 means delivery was refused
or unconfirmed. A timeout can follow a successful send.

| First argument | Icon | Expiry in ms |
| --- | --- | ---: |
| `cell-broadcast` | `dialog-warning-symbolic` | 0 |
| `modem` | `network-cellular-offline-symbolic` | 20000 |

Both styles use urgency 2. Only an active local graphical user on seat0 is
eligible. The private desktop connection targets the user-owned socket at
logind's RuntimePath. The helper rechecks session ID, UID and the exact runtime
string after connecting. Each logind call has a one-second timeout with
autostart disabled. Notify has a five-second timeout.

When launched as root, the parent closes its system connection and runs a
fresh copy via `/proc/self/exe` with cleared supplementary groups, the selected
user's IDs and a PATH-only environment. The internal non-root form is
`--deliver SESSION KIND TITLE BODY`. The parent limits that child to seven
seconds. Callers should use the three-argument form.

## Offline verification

Run the following as an unprivileged user in this crate. The differential test
uses the original Python helper as an oracle, two disposable dbus-daemon
processes and synthetic Gio services. It requires Python with PyGObject for
testing. It leaves stdin open, disables the default session bus address and
compares calls, payload types, timeouts, outputs and exit codes. The test
suite does not perform a real root-to-user transition or contact a desktop.

```sh
cargo test --offline --locked -j1
cargo build --offline --locked --release -j1
python3 -I -B tests/private_bus.py "${CARGO_TARGET_DIR:-target}/release/a22x-notify"
```

For an ARM64 build, pass `--sysroot DIR` and the ARM64 executable to the same
test script. It uses qemu-aarch64 with the supplied sysroot.
