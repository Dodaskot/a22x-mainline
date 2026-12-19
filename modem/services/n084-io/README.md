# n084 I/O for the MM owner

The MM dispatcher owns authorization, device provenance, file opening, the
operation journal, reply matching and the bus epoch. This library accepts
descriptors by value and never opens a path. There is no generic text or raw
command entry point, background worker, bus client or retry loop.

## Integration

Use the package `a22x-n084-io`, imported as `a22x_n084_io`. Both slots share
one `Io`. Provide a dedicated, linked, regular lock file and the first
verified command descriptor to `Io::new(lock, command)`. All cooperating
processes must use the same owner file. The lease also excludes aliased
descriptors in the current process. The dispatcher transfers control of
the descriptors and must never retain aliases for writing or unlocking.

* `read_source(class, file, buf)` handles initial probes before the first
  binding. For a live line use `io.read(binding, class, file, buf)`.
  Select a fresh descriptor with `class.file_name(slot)`, `.directory()`
  and `.name()`. Use `class.limit()` for reusable caller-owned buffers.
  Pass only the successful prefix to the appropriate parser. The reader
  requires EOF and rejects oversize snapshots. The consumer checks content,
  line completeness, independent cursor boundaries and slot attribution.
* `io.bind(binding)` accepts positive generations. After
  `io.interrupt(binding)`, only a newer generation can restore that slot.
  `clock()` samples boot, monotonic and wall time in nanoseconds.
  Use BOOTTIME for deadlines and low monotonic milliseconds for event rows.
* Once admission and journal writes are complete, allocate a strictly
  increasing, nonzero I/O serial across both SIMs and all operations.
  `io.submit(binding, serial, now_ns, deadline_ns, op)` uses the initial
  command descriptor once. For each further command pass a fresh descriptor
  of the same inode to `io.submit_on(binding, serial, now_ns, deadline_ns,
  command, op)`. Both slots send text to `FileName::Calls`. `Calls1` is read-only.
* `Command` covers voice start, answer, hangup, list, management, ordinary
  and IMS DTMF, SMSC lookup, SMS-SUBMIT parts, USSD and radio power.
  The slot comes exclusively from the binding. Use normalized dial strings,
  ASCII tones, the 85-byte manage body, and the 185-byte USSD frame.
  SMS uses the validated centre prefix and TPDU from the native encoder.
  Pass the one-based part and total from the same authorized SMS intent.
* Use profile commands only inside the single-use callback following
  `Service::authorize` and a durable MM attempt. The caller verifies the root,
  path, owner, mode and identity before and after opening every descriptor.
  Both profile descriptors are write-only, close-on-exec and freshly opened.
  The service uses regular files. Isolated replay uses nonblocking 0600 FIFOs.
  * `Command::HomeBegin(&packet)` requires `submit_on` and a dedicated
    nonblocking `FileName::HomeRequest` descriptor (0200). The first use pins
    its identity separately from calls, the lock and inbox. Sample BOOTTIME
    inside the callback, within the packet's 100 ms window. Send the 21
    little-endian words unchanged. The HOME observer owns the later reply.
  * `Command::InitialSubmit(&body)` accepts the 320-byte anonymous profile
    from the permit. Use `submit` or `submit_on` with calls (0600). The
    encoder selects the prefix by binding and emits 650 or 651 ASCII bytes.
* Only the durable receipt sink after sync and readback may invoke
  `io.ack_inbox(binding, serial, now_ns, deadline_ns, inbox, sequence)`.
  Provide the verified `FileName::Inbox` descriptor and exact u32 sequence
  from that receipt. The first call pins that node. Read incoming snapshots
  through `Source::Sms` (`FileName::Inbox2`).

### SIM2 diagnostic reads

Only the selected READY card's owner may supply `Command::SecondaryQuery`.
Use `Io::submit_on` and the MM-pinned `sim2_settings_v1` handle. Reopen
the 0200 single-link regular file write-only with NONBLOCK, NOFOLLOW and
CLOEXEC. MM checks the fixed name and its owner before and after opening.
The transport pins the inode separately from calls, HOME, APN and inbox.

The 56 bytes encode seven little-endian u64 words. Version 1, run, epoch,
card event, issued BOOTTIME in ns, diagnostic operation and zero basis.
Each of the four identifiers must be nonzero and below u64::MAX. Submit
within 500 ms of issue with a fresh increasing issue time and I/O serial.
No setting change or additional payload can pass this boundary.

The settings owner controls the initial packet, circuit and facility reads
(3, 2, 1). Check the binding, card witness and exclusion of pending work
before each one. A full local write is only delivery. Correlate a separate
`sim2_result_v1` receipt for channel 195 and the same witness, issue and
operation within four seconds of issue. A pending observation permits only
another read. Keep an ambiguous attempt fenced without replay.

### Secondary IMS interface

Only the MM owner maps an admitted `ims_runtime::iface::Intent` to a
command. Match the retained intent, binding, run, epoch, card event and
serial again at dispatch. With the SIM2 witness still current, map
`Action::Define` to `Command::Ims2Define` and `Action::Activate` to
`Command::Ims2Activate`. Neither takes a payload. `Configure` has no such
mapping. Both commands require the bound second slot and a verified
write-only calls descriptor. Use `submit_on` and the existing owner journal
with a new I/O attempt serial and deadline for each step.

Record a continuous calls1 boundary immediately before each submission.
`Written` means acceptance by the local writer only. Keep the specific
intent pending until an independently attributed verdict. Never use a
locally synthesized write event to confirm Define or authorize Activate.
After confirmation, issue Activate only on a fresh matching interface
sample and separate admission. A timeout, gap, changed owner or ambiguous
receipt after delivery keeps the operation unresolved. Never replay it.
Interface configuration and address readiness require their own fresh
observations and cannot identify the original request by themselves.

### Primary APN control

`FileName::Apn` identifies the separate 0600 APN node. MM checks the path,
provenance and access policy on every open. Use fresh nonblocking, close-on-exec
regular descriptors with a single link, the same owner, group and filesystem
as calls and no alias to any other endpoint. The IO owner pins one inode
for both directions. Never open it with truncation.

1. On SIM1 call `io.read_apn(binding, &mut file, &mut buffer)` with a read-only
   descriptor and an `APN_LIMIT` buffer. Use only its returned prefix. Parse
   the complete control record with profile-primary. Repeat immediately before
   authorizing the same card, HOME, request and complete control dictionary.
   The transport only allows a Set after the idle n086 layout with no
   credentials or epoch field, and a non-wrapping revision. An empty initial
   name requires revision zero. A different record remains available for
   observation. A read alone grants no permission.
2. Inside the authorized Set callback, convert the complete borrowed
   `network_core::Apn` projection with `ApnSet::from_fields(apn.fields(), reopen)`.
   Check for exclusive control, no conflicting traffic and permission to
   interrupt the primary PDN. **Even with reopen false**, a pending change
   can close an opening or active SIM1 session. Only after these checks may
   MM mark the request with `allow_session_close()`.
3. Use the existing durable attempt journal and serial. Submit the marked
   value once via `io.set_apn_on(binding, serial, now_ns, deadline_ns, file, set)`
   to a fresh write-only descriptor. It emits one canonical anonymous request,
   at most 117 bytes, without LF. No APN data should enter logs.
4. `Written` records full queue delivery. Independently confirm the same
   owner, HOME and matching local template with the next revision, no pending
   work, no reopen and no authentication. Even this does not prove which APN
   the modem applied to a live CID. InitialSubmit requires its own separate
   authorization and fresh evidence. An unknown delivery blocks both slots.

## Outcomes

`Err` means the library did not enter the write syscall. `Written` records
full byte acceptance only. The originating engine still needs its own
verdict. A short write or any syscall error gives `Unknown`. Further writes
on both SIMs, including inbox acknowledgements, stop. The original
`io.uncertain()` pair survives interruption and changes of binding.
Only independent evidence for exactly that pair permits
`io.reconcile(binding, serial, Outcome::Confirmed | Outcome::Rejected)`.
The consumed serial stays consumed. On process loss the MM journal must
retain the barrier and prevent replay. The library stores no subscriber
data or persistent journal.

## Verification

Run the following commands with Rust 1.89 or newer.

```sh
cargo test --locked --offline -j1
cargo clippy --locked --offline --all-targets -j1 -- -D warnings
cargo build --locked --offline --release -j1
```

Tests use synthetic regular files and nonblocking pipes. Set `EVIDENCE` to an
existing directory to collect private per-run fixtures there. They are
retained for inspection. No test opens a real modem endpoint.
