# A22x Cell Broadcast watcher

Use one `a22x_cb_watcher::Watcher` inside the MM event loop. This adapter
uses the existing SIM1-only CB service, receipt journal, source parser and
reassembler. It makes no modem writes, selects no channels, appends no
history, opens no bus and never chooses the installation or user session.
The independent `a22x-notify` ELF owns desktop delivery.

## MM integration

Pass four verified `std::fs::File` handles in `Config`. All must have
FD_CLOEXEC and descriptor numbers above 2. Open all other concurrent MM
descriptors close-on-exec too.

| Field | MM supplies |
| --- | --- |
| journal | Dedicated read-only, effective-UID-owned 0700 CB receipt directory |
| sources | Separate read-only directory containing the dedicated CB endpoints, owned by the effective UID, with no group or other writes |
| notify | Read-only descriptor for the selected, independently verified a22x-notify ELF, owner-executable, one link, same UID, no set-ID or group or other writes |
| null | Read-write handle to the Linux null character device with major 1 and minor 3 |

1. Call `Watcher::open(config)`. Keep the instance and its journal lock
   for the lifetime of MM. Recheck SIM1 READY, run and card counter, then
   `bind(owner, run_ns, card_event, now_ns)`. All timestamps and deadlines
   use CLOCK_BOOTTIME nanoseconds. Seed immediately with the current
   snapshot. A first observation establishes a cursor without replay.
2. On the MM source cadence call `step(owner, now_ns, sec)` where `sec`
   borrows a complete validated `Node::Sec` snapshot as `Option<&[u8]>`.
   Pass None if unavailable. The watcher owns a separate cursor. Consume
   `Update.completed`, `read_fault` and `missing` alongside `ready`.
3. For each `Key { owner, serial }` in `ready`, **independently revalidate
   the binding, run, card event and READY immediately before calling
   `apply(key, now_ns)`**, in the order offered. The serial belongs to this
   CB journal. On a lost witness, interrupt the owner and discard the rest.
   `Ok(None)` reports a child in flight. `Ok(Some(Completion))` reports a
   terminal synchronous disposition. An error never authorizes another
   execution. The caller must handle journal errors explicitly.
4. `step` also reaps. Use `poll(now_ns)` for completions between source
   samples, including after withdrawal. Observe `deadline_ns()`. When
   capacity becomes available, an immediate deadline asks MM to run
   `step` for newly available keys. No key is presented twice.
5. On withdrawal call `interrupt(owner)`. It discards unsent text, marks
   outstanding receipts unknown and stops private helper groups. Continue
   polling while `busy()` to reap asynchronously. A new generation can bind
   while retired children drain. MM must leave this watcher as the only
   reaper for its children. Destruction with active children uses a final
   synchronous cleanup.

## Sources and bounds

Only `cb_heads` (64 bytes) and `cb0` (8192 bytes) are opened relative to
the source directory. Both must be single-link 0400 regular nodes on the
directory's filesystem, owned by the effective UID. A missing head permits
legacy SEC only before any dedicated interface has been seen. Invalid
dedicated snapshots fail closed. Only a higher head reads rows. A complete
newer suffix is accepted, with gap accounting from the service.

A whole ring fits in the remaining reservation space before it is read.
Backpressure reports a read fault and keeps the cursor. The service caps
reservations at 256. Up to four helpers or offered keys share the execution
slots. An offered key expires after 15 seconds without approval. Every
launched child has a separate 15-second limit and a 50 ms reap cadence.
These are watcher execution limits. They do not change CB parsing or the
helper's own desktop timeouts.

## One-shot handoff

The service reserves the whole batch durably before any key escapes.
Immediately before launch the watcher consumes the key, checks the existing
receipt and verifies the pinned executable again. Direct execve through
`/proc/self/fd` receives the fixed arguments `cell-broadcast`, title and
body. All three standard streams use the supplied null handle. The child
has a private process group, a root working directory and a PATH-only
environment. The journal contains no title or body.

Exit 0 confirms the helper's handoff. It cannot prove a user saw the alert.
A pre-launch refusal is Rejected. Exec failure, timeout, nonzero exit,
signal or lost completion are Unknown. No disposition generates a retry.
A crash after reservation can suppress a notification that was never sent.
Never clear a failed journal or change the journal path to reissue an effect.

## Offline verification

Set TMPDIR to a private writable build directory and run
`cargo test --locked --offline -j1`. The tests compile a minimal host fixture
with cc and use an unlinked scratch file for all three streams. Only test
builds admit that scratch descriptor. The fixture checks its arguments,
environment and descriptor isolation. The ARM64 suite runs the watcher in
QEMU and spawns the same host fixture. The x86-64 differential uses Python
to extract the original reader and notification method, with in-memory
snapshots, clocks and a recording Popen substitute. No system or desktop
bus, live source or actual notification helper is used.
