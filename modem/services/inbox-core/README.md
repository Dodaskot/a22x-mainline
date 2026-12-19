# A22x D18 incoming SMS

This crate is a pure consumer of immutable SMS spool records. The existing
`a22x_telephony::sms_store` owns durable publication and confirmation. The
MM owner retains the original PDU, all file descriptors, timers and bus state.
No Python, D-Bus or storage feature is required by the production library.

## Owner contract

1. Inspect history with `Entry::from_pdu(name, mtime_ns, raw)` or combine
   `decode_hex(bytes)` with `Entry`. A successful `None` is a non-DELIVER
   TPDU. Use `Entry::source()` to validate the basename. A historical
   `.hex` record without a lane suffix has no proven source. A suffix alone
   cannot establish a card generation. Keep history without independent
   ownership evidence out of the live inbox, including after process restart.
2. Maintain one `State::default()`. Call `bind(owner)` with the independently
   established `Binding`. Sample `Clock { boottime_ns, realtime_ns }` at scan
   time. Supply filesystem mtimes in REALTIME nanoseconds, even for files
   written before boot. Use `remember_read(owner, now, entry)` for archived
   records known to belong to that binding. The read window is three days.
3. Process committed files oldest first by mtime. For SIM1 or legacy records
   pass the original bytes to the MMS collector first. Skip held or collected
   frames. SIM2 never enters that collector. A live legacy record is accepted
   only with an explicit SIM1 binding and sets `Delivery.unattributed`.
4. Call `observe(owner, now, entry)`. Ignore `Known`, archive `Duplicate`
   without a second object, and retain `Pending` parts. Publish a
   `Received(delivery)` in sequence. For each complete scan, call
   `drain(now.boottime_ns)` after MMS delivery. Schedule `deadline_ns()` on
   BOOTTIME and drain again when due. Missing parts appear as D18 gap markers
   strictly after 1800 seconds from the newest file. The earliest available
   part by index supplies the centre timestamp and sender.
5. The backend call is `backend.incoming(m.owner, m.id, m.sender, Some(m.text))`.
   Save the returned backend ID alongside the inbox ID and timestamp. The
   sender can be empty, in which case content-only repeat suppression is
   disabled. Keep any unaccepted delivery under the same owner. Re-scanning
   a known file cannot create a fresh sequence. For deletion, obtain
   `files(owner, id)`, archive those files in part order and only then
   `dismiss(owner, id)`. An uncertain storage confirmation requires separate
   reconciliation and never authorizes another modem acknowledgment.
6. On loss call `interrupt(owner)`. A higher generation passed to `bind`
   also retires the previous one. Withdraw the returned IDs, preserve
   `Retired.files` for the previous binding, and call
   `archived(previous, name)` only when that original file has left the scan.
   Persist this separation outside the crate if the process restarts. An
   older archive receipt cannot release another generation's record.

## Compatibility and bounds

The D18 codec handles GSM-7, both concatenation reference widths, application
ports, alphanumeric senders, binary placeholders and UTF-16BE replacement.
The shared GSM codec also handles septet offsets after UDH fill. UTF-16
surrogates are decoded per part. Binary payload octets remain available in
`Decoded.binary`. Delivered SMS text follows D18. The D17 sealed-cut adapter
has its own independent proof requirements and cannot be synthesized from a
spool entry.

Rust deliberately rejects truncated lengths, malformed concatenation headers,
conflicting copies of an index, wrong lanes and strings the backend cannot
publish. Conflicting indices leave the first accepted part intact. Unlike a
text-only repeat key, the identity includes PID, DCS, port elements and binary
bytes. A recent archived copy suppresses redelivery even under the same name.
A read identity expires by age while an active file remains known. File
basenames use an ASCII alphanumeric, dash or underscore stem with a supported
suffix. Limits per slot are 8192 file names, 8192 recent identities and the
native object limit for visible objects plus outstanding groups. Capacity
errors return `TooMany` and leave the caller's file intact.

## Offline verification

Run `cargo test --offline --locked -j1` from this crate with both sibling
libraries present. The synthetic store test creates a fresh private directory
under `EVIDENCE` or the crate directory. The differential test uses Python
only as a test oracle. It executes the original codec and selected D18 methods
with in-memory inputs and compares fields, ordering, copies and gap handling.
No real transport or device acceptance is implied.
