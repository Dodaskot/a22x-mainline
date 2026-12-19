# A22x D18 spool consumer

The MM owner serializes this synchronous adapter with the existing
`a22x_telephony::sms_store` writer. Call it when the writer is quiescent.
The writer owns its root lock and the modem acknowledgment. This adapter
holds a separate exclusive lock on the inbox directory. It has no service,
transport, timer, bus connection or automatic retry.

## Reading a batch

- Pass the already opened private directory to `Spool::from_file(root)`.
  The alternative `Spool::open(path)` requires a canonical absolute path.
  An existing inbox is required. The read directory is created lazily.
  Both folders and the root must belong to the process UID with mode 0700,
  be on the same filesystem and support hard links and directory fsync.
  Linux descriptor anchors use `/proc/self/fd`.
- Use `scan_batch(Folder::Inbox, limit)` and the corresponding
  `Folder::Read` for separate cursors. `scan(folder)` returns all unseen
  records. `has_new(folder)` checks metadata without consuming the cursor.
  The cursor advances only after the whole returned batch is verified.
  Retain each returned `Record` until the MM owner resolves its disposition.
  Continue until an empty batch before draining multipart expiry. A later
  arrival with an earlier mtime cannot fall behind a time watermark.
- `Record.id` is opaque within this open spool. Reset the owner's ID mapping
  on reopen. Each record supplies its basename, raw PDU, folder and stamp.
  REALTIME mtime nanoseconds are available as u64 on the record and i64 in
  the MMS-compatible stamp. `record.slot()` leaves legacy names unattributed.
  `record.entry()?` returns the decoded inbox entry or None for a different
  TPDU type. MM decides historical versus live, proves the receiving
  generation, and gives eligible SIM1 traffic to MMS before SMS deduplication.
  The filesystem alone never proves a current card generation.
- Only committed lower-case native hex records with one LF are accepted.
  The adapter checks 0600 regular files, link count, device, inode, size,
  mtime, ctime and the native hash-derived name. Scratch names outside
  `*.hex` are ignored. Per folder the inventory admits 8192 records per
  slot and at most 16640 directory entries including scratch names.
  Legacy files count against the SIM1 limit. A scan limit is 1 through
  16384. Invalid or unstable committed entries return an explicit error
  without consuming a good prefix.

## Archiving

Call `archive(owner, serial, &[&record])` or pass up to 255 distinct records
in part order. Before calling, check the exact MM generation and its ID map
for every record. Use a fresh increasing IO serial. The adapter verifies its
own spool identity, the file ID, source lane, metadata and original PDU.
A legacy file requires the owner's independently established SIM1 binding.

- `Err` means this operation moved no message. Existing producer and archive
  markers block access and require independent resolution.
- `Receipt::Archived` carries owner, serial, ordered IDs and moved and duplicate
  counts. All destinations were synced and checked before any originals
  were unlinked. An existing equivalent read copy is preserved, including
  its original timestamp. Only the producer's IPC bytes 2 through 4 may
  differ. The adapter never overwrites an archive entry. Only after matching
  this receipt may MM call `inbox_core::State::dismiss` or finish retiring
  an old record.
- `Receipt::Unknown` blocks the open spool. `uncertain()` returns the original
  binding and serial. The private root marker `archive-pending.v1` contains
  no subscriber or record identifiers. It is created and synced before
  publication and removed only after the completed archive is synced and
  checked. Never retry an unknown archive. A surviving marker blocks reopen.
  Reconcile storage independently before allowing a new owner.

Single-file publication is atomic. A group is durable in stages and has no
all-or-nothing transaction against uncoordinated external writers or power
loss. MM must preserve exclusive write ownership for the whole operation.
Run storage calls outside latency-sensitive callbacks.

## Offline verification

`cargo test --offline --locked -j1` uses private synthetic directories under
`EVIDENCE` or the temporary directory. `tests/consumer.rs` exercises the native
producer, both receiving SIMs, multipart assembly, duplicate handling, archive,
and recovery of history using the public APIs. Unit tests cover preflight
failures, a fault after durable publication, changed files, symlinks,
stale records, competing readers and a 255-part archive.
