# A22x D18 incoming SMS for MM

This Rust library joins the native Inbox2 writer, the verified filesystem
consumer and the D18 multipart decoder under one MM owner. It adds no
executable, service, transport, D-Bus connection or default activation. D17
receipts and outgoing delivery reports stay separate.

## Startup and scheduling

1. Explicitly select this writer only after excluding the independent shell
   writer for the entire session. Supply the sole MM backend, the open
   private SMS root and a distinct empty private journal directory, normally
   `inbox.v1`. Both directories must belong to the process UID with mode
   0700. Call `Inbox::attach(&mut backend, root, journal, now)` once at
   startup. Discard the backend if startup fails. Keep the same backend for
   this instance. This owner is the only publisher of incoming SMS IDs.
2. Use `Clock { boottime_ns, realtime_ns }` from a paired sample. Bindings
   follow unlocked backend lines. Searching permits storage and holds
   publication until registration. Call `interrupt(previous)` before replacing
   the line in the backend. The backend withdraws its objects on replacement.
   Each operation also checks the actual backend lines. Advancing generations
   leave old files in place without publishing them against a new card.
3. When idle, pass one externally validated, complete Inbox2 snapshot to
   `queue(&mut backend, now, snapshot)`. At most 16 rows are allowed. An
   observed empty queue can retire old native sequence numbers. A busy owner
   returns `InProgress` without taking the next input. If the per-line SMS
   table is full, an already confirmed batch stays in memory. A new snapshot
   involving that line returns `TooMany` before dispatch. Client deletions
   and other-line input remain available.
4. While `writer_pending()`, call `poll_writer(&mut backend, ack)` on the MM
   owner thread. True means idle. At most one `ack(binding, sequence)` runs
   per turn, after durable native publication and readback. The owner must
   retain the original snapshot, check its source and card witnesses again,
   reserve its transport attempt and issue exactly one typed confirmation.
   Return an error for any uncertainty. No worker has a transport descriptor.
5. Call `poll(&mut backend, now, &mut next_serial)` or `poll_with` below on
   events, after writer progress and at `deadline_ns()` in BOOTTIME. Register
   the borrowed `watch_fd()` for readability and let the library drain it.
   Also schedule bounded owner ticks while `busy()` because worker replies
   arrive independently of inotify. Each poll handles at most one disk
   reply. Unrelated watch events can trigger a verified history scan.
6. Apply `Update.added`, `removed` and `completion` on the owner thread. MM
   drains backend changes itself. Use `owns(id)`, `timestamp(id)`, `data(id)`
   and `pending(id)` for routing and property publication. A full MM change
   queue delays the local transition without another disk or modem write.

At attach, existing unread files remain excluded history. Existing read
files have no proven current generation and cannot seed that line's dedup
table. Inotify is only a wakeup hint. A fresh delivery needs a correlated
receipt, matching native creation count, full IPC bytes, verified spool
identity and the original binding. Neither an mtime nor a SIM suffix grants
ownership. `existing()` lists opaque unread file IDs for the current spool.

## Optional SIM1 MMS port

Use `poll_with(&mut backend, now, &mut next_serial, &mut route)`. The callback
receives `(Binding, &Record)` for admitted SIM1 DELIVER frames after decoding
and before SMS deduplication. False continues as SMS. True retains the record
in the inbox. With no authorized collector, use `poll`. A routing failure
prevents partial SMS publication and requires withdrawal and owner shutdown.
No buffer crosses this port by ownership.

On the MM thread, call the collector's `finish` with the full borrowed
`held(owner)` view, then release the borrow before applying actions. Supply
`existing()` at preparation. For an explicit Publish action, call
`publish_mms(&mut backend, owner, &files, data)` then acknowledge the exact
ordered files with the collector's `published` only after success. The
backend stores an incoming SMS with empty text. The inbox carries its Data
and uses the sender and timestamp of the first fragment. The same files
leave the held view until withdrawal. SIM2 always stays on the SMS path.

`withdraw_mms(&mut backend, owner)` withdraws only binary objects and never
initiates an archive. If a previously admitted client deletion overlaps a
withdrawal, wait for that completion before the next collector assembly.
The pending archive keeps exclusive use of its parts. A successful receipt
still releases the same file IDs even when the object was already withdrawn.

## Deletion and failure handling

For owned objects call `delete(&mut backend, id, serial)` with a fresh
increasing archive serial from the same source as the duplicate callback.
Ok means admission to asynchronous work. Await the matching `Completion`
with its original owner, serial and ID. Forward `files` to the collector's
`forget` after success. A preflight refusal preserves the original message.
A generation change can finish an already submitted storage operation but
cannot produce a successful client reply for the replacement card.

The exclusive journal writes and verifies a 32-byte metadata marker before
dispatch. Native confirmation and archive markers protect their own effects.
The journal contains no filename, sender, payload or subscriber identity.
A surviving marker blocks startup. A lost or ambiguous confirmation or
archive fences the instance. Stop the owner on `Aborted`, including a failed
completion, and reconcile independently. Never replay a command to determine
its outcome. The only post-failure removal allowed here is withdrawal of
previously exposed MMS objects for the same binding during shutdown.

## Offline verification

Run `cargo test --offline --locked -j1` with the sibling native, GSM codec,
inbox-core and inbox-io crates present. Tests use synthetic inputs in fresh
private directories under `EVIDENCE` or the temporary directory. They exercise
the real Rust storage, watch, decoder and MM backend with synthetic receipt
callbacks. No hardware transport or live MM behavior is implied.

For a single-line read, `snapshot(&backend, owner)` borrows each published
incoming object together with its timestamp, ordered file IDs, optional MMS
body and pending archive flag. A changed binding or missing row invalidates
the entire view. The borrow ends before changes to either owner. Deletion
uses the same validation for an individual row. Callers still authorize
each request and use the SMS service to combine incoming messages with drafts.

See [the two-SIM comparison](tests/receive/README.md) for reproduction,
the D18 entry points and the seven recorded differences.
